//! `subtitle`：ASR 引擎抽象、中文智能断句、`.srt` / `.txt` / `.ass` 生成与硬字幕烧录（`M2-04`）。
//!
//! 严格对齐 `docs/spec.md` 第 2.2 / 2.3 / 4.3-B / 5.5 / 6.1 节与 `docs/plan.md` 的 `M2-04`：
//!
//! * **CLI / HTTP 差异彻底隔离**：`sherpa-onnx-offline` 参数拼装、原始 stdout 解析与
//!   远程 Whisper 状态码映射**只允许**出现在 [`adapter`] 子模块；本模块的业务管线只消费
//!   规范化后的 [`RawAsrSegment`]（整数毫秒）与 [`SubtitleCue`]。
//! * **纯逻辑可单测**：断句、时间戳比例切分、SRT/TXT/ASS 序列化、`fontsdir` 转义与
//!   烧录参数构建全部是纯函数，单元测试不依赖 GUI、网络或真实模型。
//! * **零系统 `PATH` 依赖**：`ffmpeg` 由 IPC 层经 [`crate::env_check::resolve_sidecar`]
//!   解析为绝对路径后注入，执行期不再触碰环境变量。
//! * **受管子进程**：一切 `ffmpeg` 一律经 [`TaskProcessGuard`]（[`TaskContext::processes`]）
//!   启动，取消时强杀整棵进程树并回收句柄，杜绝僵尸进程（AGENTS.md 第 3.2 节）。
//!
//! 健壮性约束（AGENTS.md 第 6.1 节）：生产路径严禁 `.unwrap()` / `.expect()` /
//! `panic!()` / `todo!()`。

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::sync::Arc;

use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

use crate::domain::{JobResult, JobStage, MediaAsset, MediaKind, SubtitleCue, SubtitleStyleId};
use crate::env_check;
use crate::error::{AppError, ErrorCode};
use crate::media_io;
use crate::process_guard::TaskProcessGuard;
use crate::task_runner::TaskContext;

pub mod adapter;

// ---------------------------------------------------------------------------
// 常量
// ---------------------------------------------------------------------------

/// 单行字幕的最大字符数（`chars().count()`，`docs/spec.md` 第 4.3 节 B 项建议值）。
pub const MAX_CUE_LINE_CHARS: usize = 18;

/// ASS 画布宽度基线（`docs/spec.md` 第 5.5 节锁定值）。
pub const ASS_PLAY_RES_X: u32 = 1920;

/// ASS 画布高度基线（`docs/spec.md` 第 5.5 节锁定值）。
pub const ASS_PLAY_RES_Y: u32 = 1080;

/// 白字黑描边微阴影样式名（首版固定 2 套之一）。
pub const STYLE_CLASSIC_WHITE_OUTLINE: &str = "ClassicWhiteOutline";

/// 半透明深底白字样式名（首版固定 2 套之一）。
pub const STYLE_SOFT_BOX_DARK: &str = "SoftBoxDark";

/// 烧录音频流的处理方式：原样拷贝，绝不二次编码。
const BURN_IN_AUDIO_CODEC: &str = "copy";

/// 软编兜底编码器（BSD 协议，AGENTS.md 第 5.1 节）。
const FALLBACK_ENCODER: &str = "libopenh264";

/// 烧录字体目录缺失时的错误提示。
const FONT_DIR_MISSING: &str = "内置字幕字体缺失，请重新安装 VoxTrim。";

/// 未勾选任何输出内容时的错误提示。
const NO_OUTPUT_SELECTED: &str = "未选择任何字幕输出内容，请至少勾选 SRT、TXT 或硬字幕烧录。";

/// `ffmpeg` 诊断信息保留的最大字符数。
const DIAGNOSTIC_TAIL_CHARS: usize = 400;

/// `ffmpeg` stderr 捕获上限（字节），防止异常输出无限增长。
const STDERR_CAPTURE_LIMIT: usize = 64 * 1024;

/// 中文断句的标点集合：句末标点与句中停顿标点。
///
/// 仅收录全角中文标点：半角 `.` / `,` 会破坏「1.5 倍」「版本 1.2」这类片段，
/// 因此不参与切分，交给 [`MAX_CUE_LINE_CHARS`] 硬切兜底。
const CLAUSE_DELIMITERS: [char; 6] = ['。', '！', '？', '；', '，', '、'];

// ---------------------------------------------------------------------------
// ASR 引擎抽象（dyn 兼容，零 `async-trait`）
// ---------------------------------------------------------------------------

/// 一次语音识别的归一化参数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AsrTranscribeParams {
    /// 识别引擎类型（本地 / 远程），仅用于日志与分支溯源。
    pub engine: crate::domain::AsrEngineKind,
    /// 模型标识（本地为模型目录名，远程为模型名）；空串表示由适配器按目录名推断。
    pub model_id: String,
    /// 语种；空串表示自动识别（等价于 `"auto"`）。
    pub language: String,
    /// 待识别音频总时长（毫秒），用于进度换算与时间轴兜底。
    pub duration_ms: u64,
}

impl AsrTranscribeParams {
    /// 归一化后的语种：空白一律回落为 `"auto"`。
    #[must_use]
    pub fn normalized_language(&self) -> &str {
        let trimmed = self.language.trim();
        if trimmed.is_empty() {
            "auto"
        } else {
            trimmed
        }
    }
}

/// 适配器到核心管线的**唯一**中间结构（整数毫秒，禁止浮点秒）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawAsrSegment {
    /// 起点（毫秒）。
    pub start_ms: u64,
    /// 终点（毫秒）。
    pub end_ms: u64,
    /// 识别文本（未断句的原始整段）。
    pub text: String,
}

/// ASR 引擎抽象。
///
/// 使用 `Pin<Box<dyn Future>>` 而非 `async fn`，以保持 dyn 兼容（生产路径通过
/// `Arc<dyn AsrEngine>` 注入），同时**不引入** `async-trait` 依赖 —— 与
/// [`crate::vad_cut::VadEngine`] 保持完全一致的风格。
pub trait AsrEngine: Send + Sync {
    /// 识别给定 16kHz 单声道 WAV，返回已断句的规范化字幕条目。
    fn transcribe<'a>(
        &'a self,
        wav_path: &'a Path,
        params: &'a AsrTranscribeParams,
        cancel: &'a CancellationToken,
        on_progress: &'a (dyn Fn(f32) + Send + Sync),
    ) -> AsrFuture<'a>;
}

/// [`AsrEngine::transcribe`] 的 boxed future。
pub type AsrFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Vec<SubtitleCue>, AppError>> + Send + 'a>>;

// ---------------------------------------------------------------------------
// 纯逻辑：中文智能断句
// ---------------------------------------------------------------------------

/// 是否为中文断句标点。
#[must_use]
pub fn is_clause_delimiter(ch: char) -> bool {
    CLAUSE_DELIMITERS.contains(&ch)
}

/// 取出缓冲区内容并清空；全空白返回 `None`（丢弃空文本）。
fn take_clause(buffer: &mut String) -> Option<String> {
    let trimmed = buffer.trim().to_string();
    buffer.clear();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

/// 按中文标点把一段文本切成子句，标点保留在前一个子句末尾。
///
/// 换行同样作为硬断点，避免识别结果里的换行把两句话粘在一条字幕里。
#[must_use]
pub fn split_clauses(text: &str) -> Vec<String> {
    let mut clauses: Vec<String> = Vec::new();
    let mut buffer = String::new();

    for ch in text.chars() {
        if ch == '\r' || ch == '\n' {
            if let Some(clause) = take_clause(&mut buffer) {
                clauses.push(clause);
            }
            continue;
        }
        buffer.push(ch);
        if is_clause_delimiter(ch) {
            if let Some(clause) = take_clause(&mut buffer) {
                clauses.push(clause);
            }
        }
    }

    if let Some(clause) = take_clause(&mut buffer) {
        clauses.push(clause);
    }
    clauses
}

/// 把超长（无标点）子句按字符数硬切为不超过 `max_chars` 的片段。
#[must_use]
pub fn hard_split(clause: &str, max_chars: usize) -> Vec<String> {
    let limit = max_chars.max(1);
    let mut pieces: Vec<String> = Vec::new();
    let mut buffer = String::new();
    let mut count = 0usize;

    for ch in clause.chars() {
        buffer.push(ch);
        count += 1;
        if count == limit {
            if let Some(piece) = take_clause(&mut buffer) {
                pieces.push(piece);
            }
            count = 0;
        }
    }
    if let Some(piece) = take_clause(&mut buffer) {
        pieces.push(piece);
    }
    pieces
}

/// 把一段原始识别文本切成最终的字幕行（先按标点，再按字数硬切）。
#[must_use]
pub fn split_segment_text(text: &str, max_chars: usize) -> Vec<String> {
    split_clauses(text)
        .iter()
        .flat_map(|clause| hard_split(clause, max_chars))
        .collect()
}

/// 片段的切分权重（字符数，至少 1，避免零权重导致除零）。
fn piece_weight(piece: &str) -> u64 {
    let count = piece.chars().count();
    if count == 0 {
        1
    } else {
        u64::try_from(count).unwrap_or(u64::MAX)
    }
}

/// 把适配器输出的原始段落规范化为最终字幕条目。
///
/// 处理顺序（严格对齐 `docs/plan.md` `M2-04`）：
/// 1. 丢弃 `end <= start` 的段落与全空白文本；
/// 2. 按 [`CLAUSE_DELIMITERS`] 切分子句，超长无标点句按 `max_chars` 硬切；
/// 3. 子句时间戳按**字符数比例**线性切分，各片段时长之和严格等于原段时长；
/// 4. 丢弃切分后 `end <= start` 的零长片段；
/// 5. `index` 从 1 连续递增。
#[must_use]
pub fn cues_from_segments(segments: &[RawAsrSegment], max_chars: usize) -> Vec<SubtitleCue> {
    let mut cues: Vec<SubtitleCue> = Vec::new();

    for segment in segments {
        if segment.end_ms <= segment.start_ms {
            continue;
        }
        let pieces = split_segment_text(&segment.text, max_chars);
        if pieces.is_empty() {
            continue;
        }

        let weights: Vec<u64> = pieces.iter().map(|piece| piece_weight(piece)).collect();
        let total: u64 = weights
            .iter()
            .fold(0u64, |sum, weight| sum.saturating_add(*weight));
        if total == 0 {
            continue;
        }

        let span = segment.end_ms.saturating_sub(segment.start_ms);
        let mut cumulative: u64 = 0;
        let mut cursor = segment.start_ms;

        for (piece, weight) in pieces.iter().zip(weights.iter()) {
            cumulative = cumulative.saturating_add(*weight);
            // 整数比例切分：末次 `cumulative == total` 时边界严格落在原段终点
            let boundary = segment
                .start_ms
                .saturating_add(span.saturating_mul(cumulative) / total)
                .min(segment.end_ms);
            if boundary > cursor {
                cues.push(SubtitleCue {
                    index: 0,
                    start_ms: cursor,
                    end_ms: boundary,
                    text: piece.clone(),
                });
                cursor = boundary;
            }
        }
    }

    for (position, cue) in cues.iter_mut().enumerate() {
        cue.index = u32::try_from(position)
            .unwrap_or(u32::MAX)
            .saturating_add(1);
    }
    cues
}

// ---------------------------------------------------------------------------
// 纯逻辑：SRT / TXT
// ---------------------------------------------------------------------------

/// 把毫秒格式化为 SRT 时间戳 `HH:MM:SS,mmm`。
#[must_use]
pub fn format_srt_timestamp(millis: u64) -> String {
    let hours = millis / 3_600_000;
    let minutes = (millis % 3_600_000) / 60_000;
    let seconds = (millis % 60_000) / 1000;
    let millis_part = millis % 1000;
    format!("{hours:02}:{minutes:02}:{seconds:02},{millis_part:03}")
}

/// 单行文本：把内部换行折叠为空格，避免破坏 SRT 段落结构。
fn single_line(text: &str) -> String {
    text.chars()
        .map(|ch| if ch == '\r' || ch == '\n' { ' ' } else { ch })
        .collect::<String>()
        .trim()
        .to_string()
}

/// 生成 `.srt` 全文（`index\r\nstart --> end\r\ntext\r\n\r\n`）。
#[must_use]
pub fn build_srt(cues: &[SubtitleCue]) -> String {
    let mut output = String::new();
    for cue in cues {
        output.push_str(&cue.index.to_string());
        output.push_str("\r\n");
        output.push_str(&format_srt_timestamp(cue.start_ms));
        output.push_str(" --> ");
        output.push_str(&format_srt_timestamp(cue.end_ms));
        output.push_str("\r\n");
        output.push_str(&single_line(&cue.text));
        output.push_str("\r\n\r\n");
    }
    output
}

/// 生成 `.txt` 全文（每行一条字幕，行尾 `\r\n`）。
#[must_use]
pub fn build_txt(cues: &[SubtitleCue]) -> String {
    let mut output = String::new();
    for cue in cues {
        let line = single_line(&cue.text);
        if line.is_empty() {
            continue;
        }
        output.push_str(&line);
        output.push_str("\r\n");
    }
    output
}

// ---------------------------------------------------------------------------
// 纯逻辑：ASS
// ---------------------------------------------------------------------------

/// 把毫秒格式化为 ASS 时间戳 `H:MM:SS.cc`（厘秒）。
#[must_use]
pub fn format_ass_timestamp(millis: u64) -> String {
    let hours = millis / 3_600_000;
    let minutes = (millis % 3_600_000) / 60_000;
    let seconds = (millis % 60_000) / 1000;
    let centis = (millis % 1000) / 10;
    format!("{hours}:{minutes:02}:{seconds:02}.{centis:02}")
}

/// 转义 ASS 文本正文。
///
/// * 换行（`\r\n` / `\n` / `\r`）→ 单个 `\N`（ASS 硬换行）；
/// * `{` / `}` → 全角（杜绝 `{\...}` 覆盖标签注入）；
/// * `\` → 全角反斜杠（杜绝手工拼出 `\N` 之外的覆盖指令）。
///
/// 必须先把换行折叠成占位符、再写入 `\N`，否则刚写入的 `\N` 会被反斜杠替换
/// 规则二次破坏；`\r\n` 是**一个**换行而非两个，绝不能产出 `\N\N`。
#[must_use]
pub fn escape_ass_text(text: &str) -> String {
    // 第一遍：反斜杠与花括号全角化，换行统一折叠为单一 '\n' 占位符
    let mut normalized = String::with_capacity(text.len());
    let mut pending_newline = false;
    for ch in text.chars() {
        match ch {
            '\r' => {
                // `\r` 先挂起，等下一个字符判断是否为 `\r\n`
                pending_newline = true;
            }
            '\n' => {
                // `\r\n` 与孤立 `\n` 都只产生**一个**换行
                normalized.push('\n');
                pending_newline = false;
            }
            _ => {
                if pending_newline {
                    // 孤立的 `\r` 同样视为一个换行
                    normalized.push('\n');
                    pending_newline = false;
                }
                match ch {
                    '\\' => normalized.push('＼'),
                    '{' => normalized.push('｛'),
                    '}' => normalized.push('｝'),
                    other => normalized.push(other),
                }
            }
        }
    }
    if pending_newline {
        normalized.push('\n');
    }

    // 第二遍：把占位符换行改写为 ASS 硬换行 `\N`
    normalized
        .split('\n')
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<&str>>()
        .join("\\N")
}

/// 样式标识对应的 ASS 样式名。
#[must_use]
pub fn style_name(style_id: SubtitleStyleId) -> &'static str {
    match style_id {
        SubtitleStyleId::ClassicWhiteOutline => STYLE_CLASSIC_WHITE_OUTLINE,
        SubtitleStyleId::SoftBoxDark => STYLE_SOFT_BOX_DARK,
    }
}

/// 清洗注入的字体名：`,` 是 ASS Style 行分隔符，必须替换为空。
fn sanitize_font_name(font_name: &str) -> String {
    let cleaned = font_name
        .chars()
        .map(|ch| {
            if ch == ',' || ch == '\r' || ch == '\n' {
                ' '
            } else {
                ch
            }
        })
        .collect::<String>()
        .trim()
        .to_string();
    if cleaned.is_empty() {
        "sans-serif".to_string()
    } else {
        cleaned
    }
}

/// 生成 `.ass` 全文（`PlayRes` 锁定 1920×1080，固定两套样式）。
///
/// `font_name` 由调用方注入，必须精确指向随包内置 OFL 中文字体的 Family Name，
/// 并与烧录命令的 `fontsdir=` 配合，确保 Windows / macOS 中文零乱码。
#[must_use]
pub fn build_ass(cues: &[SubtitleCue], style_id: SubtitleStyleId, font_name: &str) -> String {
    let font = sanitize_font_name(font_name);
    let mut output = String::new();

    output.push_str("[Script Info]\n");
    output.push_str("; Generated by VoxTrim\n");
    output.push_str("ScriptType: v4.00+\n");
    output.push_str(&format!("PlayResX: {ASS_PLAY_RES_X}\n"));
    output.push_str(&format!("PlayResY: {ASS_PLAY_RES_Y}\n"));
    output.push_str("WrapStyle: 2\n");
    output.push_str("ScaledBorderAndShadow: yes\n");
    output.push_str("YCbCr Matrix: TV.709\n\n");

    output.push_str("[V4+ Styles]\n");
    output.push_str(
        "Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, \
         BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, \
         BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n",
    );
    // 白字 + 黑描边 + 微阴影
    output.push_str(&format!(
        "Style: {STYLE_CLASSIC_WHITE_OUTLINE},{font},64,&H00FFFFFF,&H000000FF,&H00000000,\
         &H64000000,0,0,0,0,100,100,0,0,1,3,1,2,80,80,90,1\n"
    ));
    // 半透明深底 + 白字（BorderStyle=3 为不透明底框，Outline 即内边距）
    output.push_str(&format!(
        "Style: {STYLE_SOFT_BOX_DARK},{font},58,&H00FFFFFF,&H000000FF,&H99000000,\
         &H99000000,0,0,0,0,100,100,0,0,3,14,0,2,80,80,90,1\n\n"
    ));

    output.push_str("[Events]\n");
    output.push_str(
        "Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n",
    );
    let style = style_name(style_id);
    for cue in cues {
        let text = escape_ass_text(&cue.text);
        if text.is_empty() {
            continue;
        }
        output.push_str(&format!(
            "Dialogue: 0,{},{},{style},,0,0,0,,{}\n",
            format_ass_timestamp(cue.start_ms),
            format_ass_timestamp(cue.end_ms),
            text
        ));
    }

    output
}

// ---------------------------------------------------------------------------
// 纯逻辑：FFmpeg filtergraph 转义与烧录参数
// ---------------------------------------------------------------------------

/// 路径的文本表示（非法 UTF-8 用替换符，绝不 panic）。
fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// 第一层转义：filter **option 值**（`av_opt_set_from_string`）。
///
/// `:` 分隔同一滤镜的多个选项、`\` 是转义符、`'` 是引号，三者都必须加反斜杠。
fn escape_filter_value(value: &str) -> String {
    let mut output = String::with_capacity(value.len() * 2);
    for ch in value.chars() {
        match ch {
            '\\' => output.push_str("\\\\"),
            ':' => output.push_str("\\:"),
            '\'' => output.push_str("\\'"),
            other => output.push(other),
        }
    }
    output
}

/// 第二层转义：**filtergraph** 层（`avfilter_graph_parse`）。
///
/// 该层把 `,` / `;` 视为滤镜分隔符、`[` / `]` 视为标签边界，`\` 与 `'` 同样是
/// 特殊字符；`:` 在这一层**不是**特殊字符，因此不会被重复转义。
fn escape_graph_value(value: &str) -> String {
    let mut output = String::with_capacity(value.len() * 2);
    for ch in value.chars() {
        match ch {
            '\\' => output.push_str("\\\\"),
            '\'' => output.push_str("\\'"),
            ',' => output.push_str("\\,"),
            ';' => output.push_str("\\;"),
            '[' => output.push_str("\\["),
            ']' => output.push_str("\\]"),
            other => output.push(other),
        }
    }
    output
}

/// 把文件系统路径转义为可安全嵌入 `ass=filename=...:fontsdir=...` 的形式。
///
/// 遵循「逐层转义」（先 option 值、再 filtergraph）：Windows 盘符冒号 `C:`、
/// 反斜杠分隔符与路径中的空格都必须能通过两层解析还原为原始路径。
#[must_use]
pub fn escape_fontsdir_filter_arg(path: &str) -> String {
    escape_graph_value(&escape_filter_value(path))
}

/// 构建「单次转码 + ASS 硬字幕烧录」的 `ffmpeg` 参数。
///
/// 视频由调用方注入编码器（硬件优先，失败后由调用方换下一个候选），
/// 音频**原样拷贝**，且统一注入 `-progress pipe:1 -nostats -loglevel error`
/// （`docs/spec.md` 第 4.3 节 C 项）。
#[must_use]
pub fn build_burn_in_args(
    input: &Path,
    ass_path: &Path,
    fonts_dir: &Path,
    output: &Path,
    encoder: &str,
) -> Vec<String> {
    let filter = format!(
        "ass=filename={}:fontsdir={}",
        escape_fontsdir_filter_arg(&path_text(ass_path)),
        escape_fontsdir_filter_arg(&path_text(fonts_dir))
    );

    vec![
        "-hide_banner".to_string(),
        "-y".to_string(),
        "-i".to_string(),
        path_text(input),
        "-vf".to_string(),
        filter,
        "-c:v".to_string(),
        encoder.to_string(),
        "-pix_fmt".to_string(),
        "yuv420p".to_string(),
        "-c:a".to_string(),
        BURN_IN_AUDIO_CODEC.to_string(),
        "-movflags".to_string(),
        "+faststart".to_string(),
        "-progress".to_string(),
        "pipe:1".to_string(),
        "-nostats".to_string(),
        "-loglevel".to_string(),
        "error".to_string(),
        path_text(output),
    ]
}

/// 视频编码器的尝试顺序：平台硬件编码器优先，`libopenh264` 软编兜底。
fn encoder_candidates() -> Vec<&'static str> {
    let mut candidates: Vec<&'static str> = Vec::with_capacity(2);
    if let Some(encoder) = env_check::preferred_hw_encoder() {
        candidates.push(encoder);
    }
    candidates.push(FALLBACK_ENCODER);
    candidates
}

// ---------------------------------------------------------------------------
// 受管 ffmpeg 执行
// ---------------------------------------------------------------------------

/// 有界读取管道尾部内容，防止 stderr 写满导致子进程死锁。
async fn read_tail(mut reader: impl AsyncReadExt + Unpin, limit: usize) -> String {
    let mut buffer = [0u8; 1024];
    let mut collected: Vec<u8> = Vec::new();
    loop {
        match reader.read(&mut buffer).await {
            Ok(0) => break,
            Ok(read) => {
                collected.extend_from_slice(&buffer[..read]);
                if collected.len() > limit {
                    let excess = collected.len() - limit;
                    collected.drain(..excess);
                }
            }
            Err(_) => break,
        }
    }
    String::from_utf8_lossy(&collected).into_owned()
}

/// 截取诊断尾部（脱敏由 [`AppError`] 构造统一完成）。
fn summarize_diagnostic(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return "（进程未输出诊断信息）".to_string();
    }
    let tail: String = trimmed
        .chars()
        .rev()
        .take(DIAGNOSTIC_TAIL_CHARS)
        .collect::<String>();
    tail.chars().rev().collect::<String>().trim().to_string()
}

/// 经 [`TaskProcessGuard`] 执行一次带进度回调的 `ffmpeg` 命令。
///
/// 与 `vad_cut` 内的同名私有实现保持同一模式（`run_managed_ffmpeg` 为该模块私有，
/// 不得跨模块调用，故此处按同模式自行实现）。
async fn run_managed_ffmpeg(
    guard: &TaskProcessGuard,
    binary: &Path,
    args: &[String],
    expected_duration_ms: u64,
    cancel: &CancellationToken,
    on_progress: impl FnMut(f32),
) -> Result<(), AppError> {
    let mut command = Command::new(binary);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let spawned = guard.spawn(command)?;
    let handle = spawned.handle;

    let body = async move {
        let mut on_progress = on_progress;
        let progress_task = async move {
            if let Some(stdout) = spawned.stdout {
                let mut lines = BufReader::new(stdout).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    if let Some(elapsed_us) = media_io::parse_progress_us(&line) {
                        on_progress(media_io::progress_percent_us(
                            elapsed_us,
                            expected_duration_ms,
                        ));
                    }
                }
            }
        };
        let stderr_task = async move {
            match spawned.stderr {
                Some(stderr) => read_tail(stderr, STDERR_CAPTURE_LIMIT).await,
                None => String::new(),
            }
        };

        let ((), stderr_text) = tokio::join!(progress_task, stderr_task);
        let status = guard.wait(handle).await?;
        if status.success() {
            Ok(())
        } else {
            Err(AppError::new(
                ErrorCode::EncodeFailed,
                format!(
                    "ffmpeg 退出码 {:?}：{}",
                    status.code(),
                    summarize_diagnostic(&stderr_text)
                ),
            ))
        }
    };

    tokio::select! {
        biased;
        () = cancel.cancelled() => {
            // 取消优先：强杀整棵进程树后回收句柄，绝不留下孤儿进程
            let terminate = guard.terminate_all();
            let _ = guard.wait(handle).await;
            if let Err(error) = terminate {
                tracing::warn!(
                    code = error.code.as_str(),
                    detail = %error.detail,
                    "取消时强杀 ffmpeg 进程树失败"
                );
            }
            Err(AppError::new(ErrorCode::TaskCancelled, "字幕任务已被取消"))
        }
        outcome = body => outcome,
    }
}

// ---------------------------------------------------------------------------
// 校验与路径
// ---------------------------------------------------------------------------

/// 校验素材是否具备音频轨（字幕提取的前提）。
///
/// # Errors
///
/// 视频无音轨时返回 [`ErrorCode::MediaNoAudioStream`]。
fn ensure_audio_stream(asset: &MediaAsset) -> Result<(), AppError> {
    let has_audio = asset.audio_codec.is_some() || asset.kind == MediaKind::Audio;
    if has_audio {
        return Ok(());
    }
    Err(AppError::new(
        ErrorCode::MediaNoAudioStream,
        format!("素材 {} 不含音频轨，无法提取字幕", asset.file_name),
    ))
}

/// 校验导出前缀可作为**单个**安全文件名（不含路径分隔符与 `..`）。
fn validate_output_base_name(base: &str) -> Result<(), AppError> {
    let trimmed = base.trim();
    if trimmed.is_empty() {
        return Err(AppError::new(
            ErrorCode::InternalIoError,
            "导出文件名为空，拒绝写入",
        ));
    }
    if trimmed.contains('/') || trimmed.contains('\\') || trimmed.contains("..") {
        return Err(AppError::new(
            ErrorCode::InternalIoError,
            format!("导出文件名含非法路径片段，已拒绝：{base}"),
        ));
    }
    Ok(())
}

/// 写入一个文本产物并返回其绝对路径。
async fn write_text_output(path: &Path, content: &str) -> Result<PathBuf, AppError> {
    tokio::fs::write(path, content.as_bytes())
        .await
        .map_err(|error| {
            AppError::new(
                ErrorCode::InternalIoError,
                format!("无法写入字幕文件 {}：{error}", path.display()),
            )
        })?;
    Ok(path.to_path_buf())
}

/// 确认目标文件已落盘且非空。
async fn ensure_written(path: &Path) -> Result<u64, AppError> {
    match tokio::fs::metadata(path).await {
        Ok(meta) if meta.is_file() && meta.len() > 0 => Ok(meta.len()),
        Ok(_) => Err(AppError::new(
            ErrorCode::InternalIoError,
            format!("字幕文件写入后为空：{}", path.display()),
        )),
        Err(error) => Err(AppError::new(
            ErrorCode::InternalIoError,
            format!("无法读取字幕文件 {}：{error}", path.display()),
        )),
    }
}

// ---------------------------------------------------------------------------
// 单点「字幕提取」作业执行
// ---------------------------------------------------------------------------

/// 「字幕提取」作业的注入依赖。
///
/// 所有绝对路径与引擎实例均由 IPC 层解析完成（[`TaskContext`] 不携带 `AppHandle`），
/// 执行期不再触碰任何全局 `PATH` 或环境变量。
pub struct SubtitleJobDeps {
    /// 内置 `ffmpeg` 绝对路径。
    pub ffmpeg: PathBuf,
    /// 内置 OFL 字体目录（烧录用 `fontsdir`）。
    pub fonts_dir: PathBuf,
    /// 内置 OFL 字体 Family Name（写入 ASS 样式）。
    pub font_name: String,
    /// ASR 引擎（本地或远程）。
    pub engine: Arc<dyn AsrEngine>,
    /// 已提取（或复用缓存）的 16kHz 单声道 WAV 绝对路径。
    pub wav_path: PathBuf,
}

/// 执行单点「字幕提取」作业（含可选硬字幕烧录）。
///
/// 阶段与进度映射：`Probing(5%)` → `PreparingMedia(15%)` →
/// `Transcribing(25% ~ 75%)` → `Rendering(80% ~ 92%，仅烧录)` → `Finalizing(95%)`。
///
/// * **纯提取**：跳过视频重编码，只写 `.srt` / `.txt`；
/// * **烧录**：`.ass` 写到作业目录 `subtitles.ass`，单次 `ffmpeg` 转码输出 `<base>.mp4`；
///   `MediaKind::Audio` 自动忽略 `burn_in`。
///
/// # Errors
///
/// * 无音轨 → [`ErrorCode::MediaNoAudioStream`]；
/// * 未选择任何输出内容或文件名非法 → [`ErrorCode::InternalIoError`]；
/// * 识别失败 → 由 [`AsrEngine`] 如实上抛（`MODEL_MISSING` / `INFER_TIMEOUT` /
///   `INFER_REMOTE_AUTH_FAILED` / `INFER_REMOTE_RATE_LIMIT` / `ENCODE_FAILED`）；
/// * 烧录全部编码器失败 → [`ErrorCode::EncodeFailed`]；
/// * 取消 → [`ErrorCode::TaskCancelled`]（立即上抛，不吞并）。
pub async fn run_subtitle_job(
    ctx: TaskContext,
    request: &crate::domain::TaskRequest,
    asset: &MediaAsset,
    deps: SubtitleJobDeps,
) -> Result<JobResult, AppError> {
    ctx.reporter()
        .report(JobStage::Probing, 5.0, "正在校验字幕参数...");

    ensure_audio_stream(asset)?;
    let config = request.subtitle.as_ref().ok_or_else(|| {
        AppError::new(
            ErrorCode::InternalIoError,
            "该执行分支要求携带字幕配置（subtitle）",
        )
    })?;
    validate_output_base_name(&request.output_base_name)?;

    let has_video = asset.kind == MediaKind::Video && asset.video_codec.is_some();
    // `MediaKind::Audio` 自动忽略 burn_in（无视频轨可烧）
    let burn_in = config.burn_in && has_video;
    if !burn_in && !config.export_srt && !config.export_txt {
        return Err(AppError::with_message(
            ErrorCode::InternalIoError,
            NO_OUTPUT_SELECTED,
            "未勾选 SRT / TXT，且当前素材无可烧录视频轨，任务没有可交付产物。",
        ));
    }

    let output_dir = PathBuf::from(&request.output_dir);
    tokio::fs::create_dir_all(&output_dir)
        .await
        .map_err(|error| {
            AppError::new(
                ErrorCode::InternalIoError,
                format!("无法创建导出目录 {}：{error}", output_dir.display()),
            )
        })?;

    ctx.reporter()
        .report(JobStage::PreparingMedia, 15.0, "正在准备语音识别...");

    if !deps.wav_path.is_file() {
        return Err(AppError::new(
            ErrorCode::EncodeFailed,
            format!("待识别音频不存在：{}", deps.wav_path.display()),
        ));
    }

    ctx.reporter()
        .report(JobStage::Transcribing, 25.0, "正在识别语音...");

    let params = AsrTranscribeParams {
        engine: config.engine,
        model_id: config.model_id.clone().unwrap_or_default(),
        language: config.language.clone(),
        duration_ms: asset.duration_ms,
    };
    let cancel = ctx.cancel_token();
    let reporter = ctx.reporter();
    let on_progress = move |percent: f32| {
        // 25% ~ 75% 留给识别阶段，避免与渲染阶段抢跑
        reporter.report(
            JobStage::Transcribing,
            25.0 + percent.clamp(0.0, 100.0) * 0.5,
            "正在识别语音...",
        );
    };

    let cues = deps
        .engine
        .transcribe(&deps.wav_path, &params, &cancel, &on_progress)
        .await?;

    if ctx.is_cancelled() {
        return Err(AppError::new(ErrorCode::TaskCancelled, "字幕任务已被取消"));
    }

    // ---- 纯提取产物：SRT / TXT（不涉及任何视频重编码） ----
    let base_name = request.output_base_name.trim();
    let mut output_srt_path: Option<String> = None;
    let mut output_txt_path: Option<String> = None;
    let mut smallest_written: Option<u64> = None;

    if config.export_srt {
        let path = output_dir.join(format!("{base_name}.srt"));
        write_text_output(&path, &build_srt(&cues)).await?;
        let bytes = ensure_written(&path).await?;
        smallest_written = Some(smallest_written.map_or(bytes, |current| current.min(bytes)));
        output_srt_path = Some(path_text(&path));
    }
    if config.export_txt {
        let path = output_dir.join(format!("{base_name}.txt"));
        write_text_output(&path, &build_txt(&cues)).await?;
        let bytes = ensure_written(&path).await?;
        smallest_written = Some(smallest_written.map_or(bytes, |current| current.min(bytes)));
        output_txt_path = Some(path_text(&path));
    }

    // ---- 可选：单次转码完成 ASS 硬字幕烧录 ----
    let mut output_media_path: Option<String> = None;
    let mut output_size_bytes: Option<u64> = smallest_written;

    if burn_in {
        // 字体目录是硬字幕中文字形的唯一来源：缺失时如实失败，
        // 绝不让 ffmpeg 静默回退到系统字体（AGENTS.md 第 5.1 节红线）。
        if !deps.fonts_dir.is_dir() {
            return Err(AppError::with_message(
                ErrorCode::EnvBinaryMissing,
                FONT_DIR_MISSING,
                format!("内置字体目录不存在或不可读：{}", deps.fonts_dir.display()),
            ));
        }

        ctx.reporter()
            .report(JobStage::Rendering, 80.0, "正在烧录硬字幕...");

        let ass_path = ctx.job_dir().join("subtitles.ass");
        let ass_text = build_ass(&cues, config.style_id, &deps.font_name);
        write_text_output(&ass_path, &ass_text).await?;
        ensure_written(&ass_path).await?;

        let output = output_dir.join(format!("{base_name}.mp4"));
        let guard = ctx.processes();
        let input = PathBuf::from(&asset.source_path);
        let mut last_error: Option<AppError> = None;
        let mut succeeded = false;

        for encoder in encoder_candidates() {
            let args = build_burn_in_args(&input, &ass_path, &deps.fonts_dir, &output, encoder);
            let outcome = run_managed_ffmpeg(
                &guard,
                &deps.ffmpeg,
                &args,
                asset.duration_ms,
                &cancel,
                |pct| {
                    ctx.reporter().report(
                        JobStage::Rendering,
                        80.0 + pct.clamp(0.0, 100.0) * 0.12,
                        "正在烧录硬字幕...",
                    );
                },
            )
            .await;

            match outcome {
                Ok(()) => {
                    last_error = None;
                    succeeded = true;
                    break;
                }
                // 取消必须立即上抛，绝不降级重试
                Err(error) if error.code == ErrorCode::TaskCancelled => return Err(error),
                Err(error) => {
                    tracing::warn!(
                        code = error.code.as_str(),
                        encoder = %encoder,
                        detail = %error.detail,
                        "字幕烧录失败，尝试下一个编码器"
                    );
                    last_error = Some(error);
                }
            }
        }

        if !succeeded {
            return Err(last_error.unwrap_or_else(|| {
                AppError::new(
                    ErrorCode::EncodeFailed,
                    format!("字幕烧录未产出有效成片：{}", output.display()),
                )
            }));
        }

        let written = ensure_written(&output).await?;
        output_media_path = Some(path_text(&output));
        output_size_bytes = Some(written);
    }

    ctx.reporter()
        .report(JobStage::Finalizing, 95.0, "正在收尾...");

    Ok(JobResult {
        job_id: ctx.job_id().to_string(),
        output_media_path,
        output_srt_path,
        output_txt_path,
        output_size_bytes,
        final_duration_ms: asset.duration_ms,
        elapsed_ms: ctx.elapsed_ms(),
        subtitle_cues: cues,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // -----------------------------------------------------------------
    // 测试夹具
    // -----------------------------------------------------------------

    fn cue(index: u32, start_ms: u64, end_ms: u64, text: &str) -> SubtitleCue {
        SubtitleCue {
            index,
            start_ms,
            end_ms,
            text: text.to_string(),
        }
    }

    fn raw(start_ms: u64, end_ms: u64, text: &str) -> RawAsrSegment {
        RawAsrSegment {
            start_ms,
            end_ms,
            text: text.to_string(),
        }
    }

    // -----------------------------------------------------------------
    // SRT 时间戳与文本格式
    // -----------------------------------------------------------------

    #[test]
    fn format_srt_timestamp_covers_zero_and_hour_boundary() {
        assert_eq!(format_srt_timestamp(0), "00:00:00,000");
        assert_eq!(format_srt_timestamp(999), "00:00:00,999");
        assert_eq!(format_srt_timestamp(3_661_234), "01:01:01,234");
        // 恰好 1 小时的进位边界
        assert_eq!(format_srt_timestamp(3_600_000), "01:00:00,000");
        assert_eq!(format_srt_timestamp(3_599_999), "00:59:59,999");
        // 两位数小时同样补零到 2 位
        assert_eq!(format_srt_timestamp(36_000_000), "10:00:00,000");
    }

    #[test]
    fn build_srt_uses_crlf_and_continuous_index() {
        let cues = vec![
            cue(1, 0, 1_500, "大家好，我是主播。"),
            cue(2, 1_500, 3_000, "今天聊三件事。"),
        ];
        let srt = build_srt(&cues);

        assert_eq!(
            srt,
            "1\r\n00:00:00,000 --> 00:00:01,500\r\n大家好，我是主播。\r\n\r\n\
             2\r\n00:00:01,500 --> 00:00:03,000\r\n今天聊三件事。\r\n\r\n"
        );
        // 段落间必须是空行 + CRLF，不得出现裸 LF
        assert!(
            !srt.replace("\r\n", "").contains('\n'),
            "SRT 只允许 CRLF 换行"
        );
        assert!(srt.ends_with("\r\n\r\n"), "SRT 必须以空行收尾");
    }

    #[test]
    fn build_srt_keeps_index_continuity_from_input_order() {
        let cues = cues_from_segments(&[raw(0, 1_000, "第一句。第二句。")], MAX_CUE_LINE_CHARS);
        let srt = build_srt(&cues);
        let indexes: Vec<&str> = srt
            .split("\r\n\r\n")
            .filter(|block| !block.trim().is_empty())
            .filter_map(|block| block.lines().next())
            .collect();

        assert_eq!(indexes, vec!["1", "2"], "index 必须从 1 连续递增：{srt}");
    }

    #[test]
    fn build_txt_writes_one_line_per_cue() {
        let cues = vec![cue(1, 0, 1_000, "第一行"), cue(2, 1_000, 2_000, "第二行")];
        assert_eq!(build_txt(&cues), "第一行\r\n第二行\r\n");

        // 内部换行必须折叠为单行，避免破坏「一行一条」约定
        let folded = build_txt(&[cue(1, 0, 1_000, "上半句\n下半句")]);
        assert_eq!(folded, "上半句 下半句\r\n");
    }

    // -----------------------------------------------------------------
    // ASS 文本转义与头部
    // -----------------------------------------------------------------

    #[test]
    fn escape_ass_text_maps_newline_braces_and_backslash() {
        assert_eq!(escape_ass_text("上句\n下句"), "上句\\N下句");
        assert_eq!(escape_ass_text("上句\r\n下句"), "上句\\N下句");
        // 花括号与反斜杠一律全角化，杜绝覆盖标签注入
        assert_eq!(escape_ass_text("{\\b1}粗体"), "｛＼b1｝粗体");
        assert_eq!(escape_ass_text("路径 C:\\tmp"), "路径 C:＼tmp");
        // 普通中文原样保留
        assert_eq!(escape_ass_text("大家好，我是主播。"), "大家好，我是主播。");
    }

    #[test]
    fn build_ass_locks_play_res_and_two_styles() {
        let ass = build_ass(
            &[cue(1, 0, 1_000, "测试")],
            SubtitleStyleId::ClassicWhiteOutline,
            "Noto Sans SC",
        );

        assert!(ass.contains("PlayResX: 1920"), "必须锁定 1920：{ass}");
        assert!(ass.contains("PlayResY: 1080"), "必须锁定 1080：{ass}");
        assert!(ass.contains("[Script Info]"));
        assert!(ass.contains("[V4+ Styles]"));
        assert!(ass.contains("[Events]"));
        assert!(
            ass.contains("Style: ClassicWhiteOutline,"),
            "必须包含第一套样式"
        );
        assert!(
            ass.contains("Style: SoftBoxDark,"),
            "必须包含第二套样式（首版固定两套）"
        );
        assert!(
            !ass.contains("Style: Default,"),
            "不得出现第三套样式或默认样式"
        );
        assert!(
            ass.contains("Noto Sans SC"),
            "字体名必须由调用方注入并写入样式行"
        );
    }

    #[test]
    fn build_ass_emits_one_dialogue_per_cue() {
        let cues = vec![
            cue(1, 0, 1_200, "第一句。"),
            cue(2, 1_200, 2_400, "第二句。"),
            cue(3, 2_400, 3_600, "第三句。"),
        ];
        let ass = build_ass(&cues, SubtitleStyleId::SoftBoxDark, "Noto Sans SC");
        let dialogue_lines: Vec<&str> = ass
            .lines()
            .filter(|line| line.starts_with("Dialogue:"))
            .collect();

        assert_eq!(
            dialogue_lines.len(),
            cues.len(),
            "Dialogue 行数必须等于 cue 数"
        );
        assert!(
            dialogue_lines
                .iter()
                .all(|line| line.contains(",SoftBoxDark,")),
            "全部 Dialogue 必须引用所选样式：{dialogue_lines:?}"
        );
        assert!(
            dialogue_lines[0].ends_with("第一句。"),
            "Dialogue 文本必须为转义后的正文：{}",
            dialogue_lines[0]
        );
        // 时间戳为 ASS 厘秒格式
        assert!(
            dialogue_lines[0].contains("0:00:00.00,0:00:01.20"),
            "ASS 时间戳格式错误：{}",
            dialogue_lines[0]
        );
    }

    #[test]
    fn ass_style_switch_only_changes_dialogue_style_reference() {
        let cues = vec![cue(1, 0, 1_000, "同一句")];
        let white = build_ass(&cues, SubtitleStyleId::ClassicWhiteOutline, "Noto Sans SC");
        let boxed = build_ass(&cues, SubtitleStyleId::SoftBoxDark, "Noto Sans SC");

        assert!(white.contains(",ClassicWhiteOutline,"));
        assert!(
            !white.contains(",SoftBoxDark,,"),
            "Dialogue 不应引用另一套样式"
        );
        assert!(boxed.contains(",SoftBoxDark,"));
        // 头部与两套样式定义完全一致
        let header = |text: &str| {
            text.split("[Events]")
                .next()
                .unwrap_or_default()
                .to_string()
        };
        assert_eq!(header(&white), header(&boxed));
    }

    // -----------------------------------------------------------------
    // fontsdir 转义与烧录参数
    // -----------------------------------------------------------------

    #[test]
    fn escape_fontsdir_matches_ffmpeg_verified_literal() {
        // 本断言锁定的是**已用随包 ffmpeg 实测通过**的转义结果：
        // 同一路径若只做 option 层转义（反斜杠不翻倍），libass 会把
        // `\P` `\v` `\t` 当成转义序列吃掉，路径塌缩为
        // `D:Projectvoxtrimtmpm204a bsubtitles.ass` 并报
        // `Could not create a libass track` / `Error initializing filters`。
        // 因此这里必须逐字锁定双层转义后的确切形态。
        assert_eq!(
            escape_fontsdir_filter_arg(r"D:\Project\voxtrim\tmp\m204\a b\subtitles.ass"),
            r"D\\:\\\\Project\\\\voxtrim\\\\tmp\\\\m204\\\\a b\\\\subtitles.ass"
        );
        // Unix 路径没有盘符冒号与反斜杠，应原样通过（仅 `/` 无需转义）
        assert_eq!(
            escape_fontsdir_filter_arg("/Applications/VoxTrim.app/fonts"),
            "/Applications/VoxTrim.app/fonts"
        );
    }

    #[test]
    fn escape_fontsdir_handles_drive_colon_backslash_and_space() {
        let raw = r"C:\Users\a b\fonts";
        let escaped = escape_fontsdir_filter_arg(raw);

        // 盘符冒号必须以反斜杠转义（option 层），且该反斜杠自身再被 filtergraph
        // 层翻倍，因此最终形态是 `C\\:`（两个反斜杠 + 冒号）
        assert!(escaped.starts_with(r"C\\:"), "盘符冒号未转义：{escaped}");
        // 所有反斜杠串长度均为偶数：不存在未转义的裸反斜杠
        let runs: Vec<usize> = escaped
            .split(|ch: char| ch != '\\')
            .map(str::len)
            .filter(|len| *len > 0)
            .collect();
        assert!(
            runs.iter().all(|len| len % 2 == 0),
            "存在未转义的裸反斜杠：{escaped}"
        );
        // 空格原样保留（不参与任何一层转义）
        assert!(escaped.contains("a b"), "空格不应被改写：{escaped}");
        // 反斜杠总数 = 3 个路径分隔符 × 4（两层各翻倍）
        //              + 1 个冒号转义反斜杠 × 2（仅 filtergraph 层翻倍）
        assert_eq!(
            escaped.matches('\\').count(),
            raw.matches('\\').count() * 4 + 2,
            "两层转义后的反斜杠数量不符：{escaped}"
        );
    }

    #[test]
    fn escape_fontsdir_escapes_apostrophe_and_graph_specials() {
        let escaped = escape_fontsdir_filter_arg("D:/O'Brien,fonts;x[y]");

        // 断言「无未转义的分隔符」：每个特殊字符前都必须有奇数个反斜杠
        for special in [',', ';', '[', ']', '\''] {
            let mut index = 0;
            let bytes: Vec<char> = escaped.chars().collect();
            let mut found = false;
            while index < bytes.len() {
                if bytes[index] == special {
                    found = true;
                    let mut backslashes = 0;
                    let mut cursor = index;
                    while cursor > 0 && bytes[cursor - 1] == '\\' {
                        backslashes += 1;
                        cursor -= 1;
                    }
                    assert!(backslashes % 2 == 1, "`{special}` 未被正确转义：{escaped}");
                }
                index += 1;
            }
            assert!(found, "特殊字符 `{special}` 不该在结果中消失：{escaped}");
        }
        // 单引号在 option 层与 graph 层各转义一次 → `\\\'`
        assert!(escaped.contains(r"\\\'"), "单引号转义层数不足：{escaped}");
        // 冒号（选项分隔符）必须被转义，否则两个选项会被切错
        assert!(escaped.contains(r"\:"), "冒号必须转义：{escaped}");
    }

    #[test]
    fn build_burn_in_args_includes_ass_filter_progress_and_audio_copy() {
        let args = build_burn_in_args(
            Path::new("D:/in/video.mp4"),
            Path::new("D:/cache/jobs/job-1/subtitles.ass"),
            Path::new("D:/app/resources/fonts"),
            Path::new("D:/out/成片.mp4"),
            "h264_mf",
        );
        let joined = args.join(" ");

        assert!(joined.contains("ass=filename="), "缺少 ass 滤镜：{joined}");
        assert!(joined.contains("fontsdir="), "缺少 fontsdir：{joined}");
        assert!(
            joined.contains("-progress pipe:1"),
            "缺少进度管道：{joined}"
        );
        assert!(joined.contains("-nostats"), "缺少 -nostats：{joined}");
        assert!(joined.contains("-loglevel error"));
        assert!(joined.contains("-c:a copy"), "音频必须原样拷贝：{joined}");
        assert!(joined.contains("-c:v h264_mf"), "编码器必须由调用方注入");
        assert_eq!(args.last().map(String::as_str), Some("D:/out/成片.mp4"));
        assert_eq!(args.first().map(String::as_str), Some("-hide_banner"));
    }

    #[test]
    fn build_burn_in_args_escapes_windows_paths_inside_filter() {
        let ass = Path::new(r"D:\cache\jobs\job-1\subtitles.ass");
        let fonts = Path::new(r"D:\app\resources\fonts");
        let args = build_burn_in_args(
            Path::new(r"D:\in\a b.mp4"),
            ass,
            fonts,
            Path::new(r"D:\out\out.mp4"),
            "libopenh264",
        );
        let filter = args
            .iter()
            .position(|arg| arg == "-vf")
            .and_then(|index| args.get(index + 1))
            .map(String::as_str)
            .unwrap_or_default();

        // 滤镜值必须逐字等于「两段各自独立转义后的路径」拼装结果
        let expected = format!(
            "ass=filename={}:fontsdir={}",
            escape_fontsdir_filter_arg(&path_text(ass)),
            escape_fontsdir_filter_arg(&path_text(fonts))
        );
        assert_eq!(filter, expected, "滤镜值必须与转义函数输出严格一致");

        // 结构断言：两个选项之间只有一个未转义的分隔冒号
        assert!(
            filter.starts_with("ass=filename="),
            "滤镜格式错误：{filter}"
        );
        assert_eq!(
            filter.matches(":fontsdir=").count(),
            1,
            "选项分隔符必须保留且唯一：{filter}"
        );
        // 盘符冒号必须出现在转义形态下（`C\\:` 即「两个反斜杠 + 冒号」）
        assert!(
            filter.contains(r"D\\:"),
            "盘符冒号未按 filtergraph 规范转义：{filter}"
        );
        assert!(
            filter.contains(r"resources\\\\fonts"),
            "字体目录反斜杠未逐层转义：{filter}"
        );
    }

    // -----------------------------------------------------------------
    // 中文智能断句
    // -----------------------------------------------------------------

    #[test]
    fn short_clause_is_not_split() {
        let cues = cues_from_segments(&[raw(0, 2_000, "大家好，我是主播。")], MAX_CUE_LINE_CHARS);

        // 「大家好，」与「我是主播。」各自不超过 18 字，按标点切成两条
        assert_eq!(cues.len(), 2);
        assert_eq!(cues[0].text, "大家好，");
        assert_eq!(cues[1].text, "我是主播。");

        // 完全无标点的短句必须原样保留为单条
        let single = cues_from_segments(&[raw(0, 1_000, "今天天气不错")], MAX_CUE_LINE_CHARS);
        assert_eq!(single.len(), 1);
        assert_eq!(single[0].text, "今天天气不错");
    }

    #[test]
    fn long_unpunctuated_text_is_hard_split_at_eighteen_chars() {
        let text = "一二三四五六七八九十一二三四五六七八九十一二三四五"; // 25 字，无标点
        assert_eq!(text.chars().count(), 25);

        let cues = cues_from_segments(&[raw(0, 5_000, text)], MAX_CUE_LINE_CHARS);
        assert_eq!(cues.len(), 2, "25 字应硬切为 18 + 7 两条");
        assert_eq!(cues[0].text.chars().count(), MAX_CUE_LINE_CHARS);
        assert_eq!(cues[1].text.chars().count(), 7);
        assert!(cues
            .iter()
            .all(|cue| cue.text.chars().count() <= MAX_CUE_LINE_CHARS));
        // 硬切不得丢字
        assert_eq!(
            format!("{}{}", cues[0].text, cues[1].text),
            text,
            "硬切后拼接必须还原原文"
        );
    }

    #[test]
    fn timestamps_are_split_proportionally_and_sum_to_segment() {
        // 4 字 + 8 字，总时长 1200ms → 400ms / 800ms
        let cues = cues_from_segments(&[raw(1_000, 2_200, "四字句。八个字的一句话。")], 18);
        assert_eq!(cues.len(), 2);
        assert_eq!(cues[0].start_ms, 1_000);
        assert_eq!(cues[0].end_ms, 1_400);
        assert_eq!(cues[1].start_ms, 1_400);
        assert_eq!(cues[1].end_ms, 2_200);

        let total: u64 = cues.iter().map(|cue| cue.end_ms - cue.start_ms).sum();
        assert_eq!(total, 1_200, "切分后时长之和必须等于原段时长");
    }

    #[test]
    fn timestamps_end_exactly_on_segment_boundary_after_rounding() {
        // 3 条等长片段，7ms 无法整除：末条必须严格收在原段终点
        let cues = cues_from_segments(&[raw(0, 7, "甲。乙。丙。")], 18);
        assert_eq!(cues.len(), 3);
        assert_eq!(cues[0].start_ms, 0);
        assert_eq!(cues.last().map(|cue| cue.end_ms), Some(7));
        // 片段首尾相接，不重叠不留缝
        for pair in cues.windows(2) {
            assert_eq!(pair[0].end_ms, pair[1].start_ms);
        }
    }

    #[test]
    fn empty_text_and_reversed_range_are_dropped() {
        let cues = cues_from_segments(
            &[
                raw(0, 1_000, "   "),          // 全空白
                raw(2_000, 1_000, "反向"),     // end <= start
                raw(3_000, 3_000, "零长"),     // end == start
                raw(4_000, 5_000, "有效句。"), // 唯一有效
            ],
            MAX_CUE_LINE_CHARS,
        );
        assert_eq!(cues.len(), 1);
        assert_eq!(cues[0].text, "有效句。");
        assert_eq!(cues[0].start_ms, 4_000);
    }

    #[test]
    fn cue_index_starts_at_one_and_increments() {
        let cues = cues_from_segments(
            &[raw(0, 3_000, "第一句。第二句。第三句。")],
            MAX_CUE_LINE_CHARS,
        );
        assert_eq!(cues.len(), 3);
        let indexes: Vec<u32> = cues.iter().map(|cue| cue.index).collect();
        assert_eq!(indexes, vec![1, 2, 3]);

        // 多段输入时 index 也必须跨段连续
        let multi = cues_from_segments(
            &[raw(0, 1_000, "甲。"), raw(2_000, 3_000, "乙。丙。")],
            MAX_CUE_LINE_CHARS,
        );
        let multi_indexes: Vec<u32> = multi.iter().map(|cue| cue.index).collect();
        assert_eq!(multi_indexes, vec![1, 2, 3]);
    }

    #[test]
    fn split_clauses_keeps_punctuation_attached() {
        assert_eq!(
            split_clauses("先这样；再那样！最后呢？"),
            vec!["先这样；", "再那样！", "最后呢？"]
        );
        // 连续标点与空白不产生空子句
        assert_eq!(split_clauses("  好。。  "), vec!["好。", "。"]);
        assert!(split_clauses("   ").is_empty());
    }

    #[test]
    fn normalized_language_defaults_to_auto() {
        let mut params = AsrTranscribeParams {
            engine: crate::domain::AsrEngineKind::LocalSherpa,
            model_id: String::new(),
            language: String::new(),
            duration_ms: 1_000,
        };
        assert_eq!(params.normalized_language(), "auto");

        params.language = "  \t ".to_string();
        assert_eq!(params.normalized_language(), "auto");

        params.language = "zh".to_string();
        assert_eq!(params.normalized_language(), "zh");
    }

    #[test]
    fn validate_output_base_name_rejects_path_traversal() {
        assert!(validate_output_base_name("成片").is_ok());
        assert!(validate_output_base_name("").is_err());
        assert!(validate_output_base_name("  ").is_err());
        assert!(validate_output_base_name("../evil").is_err());
        assert!(validate_output_base_name("a/b").is_err());
        assert!(validate_output_base_name(r"a\b").is_err());
    }
}
