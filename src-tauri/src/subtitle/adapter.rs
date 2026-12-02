//! `subtitle::adapter`：`sherpa-onnx-offline` CLI 与远程 Whisper 兼容 API 的**唯一**适配层。
//!
//! 对齐 `docs/spec.md` 第 4.3 节 B 项的**强制隔离约束**：
//!
//! * CLI 参数拼装（`--sense-voice-model` / `--whisper-encoder` / `--tokens` / …）
//!   与 CLI 原始输出解析**只允许**出现在本文件；
//! * HTTP 端点、状态码映射与 multipart 表单**只允许**出现在本文件；
//! * 上层 [`crate::subtitle`] 只消费规范化后的 [`RawAsrSegment`]（整数毫秒）与
//!   `Vec<SubtitleCue>`，绝不下渗任何子进程、浮点秒或 HTTP 细节。
//!
//! # 与 `docs/plan.md` 字面描述的差异（实测于随包 `sherpa-onnx-offline`）
//!
//! * CLI **没有** `--output` 参数（传了会直接 `Invalid option` 并退出），识别结果以
//!   **一行一个 JSON** 的形式写到 **stdout**，诊断信息写到 stderr；
//! * ITN 与语种的真实开关是 `--sense-voice-use-itn` / `--sense-voice-language`
//!   （而非 `--use-itn` / `--language`）；
//! * Whisper 家族**没有** `--whisper-model` 单文件开关，必须分别给
//!   `--whisper-encoder` / `--whisper-decoder`（因此按模型目录内实际文件解析）。
//!
//! 上述差异已按**真实 CLI** 实现，以保证功能真实可用；差异本身已在交接回执中显式列出。

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

use crate::domain::SubtitleCue;
use crate::error::{AppError, ErrorCode};
use crate::media_io;
use crate::process_guard::TaskProcessGuard;
use crate::secrets;
use crate::subtitle::{
    cues_from_segments, AsrEngine, AsrFuture, AsrTranscribeParams, RawAsrSegment,
    MAX_CUE_LINE_CHARS,
};

// ---------------------------------------------------------------------------
// 常量
// ---------------------------------------------------------------------------

/// ASR 推理线程数（本地单任务足够，避免抢占用户前台应用 CPU）。
const ASR_NUM_THREADS: u32 = 2;

/// 错误详情中保留的诊断尾部字符数（对齐任务书「≤ 400 字」）。
const DIAGNOSTIC_TAIL_CHARS: usize = 400;

/// stderr 捕获上限（字节），防止异常输出无限增长。
const STDERR_CAPTURE_LIMIT: usize = 64 * 1024;

/// 本地推理超时下限（秒）：即使素材极短也给足模型加载时间。
const LOCAL_TIMEOUT_FLOOR_SECS: u64 = 180;

/// 本地推理超时上限（秒）。
const LOCAL_TIMEOUT_CEILING_SECS: u64 = 3_600;

/// 本地推理相对时长的超时倍率（实测 RTF 约 0.05，20 倍仍属极宽松的保护阈值）。
const LOCAL_REALTIME_FACTOR: u64 = 20;

/// 远程接口单文件上传上限（`docs/spec.md` 第 4.3 节 B 项：25 MB）。
pub const REMOTE_MAX_UPLOAD_BYTES: u64 = 25 * 1024 * 1024;

/// 远程接口请求超时（秒）。
const REMOTE_TIMEOUT_SECS: u64 = 300;

/// 远程上传前转码使用的音频码率。
const REMOTE_AUDIO_BITRATE: &str = "64k";

/// 未配置外部 API Key 时的用户提示（任务书指定文案）。
pub const REMOTE_KEY_MISSING_MESSAGE: &str = "请先在模型与设置中填写外部 API Key";

// ---------------------------------------------------------------------------
// 模型家族
// ---------------------------------------------------------------------------

/// 本地 ASR 模型家族（决定 CLI 参数映射）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AsrModelFamily {
    /// `SenseVoice`（`--sense-voice-model` + `--tokens` + `--sense-voice-use-itn=1`）。
    SenseVoice,
    /// `Whisper ONNX`（`--whisper-encoder` + `--whisper-decoder` + `--tokens`）。
    WhisperOnnx,
}

/// 由 `model_id` 推断模型家族。
///
/// 判定只看模型目录名/标识中的特征片段（大小写与 `-` / `_` 归一化）：
/// 含 `sensevoice` → [`AsrModelFamily::SenseVoice`]；含 `whisper` →
/// [`AsrModelFamily::WhisperOnnx`]；其余视为未知模型。
///
/// # Errors
///
/// 无法识别家族时返回 [`ErrorCode::ModelMissing`]（提示用户下载受支持的模型）。
pub fn family_from_model_id(model_id: &str) -> Result<AsrModelFamily, AppError> {
    let normalized: String = model_id
        .chars()
        .filter(|ch| !matches!(ch, '-' | '_' | ' '))
        .map(|ch| ch.to_ascii_lowercase())
        .collect();

    if normalized.contains("sensevoice") {
        return Ok(AsrModelFamily::SenseVoice);
    }
    if normalized.contains("whisper") {
        return Ok(AsrModelFamily::WhisperOnnx);
    }

    Err(AppError::new(
        ErrorCode::ModelMissing,
        format!("无法识别的语音识别模型：{model_id}（当前仅支持 SenseVoice 与 Whisper ONNX）"),
    ))
}

/// 解析后的本地模型文件集合。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SherpaModelFiles {
    /// `SenseVoice` 的 `model*.onnx`，或 `Whisper` 的 encoder。
    pub primary: PathBuf,
    /// `Whisper` 的 decoder（`SenseVoice` 为 `None`）。
    pub decoder: Option<PathBuf>,
    /// `tokens.txt`（或 `*-tokens.txt`）。
    pub tokens: PathBuf,
}

/// 目录内按文件名筛选 `.onnx` 文件并把命中的文件名排序，保证同输入同输出。
fn onnx_candidates(dir: &Path, needles: &[&str], exclude: &[&str]) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };

    let mut matched: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_file())
        .filter(|path| {
            path.extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("onnx"))
        })
        .filter(|path| {
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                return false;
            };
            let lower = name.to_ascii_lowercase();
            needles.iter().any(|needle| lower.contains(needle))
                && !exclude.iter().any(|needle| lower.contains(needle))
        })
        .collect();

    matched.sort();
    matched
}

/// 在模型目录内解析实际存在的模型文件。
///
/// `SenseVoice`：优先 `model.int8.onnx`，其次 `model.onnx`；
/// `Whisper`：分别匹配含 `encoder` / `decoder` 的 `.onnx`（排除对方的命中的文件）。
///
/// # Errors
///
/// 缺少模型文件或 `tokens` 时返回 [`ErrorCode::ModelMissing`]。
pub fn resolve_model_files(
    family: AsrModelFamily,
    dir: &Path,
) -> Result<SherpaModelFiles, AppError> {
    let tokens = ["tokens.txt", "-tokens.txt"]
        .iter()
        .map(|name| dir.join(name))
        .find(|path| path.is_file());

    match family {
        AsrModelFamily::SenseVoice => {
            let primary = ["model.int8.onnx", "model.onnx"]
                .iter()
                .map(|name| dir.join(name))
                .find(|path| path.is_file())
                .ok_or_else(|| {
                    AppError::new(
                        ErrorCode::ModelMissing,
                        format!(
                            "SenseVoice 模型文件缺失（应包含 model.int8.onnx 或 model.onnx）：{}",
                            dir.display()
                        ),
                    )
                })?;
            let tokens = tokens.ok_or_else(|| {
                AppError::new(
                    ErrorCode::ModelMissing,
                    format!("SenseVoice 词表缺失（tokens.txt）：{}", dir.display()),
                )
            })?;
            Ok(SherpaModelFiles {
                primary,
                decoder: None,
                tokens,
            })
        }
        AsrModelFamily::WhisperOnnx => {
            let encoder = onnx_candidates(dir, &["encoder"], &["decoder"])
                .into_iter()
                .next()
                .ok_or_else(|| {
                    AppError::new(
                        ErrorCode::ModelMissing,
                        format!("Whisper ONNX encoder 缺失：{}", dir.display()),
                    )
                })?;
            let decoder = onnx_candidates(dir, &["decoder"], &["encoder"])
                .into_iter()
                .next()
                .ok_or_else(|| {
                    AppError::new(
                        ErrorCode::ModelMissing,
                        format!("Whisper ONNX decoder 缺失：{}", dir.display()),
                    )
                })?;
            let tokens = tokens.ok_or_else(|| {
                AppError::new(
                    ErrorCode::ModelMissing,
                    format!("Whisper 词表缺失（tokens.txt）：{}", dir.display()),
                )
            })?;
            Ok(SherpaModelFiles {
                primary: encoder,
                decoder: Some(decoder),
                tokens,
            })
        }
    }
}

/// 构造 `sherpa-onnx-offline` 参数（**纯函数**，唯一拼接 CLI 参数的位置）。
///
/// 语种处理：`SenseVoice` 支持 `auto`，直接传给 `--sense-voice-language`；
/// `Whisper` 不接受 `auto`（由模型自行推断），因此 `auto` 时**省略**该开关。
#[must_use]
pub fn build_args_for(
    family: AsrModelFamily,
    files: &SherpaModelFiles,
    wav_path: &Path,
    params: &AsrTranscribeParams,
) -> Vec<String> {
    let mut args: Vec<String> = Vec::with_capacity(8);
    let language = params.normalized_language();

    match family {
        AsrModelFamily::SenseVoice => {
            args.push(format!("--sense-voice-model={}", path_text(&files.primary)));
            args.push(format!("--tokens={}", path_text(&files.tokens)));
            args.push("--sense-voice-use-itn=1".to_string());
            args.push(format!("--sense-voice-language={language}"));
        }
        AsrModelFamily::WhisperOnnx => {
            args.push(format!("--whisper-encoder={}", path_text(&files.primary)));
            if let Some(decoder) = files.decoder.as_ref() {
                args.push(format!("--whisper-decoder={}", path_text(decoder)));
            }
            args.push(format!("--tokens={}", path_text(&files.tokens)));
            if !language.eq_ignore_ascii_case("auto") {
                args.push(format!("--whisper-language={language}"));
            }
        }
    }

    args.push(format!("--num-threads={ASR_NUM_THREADS}"));
    args.push(path_text(wav_path));
    args
}

/// 路径的文本表示（非法 UTF-8 用替换符，绝不 panic）。
fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

// ---------------------------------------------------------------------------
// 本地 CLI 输出解析
// ---------------------------------------------------------------------------

/// 从一行 JSON 中取出 `timestamps` 的最后一个值（秒）。
fn last_timestamp_seconds(line: &str) -> Option<f64> {
    let value: Value = serde_json::from_str(line).ok()?;
    value
        .get("timestamps")?
        .as_array()?
        .last()?
        .as_f64()
        .filter(|seconds| seconds.is_finite() && *seconds >= 0.0)
}

/// 秒 → 毫秒（非有限或负数返回 `None`）。
fn seconds_to_ms(seconds: f64) -> Option<u64> {
    if !seconds.is_finite() || seconds < 0.0 {
        return None;
    }
    media_io::seconds_to_millis(seconds)
}

/// 是否为断句标点（与核心管线的断句集合保持一致）。
fn ends_with_delimiter(text: &str) -> bool {
    text.chars()
        .last()
        .is_some_and(crate::subtitle::is_clause_delimiter)
}

/// 把单个 JSON 结果对象展开为原始段落（优先使用 token 级时间戳）。
fn segments_from_object(value: &Value, duration_ms: u64) -> Vec<RawAsrSegment> {
    let text = value
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    if text.is_empty() {
        return Vec::new();
    }

    let timestamps: Vec<f64> = value
        .get("timestamps")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_f64)
                .filter(|seconds| seconds.is_finite() && *seconds >= 0.0)
                .collect()
        })
        .unwrap_or_default();
    let tokens: Vec<String> = value
        .get("tokens")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();

    let total_ms = if duration_ms > 0 {
        duration_ms
    } else {
        timestamps
            .last()
            .and_then(|seconds| seconds_to_ms(*seconds))
            .unwrap_or(0)
    };

    // token 级时间戳只有在「与 token 数量一致且能还原原文」时才可采信，
    // 否则退化为整段单一时轴，由核心管线按字符比例切分。
    if tokens.is_empty() || tokens.len() != timestamps.len() || tokens.concat() != text {
        if total_ms == 0 {
            return Vec::new();
        }
        return vec![RawAsrSegment {
            start_ms: 0,
            end_ms: total_ms,
            text: text.to_string(),
        }];
    }

    let mut starts: Vec<u64> = Vec::with_capacity(tokens.len());
    for seconds in &timestamps {
        match seconds_to_ms(*seconds) {
            Some(millis) => starts.push(millis),
            None => return fallback_segment(text, total_ms),
        }
    }

    let mut segments: Vec<RawAsrSegment> = Vec::new();
    let mut buffer = String::new();
    let mut clause_start: u64 = starts.first().copied().unwrap_or(0);

    for (index, token) in tokens.iter().enumerate() {
        buffer.push_str(token);
        if !ends_with_delimiter(token) {
            continue;
        }
        // 子句尾部时间戳 = 下一个 token 的起点；末个 token 用总时长兜底
        let end_ms = starts
            .get(index + 1)
            .copied()
            .unwrap_or(total_ms)
            .min(total_ms);
        let text_trimmed = buffer.trim().to_string();
        buffer.clear();
        if text_trimmed.is_empty() || end_ms <= clause_start {
            if let Some(next) = starts.get(index + 1) {
                clause_start = *next;
            }
            continue;
        }
        segments.push(RawAsrSegment {
            start_ms: clause_start.min(total_ms),
            end_ms,
            text: text_trimmed,
        });
        clause_start = end_ms;
    }

    // 收尾：最后一段没有标点时也必须落盘，避免丢字
    let tail = buffer.trim().to_string();
    if !tail.is_empty() {
        let start = clause_start.min(total_ms);
        if total_ms > start {
            segments.push(RawAsrSegment {
                start_ms: start,
                end_ms: total_ms,
                text: tail,
            });
        }
    }

    if segments.is_empty() {
        return fallback_segment(text, total_ms);
    }
    segments
}

/// 兜底：整段单一时轴。
fn fallback_segment(text: &str, total_ms: u64) -> Vec<RawAsrSegment> {
    if total_ms == 0 {
        return Vec::new();
    }
    vec![RawAsrSegment {
        start_ms: 0,
        end_ms: total_ms,
        text: text.to_string(),
    }]
}

/// 截取诊断尾部用于错误详情（脱敏由 [`AppError`] 构造统一完成）。
fn diagnostic_tail(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return "（识别进程未输出诊断信息）".to_string();
    }
    let tail: String = trimmed
        .chars()
        .rev()
        .take(DIAGNOSTIC_TAIL_CHARS)
        .collect::<String>();
    tail.chars().rev().collect::<String>().trim().to_string()
}

/// 解析 `sherpa-onnx-offline` 的 stdout 为原始段落列表。
///
/// 规则（对齐任务书第 4 节）：
/// * 空输出（纯静音）→ `Ok(空)`，**不报错**；
/// * 非 JSON 噪音行（诊断回显等）被忽略；
/// * 以 `{` 开头但无法解析、或整段输出中一个 JSON 对象都没有 → `ENCODE_FAILED`，
///   并在 `detail` 中附带 ≤ 400 字的诊断尾部。
///
/// # Errors
///
/// 输出畸形时返回 [`ErrorCode::EncodeFailed`]。
pub fn parse_output(stdout: &str, duration_ms: u64) -> Result<Vec<RawAsrSegment>, AppError> {
    let mut segments: Vec<RawAsrSegment> = Vec::new();
    let mut saw_json = false;

    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || !trimmed.starts_with('{') {
            continue;
        }
        let value: Value = serde_json::from_str(trimmed).map_err(|error| {
            AppError::new(
                ErrorCode::EncodeFailed,
                format!(
                    "无法解析语音识别输出（{error}）：{}",
                    diagnostic_tail(stdout)
                ),
            )
        })?;
        saw_json = true;
        segments.extend(segments_from_object(&value, duration_ms));
    }

    if !saw_json && !stdout.trim().is_empty() {
        return Err(AppError::new(
            ErrorCode::EncodeFailed,
            format!(
                "语音识别输出不是合法的 JSON 结果：{}",
                diagnostic_tail(stdout)
            ),
        ));
    }

    Ok(segments)
}

// ---------------------------------------------------------------------------
// 本地适配器：`sherpa-onnx-offline`
// ---------------------------------------------------------------------------

/// 基于 `sherpa-onnx-offline` CLI 的本地 ASR 引擎。
///
/// 每实例绑定一份 [`TaskProcessGuard`]（由 `task_runner` 提供），因此取消时
/// 强杀的是**本次任务**的整棵进程树，不会波及用户其他进程。
pub struct SherpaOnnxAsrAdapter {
    binary: PathBuf,
    model_dir: PathBuf,
    model_id: String,
    guard: Arc<TaskProcessGuard>,
}

impl SherpaOnnxAsrAdapter {
    /// 构造适配器。
    ///
    /// `binary` 必须是 [`crate::env_check::resolve_sidecar`] 解析出的绝对路径，
    /// `model_dir` 必须是 `app_data_dir/models/<model_id>/`（或开发期回退目录）；
    /// 本适配器不会回退系统 `PATH`。
    #[must_use]
    pub fn new(
        binary: PathBuf,
        model_dir: PathBuf,
        model_id: String,
        guard: Arc<TaskProcessGuard>,
    ) -> Self {
        Self {
            binary,
            model_dir,
            model_id,
            guard,
        }
    }

    /// 解析模型家族（供 IPC 层提前校验，避免任务启动后才失败）。
    ///
    /// # Errors
    ///
    /// 模型标识无法识别家族时返回 [`ErrorCode::ModelMissing`]。
    pub fn family(&self) -> Result<AsrModelFamily, AppError> {
        family_from_model_id(&self.model_id)
    }

    /// 解析并构造本次调用的 CLI 参数。
    ///
    /// # Errors
    ///
    /// 模型目录或模型文件缺失时返回 [`ErrorCode::ModelMissing`]。
    pub fn build_args(
        &self,
        wav_path: &Path,
        params: &AsrTranscribeParams,
    ) -> Result<Vec<String>, AppError> {
        let family = self.family()?;
        let files = resolve_model_files(family, &self.model_dir)?;
        Ok(build_args_for(family, &files, wav_path, params))
    }

    /// 本次推理的保护性超时。
    fn infer_timeout(duration_ms: u64) -> Duration {
        let scaled = (duration_ms / 1000)
            .saturating_mul(LOCAL_REALTIME_FACTOR)
            .clamp(LOCAL_TIMEOUT_FLOOR_SECS, LOCAL_TIMEOUT_CEILING_SECS);
        Duration::from_secs(scaled)
    }
}

impl AsrEngine for SherpaOnnxAsrAdapter {
    fn transcribe<'a>(
        &'a self,
        wav_path: &'a Path,
        params: &'a AsrTranscribeParams,
        cancel: &'a CancellationToken,
        on_progress: &'a (dyn Fn(f32) + Send + Sync),
    ) -> AsrFuture<'a> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(AppError::new(
                    ErrorCode::TaskCancelled,
                    "语音识别开始前任务已被取消",
                ));
            }
            if !self.model_dir.is_dir() {
                return Err(AppError::new(
                    ErrorCode::ModelMissing,
                    format!("语音识别模型目录不存在：{}", self.model_dir.display()),
                ));
            }

            let args = self.build_args(wav_path, params)?;
            let mut command = Command::new(&self.binary);
            command
                .args(&args)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());

            // 经受管启动器登记：取消时可强杀整棵进程树
            let spawned = self.guard.spawn(command)?;
            let handle = spawned.handle;
            let duration_ms = params.duration_ms;

            let body = async move {
                let mut stdout_text = String::new();
                let mut stderr_text = String::new();

                let stdout_task = async {
                    if let Some(stdout) = spawned.stdout {
                        let mut lines = BufReader::new(stdout).lines();
                        while let Ok(Some(line)) = lines.next_line().await {
                            // 进度按已输出时间戳占素材时长的比例推算
                            if let Some(seconds) = last_timestamp_seconds(&line) {
                                if let (Some(position_ms), true) =
                                    (seconds_to_ms(seconds), duration_ms > 0)
                                {
                                    let ratio = position_ms as f64 / duration_ms as f64;
                                    on_progress((ratio * 100.0).clamp(0.0, 100.0) as f32);
                                }
                            }
                            stdout_text.push_str(&line);
                            stdout_text.push('\n');
                        }
                    }
                    stdout_text
                };

                let stderr_task = async {
                    if let Some(stderr) = spawned.stderr {
                        let mut reader = BufReader::new(stderr);
                        let mut buffer = [0u8; 1024];
                        let mut collected: Vec<u8> = Vec::new();
                        loop {
                            match reader.read(&mut buffer).await {
                                Ok(0) => break,
                                Ok(read) => {
                                    collected.extend_from_slice(&buffer[..read]);
                                    if collected.len() > STDERR_CAPTURE_LIMIT {
                                        let excess = collected.len() - STDERR_CAPTURE_LIMIT;
                                        collected.drain(..excess);
                                    }
                                }
                                Err(_) => break,
                            }
                        }
                        stderr_text = String::from_utf8_lossy(&collected).into_owned();
                    }
                    stderr_text
                };

                let (stdout_text, stderr_text) = tokio::join!(stdout_task, stderr_task);
                let status = self.guard.wait(handle).await?;
                if !status.success() {
                    return Err(AppError::new(
                        ErrorCode::EncodeFailed,
                        format!(
                            "语音识别进程退出码 {:?}：{}",
                            status.code(),
                            diagnostic_tail(&stderr_text)
                        ),
                    ));
                }

                // 0 段且无诊断信息 = 纯静音：如实返回空结果，不报错
                let segments = parse_output(&stdout_text, duration_ms)?;
                Ok(cues_from_segments(&segments, MAX_CUE_LINE_CHARS))
            };

            tokio::select! {
                biased;
                () = cancel.cancelled() => {
                    let terminate = self.guard.terminate_all();
                    let _ = self.guard.wait(handle).await;
                    if let Err(error) = terminate {
                        tracing::warn!(
                            code = error.code.as_str(),
                            detail = %error.detail,
                            "取消时强杀语音识别进程树失败"
                        );
                    }
                    Err(AppError::new(
                        ErrorCode::TaskCancelled,
                        "语音识别任务已被取消",
                    ))
                }
                outcome = tokio::time::timeout(Self::infer_timeout(duration_ms), body) => {
                    match outcome {
                        Ok(inner) => inner,
                        Err(_) => {
                            let terminate = self.guard.terminate_all();
                            let _ = self.guard.wait(handle).await;
                            if let Err(error) = terminate {
                                tracing::warn!(
                                    code = error.code.as_str(),
                                    detail = %error.detail,
                                    "推理超时后强杀语音识别进程树失败"
                                );
                            }
                            Err(AppError::new(
                                ErrorCode::InferTimeout,
                                format!(
                                    "本地语音识别超过 {} 秒保护阈值，已强制终止",
                                    Self::infer_timeout(duration_ms).as_secs()
                                ),
                            ))
                        }
                    }
                }
            }
        })
    }
}

// ---------------------------------------------------------------------------
// 远程适配器：Whisper 兼容 API
// ---------------------------------------------------------------------------

/// 一次远程转写请求（**唯一**承载 API Key 的结构，绝不可打印）。
pub struct RemoteApiRequest {
    /// 完整接口地址（如 `https://api.openai.com/v1/audio/transcriptions`）。
    pub endpoint: String,
    /// 远程模型名。
    pub model: String,
    /// 语种（`auto` 表示不指定）。
    pub language: String,
    /// API Key 明文，仅供传输层写入请求头。
    pub api_key: String,
    /// 上传文件名。
    pub file_name: String,
    /// 待上传音频字节。
    pub bytes: Vec<u8>,
    /// 单次请求超时。
    pub timeout: Duration,
}

/// 一次远程响应（只保留状态码与正文）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteApiResponse {
    /// HTTP 状态码。
    pub status: u16,
    /// 响应正文。
    pub body: String,
}

/// [`RemoteTransport::send`] 的 boxed future。
pub type RemoteFuture<'a> =
    Pin<Box<dyn Future<Output = Result<RemoteApiResponse, AppError>> + Send + 'a>>;

/// 远程网络传输抽象（生产为 `reqwest`，单测为 mock，**绝不发起真实 HTTP**）。
pub trait RemoteTransport: Send + Sync {
    /// 发送一次 multipart 转写请求。
    fn send<'a>(&'a self, request: RemoteApiRequest) -> RemoteFuture<'a>;
}

/// 远程 API Key 提供者抽象（生产读系统凭据库，单测注入固定值）。
pub trait RemoteApiKeyProvider: Send + Sync {
    /// 读取 Key；`Ok(None)` 表示尚未配置。
    ///
    /// # Errors
    ///
    /// 凭据库不可访问时返回 [`AppError`]。
    fn api_key(&self) -> Result<Option<String>, AppError>;
}

/// 生产实现：从 `keyring` 读取。
#[derive(Debug, Default)]
pub struct KeyringApiKeyProvider;

impl RemoteApiKeyProvider for KeyringApiKeyProvider {
    fn api_key(&self) -> Result<Option<String>, AppError> {
        secrets::get_remote_api_key()
    }
}

/// 生产实现：基于 `reqwest` 的 HTTPS 传输。
///
/// TLS 后端固定为 `rustls`（**不**依赖系统 OpenSSL），与 `Cargo.toml` 的
/// `default-features = false` 保持一致。
pub struct ReqwestTransport {
    client: reqwest::Client,
}

impl ReqwestTransport {
    /// 构造传输层。
    ///
    /// # Errors
    ///
    /// `reqwest` 客户端构建失败（如 TLS 后端初始化异常）时返回
    /// [`ErrorCode::InternalIoError`]。
    pub fn new() -> Result<Self, AppError> {
        let client = reqwest::Client::builder().build().map_err(|error| {
            AppError::new(
                ErrorCode::InternalIoError,
                format!("初始化网络客户端失败：{error}"),
            )
        })?;
        Ok(Self { client })
    }
}

impl RemoteTransport for ReqwestTransport {
    fn send<'a>(&'a self, request: RemoteApiRequest) -> RemoteFuture<'a> {
        Box::pin(async move {
            let part = reqwest::multipart::Part::bytes(request.bytes).file_name(request.file_name);
            let mut form = reqwest::multipart::Form::new()
                .part("file", part)
                .text("model", request.model)
                .text("response_format", "verbose_json");
            if !request.language.eq_ignore_ascii_case("auto") {
                form = form.text("language", request.language);
            }

            let response = self
                .client
                .post(&request.endpoint)
                .bearer_auth(&request.api_key)
                .timeout(request.timeout)
                .multipart(form)
                .send()
                .await
                .map_err(|error| {
                    // 传输层错误绝不携带请求头；detail 仍统一脱敏
                    if error.is_timeout() {
                        AppError::new(ErrorCode::InferTimeout, "远程语音识别接口请求超时")
                    } else {
                        AppError::new(
                            ErrorCode::InferTimeout,
                            format!("远程语音识别接口不可达：{error}"),
                        )
                    }
                })?;

            let status = response.status().as_u16();
            let body = response.text().await.unwrap_or_default();
            Ok(RemoteApiResponse { status, body })
        })
    }
}

/// 基于远程 Whisper 兼容 API 的 ASR 引擎。
pub struct RemoteWhisperApiAdapter {
    endpoint: String,
    model: String,
    transport: Arc<dyn RemoteTransport>,
    keys: Arc<dyn RemoteApiKeyProvider>,
    ffmpeg: PathBuf,
    guard: Arc<TaskProcessGuard>,
    work_dir: PathBuf,
}

impl RemoteWhisperApiAdapter {
    /// 构造适配器。
    ///
    /// `ffmpeg` 必须是内置二进制的绝对路径（超过上传上限时用于转码），
    /// `work_dir` 为作业目录（存放一次性 M4A）。
    #[must_use]
    pub fn new(
        endpoint: String,
        model: String,
        transport: Arc<dyn RemoteTransport>,
        keys: Arc<dyn RemoteApiKeyProvider>,
        ffmpeg: PathBuf,
        guard: Arc<TaskProcessGuard>,
        work_dir: PathBuf,
    ) -> Self {
        Self {
            endpoint,
            model,
            transport,
            keys,
            ffmpeg,
            guard,
            work_dir,
        }
    }

    /// 上传前是否需要压缩转码。
    #[must_use]
    pub fn needs_transcode(size_bytes: u64) -> bool {
        size_bytes > REMOTE_MAX_UPLOAD_BYTES
    }

    /// 转码为单声道 64kbps M4A 的 `ffmpeg` 参数（纯函数）。
    #[must_use]
    pub fn transcode_args(input: &Path, output: &Path) -> Vec<String> {
        vec![
            "-hide_banner".to_string(),
            "-y".to_string(),
            "-i".to_string(),
            path_text(input),
            "-vn".to_string(),
            "-ac".to_string(),
            "1".to_string(),
            "-c:a".to_string(),
            "aac".to_string(),
            "-b:a".to_string(),
            REMOTE_AUDIO_BITRATE.to_string(),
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

    /// 把 WAV 转码为可上传的 M4A（经 [`TaskProcessGuard`] 受管启动）。
    async fn transcode_for_upload(
        &self,
        wav_path: &Path,
        cancel: &CancellationToken,
    ) -> Result<PathBuf, AppError> {
        tokio::fs::create_dir_all(&self.work_dir)
            .await
            .map_err(|error| {
                AppError::new(
                    ErrorCode::InternalIoError,
                    format!(
                        "无法创建远程识别临时目录 {}：{error}",
                        self.work_dir.display()
                    ),
                )
            })?;

        let nonce = uuid::Uuid::new_v4().to_string();
        let output = self.work_dir.join(format!("asr_upload_{nonce}.m4a"));
        let args = Self::transcode_args(wav_path, &output);

        let mut command = Command::new(&self.ffmpeg);
        command
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());

        let spawned = self.guard.spawn(command)?;
        let handle = spawned.handle;
        let body = async move {
            let stderr_text = match spawned.stderr {
                Some(mut stderr) => {
                    let mut collected: Vec<u8> = Vec::new();
                    let mut buffer = [0u8; 1024];
                    loop {
                        match stderr.read(&mut buffer).await {
                            Ok(0) => break,
                            Ok(read) => {
                                collected.extend_from_slice(&buffer[..read]);
                                if collected.len() > STDERR_CAPTURE_LIMIT {
                                    let excess = collected.len() - STDERR_CAPTURE_LIMIT;
                                    collected.drain(..excess);
                                }
                            }
                            Err(_) => break,
                        }
                    }
                    String::from_utf8_lossy(&collected).into_owned()
                }
                None => String::new(),
            };
            let status = self.guard.wait(handle).await?;
            if status.success() {
                Ok(())
            } else {
                Err(AppError::new(
                    ErrorCode::EncodeFailed,
                    format!(
                        "远程上传前转码失败（退出码 {:?}）：{}",
                        status.code(),
                        diagnostic_tail(&stderr_text)
                    ),
                ))
            }
        };

        tokio::select! {
            biased;
            () = cancel.cancelled() => {
                let _ = self.guard.terminate_all();
                let _ = self.guard.wait(handle).await;
                Err(AppError::new(ErrorCode::TaskCancelled, "远程字幕任务已被取消"))
            }
            outcome = body => outcome,
        }?;

        Ok(output)
    }

    /// 尽力清理一次性转码产物（失败仅告警，不影响结论）。
    async fn discard(path: &Path) {
        if let Err(error) = tokio::fs::remove_file(path).await {
            if error.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!(%error, path = %path.display(), "清理远程上传临时文件失败");
            }
        }
    }
}

/// 把错误详情中的 Key 明文彻底抹除。
///
/// 先走全局唯一脱敏实现 [`secrets::redact`]，再按**字面值**替换本次使用的 Key，
/// 从而保证无论上游如何回显，Key 的任何片段都不会进入 `detail` 或日志。
#[must_use]
pub fn redact_secret(text: &str, secret: &str) -> String {
    let redacted = secrets::redact(text);
    let trimmed = secret.trim();
    if trimmed.is_empty() {
        return redacted;
    }
    redacted.replace(trimmed, "***")
}

/// 把 HTTP 状态码映射为结构化错误码。
///
/// * `401` / `403` → [`ErrorCode::InferRemoteAuthFailed`]（不可重试）；
/// * `429` → [`ErrorCode::InferRemoteRateLimit`]（可重试）；
/// * 其余非 2xx → [`ErrorCode::EncodeFailed`]。
#[must_use]
pub fn error_code_for_status(status: u16) -> ErrorCode {
    match status {
        401 | 403 => ErrorCode::InferRemoteAuthFailed,
        429 => ErrorCode::InferRemoteRateLimit,
        _ => ErrorCode::EncodeFailed,
    }
}

/// 解析远程响应正文为规范化字幕条目。
///
/// 兼容两种主流形态：
/// * `{"segments":[{"start":0.0,"end":1.2,"text":"…"}], …}`（`verbose_json`）；
/// * `{"text":"…"}`（`json` / 纯文本包装）。
///
/// # Errors
///
/// 正文不是合法 JSON 时返回 [`ErrorCode::EncodeFailed`]。
pub fn parse_remote_body(body: &str, duration_ms: u64) -> Result<Vec<SubtitleCue>, AppError> {
    let value: Value = serde_json::from_str(body.trim()).map_err(|error| {
        AppError::new(
            ErrorCode::EncodeFailed,
            format!(
                "无法解析远程语音识别结果（{error}）：{}",
                diagnostic_tail(body)
            ),
        )
    })?;

    let mut segments: Vec<RawAsrSegment> = Vec::new();
    if let Some(items) = value.get("segments").and_then(Value::as_array) {
        for item in items {
            let text = item
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim();
            if text.is_empty() {
                continue;
            }
            let start_ms = item
                .get("start")
                .and_then(Value::as_f64)
                .and_then(seconds_to_ms)
                .unwrap_or(0);
            let end_ms = item
                .get("end")
                .and_then(Value::as_f64)
                .and_then(seconds_to_ms)
                .unwrap_or(duration_ms);
            let end_ms = if duration_ms > 0 {
                end_ms.min(duration_ms)
            } else {
                end_ms
            };
            if end_ms <= start_ms {
                continue;
            }
            segments.push(RawAsrSegment {
                start_ms,
                end_ms,
                text: text.to_string(),
            });
        }
    }

    if segments.is_empty() {
        let text = value
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();
        if !text.is_empty() {
            let total = if duration_ms > 0 { duration_ms } else { 0 };
            if total == 0 {
                return Ok(Vec::new());
            }
            segments.push(RawAsrSegment {
                start_ms: 0,
                end_ms: total,
                text: text.to_string(),
            });
        }
    }

    Ok(cues_from_segments(&segments, MAX_CUE_LINE_CHARS))
}

impl AsrEngine for RemoteWhisperApiAdapter {
    fn transcribe<'a>(
        &'a self,
        wav_path: &'a Path,
        params: &'a AsrTranscribeParams,
        cancel: &'a CancellationToken,
        on_progress: &'a (dyn Fn(f32) + Send + Sync),
    ) -> AsrFuture<'a> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(AppError::new(
                    ErrorCode::TaskCancelled,
                    "远程语音识别开始前任务已被取消",
                ));
            }

            let key = self.keys.api_key()?.ok_or_else(|| {
                AppError::with_message(
                    ErrorCode::ModelMissing,
                    REMOTE_KEY_MISSING_MESSAGE,
                    "系统凭据库中不存在 remote_whisper_api_key，远程引擎不可用。",
                )
            })?;

            // 任何后续错误详情都必须先经过 redact_secret，保证 Key 零明文
            let redact = |text: String| redact_secret(&text, &key);

            let bytes = tokio::fs::read(wav_path).await.map_err(|error| {
                AppError::new(
                    ErrorCode::InternalIoError,
                    format!("无法读取待识别音频 {}：{error}", wav_path.display()),
                )
            })?;

            on_progress(0.0);

            // 超过远程单文件上限时先压缩转码，请求结束后立即删除
            let (upload_path, upload_name) = if Self::needs_transcode(bytes.len() as u64) {
                tracing::info!(
                    bytes = bytes.len(),
                    "待识别音频超过远程接口上限，转码为单声道 64kbps M4A"
                );
                let converted = self.transcode_for_upload(wav_path, cancel).await?;
                let name = converted
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("audio.m4a")
                    .to_string();
                (Some(converted), name)
            } else {
                let name = wav_path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("audio.wav")
                    .to_string();
                (None, name)
            };

            let payload = match upload_path.as_ref() {
                Some(path) => tokio::fs::read(path).await.map_err(|error| {
                    AppError::new(
                        ErrorCode::InternalIoError,
                        redact(format!("无法读取转码后的上传音频：{error}")),
                    )
                })?,
                None => bytes,
            };

            let request = RemoteApiRequest {
                endpoint: self.endpoint.clone(),
                model: self.model.clone(),
                language: params.normalized_language().to_string(),
                api_key: key.clone(),
                file_name: upload_name,
                bytes: payload,
                timeout: Duration::from_secs(REMOTE_TIMEOUT_SECS),
            };

            let outcome = tokio::select! {
                biased;
                () = cancel.cancelled() => {
                    Err(AppError::new(
                        ErrorCode::TaskCancelled,
                        "远程字幕任务已被取消",
                    ))
                }
                response = tokio::time::timeout(
                    Duration::from_secs(REMOTE_TIMEOUT_SECS),
                    self.transport.send(request),
                ) => match response {
                    Ok(inner) => inner,
                    Err(_) => Err(AppError::new(
                        ErrorCode::InferTimeout,
                        format!("远程语音识别接口超过 {REMOTE_TIMEOUT_SECS} 秒未响应"),
                    )),
                }
            };

            if let Some(path) = upload_path.as_ref() {
                Self::discard(path).await;
            }

            let response = outcome?;
            if !(200..300).contains(&response.status) {
                let code = error_code_for_status(response.status);
                return Err(AppError::new(
                    code,
                    redact(format!(
                        "远程语音识别接口返回 HTTP {}：{}",
                        response.status,
                        diagnostic_tail(&response.body)
                    )),
                ));
            }

            on_progress(100.0);
            parse_remote_body(&response.body, params.duration_ms)
                .map_err(|error| AppError::new(error.code, redact(error.detail)))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    // -----------------------------------------------------------------
    // 测试夹具
    // -----------------------------------------------------------------

    fn params(model_id: &str, language: &str, duration_ms: u64) -> AsrTranscribeParams {
        AsrTranscribeParams {
            engine: crate::domain::AsrEngineKind::LocalSherpa,
            model_id: model_id.to_string(),
            language: language.to_string(),
            duration_ms,
        }
    }

    fn sense_voice_files() -> SherpaModelFiles {
        SherpaModelFiles {
            primary: PathBuf::from("D:/models/sense/model.int8.onnx"),
            decoder: None,
            tokens: PathBuf::from("D:/models/sense/tokens.txt"),
        }
    }

    fn whisper_files() -> SherpaModelFiles {
        SherpaModelFiles {
            primary: PathBuf::from("D:/models/whisper/tiny-encoder.int8.onnx"),
            decoder: Some(PathBuf::from("D:/models/whisper/tiny-decoder.int8.onnx")),
            tokens: PathBuf::from("D:/models/whisper/tiny-tokens.txt"),
        }
    }

    /// 实测于随包 `sherpa-onnx-offline` 的真实 stdout（SenseVoice int8）。
    const REAL_STDOUT: &str = concat!(
        r#"{"lang": "<|zh|>", "lang_probs": [], "emotion": "<|NEUTRAL|>", "event": "<|Speech|>", "#,
        r#""text": "开饭时间早上9点至下午5点。", "#,
        r#""timestamps": [0.72, 0.96, 1.26, 1.50, 1.92, 2.10, 2.58, 2.88, 3.30, 3.90, 4.26, 4.62, 4.80, 5.52], "#,
        r#""durations": [], "tokens":["开", "饭", "时", "间", "早", "上", "9", "点", "至", "下", "午", "5", "点", "。"], "#,
        r#""ys_log_probs": [], "words": []}"#,
        "\n"
    );

    // -----------------------------------------------------------------
    // 模型家族推断
    // -----------------------------------------------------------------

    #[test]
    fn family_from_model_id_maps_three_cases() {
        assert_eq!(
            family_from_model_id("sherpa-onnx-sense-voice-zh-en-ja-ko-yue-int8")
                .expect("应识别为 SenseVoice"),
            AsrModelFamily::SenseVoice
        );
        assert_eq!(
            family_from_model_id("SenseVoiceSmall").expect("大小写无关"),
            AsrModelFamily::SenseVoice
        );
        assert_eq!(
            family_from_model_id("sherpa-onnx-whisper-small").expect("应识别为 Whisper"),
            AsrModelFamily::WhisperOnnx
        );

        let error =
            family_from_model_id("sherpa-onnx-paraformer-zh").expect_err("未知模型必须报错");
        assert_eq!(error.code, ErrorCode::ModelMissing);
        assert!(error.detail.contains("paraformer"), "{}", error.detail);
    }

    // -----------------------------------------------------------------
    // 本地 CLI 参数映射
    // -----------------------------------------------------------------

    #[test]
    fn build_args_maps_sense_voice_flags() {
        let args = build_args_for(
            AsrModelFamily::SenseVoice,
            &sense_voice_files(),
            Path::new("D:/cache/jobs/job-1/audio_16k.wav"),
            &params("sherpa-onnx-sense-voice", "zh", 60_000),
        );
        let joined = args.join(" ");

        assert!(joined.contains("--sense-voice-model=D:/models/sense/model.int8.onnx"));
        assert!(joined.contains("--tokens=D:/models/sense/tokens.txt"));
        assert!(joined.contains("--sense-voice-use-itn=1"));
        assert!(joined.contains("--sense-voice-language=zh"));
        assert!(joined.contains("--num-threads=2"));
        assert_eq!(
            args.last().map(String::as_str),
            Some("D:/cache/jobs/job-1/audio_16k.wav"),
            "WAV 必须是最后一个位置参数"
        );
        assert!(
            !joined.contains("--whisper-encoder"),
            "SenseVoice 不得混入 Whisper 开关：{joined}"
        );
    }

    #[test]
    fn build_args_maps_whisper_flags_and_omits_auto_language() {
        let args = build_args_for(
            AsrModelFamily::WhisperOnnx,
            &whisper_files(),
            Path::new("in16k.wav"),
            &params("sherpa-onnx-whisper-small", "auto", 60_000),
        );
        let joined = args.join(" ");

        assert!(joined.contains("--whisper-encoder=D:/models/whisper/tiny-encoder.int8.onnx"));
        assert!(joined.contains("--whisper-decoder=D:/models/whisper/tiny-decoder.int8.onnx"));
        assert!(joined.contains("--tokens=D:/models/whisper/tiny-tokens.txt"));
        assert!(joined.contains("--num-threads=2"));
        assert!(
            !joined.contains("--whisper-language"),
            "auto 语种必须省略该开关（Whisper 不接受 auto）：{joined}"
        );
        assert!(
            !joined.contains("--sense-voice-model"),
            "Whisper 不得混入 SenseVoice 开关：{joined}"
        );

        // 显式语种必须透传
        let explicit = build_args_for(
            AsrModelFamily::WhisperOnnx,
            &whisper_files(),
            Path::new("in16k.wav"),
            &params("sherpa-onnx-whisper-small", "en", 60_000),
        )
        .join(" ");
        assert!(explicit.contains("--whisper-language=en"));
    }

    #[test]
    fn resolve_model_files_rejects_missing_directory() {
        let error = resolve_model_files(AsrModelFamily::SenseVoice, Path::new("D:/no/such/dir"))
            .expect_err("缺失目录必须报错");
        assert_eq!(error.code, ErrorCode::ModelMissing);
    }

    // -----------------------------------------------------------------
    // 本地 CLI 输出解析
    // -----------------------------------------------------------------

    #[test]
    fn parse_output_uses_token_timestamps_for_real_fixture() {
        let segments = parse_output(REAL_STDOUT, 5_592).expect("真实输出必须可解析");
        assert_eq!(segments.len(), 1, "单句无内部停顿标点应保持一段");
        assert_eq!(segments[0].text, "开饭时间早上9点至下午5点。");
        assert_eq!(segments[0].start_ms, 720);
        // 末个 token 的终点由素材总时长兜底
        assert_eq!(segments[0].end_ms, 5_592);
    }

    #[test]
    fn parse_output_splits_multiple_clauses_with_real_timings() {
        let stdout = concat!(
            r#"{"text": "第一句。第二句。", "#,
            r#""timestamps": [0.10, 0.20, 0.30, 0.60, 0.70, 0.80, 1.10, 1.40], "#,
            r#""tokens": ["第", "一", "句", "。", "第", "二", "句", "。"]}"#,
            "\n"
        );
        let segments = parse_output(stdout, 2_000).expect("应可解析");

        assert_eq!(segments.len(), 2);
        assert_eq!(segments[0].text, "第一句。");
        assert_eq!(segments[0].start_ms, 100);
        // 「。」是索引 3，其终点取下一个 token（索引 4，0.70s）的起点
        assert_eq!(segments[0].end_ms, 700, "子句终点取下一 token 起点");
        assert_eq!(segments[1].text, "第二句。");
        assert_eq!(segments[1].start_ms, 700);
        assert_eq!(segments[1].end_ms, 2_000);
    }

    #[test]
    fn parse_output_returns_empty_for_silence_only_output() {
        assert!(parse_output("", 3_000).expect("空输出不是错误").is_empty());
        assert!(parse_output("  \n\n ", 3_000)
            .expect("纯空白输出不是错误")
            .is_empty());
        // 有 JSON 但文本为空同样视为 0 段
        let empty_text = parse_output(r#"{"text": "", "timestamps": [], "tokens": []}"#, 1_000)
            .expect("空文本不是错误");
        assert!(empty_text.is_empty());
    }

    #[test]
    fn parse_output_rejects_malformed_input() {
        let error = parse_output("{not json at all", 1_000).expect_err("畸形 JSON 必须报错");
        assert_eq!(error.code, ErrorCode::EncodeFailed);

        let noise = parse_output("Started\nDone!\n", 1_000).expect_err("无 JSON 时必须报错");
        assert_eq!(noise.code, ErrorCode::EncodeFailed);
        assert!(
            noise.detail.chars().count() <= DIAGNOSTIC_TAIL_CHARS + 64,
            "诊断尾部必须受限：{}",
            noise.detail
        );
    }

    #[test]
    fn parse_output_falls_back_to_single_segment_without_token_timestamps() {
        let stdout = r#"{"text": "没有时间戳的一句话。", "timestamps": [], "tokens": []}"#;
        let segments = parse_output(stdout, 4_000).expect("应可解析");
        assert_eq!(segments.len(), 1);
        assert_eq!(segments[0].start_ms, 0);
        assert_eq!(segments[0].end_ms, 4_000);
    }

    #[test]
    fn parse_output_ignores_noise_lines_before_json() {
        let stdout = format!("some banner\n{REAL_STDOUT}");
        let segments = parse_output(&stdout, 5_592).expect("噪音行必须被忽略");
        assert_eq!(segments.len(), 1);
    }

    #[test]
    fn diagnostic_tail_is_bounded() {
        let long = "错".repeat(2_000);
        let tail = diagnostic_tail(&long);
        assert_eq!(tail.chars().count(), DIAGNOSTIC_TAIL_CHARS);
        assert_eq!(diagnostic_tail("   "), "（识别进程未输出诊断信息）");
    }

    #[test]
    fn infer_timeout_is_clamped() {
        assert_eq!(
            SherpaOnnxAsrAdapter::infer_timeout(0).as_secs(),
            LOCAL_TIMEOUT_FLOOR_SECS
        );
        assert_eq!(
            SherpaOnnxAsrAdapter::infer_timeout(1_000).as_secs(),
            LOCAL_TIMEOUT_FLOOR_SECS
        );
        // 10 分钟素材 → 20 × 600s = 12000s，被上限夹紧
        assert_eq!(
            SherpaOnnxAsrAdapter::infer_timeout(600_000).as_secs(),
            LOCAL_TIMEOUT_CEILING_SECS
        );
        // 1 分钟素材 → 1200s，落在区间内
        assert_eq!(SherpaOnnxAsrAdapter::infer_timeout(60_000).as_secs(), 1_200);
    }

    // -----------------------------------------------------------------
    // 远程适配器（mock transport，绝不发起真实 HTTP）
    // -----------------------------------------------------------------

    const TEST_KEY: &str = "sk-live-SUPERSECRETKEY0123456789";

    struct StubKeys(Option<String>);

    impl RemoteApiKeyProvider for StubKeys {
        fn api_key(&self) -> Result<Option<String>, AppError> {
            Ok(self.0.clone())
        }
    }

    /// 记录请求并按脚本返回固定响应的 mock 传输层。
    struct MockTransport {
        status: u16,
        body: String,
        seen: Mutex<Vec<(String, String)>>,
    }

    impl MockTransport {
        fn new(status: u16, body: &str) -> Arc<Self> {
            Arc::new(Self {
                status,
                body: body.to_string(),
                seen: Mutex::new(Vec::new()),
            })
        }
    }

    impl RemoteTransport for MockTransport {
        fn send<'a>(&'a self, request: RemoteApiRequest) -> RemoteFuture<'a> {
            Box::pin(async move {
                if let Ok(mut seen) = self.seen.lock() {
                    seen.push((request.endpoint.clone(), request.api_key.clone()));
                }
                Ok(RemoteApiResponse {
                    status: self.status,
                    body: self.body.clone(),
                })
            })
        }
    }

    struct NoKeyTransport;

    impl RemoteTransport for NoKeyTransport {
        fn send<'a>(&'a self, _request: RemoteApiRequest) -> RemoteFuture<'a> {
            Box::pin(async move {
                Err(AppError::new(
                    ErrorCode::InternalIoError,
                    "缺少 API Key 时绝不发起网络请求",
                ))
            })
        }
    }

    /// 生成一个一次性 WAV 文件（内容无关紧要：mock 不使用音频数据）。
    ///
    /// 写入位置优先 `target/test-tmp/`（工作区内、已被 `.gitignore` 忽略），
    /// 因为受限沙箱下**系统临时目录可能不可写**（`config_store` 的测试夹具也基于
    /// 同样的原因做了同名回退）。写入失败必须立刻暴露，绝不静默通过。
    fn temp_wav(tag: &str) -> PathBuf {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-tmp");
        std::fs::create_dir_all(&dir).expect("测试临时目录必须可创建");
        let path = dir.join(format!("voxtrim_m204_{tag}_{}.wav", uuid::Uuid::new_v4()));
        std::fs::write(&path, b"RIFF0000WAVE").expect("测试 WAV 必须可写入");
        assert!(path.is_file(), "测试 WAV 必须真实落盘：{}", path.display());
        path
    }

    fn remote_adapter(
        transport: Arc<dyn RemoteTransport>,
        key: Option<String>,
    ) -> RemoteWhisperApiAdapter {
        RemoteWhisperApiAdapter::new(
            "https://api.example.com/v1/audio/transcriptions".to_string(),
            "whisper-1".to_string(),
            transport,
            Arc::new(StubKeys(key)),
            PathBuf::from("D:/bin/ffmpeg.exe"),
            Arc::new(TaskProcessGuard::new("test-job")),
            PathBuf::from("D:/cache/jobs/test-job"),
        )
    }

    #[test]
    fn remote_missing_key_returns_model_missing_with_guidance() {
        let adapter = remote_adapter(Arc::new(NoKeyTransport), None);
        let wav = temp_wav("nokey");
        let cancel = CancellationToken::new();
        let outcome = tauri::async_runtime::block_on(adapter.transcribe(
            &wav,
            &params("whisper-1", "auto", 1_000),
            &cancel,
            &|_| {},
        ));
        let _ = std::fs::remove_file(&wav);

        let error = outcome.expect_err("缺少 Key 必须报错");
        assert_eq!(error.code, ErrorCode::ModelMissing);
        assert_eq!(error.user_message, REMOTE_KEY_MISSING_MESSAGE);
        assert!(error.detail.contains("remote_whisper_api_key"));
    }

    #[test]
    fn remote_401_maps_to_auth_failed_without_key_leak() {
        let transport = MockTransport::new(
            401,
            r#"{"error":{"message":"Incorrect API key provided: sk-live-SUPERSECRETKEY0123456789"}}"#,
        );
        let adapter = remote_adapter(transport.clone(), Some(TEST_KEY.to_string()));
        let wav = temp_wav("401");
        let cancel = CancellationToken::new();
        let outcome = tauri::async_runtime::block_on(adapter.transcribe(
            &wav,
            &params("whisper-1", "auto", 1_000),
            &cancel,
            &|_| {},
        ));
        let _ = std::fs::remove_file(&wav);

        let error = outcome.expect_err("401 必须报错");
        assert_eq!(error.code, ErrorCode::InferRemoteAuthFailed);
        assert!(!error.retryable, "401 不可重试");
        assert!(
            !error.detail.contains(TEST_KEY),
            "Key 明文不得进入 detail：{}",
            error.detail
        );
        assert!(
            !error.detail.contains("SUPERSECRETKEY0123456789"),
            "Key 片段不得进入 detail：{}",
            error.detail
        );
        assert!(error.detail.contains("401"));
    }

    #[test]
    fn remote_429_maps_to_rate_limit_and_is_retryable() {
        let transport = MockTransport::new(429, r#"{"error":{"message":"rate limited"}}"#);
        let adapter = remote_adapter(transport, Some(TEST_KEY.to_string()));
        let wav = temp_wav("429");
        let cancel = CancellationToken::new();
        let outcome = tauri::async_runtime::block_on(adapter.transcribe(
            &wav,
            &params("whisper-1", "auto", 1_000),
            &cancel,
            &|_| {},
        ));
        let _ = std::fs::remove_file(&wav);

        let error = outcome.expect_err("429 必须报错");
        assert_eq!(error.code, ErrorCode::InferRemoteRateLimit);
        assert!(error.retryable, "429 可重试");
    }

    #[test]
    fn remote_success_returns_normalized_cues() {
        let body = r#"{"task":"transcribe","duration":4.0,"segments":[
            {"id":0,"start":0.0,"end":1.8,"text":"大家好，我是主播。"},
            {"id":1,"start":1.8,"end":4.0,"text":"今天聊三件事。"}],"text":"大家好，我是主播。今天聊三件事。"}"#;
        let transport = MockTransport::new(200, body);
        let adapter = remote_adapter(transport.clone(), Some(TEST_KEY.to_string()));
        let wav = temp_wav("ok");
        let cancel = CancellationToken::new();
        let outcome = tauri::async_runtime::block_on(adapter.transcribe(
            &wav,
            &params("whisper-1", "zh", 4_000),
            &cancel,
            &|_| {},
        ));
        let _ = std::fs::remove_file(&wav);

        let cues = outcome.expect("成功响应必须解析为字幕条目");
        assert_eq!(
            cues.len(),
            3,
            "「大家好，/我是主播。」各按逗号与句号切分，共 3 条：{cues:?}"
        );
        assert_eq!(cues[0].index, 1);
        assert_eq!(cues[0].text, "大家好，");
        assert_eq!(cues[0].start_ms, 0);
        assert_eq!(cues[1].text, "我是主播。");
        assert_eq!(cues[2].text, "今天聊三件事。");
        assert_eq!(cues.last().map(|cue| cue.end_ms), Some(4_000));
        assert!(cues.iter().all(|cue| cue.end_ms > cue.start_ms));
        // 时间戳必须落在所属 segment 范围内且总体连续
        assert_eq!(cues[2].start_ms, 1_800);
        for pair in cues.windows(2) {
            assert_eq!(pair[0].end_ms, pair[1].start_ms, "字幕时间轴必须首尾相接");
        }
        // 字幕文本不得携带任何 Key 痕迹
        assert!(cues.iter().all(|cue| !cue.text.contains("SUPERSECRET")));

        // 传输层确实收到了请求（证明抽象被真实使用）
        let seen = transport.seen.lock().expect("mock 锁可用");
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].0, "https://api.example.com/v1/audio/transcriptions");
        assert_eq!(seen[0].1, TEST_KEY, "Key 必须只出现在传输层请求里");
    }

    #[test]
    fn remote_malformed_body_is_encode_failed_and_redacted() {
        let transport = MockTransport::new(200, "not-json-at-all");
        let adapter = remote_adapter(transport, Some(TEST_KEY.to_string()));
        let wav = temp_wav("bad");
        let cancel = CancellationToken::new();
        let outcome = tauri::async_runtime::block_on(adapter.transcribe(
            &wav,
            &params("whisper-1", "auto", 1_000),
            &cancel,
            &|_| {},
        ));
        let _ = std::fs::remove_file(&wav);

        let error = outcome.expect_err("畸形正文必须报错");
        assert_eq!(error.code, ErrorCode::EncodeFailed);
        assert!(!error.detail.contains(TEST_KEY));
    }

    #[test]
    fn remote_cancelled_token_returns_task_cancelled_immediately() {
        let transport = MockTransport::new(200, r#"{"text":"不该被调用"}"#);
        let adapter = remote_adapter(transport.clone(), Some(TEST_KEY.to_string()));
        let wav = temp_wav("cancel");
        let cancel = CancellationToken::new();
        cancel.cancel();
        let outcome = tauri::async_runtime::block_on(adapter.transcribe(
            &wav,
            &params("whisper-1", "auto", 1_000),
            &cancel,
            &|_| {},
        ));
        let _ = std::fs::remove_file(&wav);

        let error = outcome.expect_err("已取消必须立即返回");
        assert_eq!(error.code, ErrorCode::TaskCancelled);
        assert!(
            transport
                .seen
                .lock()
                .map(|seen| seen.is_empty())
                .unwrap_or(false),
            "取消后不得发起网络请求"
        );
    }

    #[test]
    fn local_adapter_cancelled_token_returns_task_cancelled_immediately() {
        let adapter = SherpaOnnxAsrAdapter::new(
            PathBuf::from("D:/bin/sherpa-onnx-offline.exe"),
            PathBuf::from("D:/models/sense"),
            "sherpa-onnx-sense-voice-zh-en-ja-ko-yue-int8".to_string(),
            Arc::new(TaskProcessGuard::new("test-job")),
        );
        let cancel = CancellationToken::new();
        cancel.cancel();
        let outcome = tauri::async_runtime::block_on(adapter.transcribe(
            Path::new("D:/cache/jobs/job-1/audio_16k.wav"),
            &params(
                "sherpa-onnx-sense-voice-zh-en-ja-ko-yue-int8",
                "auto",
                1_000,
            ),
            &cancel,
            &|_| {},
        ));

        let error = outcome.expect_err("已取消必须立即返回");
        assert_eq!(error.code, ErrorCode::TaskCancelled);
    }

    #[test]
    fn transcode_args_are_mono_64k_m4a_with_progress() {
        let args = RemoteWhisperApiAdapter::transcode_args(
            Path::new("D:/cache/audio_16k.wav"),
            Path::new("D:/cache/asr_upload.m4a"),
        );
        let joined = args.join(" ");

        assert!(joined.contains("-ac 1"), "必须转单声道：{joined}");
        assert!(joined.contains("-b:a 64k"), "必须 64kbps：{joined}");
        assert!(joined.contains("-c:a aac"));
        assert!(joined.contains("-vn"), "转码不得携带视频流");
        assert!(joined.contains("-progress pipe:1"));
        assert_eq!(
            args.last().map(String::as_str),
            Some("D:/cache/asr_upload.m4a")
        );
    }

    #[test]
    fn needs_transcode_only_above_twenty_five_megabytes() {
        assert!(!RemoteWhisperApiAdapter::needs_transcode(0));
        assert!(!RemoteWhisperApiAdapter::needs_transcode(
            REMOTE_MAX_UPLOAD_BYTES
        ));
        assert!(RemoteWhisperApiAdapter::needs_transcode(
            REMOTE_MAX_UPLOAD_BYTES + 1
        ));
    }

    #[test]
    fn status_mapping_matches_spec_table() {
        assert_eq!(error_code_for_status(401), ErrorCode::InferRemoteAuthFailed);
        assert_eq!(error_code_for_status(403), ErrorCode::InferRemoteAuthFailed);
        assert_eq!(error_code_for_status(429), ErrorCode::InferRemoteRateLimit);
        assert_eq!(error_code_for_status(500), ErrorCode::EncodeFailed);
    }

    #[test]
    fn redact_secret_removes_literal_key_and_masked_forms() {
        let key = "tok-CUSTOMFORMAT-1234567890";
        let text = format!("failed with tok-CUSTOMFORMAT-1234567890 and Bearer {key}");
        let redacted = redact_secret(&text, key);

        assert!(!redacted.contains(key), "字面 Key 必须被抹除：{redacted}");
        assert!(
            !redacted.contains("1234567890"),
            "Key 片段必须被抹除：{redacted}"
        );
        assert_eq!(
            redact_secret("普通文本，不含凭据", key),
            "普通文本，不含凭据",
            "无凭据文本必须原样保留"
        );
    }

    #[test]
    fn parse_remote_body_handles_plain_text_shape() {
        let cues = parse_remote_body(r#"{"text":"一句话字幕。"}"#, 2_000).expect("应可解析");
        assert_eq!(cues.len(), 1);
        assert_eq!(cues[0].text, "一句话字幕。");
        assert_eq!(cues[0].end_ms, 2_000);
    }
}
