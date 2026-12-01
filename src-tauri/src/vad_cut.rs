//! `vad_cut`：Silero VAD 气口检测、片段合并/缓冲扩展、局部试听切片与无爆音拼接（`M2-03`）。
//!
//! 严格对齐 `docs/spec.md` 第 3.1 / 5.3 节与 `docs/plan.md` 的 `M2-03` 原子任务：
//!
//! * **CLI 差异彻底隔离**：所有 `sherpa-onnx-vad` 参数拼装与原始 stderr 解析只允许
//!   出现在 [`adapter`] 子模块；本模块的业务逻辑只消费规范化后的
//!   [`SpeechSpanMs`]（整数毫秒，**禁止**浮点秒领域对象）。
//! * **纯逻辑可单测**：区间夹紧/排序/过滤/扩展/合并、试听窗口计算、滤镜图与
//!   导出参数构建全部是纯函数，单元测试不依赖任何真实二进制或音视频样本。
//! * **零系统 `PATH` 依赖**：`sherpa-onnx-vad` / `ffmpeg` 一律通过
//!   [`crate::env_check::resolve_sidecar`] 解析出的绝对路径执行。
//! * **受管子进程**：一律经 [`TaskProcessGuard`] 启动，取消时强杀整棵进程树，
//!   杜绝僵尸进程（AGENTS.md 第 3.2 节）。
//! * **无爆音拼接**：只保留 `keep == true` 区间，禁用 `concat=n=0` 与 `-c copy`；
//!   片段 `>= 30ms` 追加 10ms 首尾 `afade`，更短片段跳过淡入淡出以防负时间。
//!
//! 健壮性约束（AGENTS.md 第 6.1 节）：生产路径严禁 `.unwrap()` / `.expect()` /
//! `panic!()` / `todo!()`。

use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::sync::{Arc, Mutex, MutexGuard};

use tauri::{AppHandle, Manager};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

use crate::domain::{
    CutConservatism, CutDetectConfig, CutSegment, JobResult, JobStage, MediaAsset, MediaKind,
    SegmentKind, TaskRequest,
};
use crate::env_check::{self, BIN_FFMPEG};
use crate::error::{AppError, ErrorCode};
use crate::media_io;
use crate::process_guard::{TaskProcessGuard, CHILD_WAIT_TIMEOUT};
use crate::task_runner::TaskContext;

pub mod adapter;

// ---------------------------------------------------------------------------
// 进程内素材注册表
// ---------------------------------------------------------------------------

/// 当前已在进程内登记的素材（`asset_id` → 探测快照）。
///
/// 由 Tauri `State` 托管（**严禁**使用全局可变静态变量，也**不**做项目持久化）。
/// 登记时机是 `probe_media` 成功之后，注销时机是 `release_asset` 完成清理之后，
/// 从而杜绝「已释放素材仍能启动任务」。
#[derive(Debug, Default)]
pub struct MediaRegistry {
    entries: Mutex<HashMap<String, MediaAsset>>,
}

impl MediaRegistry {
    /// 创建空注册表。
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<String, MediaAsset>> {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// 登记（或覆盖）一个素材快照。
    pub fn register(&self, asset: MediaAsset) {
        self.lock().insert(asset.id.clone(), asset);
    }

    /// 注销素材；返回被移除的快照。
    pub fn release(&self, asset_id: &str) -> Option<MediaAsset> {
        self.lock().remove(asset_id)
    }

    /// 查询素材快照的克隆。
    #[must_use]
    pub fn get(&self, asset_id: &str) -> Option<MediaAsset> {
        self.lock().get(asset_id).cloned()
    }

    /// 当前登记数量（日志与测试用）。
    #[must_use]
    pub fn len(&self) -> usize {
        self.lock().len()
    }

    /// 注册表是否为空。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.lock().is_empty()
    }
}

/// 从注册表取素材；未登记时返回明确的「请重新导入」错误。
///
/// # Errors
///
/// 素材未登记（已被释放或进程重启）时返回 [`ErrorCode::MediaNotFound`]。
pub fn require_asset(registry: &MediaRegistry, asset_id: &str) -> Result<MediaAsset, AppError> {
    registry.get(asset_id).ok_or_else(|| {
        AppError::with_message(
            ErrorCode::MediaNotFound,
            "该素材已失效，请重新拖入文件。",
            format!("素材 {asset_id} 未在进程内注册（可能已释放或应用已重启）"),
        )
    })
}

// ---------------------------------------------------------------------------
// 常量
// ---------------------------------------------------------------------------

/// `sherpa-onnx` VAD CLI 逻辑名（与 [`crate::env_check`] 的 Sidecar 命名一致）。
const BIN_VAD: &str = "sherpa-onnx-vad";

/// Silero VAD 模型标识（`docs/spec.md` 第 4.4 节默认模型矩阵首项）。
const SILERO_MODEL_ID: &str = "silero-vad-v5";

/// Silero VAD 模型文件名。
const SILERO_MODEL_FILE: &str = "silero_vad.onnx";

/// 试听切片的前后各扩展时长（毫秒）。
const AUDITION_MARGIN_MS: u64 = 1000;

/// 允许追加 `afade` 的最短片段时长（毫秒）。
///
/// 低于该阈值的片段若仍插入 10ms 淡入淡出，会因淡出起点为负而报错，
/// 故直接跳过淡入淡出（`docs/spec.md` 第 5.3 节）。
const AFADE_MIN_SEGMENT_MS: u64 = 30;

/// 单侧 `afade` 时长（毫秒）。
const AFADE_DURATION_MS: u64 = 10;

/// 软编兜底 H.264 编码器（LGPL 构建内的 BSD 编码器）。
const FALLBACK_ENCODER: &str = "libopenh264";

/// 视频输出音频码率。
const OUTPUT_AUDIO_BITRATE: &str = "128k";

/// 目标导出目录内自动改名时尝试的最大序号。
const MAX_OUTPUT_NAME_ATTEMPTS: u32 = 100;

/// 单次拼接允许的最大保留区间数。
///
/// 每个区间都会向 `-filter_complex` 贡献一条 `trim`/`atrim` 链，并成为
/// `concat` 的一个输入；片段数失控会让滤镜图长度与内存占用无界增长，
/// 因此在上限处显式失败，而不是让 `ffmpeg` 在运行期报出难以理解的错误。
const MAX_CONCAT_SEGMENTS: usize = 512;

/// 子进程 stderr 有界读取上限（字节），防止管道缓冲区写满死锁。
const STDERR_CAPTURE_LIMIT: usize = 64 * 1024;

/// 错误详情中保留的诊断尾部字符数。
const DIAGNOSTIC_TAIL_CHARS: usize = 400;

// ---------------------------------------------------------------------------
// 预设映射
// ---------------------------------------------------------------------------

impl CutConservatism {
    /// 该保守度对应的「最小静音时长」阈值（毫秒）。
    ///
    /// 直接映射 `sherpa-onnx-vad --silero-vad-min-silence-duration`。
    #[must_use]
    pub fn min_silence_ms(self) -> u64 {
        match self {
            CutConservatism::Conservative => 900,
            CutConservatism::Balanced => 600,
            CutConservatism::Tight => 400,
        }
    }

    /// 该保守度对应的前后缓冲扩展时长（毫秒）。
    #[must_use]
    pub fn padding_ms(self) -> u64 {
        match self {
            CutConservatism::Conservative => 180,
            CutConservatism::Balanced => 120,
            CutConservatism::Tight => 80,
        }
    }
}

// ---------------------------------------------------------------------------
// VAD 领域对象
// ---------------------------------------------------------------------------

/// VAD 输出的单个语音区间（整数毫秒）。
///
/// 这是 [`adapter`] 与业务逻辑之间**唯一**的交接类型：适配器不得把 CLI 的
/// 浮点秒数泄漏到领域层。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpeechSpanMs {
    /// 区间起点（毫秒）。
    pub start_ms: u64,
    /// 区间终点（毫秒）。
    pub end_ms: u64,
}

/// 一次 VAD 检测的归一化参数。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VadDetectParams {
    /// 保守度预设（决定最小静音时长与缓冲扩展）。
    pub conservatism: CutConservatism,
    /// 有效人声最短时长（毫秒）。
    pub min_speech_ms: u64,
    /// 相邻语音合并间隔阈值（毫秒）。
    pub merge_gap_ms: u64,
    /// 素材总时长（毫秒），用于进度换算与边界夹紧。
    pub total_duration_ms: u64,
}

impl VadDetectParams {
    /// 由 IPC 配置构造归一化参数。
    #[must_use]
    pub fn from_config(config: &CutDetectConfig, total_duration_ms: u64) -> Self {
        Self {
            conservatism: config.conservatism,
            min_speech_ms: config.min_speech_ms,
            merge_gap_ms: config.merge_gap_ms,
            total_duration_ms,
        }
    }
}

/// VAD 引擎抽象。
///
/// 使用 `Pin<Box<dyn Future>>` 而非 `async fn`，以保持 dyn 兼容（生产路径通过
/// `Arc<dyn VadEngine>` 注入），同时**不引入** `async-trait` 依赖。
pub trait VadEngine: Send + Sync {
    /// 检测给定 16kHz 单声道 WAV 中的语音区间。
    fn detect_speech<'a>(
        &'a self,
        wav_path: &'a Path,
        params: &'a VadDetectParams,
        cancel: &'a CancellationToken,
        on_progress: &'a (dyn Fn(f32) + Send + Sync),
    ) -> VadDetectFuture<'a>;
}

/// [`VadEngine::detect_speech`] 的 boxed future。
pub type VadDetectFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Vec<SpeechSpanMs>, AppError>> + Send + 'a>>;

// ---------------------------------------------------------------------------
// 纯逻辑：分段构建
// ---------------------------------------------------------------------------

/// 生成片段的稳定标识（1 起递增，保证同输入同输出）。
fn segment_id(index: usize) -> String {
    format!("seg-{}", index + 1)
}

/// 把 VAD 语音区间规范化为**连续、无重叠**的 `Speech` / `Silence` 序列。
///
/// 处理顺序严格对齐 `docs/plan.md` `M2-03`：
/// 1. 校验并夹紧到 `[0, duration_ms]`（丢弃零长、反向与越界后为空的区间）；
/// 2. 按起点排序（允许调用方传入乱序输入）；
/// 3. 过滤短于 `min_speech_ms` 的杂音（基于**未扩展**的原始长度）；
/// 4. 按 `padding_ms` 向外扩展并再次夹紧；
/// 5. 按 `merge_gap_ms` 合并相邻/重叠区间；
/// 6. 补全空隙，输出覆盖全时间轴的连续序列。
///
/// 输出默认 `Speech.keep = true`、`Silence.keep = false`。
///
/// `duration_ms == 0` 时返回空列表（无时间轴可分）。
///
/// # Errors
///
/// 当前实现不产生错误（保留 `Result` 以匹配 IPC 契约与后续扩展）。
pub fn build_segments(
    spans: &[SpeechSpanMs],
    duration_ms: u64,
    params: &VadDetectParams,
) -> Result<Vec<CutSegment>, AppError> {
    if duration_ms == 0 {
        return Ok(Vec::new());
    }

    // 1) 夹紧 + 丢弃空区间
    let mut normalized: Vec<SpeechSpanMs> = Vec::with_capacity(spans.len());
    for span in spans {
        let start = span.start_ms.min(duration_ms);
        let end = span.end_ms.min(duration_ms);
        if end <= start {
            continue;
        }
        normalized.push(SpeechSpanMs {
            start_ms: start,
            end_ms: end,
        });
    }

    // 2) 排序（容忍乱序输入）
    normalized.sort_unstable_by_key(|span| (span.start_ms, span.end_ms));

    // 3) 过滤过短杂音
    normalized.retain(|span| span.end_ms.saturating_sub(span.start_ms) >= params.min_speech_ms);

    // 4) padding 扩展 + 夹紧
    let padding = params.conservatism.padding_ms();
    let mut expanded: Vec<SpeechSpanMs> = normalized
        .iter()
        .map(|span| SpeechSpanMs {
            start_ms: span.start_ms.saturating_sub(padding),
            end_ms: span.end_ms.saturating_add(padding).min(duration_ms),
        })
        .collect();
    expanded.sort_unstable_by_key(|span| (span.start_ms, span.end_ms));

    // 5) 合并：重叠必定合并（保证无重叠输出），间隔小于阈值同样合并
    let mut merged: Vec<SpeechSpanMs> = Vec::with_capacity(expanded.len());
    for span in expanded {
        match merged.last_mut() {
            Some(last)
                if span.start_ms <= last.end_ms
                    || span.start_ms.saturating_sub(last.end_ms) < params.merge_gap_ms =>
            {
                last.end_ms = last.end_ms.max(span.end_ms);
            }
            _ => merged.push(span),
        }
    }

    // 6) 补全连续序列
    let mut segments: Vec<CutSegment> = Vec::with_capacity(merged.len().saturating_mul(2) + 1);
    let mut cursor: u64 = 0;
    for span in merged {
        if span.start_ms > cursor {
            segments.push(CutSegment {
                id: segment_id(segments.len()),
                start_ms: cursor,
                end_ms: span.start_ms,
                kind: SegmentKind::Silence,
                keep: false,
            });
        }
        if span.end_ms > span.start_ms {
            segments.push(CutSegment {
                id: segment_id(segments.len()),
                start_ms: span.start_ms,
                end_ms: span.end_ms,
                kind: SegmentKind::Speech,
                keep: true,
            });
            cursor = cursor.max(span.end_ms);
        }
    }
    if cursor < duration_ms {
        segments.push(CutSegment {
            id: segment_id(segments.len()),
            start_ms: cursor,
            end_ms: duration_ms,
            kind: SegmentKind::Silence,
            keep: false,
        });
    }

    Ok(segments)
}

// ---------------------------------------------------------------------------
// 纯逻辑：试听切片
// ---------------------------------------------------------------------------

/// 计算试听切片的时间窗口 `[max(0, start - 1000), min(duration, end + 1000)]`。
///
/// # Errors
///
/// * `end_ms <= start_ms` → 区间非法；
/// * `start_ms >= duration_ms` 或 `end_ms > duration_ms` → 越界；
/// * 扩展后窗口为空 → 区间非法。
pub fn audition_window(
    start_ms: u64,
    end_ms: u64,
    duration_ms: u64,
) -> Result<(u64, u64), AppError> {
    if end_ms <= start_ms {
        return Err(AppError::new(
            ErrorCode::InternalIoError,
            format!("试听区间非法：起点 {start_ms}ms 必须小于终点 {end_ms}ms"),
        ));
    }
    if duration_ms == 0 || start_ms >= duration_ms || end_ms > duration_ms {
        return Err(AppError::new(
            ErrorCode::InternalIoError,
            format!("试听区间越界：[{start_ms}, {end_ms}] 超出素材时长 {duration_ms}ms"),
        ));
    }

    let window_start = start_ms.saturating_sub(AUDITION_MARGIN_MS);
    let window_end = end_ms.saturating_add(AUDITION_MARGIN_MS).min(duration_ms);
    if window_end <= window_start {
        return Err(AppError::new(
            ErrorCode::InternalIoError,
            format!("试听区间扩展后为空：[{window_start}, {window_end}]"),
        ));
    }
    Ok((window_start, window_end))
}

/// 构造试听切片的输出路径：`<asset_job_dir>/audition_<start>_<end>_<nonce>.wav`。
///
/// `nonce` 由调用方提供（UUID），确保重复点击同一切点不会互相覆盖。
#[must_use]
pub fn audition_clip_path(dir: &Path, start_ms: u64, end_ms: u64, nonce: &str) -> PathBuf {
    dir.join(format!("audition_{start_ms}_{end_ms}_{nonce}.wav"))
}

/// 试听切片的 `ffmpeg` 参数（极速音频切片，不解码视频）。
#[must_use]
pub fn audition_args(input: &Path, output: &Path, window: (u64, u64)) -> Vec<String> {
    let length_ms = window.1.saturating_sub(window.0);
    vec![
        "-hide_banner".to_string(),
        "-y".to_string(),
        // 输入侧定位：交给容器索引快速跳转
        "-ss".to_string(),
        seconds_arg(window.0),
        "-i".to_string(),
        path_arg(input),
        // 输出侧限长，语义明确且不依赖 seek 精度
        "-t".to_string(),
        seconds_arg(length_ms),
        "-vn".to_string(),
        "-ac".to_string(),
        "1".to_string(),
        "-ar".to_string(),
        "16000".to_string(),
        "-c:a".to_string(),
        "pcm_s16le".to_string(),
        "-progress".to_string(),
        "pipe:1".to_string(),
        "-nostats".to_string(),
        "-loglevel".to_string(),
        "error".to_string(),
        path_arg(output),
    ]
}

// ---------------------------------------------------------------------------
// 纯逻辑：无爆音拼接滤镜图
// ---------------------------------------------------------------------------

/// 一次拼接的滤镜图与输出契约。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConcatPlan {
    /// 完整 `-filter_complex` 参数值。
    pub filter_complex: String,
    /// 视频输出标签（不含方括号），纯音频时为 `None`。
    pub video_label: Option<String>,
    /// 音频输出标签（不含方括号）。
    pub audio_label: String,
    /// 成片总时长（毫秒，饱和累加，绝不溢出）。
    pub final_duration_ms: u64,
    /// 参与拼接的片段数量。
    pub kept_segments: usize,
}

/// 单个待保留区间（`keep == true` 且已夹紧）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct KeepRange {
    start_ms: u64,
    end_ms: u64,
}

impl KeepRange {
    fn len_ms(self) -> u64 {
        self.end_ms.saturating_sub(self.start_ms)
    }
}

/// 把毫秒格式化为 `ffmpeg` 接受的秒数（固定 3 位小数，避免浮点误差）。
#[must_use]
pub fn seconds_arg(millis: u64) -> String {
    format!("{}.{:03}", millis / 1000, millis % 1000)
}

fn path_arg(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// 收集需要保留的区间：仅 `keep == true`，夹紧到 `[0, duration]`，
/// 丢弃空区间并消除重叠（后一段起点被抬到前一段终点）。
fn collect_keep_ranges(segments: &[CutSegment], duration_ms: u64) -> Vec<KeepRange> {
    let mut candidates: Vec<KeepRange> = segments
        .iter()
        .filter(|segment| segment.keep)
        .map(|segment| KeepRange {
            start_ms: segment.start_ms.min(duration_ms),
            end_ms: segment.end_ms.min(duration_ms),
        })
        .filter(|range| range.end_ms > range.start_ms)
        .collect();
    candidates.sort_unstable_by_key(|range| (range.start_ms, range.end_ms));

    let mut ranges: Vec<KeepRange> = Vec::with_capacity(candidates.len());
    for candidate in candidates {
        let start = match ranges.last() {
            Some(last) => candidate.start_ms.max(last.end_ms),
            None => candidate.start_ms,
        };
        if candidate.end_ms <= start {
            continue;
        }
        ranges.push(KeepRange {
            start_ms: start,
            end_ms: candidate.end_ms,
        });
    }
    ranges
}

/// 构建无爆音拼接滤镜图。
///
/// * 视频：`trim` + `setpts=PTS-STARTPTS`；
/// * 音频：`atrim` + `asetpts=PTS-STARTPTS`，片段 `>= 30ms` 追加 10ms 首尾
///   `afade`（淡出起点 `(len_ms - 10) / 1000`），更短片段跳过；
/// * 合流：视频 `concat=n=K:v=1:a=1`，纯音频 `concat=n=K:v=0:a=1`。
///
/// 绝不在无有效区间时生成 `concat=n=0`，也绝不使用 `-c copy`。
///
/// # Errors
///
/// 以下情况均返回 [`ErrorCode::EncodeFailed`]（带用户可读中文提示）：
///
/// * 素材时长为 0；
/// * 无任何 `keep == true` 的有效区间；
/// * 有效保留区间数超过 [`MAX_CONCAT_SEGMENTS`]。
pub fn build_concat_plan(
    segments: &[CutSegment],
    duration_ms: u64,
    has_video: bool,
) -> Result<ConcatPlan, AppError> {
    if duration_ms == 0 {
        return Err(AppError::with_message(
            ErrorCode::EncodeFailed,
            "素材时长为 0，无法导出成片。",
            "build_concat_plan 收到 duration_ms = 0",
        ));
    }

    let ranges = collect_keep_ranges(segments, duration_ms);
    if ranges.is_empty() {
        return Err(AppError::with_message(
            ErrorCode::EncodeFailed,
            "没有可导出的片段，请至少保留一段语音后再试。",
            "build_concat_plan 未收集到任何 keep == true 的有效区间",
        ));
    }
    if ranges.len() > MAX_CONCAT_SEGMENTS {
        return Err(AppError::with_message(
            ErrorCode::EncodeFailed,
            "待拼接片段过多，请先合并相邻气口后再导出。",
            format!("保留区间数 {} 超过上限 {MAX_CONCAT_SEGMENTS}", ranges.len()),
        ));
    }

    let count = ranges.len();
    let mut parts: Vec<String> = Vec::with_capacity(count * 2 + 1);
    for (index, range) in ranges.iter().enumerate() {
        if has_video {
            parts.push(format!(
                "[0:v]trim=start={}:end={},setpts=PTS-STARTPTS[v{index}]",
                seconds_arg(range.start_ms),
                seconds_arg(range.end_ms)
            ));
        }
        parts.push(format!(
            "[0:a]atrim=start={}:end={},asetpts=PTS-STARTPTS{}[a{index}]",
            seconds_arg(range.start_ms),
            seconds_arg(range.end_ms),
            afade_chain(*range)
        ));
    }

    let concat_inputs: String = if has_video {
        (0..count)
            .map(|index| format!("[v{index}][a{index}]"))
            .collect()
    } else {
        (0..count).map(|index| format!("[a{index}]")).collect()
    };
    parts.push(if has_video {
        format!("{concat_inputs}concat=n={count}:v=1:a=1[vout][aout]")
    } else {
        format!("{concat_inputs}concat=n={count}:v=0:a=1[aout]")
    });

    let final_duration_ms = ranges
        .iter()
        .fold(0u64, |total, range| total.saturating_add(range.len_ms()));

    Ok(ConcatPlan {
        filter_complex: parts.join(";"),
        video_label: has_video.then(|| "vout".to_string()),
        audio_label: "aout".to_string(),
        final_duration_ms,
        kept_segments: count,
    })
}

/// 生成单个片段的 `afade` 滤镜链（含 `len_ms < 30ms` 的跳过保护）。
fn afade_chain(range: KeepRange) -> String {
    let len_ms = range.len_ms();
    if len_ms < AFADE_MIN_SEGMENT_MS {
        return String::new();
    }
    // `len_ms >= 30 > 10`，此处减法绝不产生负值
    let fade_out_start = len_ms.saturating_sub(AFADE_DURATION_MS);
    format!(
        ",afade=t=in:st={}:d={},afade=t=out:st={}:d={}",
        seconds_arg(0),
        seconds_arg(AFADE_DURATION_MS),
        seconds_arg(fade_out_start),
        seconds_arg(AFADE_DURATION_MS)
    )
}

// ---------------------------------------------------------------------------
// 纯逻辑：导出参数
// ---------------------------------------------------------------------------

/// 成片导出的声明式参数。
#[derive(Debug, Clone)]
pub struct ExportSpec<'a> {
    /// 输入源文件（**原始素材**，绝不使用预览代理）。
    pub input: &'a Path,
    /// 输出文件。
    pub output: &'a Path,
    /// 媒体类型：`Video` → MP4，`Audio` → WAV。
    pub kind: MediaKind,
    /// 视频编码器名称（仅 `Video` 生效）。
    pub encoder: &'a str,
    /// 按需的 CFR 归一化参数（由 [`media_io::cfr_args`] 产生，可为空）。
    pub cfr_args: Vec<String>,
}

/// 构建成片导出的 `ffmpeg` 参数。
///
/// 视频输出固定 `H.264 + AAC`（均为 LGPL/BSD 可用编码器），音频输出为
/// `pcm_s16le` WAV；两者都不使用 `-c copy`。
#[must_use]
pub fn build_export_args(spec: &ExportSpec<'_>, plan: &ConcatPlan) -> Vec<String> {
    let mut args: Vec<String> = vec![
        "-hide_banner".to_string(),
        "-y".to_string(),
        "-i".to_string(),
        path_arg(spec.input),
        "-filter_complex".to_string(),
        plan.filter_complex.clone(),
    ];

    match (spec.kind, plan.video_label.as_deref()) {
        (MediaKind::Video, Some(video_label)) => {
            args.extend([
                "-map".to_string(),
                format!("[{video_label}]"),
                "-map".to_string(),
                format!("[{}]", plan.audio_label),
                "-c:v".to_string(),
                spec.encoder.to_string(),
                "-pix_fmt".to_string(),
                "yuv420p".to_string(),
                "-c:a".to_string(),
                "aac".to_string(),
                "-b:a".to_string(),
                OUTPUT_AUDIO_BITRATE.to_string(),
                "-movflags".to_string(),
                "+faststart".to_string(),
            ]);
            args.extend(spec.cfr_args.iter().cloned());
        }
        _ => {
            args.extend([
                "-map".to_string(),
                format!("[{}]", plan.audio_label),
                "-c:a".to_string(),
                "pcm_s16le".to_string(),
            ]);
        }
    }

    args.extend([
        "-progress".to_string(),
        "pipe:1".to_string(),
        "-nostats".to_string(),
        "-loglevel".to_string(),
        "error".to_string(),
        path_arg(spec.output),
    ]);
    args
}

/// 视频编码器的尝试顺序：平台硬件编码器优先，软编兜底。
fn encoder_candidates() -> Vec<&'static str> {
    let mut candidates: Vec<&'static str> = Vec::with_capacity(2);
    if let Some(encoder) = env_check::preferred_hw_encoder() {
        candidates.push(encoder);
    }
    candidates.push(FALLBACK_ENCODER);
    candidates
}

// ---------------------------------------------------------------------------
// 校验
// ---------------------------------------------------------------------------

/// 校验素材是否具备音频轨（气口检测与试听切片的前提）。
///
/// # Errors
///
/// 视频无音轨时返回 [`ErrorCode::MediaNoAudioStream`]。
pub fn ensure_audio_stream(asset: &MediaAsset) -> Result<(), AppError> {
    let has_audio = asset.audio_codec.is_some() || asset.kind == MediaKind::Audio;
    if has_audio {
        return Ok(());
    }
    Err(AppError::new(
        ErrorCode::MediaNoAudioStream,
        format!("素材 {} 不含音频轨，无法进行气口检测", asset.file_name),
    ))
}

/// 校验当前任务是否**只有**气口切除一项。
///
/// 字幕与压缩尚未接入（`M2-04` / `M2-05`），携带这些字段时必须显式报错，
/// 绝不能让用户以为它们已经生效。
///
/// # Errors
///
/// * `cut` 为空 → [`ErrorCode::InternalIoError`]（调用方不应走该分支）；
/// * 携带 `subtitle` / `compress` → [`ErrorCode::InternalIoError`]。
pub fn validate_cut_only(request: &TaskRequest) -> Result<(), AppError> {
    if request.cut.is_none() {
        return Err(AppError::new(
            ErrorCode::InternalIoError,
            "该执行分支要求携带气口切除配置（cut），当前请求为空",
        ));
    }
    let mut pending: Vec<&str> = Vec::new();
    if request.subtitle.is_some() {
        pending.push("字幕提取");
    }
    if request.compress.is_some() {
        pending.push("视频瘦身");
    }
    if pending.is_empty() {
        return Ok(());
    }
    Err(AppError::with_message(
        ErrorCode::InternalIoError,
        format!(
            "「{}」尚未接入，本次请只执行气口切除。",
            pending.join("」与「")
        ),
        format!("M2-03 仅实现气口切除单点闭环，请求同时携带：{pending:?}"),
    ))
}

// ---------------------------------------------------------------------------
// 子进程执行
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

/// 截取诊断尾部（脱敏由 [`AppError`] 构造时统一完成）。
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
/// 取消时立即强杀整棵进程树并回收句柄，返回 [`ErrorCode::TaskCancelled`]。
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
            Err(AppError::new(
                ErrorCode::TaskCancelled,
                "气口切除任务已被取消",
            ))
        }
        outcome = body => outcome,
    }
}

// ---------------------------------------------------------------------------
// 素材目录与模型解析
// ---------------------------------------------------------------------------

/// 解析应用缓存目录（与冷启动清道夫、`media_io` 同源）。
fn cache_root(app: &AppHandle) -> Result<PathBuf, AppError> {
    app.path().app_cache_dir().map_err(|error| {
        AppError::new(
            ErrorCode::InternalIoError,
            format!("无法定位应用缓存目录：{error}"),
        )
    })
}

/// 解析 Silero VAD 模型绝对路径。
///
/// 顺序：`app_data_dir/models/silero-vad-v5/silero_vad.onnx`（生产安装位置，
/// 对齐 `docs/spec.md` 第 4.4 节）→ 开发期仓库 `tmp/models/...`（仅 debug 构建）。
///
/// # Errors
///
/// 两个候选均不存在时返回 [`ErrorCode::ModelMissing`]。
fn resolve_silero_model(app: &AppHandle) -> Result<PathBuf, AppError> {
    let mut candidates: Vec<PathBuf> = Vec::with_capacity(2);
    if let Ok(data_dir) = app.path().app_data_dir() {
        candidates.push(
            data_dir
                .join("models")
                .join(SILERO_MODEL_ID)
                .join(SILERO_MODEL_FILE),
        );
    }
    #[cfg(debug_assertions)]
    if let Some(manifest_dir) = std::env::var_os("CARGO_MANIFEST_DIR") {
        candidates.push(
            PathBuf::from(manifest_dir)
                .join("..")
                .join("tmp")
                .join("models")
                .join(SILERO_MODEL_ID)
                .join(SILERO_MODEL_FILE),
        );
    }

    candidates
        .into_iter()
        .find(|path| path.is_file())
        .ok_or_else(|| {
            AppError::new(
                ErrorCode::ModelMissing,
                format!(
                    "未找到 VAD 模型 {SILERO_MODEL_ID}/{SILERO_MODEL_FILE}，请先在「模型与设置」中完成下载"
                ),
            )
        })
}

// ---------------------------------------------------------------------------
// IPC 入口：气口检测
// ---------------------------------------------------------------------------

/// 运行一次 VAD 气口检测并返回规范化片段列表（`detect_vad_segments` 实现）。
///
/// # Errors
///
/// * 无音轨 → [`ErrorCode::MediaNoAudioStream`]；
/// * 缺少内置 VAD 组件 → [`ErrorCode::EnvBinaryMissing`]；
/// * 缺少 Silero 模型 → [`ErrorCode::ModelMissing`]；
/// * 16kHz WAV 提取或检测失败 → [`ErrorCode::EncodeFailed`]；
/// * 作业目录 IO 失败 → [`ErrorCode::InternalIoError`]。
pub async fn detect_vad_segments_command(
    app: &AppHandle,
    asset: &MediaAsset,
    config: &CutDetectConfig,
) -> Result<Vec<CutSegment>, AppError> {
    ensure_audio_stream(asset)?;

    let job_dir = media_io::asset_job_dir(&cache_root(app)?, &asset.id)?;
    let source = Path::new(&asset.source_path);
    let wav =
        media_io::extract_audio_16k(app, source, &job_dir, true, asset.duration_ms, |_| {}).await?;

    let binary = env_check::resolve_sidecar(app, BIN_VAD)?;
    let model = resolve_silero_model(app)?;

    let guard = Arc::new(TaskProcessGuard::new(format!("vad-{}", asset.id)));
    let engine =
        adapter::SherpaOnnxVadAdapter::new(binary, model, Arc::clone(&guard), job_dir.clone());
    let params = VadDetectParams::from_config(config, asset.duration_ms);
    let cancel = CancellationToken::new();

    let spans = engine
        .detect_speech(&wav, &params, &cancel, &|_percent| {})
        .await;

    // 防御性回收：无论成功与否都不遗留子进程句柄
    let _ = guard.wait_all(CHILD_WAIT_TIMEOUT).await;

    let spans = spans?;
    build_segments(&spans, asset.duration_ms, &params)
}

// ---------------------------------------------------------------------------
// IPC 入口：试听切片
// ---------------------------------------------------------------------------

/// 生成待删气口的局部试听切片，返回切片绝对路径（`render_audition_clip` 实现）。
///
/// 输出固定落在 `app_cache_dir/jobs/<asset_id>/audition_*.wav`，文件名带随机
/// 序号，重复点击同一切点不会互相覆盖。
///
/// # Errors
///
/// * 无音轨 → [`ErrorCode::MediaNoAudioStream`]；
/// * 区间非法/越界 → [`ErrorCode::InternalIoError`]；
/// * 切片生成失败或输出为空文件 → [`ErrorCode::EncodeFailed`]。
pub async fn render_audition_clip_command(
    app: &AppHandle,
    asset: &MediaAsset,
    start_ms: u64,
    end_ms: u64,
) -> Result<String, AppError> {
    ensure_audio_stream(asset)?;
    let window = audition_window(start_ms, end_ms, asset.duration_ms)?;

    let job_dir = media_io::asset_job_dir(&cache_root(app)?, &asset.id)?;
    tokio::fs::create_dir_all(&job_dir).await.map_err(|error| {
        AppError::new(
            ErrorCode::InternalIoError,
            format!("无法创建素材作业目录 {}：{error}", job_dir.display()),
        )
    })?;

    let nonce = uuid::Uuid::new_v4().to_string();
    let output = audition_clip_path(&job_dir, start_ms, end_ms, &nonce);
    let ffmpeg = env_check::resolve_sidecar(app, BIN_FFMPEG)?;
    let guard = TaskProcessGuard::new(format!("audition-{}", asset.id));
    let args = audition_args(Path::new(&asset.source_path), &output, window);

    run_managed_ffmpeg(
        &guard,
        &ffmpeg,
        &args,
        window.1.saturating_sub(window.0),
        &CancellationToken::new(),
        |_| {},
    )
    .await?;

    let produced = tokio::fs::metadata(&output)
        .await
        .is_ok_and(|meta| meta.is_file() && meta.len() > 0);
    if !produced {
        return Err(AppError::new(
            ErrorCode::EncodeFailed,
            format!("试听切片未生成有效文件：{}", output.display()),
        ));
    }

    Ok(path_arg(&output))
}

// ---------------------------------------------------------------------------
// 单点「气口切除」作业执行
// ---------------------------------------------------------------------------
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

/// 计算不覆盖任何既有文件（也不等于素材原文件）的导出路径。
///
/// 冲突时依次尝试 `<base>_1.<ext>`、`<base>_2.<ext>` …，至多
/// [`MAX_OUTPUT_NAME_ATTEMPTS`] 次。
fn resolve_output_path(
    dir: &Path,
    base: &str,
    extension: &str,
    source: &Path,
) -> Result<PathBuf, AppError> {
    let source_key = path_arg(source);
    for attempt in 0..=MAX_OUTPUT_NAME_ATTEMPTS {
        let name = if attempt == 0 {
            format!("{base}.{extension}")
        } else {
            format!("{base}_{attempt}.{extension}")
        };
        let candidate = dir.join(&name);
        let is_source = path_arg(&candidate).eq_ignore_ascii_case(&source_key);
        if !is_source && !candidate.exists() {
            return Ok(candidate);
        }
    }
    Err(AppError::new(
        ErrorCode::InternalIoError,
        format!(
            "导出目录中同名文件过多，无法生成新文件名：{}",
            dir.join(base).display()
        ),
    ))
}

/// 执行单点「气口切除」作业。
///
/// `ffmpeg` 由 IPC 层在构造执行器时通过 [`crate::env_check::resolve_sidecar`]
/// 解析（[`TaskContext`] 不携带 `AppHandle`，此处绝不伪造句柄或回退系统 `PATH`）。
///
/// 只读取原始素材、只写目标导出目录：视频输出 MP4（H.264 + AAC），音频输出
/// WAV（`pcm_s16le`）；VFR 素材按需追加 `-fps_mode cfr -r <nominal_fps>`。
///
/// # Errors
///
/// * 无音轨 → [`ErrorCode::MediaNoAudioStream`]；
/// * 无有效保留区间 → [`ErrorCode::EncodeFailed`]；
/// * 转码失败 → [`ErrorCode::EncodeFailed`]（逐个编码器尝试后汇总）；
/// * 取消 → [`ErrorCode::TaskCancelled`]；
/// * 输出目录创建/命名失败 → [`ErrorCode::InternalIoError`]。
pub async fn run_cut_job(
    ctx: TaskContext,
    request: &TaskRequest,
    asset: &MediaAsset,
    ffmpeg: &Path,
) -> Result<JobResult, AppError> {
    ctx.reporter()
        .report(JobStage::Probing, 5.0, "正在校验素材信息...");
    ensure_audio_stream(asset)?;
    validate_cut_only(request)?;
    validate_output_base_name(&request.output_base_name)?;

    let cut = request.cut.as_ref().ok_or_else(|| {
        AppError::new(
            ErrorCode::InternalIoError,
            "该执行分支要求携带气口切除配置（cut）",
        )
    })?;

    let has_video = asset.kind == MediaKind::Video && asset.video_codec.is_some();
    let plan = build_concat_plan(&cut.segments, asset.duration_ms, has_video)?;

    let output_dir = PathBuf::from(&request.output_dir);
    let source = PathBuf::from(&asset.source_path);
    tokio::fs::create_dir_all(&output_dir)
        .await
        .map_err(|error| {
            AppError::new(
                ErrorCode::InternalIoError,
                format!("无法创建导出目录 {}：{error}", output_dir.display()),
            )
        })?;

    let extension = if has_video { "mp4" } else { "wav" };
    let output = resolve_output_path(
        &output_dir,
        request.output_base_name.trim(),
        extension,
        &source,
    )?;

    ctx.reporter()
        .report(JobStage::PreparingMedia, 20.0, "正在准备导出参数...");

    let cfr_args = media_io::cfr_args(asset.is_vfr, has_video, asset.nominal_fps);
    let cancel = ctx.cancel_token();
    let guard = ctx.processes();
    let expected = asset.duration_ms;

    let mut last_error: Option<AppError> = None;
    for encoder in encoder_candidates() {
        let spec = ExportSpec {
            input: &source,
            output: &output,
            kind: if has_video {
                MediaKind::Video
            } else {
                MediaKind::Audio
            },
            encoder,
            cfr_args: cfr_args.clone(),
        };
        let args = build_export_args(&spec, &plan);

        let outcome = run_managed_ffmpeg(&guard, ffmpeg, &args, expected, &cancel, |percent| {
            ctx.reporter().report(
                JobStage::Rendering,
                40.0 + percent * 0.5,
                "正在拼接并重新编码...",
            );
        })
        .await;

        match outcome {
            Ok(()) => {
                last_error = None;
                break;
            }
            Err(error) if error.code == ErrorCode::TaskCancelled => return Err(error),
            Err(error) => {
                tracing::warn!(
                    code = error.code.as_str(),
                    encoder = %encoder,
                    detail = %error.detail,
                    "气口切除转码失败，尝试下一个编码器"
                );
                last_error = Some(error);
            }
        }
    }

    if let Some(error) = last_error {
        return Err(error);
    }

    let produced = tokio::fs::metadata(&output)
        .await
        .is_ok_and(|meta| meta.is_file() && meta.len() > 0);
    if !produced {
        return Err(AppError::new(
            ErrorCode::EncodeFailed,
            format!("成片未生成有效文件：{}", output.display()),
        ));
    }

    ctx.reporter()
        .report(JobStage::Finalizing, 95.0, "正在收尾...");

    Ok(JobResult {
        job_id: ctx.job_id().to_string(),
        output_media_path: Some(path_arg(&output)),
        output_srt_path: None,
        output_txt_path: None,
        output_size_bytes: tokio::fs::metadata(&output)
            .await
            .map(|meta| meta.len())
            .ok(),
        final_duration_ms: plan.final_duration_ms,
        elapsed_ms: ctx.elapsed_ms(),
        subtitle_cues: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // -----------------------------------------------------------------
    // 测试夹具
    // -----------------------------------------------------------------

    fn params(conservatism: CutConservatism) -> VadDetectParams {
        VadDetectParams {
            conservatism,
            min_speech_ms: 250,
            merge_gap_ms: 300,
            total_duration_ms: 60_000,
        }
    }

    fn span(start_ms: u64, end_ms: u64) -> SpeechSpanMs {
        SpeechSpanMs { start_ms, end_ms }
    }

    fn segment(start_ms: u64, end_ms: u64, kind: SegmentKind, keep: bool) -> CutSegment {
        CutSegment {
            id: format!("seg-{start_ms}"),
            start_ms,
            end_ms,
            kind,
            keep,
        }
    }

    fn asset_with(kind: MediaKind, audio: Option<&str>, duration_ms: u64) -> MediaAsset {
        MediaAsset {
            id: "6f1f0c1e-0000-4000-8000-000000000001".to_string(),
            source_path: "D:/samples/input.mp4".to_string(),
            file_name: "input.mp4".to_string(),
            file_size_bytes: 1024,
            kind,
            duration_ms,
            container: "mov,mp4,m4a,3gp,3g2,mj2".to_string(),
            video_codec: Some("h264".to_string()),
            audio_codec: audio.map(str::to_string),
            width: Some(1920),
            height: Some(1080),
            sample_rate: Some(48_000),
            channels: Some(2),
            is_vfr: false,
            nominal_fps: Some(30.0),
            needs_proxy: false,
            preview_path: "D:/samples/input.mp4".to_string(),
        }
    }

    // -----------------------------------------------------------------
    // 预设映射
    // -----------------------------------------------------------------

    #[test]
    fn conservatism_presets_match_spec() {
        assert_eq!(CutConservatism::Conservative.min_silence_ms(), 900);
        assert_eq!(CutConservatism::Conservative.padding_ms(), 180);
        assert_eq!(CutConservatism::Balanced.min_silence_ms(), 600);
        assert_eq!(CutConservatism::Balanced.padding_ms(), 120);
        assert_eq!(CutConservatism::Tight.min_silence_ms(), 400);
        assert_eq!(CutConservatism::Tight.padding_ms(), 80);
    }

    // -----------------------------------------------------------------
    // 分段构建
    // -----------------------------------------------------------------

    #[test]
    fn empty_spans_fill_whole_timeline_with_silence() {
        let segments = build_segments(&[], 5_000, &params(CutConservatism::Balanced))
            .expect("空输入应产出全静音序列");

        assert_eq!(segments.len(), 1);
        assert_eq!(segments[0].start_ms, 0);
        assert_eq!(segments[0].end_ms, 5_000);
        assert_eq!(segments[0].kind, SegmentKind::Silence);
        assert!(!segments[0].keep);
    }

    #[test]
    fn zero_duration_yields_empty_segments() {
        let segments = build_segments(&[span(0, 100)], 0, &params(CutConservatism::Tight))
            .expect("零长素材应返回空列表");
        assert!(segments.is_empty());
    }

    #[test]
    fn out_of_range_spans_are_clamped() {
        let segments = build_segments(
            &[span(9_500, 99_999)],
            10_000,
            &params(CutConservatism::Balanced),
        )
        .expect("越界区间应被夹紧");

        assert_eq!(segments.last().map(|s| s.end_ms), Some(10_000));
        assert!(segments.iter().all(|s| s.end_ms <= 10_000));
        assert!(segments
            .iter()
            .any(|s| s.kind == SegmentKind::Speech && s.keep));
    }

    #[test]
    fn speech_shorter_than_min_speech_is_filtered() {
        // 200ms < min_speech_ms(250) → 应被过滤，只剩静音
        let segments = build_segments(
            &[span(1_000, 1_200)],
            5_000,
            &params(CutConservatism::Balanced),
        )
        .expect("应正常返回");
        assert!(segments.iter().all(|s| s.kind == SegmentKind::Silence));

        // 恰好 250ms → 保留（>= 阈值）
        let kept = build_segments(
            &[span(1_000, 1_250)],
            5_000,
            &params(CutConservatism::Balanced),
        )
        .expect("应正常返回");
        assert!(kept.iter().any(|s| s.kind == SegmentKind::Speech));
    }

    #[test]
    fn gap_below_merge_threshold_is_merged() {
        // 间隔 200ms < merge_gap_ms(300)，且 padding 扩大后直接重叠
        let segments = build_segments(
            &[span(1_000, 2_000), span(2_200, 3_000)],
            5_000,
            &params(CutConservatism::Tight),
        )
        .expect("应正常返回");

        let speech: Vec<&CutSegment> = segments
            .iter()
            .filter(|s| s.kind == SegmentKind::Speech)
            .collect();
        assert_eq!(speech.len(), 1, "间隔小于阈值必须合并为单段语音");
    }

    #[test]
    fn gap_equal_to_merge_threshold_is_not_merged() {
        // 合并条件是严格小于（`gap < merge_gap_ms`，对齐 docs/spec.md:364），
        // 因此间距恰等于阈值时必须**保持两段**，这里锁定该边界。
        let pad = CutConservatism::Tight.padding_ms();
        let mut p = params(CutConservatism::Tight);
        p.min_speech_ms = 0;
        p.merge_gap_ms = 300;

        // 第一段扩展后为 [1000 - pad, 2000 + pad]。
        // 让第二段起点为 `2000 + 300 + 2 * pad`，扩展后间距恰为 300ms。
        let boundary_start = 2_000 + p.merge_gap_ms + 2 * pad;
        let boundary = build_segments(
            &[span(1_000, 2_000), span(boundary_start, 3_000)],
            5_000,
            &p,
        )
        .expect("应正常返回");
        let boundary_speech = boundary
            .iter()
            .filter(|s| s.kind == SegmentKind::Speech)
            .count();
        assert_eq!(
            boundary_speech, 2,
            "间距恰等于 merge_gap_ms({}) 时不得合并（严格小于才合并）",
            p.merge_gap_ms
        );

        // 对照：间距 299ms（严格小于阈值）必须合并为单段。
        let merged_start = 2_000 + p.merge_gap_ms - 1 + 2 * pad;
        let merged = build_segments(&[span(1_000, 2_000), span(merged_start, 3_000)], 5_000, &p)
            .expect("应正常返回");
        let merged_speech = merged
            .iter()
            .filter(|s| s.kind == SegmentKind::Speech)
            .count();
        assert_eq!(merged_speech, 1, "间距 299ms 小于阈值必须合并为单段");
    }

    #[test]
    fn unsorted_spans_are_sorted_and_contiguous() {
        let segments = build_segments(
            &[span(6_000, 7_000), span(1_000, 2_000), span(3_000, 4_000)],
            8_000,
            &params(CutConservatism::Tight),
        )
        .expect("乱序输入应被排序");

        assert_contiguous(segments.as_slice(), 8_000);
        let starts: Vec<u64> = segments.iter().map(|s| s.start_ms).collect();
        let mut sorted = starts.clone();
        sorted.sort_unstable();
        assert_eq!(starts, sorted, "输出必须按时间升序");
    }

    #[test]
    fn zero_length_and_inverted_spans_are_dropped() {
        let segments = build_segments(
            &[span(1_000, 1_000), span(4_000, 3_000)],
            5_000,
            &params(CutConservatism::Balanced),
        )
        .expect("零长与反向区间应被忽略");

        assert!(segments.iter().all(|s| s.kind == SegmentKind::Silence));
    }

    #[test]
    fn overlapping_spans_never_produce_overlap_even_with_zero_gap() {
        let mut p = params(CutConservatism::Tight);
        p.merge_gap_ms = 0;
        p.min_speech_ms = 0;

        let segments = build_segments(&[span(1_000, 3_000), span(2_000, 4_000)], 5_000, &p)
            .expect("应正常返回");
        assert_contiguous(segments.as_slice(), 5_000);
    }

    #[test]
    fn padding_expands_first_and_last_speech() {
        let segments = build_segments(
            &[span(2_000, 3_000)],
            5_000,
            &params(CutConservatism::Conservative),
        )
        .expect("应正常返回");

        // padding = 180ms → [1820, 3180]
        let speech = segments
            .iter()
            .find(|s| s.kind == SegmentKind::Speech)
            .expect("应存在语音段");
        assert_eq!(speech.start_ms, 1_820);
        assert_eq!(speech.end_ms, 3_180);
        assert_contiguous(segments.as_slice(), 5_000);
    }

    #[test]
    fn padding_near_boundary_is_clamped_to_zero() {
        let segments = build_segments(
            &[span(50, 1_000)],
            5_000,
            &params(CutConservatism::Conservative),
        )
        .expect("应正常返回");

        assert_eq!(segments[0].start_ms, 0);
        assert_eq!(segments[0].kind, SegmentKind::Speech, "夹紧后应从 0 开始");
    }

    #[test]
    fn keep_flags_follow_speech_and_silence_defaults() {
        let segments = build_segments(
            &[span(1_000, 2_000), span(4_000, 5_000)],
            6_000,
            &params(CutConservatism::Tight),
        )
        .expect("应正常返回");

        for segment in &segments {
            match segment.kind {
                SegmentKind::Speech => assert!(segment.keep, "语音段默认保留"),
                SegmentKind::Silence => assert!(!segment.keep, "静音段默认切除"),
            }
        }
        assert_eq!(segments[0].id, "seg-1", "标识必须从 1 起递增");
    }

    fn assert_contiguous(segments: &[CutSegment], duration_ms: u64) {
        assert!(!segments.is_empty(), "序列不应为空");
        assert_eq!(segments[0].start_ms, 0, "序列必须从 0 开始");
        assert_eq!(
            segments.last().map(|s| s.end_ms),
            Some(duration_ms),
            "序列必须覆盖到素材终点"
        );
        for pair in segments.windows(2) {
            assert_eq!(
                pair[0].end_ms, pair[1].start_ms,
                "相邻片段必须首尾相接且无重叠"
            );
        }
        for segment in segments {
            assert!(segment.end_ms > segment.start_ms, "禁止零长片段");
        }
    }

    // -----------------------------------------------------------------
    // 试听切片
    // -----------------------------------------------------------------

    #[test]
    fn audition_window_expands_one_second_each_side() {
        assert_eq!(
            audition_window(10_000, 12_000, 60_000).expect("应正常返回"),
            (9_000, 13_000)
        );
    }

    #[test]
    fn audition_window_clamps_at_zero_and_duration() {
        assert_eq!(
            audition_window(500, 1_500, 60_000).expect("应正常返回"),
            (0, 2_500)
        );
        assert_eq!(
            audition_window(58_000, 59_500, 60_000).expect("应正常返回"),
            (57_000, 60_000)
        );
    }

    #[test]
    fn audition_window_rejects_invalid_ranges() {
        assert!(
            audition_window(2_000, 2_000, 60_000).is_err(),
            "起止相等非法"
        );
        assert!(
            audition_window(3_000, 2_000, 60_000).is_err(),
            "起点大于终点非法"
        );
        assert!(audition_window(0, 60_001, 60_000).is_err(), "终点越界非法");
        assert!(
            audition_window(60_000, 60_000, 60_000).is_err(),
            "零长越界非法"
        );
    }

    #[test]
    fn audition_clip_path_is_prefixed_and_unique() {
        let dir = Path::new("D:/cache/jobs/asset-1");
        let first = audition_clip_path(dir, 1_000, 2_000, "aaa");
        let second = audition_clip_path(dir, 1_000, 2_000, "bbb");

        assert_ne!(first, second, "同一切点的不同 nonce 必须产生不同路径");
        let name = first
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        assert!(name.starts_with("audition_1000_2000_"));
        assert!(name.ends_with(".wav"));
        assert_eq!(first.extension().and_then(|e| e.to_str()), Some("wav"));
    }

    #[test]
    fn audition_args_use_seek_and_bounded_length() {
        let args = audition_args(Path::new("in.mp4"), Path::new("out.wav"), (9_000, 13_000));
        let joined = args.join(" ");
        assert!(joined.contains("-ss 9.000"), "输入侧定位：{joined}");
        assert!(
            joined.contains("-t 4.000"),
            "输出时长应为窗口长度：{joined}"
        );
        assert!(joined.contains("-ac 1"));
        assert!(joined.contains("-ar 16000"));
        assert!(joined.contains("pcm_s16le"));
    }

    #[test]
    fn audition_rejects_asset_without_audio() {
        let asset = asset_with(MediaKind::Video, None, 10_000);
        let error = ensure_audio_stream(&asset).expect_err("无音轨必须报错");
        assert_eq!(error.code, ErrorCode::MediaNoAudioStream);
    }

    #[test]
    fn asset_with_audio_is_accepted() {
        let asset = asset_with(MediaKind::Video, Some("aac"), 10_000);
        assert!(ensure_audio_stream(&asset).is_ok());
    }

    // -----------------------------------------------------------------
    // 无爆音拼接滤镜图
    // -----------------------------------------------------------------

    #[test]
    fn video_concat_plan_contains_trim_and_interleaved_labels() {
        let segments = vec![
            segment(0, 2_000, SegmentKind::Speech, true),
            segment(2_000, 3_000, SegmentKind::Silence, false),
            segment(3_000, 5_000, SegmentKind::Speech, true),
        ];
        let plan = build_concat_plan(&segments, 5_000, true).expect("应正常返回");

        assert_eq!(plan.kept_segments, 2);
        assert_eq!(plan.final_duration_ms, 4_000);
        assert_eq!(plan.video_label.as_deref(), Some("vout"));
        assert_eq!(plan.audio_label, "aout");

        let graph = &plan.filter_complex;
        assert!(graph.contains("[0:v]trim=start=0.000:end=2.000,setpts=PTS-STARTPTS[v0]"));
        assert!(graph.contains("[0:a]atrim=start=0.000:end=2.000,asetpts=PTS-STARTPTS"));
        assert!(graph.contains("[v0][a0][v1][a1]concat=n=2:v=1:a=1[vout][aout]"));
        assert!(!graph.contains("concat=n=0"), "禁止 concat=n=0");
    }

    #[test]
    fn audio_only_concat_plan_uses_v0_a1() {
        let segments = vec![
            segment(0, 1_000, SegmentKind::Speech, true),
            segment(1_000, 2_000, SegmentKind::Silence, false),
            segment(2_000, 3_000, SegmentKind::Speech, true),
        ];
        let plan = build_concat_plan(&segments, 3_000, false).expect("应正常返回");

        assert!(plan.video_label.is_none(), "纯音频不得有视频标签");
        let graph = &plan.filter_complex;
        assert!(graph.contains("[a0][a1]concat=n=2:v=0:a=1[aout]"));
        assert!(!graph.contains("[0:v]"), "纯音频不得出现视频滤镜：{graph}");
        // 注意：`atrim=start` 含 `trim=start` 子串，不能用裸子串断言视频 trim
        assert!(!graph.contains("[v0]"), "不得出现视频流标签：{graph}");
        assert!(
            !graph.contains("setpts=PTS-STARTPTS["),
            "不得出现视频 setpts：{graph}"
        );
    }

    #[test]
    fn afade_applied_at_or_above_thirty_ms() {
        let thirty = vec![segment(0, 30, SegmentKind::Speech, true)];
        let plan = build_concat_plan(&thirty, 30, false).expect("应正常返回");
        assert!(plan.filter_complex.contains("afade=t=in:st=0.000:d=0.010"));
        // 淡出起点 = (30 - 10) / 1000 = 0.020
        assert!(plan.filter_complex.contains("afade=t=out:st=0.020:d=0.010"));
    }

    #[test]
    fn afade_skipped_below_thirty_ms() {
        let short = vec![segment(0, 29, SegmentKind::Speech, true)];
        let plan = build_concat_plan(&short, 29, false).expect("应正常返回");
        assert!(
            !plan.filter_complex.contains("afade"),
            "29ms 片段必须跳过淡入淡出：{}",
            plan.filter_complex
        );
    }

    #[test]
    fn afade_out_start_is_length_minus_ten_ms() {
        let segments = vec![segment(0, 3_200, SegmentKind::Speech, true)];
        let plan = build_concat_plan(&segments, 3_200, false).expect("应正常返回");
        // (3200 - 10) = 3190ms → 3.190
        assert!(plan.filter_complex.contains("afade=t=out:st=3.190:d=0.010"));
    }

    #[test]
    fn empty_keep_list_is_rejected() {
        let segments = vec![segment(0, 1_000, SegmentKind::Silence, false)];
        let error = build_concat_plan(&segments, 1_000, true).expect_err("全删必须报错");
        assert_eq!(error.code, ErrorCode::EncodeFailed);
        assert!(error.user_message.contains("至少保留一段语音"));
    }

    #[test]
    fn zero_duration_is_rejected() {
        let segments = vec![segment(0, 0, SegmentKind::Speech, true)];
        assert!(build_concat_plan(&segments, 0, true).is_err());
    }

    #[test]
    fn concat_plan_rejects_more_than_512_ranges() {
        // 构造互不相邻的 `keep == true` 片段：每段 20ms，间隔 20ms
        let build = |count: usize| -> Vec<CutSegment> {
            (0..count)
                .map(|index| {
                    let start = (index as u64) * 40;
                    segment(start, start + 20, SegmentKind::Speech, true)
                })
                .collect()
        };

        let over = build(MAX_CONCAT_SEGMENTS + 1);
        let duration = (MAX_CONCAT_SEGMENTS as u64 + 2) * 40;
        let error = build_concat_plan(&over, duration, false).expect_err("超出上限必须报错");
        assert_eq!(error.code, ErrorCode::EncodeFailed);
        assert!(
            error.user_message.contains("待拼接片段过多"),
            "应给出可读提示：{}",
            error.user_message
        );

        // 恰好等于上限必须放行
        let at_limit = build(MAX_CONCAT_SEGMENTS);
        let plan = build_concat_plan(&at_limit, duration, false).expect("恰好 512 段应允许");
        assert_eq!(plan.kept_segments, MAX_CONCAT_SEGMENTS);
    }

    #[test]
    fn silence_segments_are_ignored_and_overlaps_clamped() {
        let segments = vec![
            segment(0, 3_000, SegmentKind::Speech, true),
            segment(2_000, 4_000, SegmentKind::Speech, true),
            segment(4_000, 5_000, SegmentKind::Silence, false),
        ];
        let plan = build_concat_plan(&segments, 5_000, false).expect("应正常返回");
        assert_eq!(plan.kept_segments, 2);
        // 第二段被抬到 3000 起：总长 = 3000 + 1000
        assert_eq!(plan.final_duration_ms, 4_000);
        assert!(plan.filter_complex.contains("atrim=start=3.000:end=4.000"));
    }

    #[test]
    fn final_duration_saturates_instead_of_overflowing() {
        let segments = vec![
            segment(0, u64::MAX, SegmentKind::Speech, true),
            segment(0, u64::MAX, SegmentKind::Speech, true),
        ];
        let plan = build_concat_plan(&segments, u64::MAX, false).expect("应正常返回");
        assert_eq!(plan.final_duration_ms, u64::MAX, "累加必须饱和而非回绕");
    }

    // -----------------------------------------------------------------
    // 导出参数
    // -----------------------------------------------------------------

    #[test]
    fn video_export_args_use_h264_aac_and_no_copy() {
        let segments = vec![segment(0, 2_000, SegmentKind::Speech, true)];
        let plan = build_concat_plan(&segments, 2_000, true).expect("应正常返回");

        let spec = ExportSpec {
            input: Path::new("D:/samples/input.mp4"),
            output: Path::new("D:/out/final.mp4"),
            kind: MediaKind::Video,
            encoder: "libopenh264",
            cfr_args: Vec::new(),
        };
        let args = build_export_args(&spec, &plan);
        let joined = args.join(" ");

        assert!(joined.contains("-map [vout]"));
        assert!(joined.contains("-map [aout]"));
        assert!(joined.contains("-c:v libopenh264"));
        assert!(joined.contains("-c:a aac"));
        assert!(joined.contains("-movflags +faststart"));
        assert!(joined.contains("-progress pipe:1"));
        assert!(!joined.contains("-c copy"), "严禁使用 -c copy：{joined}");
        assert!(joined.contains("-filter_complex"));
    }

    #[test]
    fn vfr_material_appends_cfr_flags() {
        let segments = vec![segment(0, 2_000, SegmentKind::Speech, true)];
        let plan = build_concat_plan(&segments, 2_000, true).expect("应正常返回");
        let cfr = media_io::cfr_args(true, true, Some(30.0));
        assert!(!cfr.is_empty(), "VFR 素材应产生 CFR 参数");

        let spec = ExportSpec {
            input: Path::new("in.mp4"),
            output: Path::new("out.mp4"),
            kind: MediaKind::Video,
            encoder: "libopenh264",
            cfr_args: cfr,
        };
        let joined = build_export_args(&spec, &plan).join(" ");
        assert!(joined.contains("-fps_mode cfr"), "VFR 必须归一化：{joined}");
        assert!(joined.contains("-r 30"));
    }

    #[test]
    fn cfr_material_has_no_cfr_flags() {
        assert!(media_io::cfr_args(false, true, Some(30.0)).is_empty());
        assert!(media_io::cfr_args(true, false, Some(30.0)).is_empty());
    }

    #[test]
    fn audio_export_args_write_pcm_wav() {
        let segments = vec![segment(0, 2_000, SegmentKind::Speech, true)];
        let plan = build_concat_plan(&segments, 2_000, false).expect("应正常返回");

        let spec = ExportSpec {
            input: Path::new("D:/samples/audio.m4a"),
            output: Path::new("D:/out/final.wav"),
            kind: MediaKind::Audio,
            encoder: "ignored",
            cfr_args: Vec::new(),
        };
        let joined = build_export_args(&spec, &plan).join(" ");

        assert!(joined.contains("-c:a pcm_s16le"));
        assert!(!joined.contains("-c:v"), "纯音频不得出现视频编码器");
        assert!(!joined.contains("aac"));
    }

    // -----------------------------------------------------------------
    // 参数校验
    // -----------------------------------------------------------------

    #[test]
    fn output_base_name_rejects_path_traversal() {
        assert!(validate_output_base_name("clean").is_ok());
        assert!(validate_output_base_name("").is_err());
        assert!(validate_output_base_name("   ").is_err());
        assert!(validate_output_base_name("a/b").is_err());
        assert!(validate_output_base_name("a\\b").is_err());
        assert!(validate_output_base_name("../evil").is_err());
    }

    #[test]
    fn output_path_avoids_source_and_existing_files() {
        let dir = std::env::temp_dir();
        let base = format!("voxtrim-name-{}", std::process::id());
        let source = dir.join(format!("{base}.mp4"));
        let first = resolve_output_path(&dir, &base, "mp4", &source).expect("应正常返回");
        assert_ne!(first, source, "不得覆盖源文件");
    }
}
