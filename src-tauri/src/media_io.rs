//! `media_io`：媒体探测、按需 VFR 归一化参数规划、预览代理（Proxy）与 16kHz WAV 提取。
//!
//! 严格对齐 `docs/spec.md` 第 1.2 / 4.1 / 4.3C / 5.1 / 5.2 / 7.1 节与
//! `docs/plan.md` 的 `M2-01` 原子任务：
//!
//! * **唯一探测入口**：只允许本模块调用 `ffprobe`；其他模块不得自行探测文件或
//!   决定代理路径（`spec.md` 第 1.2 节硬边界）。
//! * **零系统 `PATH` 依赖**：`ffmpeg` / `ffprobe` 一律通过
//!   [`crate::env_check::resolve_sidecar`] 解析出的**绝对路径**执行，
//!   严禁出现 `Command::new("ffmpeg")` 这类回退系统全局二进制的调用。
//! * **纯逻辑与子进程分离**：JSON 解析、VFR 判定、Proxy 规划、进度换算与
//!   路径安全校验全部是可单测的纯函数，单元测试不依赖任何真实二进制或样本。
//! * **按需归一化**：本模块只**声明** CFR 参数（[`cfr_args`]），探测与预览代理
//!   绝不触发 VFR→CFR 归一化重编码；成片渲染管线由 `M3-01` 接入。
//! * **临时产物收口**：所有中间产物只写入
//!   `app_cache_dir/jobs/<asset_id>/`，不写安装目录、不写仓库 `tmp/`。
//!
//! 健壮性约束（AGENTS.md 第 6.1 节）：生产路径严禁 `.unwrap()` / `.expect()` /
//! `panic!()` / `todo!()`。

use std::path::{Path, PathBuf};
use std::process::Stdio;

use serde_json::Value;
use tauri::{AppHandle, Manager};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::Command;

use crate::domain::{MediaAsset, MediaKind};
use crate::env_check::{self, BIN_FFMPEG, BIN_FFPROBE};
use crate::error::{AppError, ErrorCode};

// ---------------------------------------------------------------------------
// 常量
// ---------------------------------------------------------------------------

/// 允许导入的视频后缀（小写，大小写不敏感比对）。
const VIDEO_EXTENSIONS: [&str; 5] = ["mp4", "mov", "m4v", "mkv", "webm"];

/// 允许导入的音频后缀（小写，大小写不敏感比对）。
const AUDIO_EXTENSIONS: [&str; 3] = ["mp3", "m4a", "wav"];

/// 标准帧率集合（`spec.md` 第 5.1 节）。
const STANDARD_FPS: [f64; 5] = [24.0, 25.0, 30.0, 50.0, 60.0];

/// `r_frame_rate` 与 `avg_frame_rate` 的相对偏差阈值（严格大于才判 VFR）。
const FPS_DIFF_RATIO_THRESHOLD: f64 = 0.015;

/// 标准帧率邻域容差（吸收 `30000/1001`、`59.94` 等舍入噪声，避免误判 VFR）。
const FPS_STANDARD_TOLERANCE: f64 = 0.02;

/// 帧率信息不可用时的安全回退参考帧率。
const FALLBACK_NOMINAL_FPS: f64 = 30.0;

/// `nominal_fps` 上限。
const MAX_NOMINAL_FPS: f64 = 60.0;

/// 预览代理二档的目标最大高度（像素）。
const PROXY_MAX_HEIGHT: u32 = 720;

/// 预览代理二档的视频目标码率。
const PROXY_VIDEO_BITRATE: &str = "1500k";

/// 预览代理的音频目标码率。
const PROXY_AUDIO_BITRATE: &str = "128k";

/// 软编兜底编码器（LGPL 构建内的 BSD 编码器）。
const FALLBACK_ENCODER: &str = "libopenh264";

/// 可直通 / 可转封装的 `H.264` 像素格式白名单（**收口为 8-bit 4:2:0**）。
///
/// Windows WebView2 与 macOS WKWebView 的 `<video>` 只在 8-bit 4:2:0 的
/// `H.264` 上有稳定硬解路径；`yuv422p` / `yuv444p` / `nv12` / `nv21` /
/// `yuva420p` / `gray` 即便同为 8-bit 也存在浏览器解码差异或直接黑屏。
///
/// 因此采用**最小白名单**而非黑名单：仅 `yuv420p` / `yuvj420p` 可直通，
/// 其余格式（含 `yuv420p10le`、`p010le` 等高位深，以及任何未知格式）一律
/// 落入二档转码（`spec.md` 第 5.2 节、AGENTS.md 第 5.2 节预览兜底红线）。
const H264_PASSTHROUGH_PIX_FMTS: [&str; 2] = ["yuv420p", "yuvj420p"];

/// 作业目录根名（`app_cache_dir/jobs/`）。
const JOBS_DIR_NAME: &str = "jobs";

/// 预览代理文件名。
const PREVIEW_FILE_NAME: &str = "preview.mp4";

/// 16kHz 单声道 WAV 文件名。
const AUDIO_WAV_FILE_NAME: &str = "audio_16k.wav";

/// stderr 有界读取上限（字节），防止管道缓冲区死锁。
const STDERR_CAPTURE_LIMIT: usize = 4096;

/// 错误详情中保留的 stderr 尾部字符数。
const STDERR_SUMMARY_CHARS: usize = 400;

// ---------------------------------------------------------------------------
// 后缀与容器判定
// ---------------------------------------------------------------------------

/// 后缀所属的媒体大类（仅用于导入前的前置校验，最终类型以流内容为准）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SupportedContainer {
    /// 视频后缀：`mp4` / `mov` / `m4v` / `mkv` / `webm`。
    Video,
    /// 音频后缀：`mp3` / `m4a` / `wav`。
    Audio,
}

/// 校验文件后缀是否受支持（大小写不敏感）。
///
/// # Errors
///
/// 后缀缺失或不在白名单内时返回 [`ErrorCode::MediaUnsupported`]。
pub fn classify_extension(path: &Path) -> Result<SupportedContainer, AppError> {
    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.trim().to_ascii_lowercase());

    match extension.as_deref() {
        Some(ext) if VIDEO_EXTENSIONS.contains(&ext) => Ok(SupportedContainer::Video),
        Some(ext) if AUDIO_EXTENSIONS.contains(&ext) => Ok(SupportedContainer::Audio),
        Some(ext) => Err(AppError::new(
            ErrorCode::MediaUnsupported,
            format!("不支持的文件后缀：.{ext}"),
        )),
        None => Err(AppError::new(
            ErrorCode::MediaUnsupported,
            "文件缺少扩展名，无法判定媒体类型",
        )),
    }
}

/// 判定 `ffprobe` 的 `format_name` 是否属于受支持的容器族。
///
/// `format_name` 是逗号分隔的多别名串（如 `"mov,mp4,m4a,3gp,3g2,mj2"`），
/// 必须按别名拆分比对，禁止裸子串匹配。
#[must_use]
pub fn container_supported(kind: MediaKind, container: &str) -> bool {
    let families: Vec<&str> = container
        .split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect();

    let is_mov_family = families
        .iter()
        .any(|part| matches!(*part, "mp4" | "mov" | "m4v" | "m4a" | "3gp" | "3g2" | "mj2"));
    let is_matroska = families
        .iter()
        .any(|part| matches!(*part, "matroska" | "webm"));
    let is_mp3 = families.contains(&"mp3");
    let is_wav = families.iter().any(|part| matches!(*part, "wav" | "wave"));

    match kind {
        MediaKind::Video => is_mov_family || is_matroska,
        MediaKind::Audio => is_mov_family || is_matroska || is_mp3 || is_wav,
    }
}

// ---------------------------------------------------------------------------
// ffprobe JSON 解析（纯函数）
// ---------------------------------------------------------------------------

/// 首条视频流的探测结果。
#[derive(Debug, Clone, PartialEq)]
pub struct VideoStream {
    /// 视频编码名，如 `"h264"` / `"hevc"`（已转小写）。
    pub codec: String,
    /// 像素格式，如 `"yuv420p"` / `"yuv420p10le"`（已转小写）。
    pub pix_fmt: Option<String>,
    /// 宽度（像素）。
    pub width: Option<u32>,
    /// 高度（像素）。
    pub height: Option<u32>,
    /// 标称帧率（`r_frame_rate`）。
    pub r_frame_rate: Option<f64>,
    /// 平均帧率（`avg_frame_rate`）。
    pub avg_frame_rate: Option<f64>,
}

/// 首条音频流的探测结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioStream {
    /// 音频编码名，如 `"aac"` / `"opus"`（已转小写）。
    pub codec: String,
    /// 采样率（Hz）。
    pub sample_rate: Option<u32>,
    /// 声道数。
    pub channels: Option<u8>,
}

/// 单次 `ffprobe` 探测得到的结构化摘要。
#[derive(Debug, Clone, PartialEq)]
pub struct ProbeInfo {
    /// `format_name`（原样保留逗号分隔别名串）。
    pub container: String,
    /// 媒体总时长（毫秒）。
    pub duration_ms: u64,
    /// 首条视频流（已排除封面图 `attached_pic`）。
    pub video: Option<VideoStream>,
    /// 首条音频流。
    pub audio: Option<AudioStream>,
}

/// 构造 `MEDIA_CORRUPTED` 错误。
fn corrupted(detail: impl Into<String>) -> AppError {
    AppError::new(ErrorCode::MediaCorrupted, detail)
}

/// 把 JSON 数字/数字字符串统一读成 `f64`。
fn json_number(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.trim().parse::<f64>().ok(),
        _ => None,
    }
}

/// 把 JSON 数字/数字字符串统一读成 `u64`。
fn json_unsigned(value: &Value) -> Option<u64> {
    match value {
        Value::Number(number) => number.as_u64(),
        Value::String(text) => text.trim().parse::<u64>().ok(),
        _ => None,
    }
}

/// 把秒数安全换算为整数毫秒（饱和式，非法值返回 `None`）。
#[must_use]
pub fn seconds_to_millis(seconds: f64) -> Option<u64> {
    if !seconds.is_finite() || seconds < 0.0 {
        return None;
    }
    let millis = (seconds * 1000.0).round();
    // `as u64` 对浮点采用饱和转换，显式取 min 以表达意图并避免任何溢出疑虑
    Some(millis.min(u64::MAX as f64) as u64)
}

/// 解析 `ffprobe` 的帧率字段：`"30000/1001"`、`"30"`、`"29.97"` 均可。
///
/// 缺失、非数字、非有限值、`<= 0`、分母为 `0` 一律视为无效帧率。
#[must_use]
pub fn parse_frame_rate(raw: &str) -> Option<f64> {
    let text = raw.trim();
    if text.is_empty() {
        return None;
    }

    let value = match text.split_once('/') {
        Some((numerator, denominator)) => {
            let numerator = numerator.trim().parse::<f64>().ok()?;
            let denominator = denominator.trim().parse::<f64>().ok()?;
            if !denominator.is_finite() || denominator == 0.0 {
                return None;
            }
            numerator / denominator
        }
        None => text.parse::<f64>().ok()?,
    };

    if !value.is_finite() || value <= 0.0 {
        return None;
    }
    Some(value)
}

/// 是否为封面图流（`disposition.attached_pic == 1`）。
fn is_attached_picture(stream: &Value) -> bool {
    stream
        .get("disposition")
        .and_then(|disposition| disposition.get("attached_pic"))
        .and_then(Value::as_i64)
        == Some(1)
}

/// 读取并规范化流的 `codec_name`。
fn stream_codec(stream: &Value) -> Result<String, AppError> {
    stream
        .get("codec_name")
        .and_then(Value::as_str)
        .map(|name| name.trim().to_ascii_lowercase())
        .filter(|name| !name.is_empty())
        .ok_or_else(|| corrupted("媒体流缺少 codec_name 字段"))
}

/// 解析首条视频流。
fn parse_video_stream(stream: &Value) -> Result<VideoStream, AppError> {
    Ok(VideoStream {
        codec: stream_codec(stream)?,
        pix_fmt: stream
            .get("pix_fmt")
            .and_then(Value::as_str)
            .map(|fmt| fmt.trim().to_ascii_lowercase())
            .filter(|fmt| !fmt.is_empty()),
        width: stream
            .get("width")
            .and_then(json_unsigned)
            .and_then(|value| u32::try_from(value).ok()),
        height: stream
            .get("height")
            .and_then(json_unsigned)
            .and_then(|value| u32::try_from(value).ok()),
        r_frame_rate: stream
            .get("r_frame_rate")
            .and_then(Value::as_str)
            .and_then(parse_frame_rate),
        avg_frame_rate: stream
            .get("avg_frame_rate")
            .and_then(Value::as_str)
            .and_then(parse_frame_rate),
    })
}

/// 解析首条音频流。
fn parse_audio_stream(stream: &Value) -> Result<AudioStream, AppError> {
    Ok(AudioStream {
        codec: stream_codec(stream)?,
        sample_rate: stream
            .get("sample_rate")
            .and_then(json_unsigned)
            .and_then(|value| u32::try_from(value).ok()),
        channels: stream
            .get("channels")
            .and_then(json_unsigned)
            .and_then(|value| u8::try_from(value).ok()),
    })
}

/// 解析 `ffprobe` 的完整 JSON 输出。
///
/// # Errors
///
/// JSON 非法、缺少 `format` / `streams` 段、时长缺失或非有限、视频流缺少
/// 必要字段时返回 [`ErrorCode::MediaCorrupted`]。
pub fn parse_probe_json(text: &str) -> Result<ProbeInfo, AppError> {
    let root: Value = serde_json::from_str(text)
        .map_err(|error| corrupted(format!("ffprobe JSON 解析失败：{error}")))?;

    let format = root
        .get("format")
        .ok_or_else(|| corrupted("ffprobe 输出缺少 format 段"))?;

    let container = format
        .get("format_name")
        .and_then(Value::as_str)
        .map(|name| name.trim().to_ascii_lowercase())
        .filter(|name| !name.is_empty())
        .ok_or_else(|| corrupted("ffprobe 输出缺少 format_name"))?;

    let duration_ms = format
        .get("duration")
        .and_then(json_number)
        .and_then(seconds_to_millis)
        .ok_or_else(|| corrupted("ffprobe 输出的时长缺失或非法"))?;

    let streams = root
        .get("streams")
        .and_then(Value::as_array)
        .ok_or_else(|| corrupted("ffprobe 输出缺少 streams 段"))?;

    let video = match streams.iter().find(|stream| {
        stream.get("codec_type").and_then(Value::as_str) == Some("video")
            && !is_attached_picture(stream)
    }) {
        Some(stream) => Some(parse_video_stream(stream)?),
        None => None,
    };

    let audio = match streams
        .iter()
        .find(|stream| stream.get("codec_type").and_then(Value::as_str) == Some("audio"))
    {
        Some(stream) => Some(parse_audio_stream(stream)?),
        None => None,
    };

    Ok(ProbeInfo {
        container,
        duration_ms,
        video,
        audio,
    })
}

// ---------------------------------------------------------------------------
// VFR 判定与 CFR 参数（纯函数）
// ---------------------------------------------------------------------------

/// 帧率评估结果。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FpsAssessment {
    /// 是否判定为可变帧率。
    pub is_vfr: bool,
    /// 归一化目标参考帧率（永远落在 `[24, 60]` 标准档内）。
    pub nominal_fps: f64,
}

/// 帧率是否位于某个标准帧率的邻域内（容忍 `NTSC` 舍入噪声）。
#[must_use]
pub fn is_standard_frame_rate(fps: f64) -> bool {
    if !fps.is_finite() || fps <= 0.0 {
        return false;
    }
    STANDARD_FPS
        .iter()
        .any(|standard| (fps - standard).abs() / standard <= FPS_STANDARD_TOLERANCE)
}

/// 取「不低于给定帧率的最近标准档」，上限 60。
#[must_use]
pub fn nominal_fps_for(fps: f64) -> f64 {
    if !fps.is_finite() || fps <= 0.0 {
        return FALLBACK_NOMINAL_FPS;
    }
    let clamped = if fps > MAX_NOMINAL_FPS {
        MAX_NOMINAL_FPS
    } else {
        fps
    };
    // 允许 2% 的向下回卷：`23.976` 应命中 `24`，`29.97` 应命中 `30`
    let floor = clamped * (1.0 - FPS_STANDARD_TOLERANCE);
    STANDARD_FPS
        .iter()
        .copied()
        .find(|standard| *standard >= floor)
        .unwrap_or(MAX_NOMINAL_FPS)
}

/// 依据 `r_frame_rate` 与 `avg_frame_rate` 评估 VFR 与目标参考帧率。
///
/// 判定规则（`spec.md` 第 5.1 节）：
/// 1. 两者均有效且 `|r - avg| / r > 0.015` → VFR；
/// 2. 参考帧率明显偏离标准集合 → VFR；
/// 3. 帧率信息全部无效 → 非 VFR，`nominal_fps` 安全取 30。
#[must_use]
pub fn assess_frame_rate(r_frame_rate: Option<f64>, avg_frame_rate: Option<f64>) -> FpsAssessment {
    let reference = avg_frame_rate.or(r_frame_rate);
    let Some(reference) = reference else {
        return FpsAssessment {
            is_vfr: false,
            nominal_fps: FALLBACK_NOMINAL_FPS,
        };
    };

    let deviation_vfr = match (r_frame_rate, avg_frame_rate) {
        (Some(r), Some(avg)) if r > 0.0 => (r - avg).abs() / r > FPS_DIFF_RATIO_THRESHOLD,
        _ => false,
    };
    let non_standard_vfr = !is_standard_frame_rate(reference);

    FpsAssessment {
        is_vfr: deviation_vfr || non_standard_vfr,
        nominal_fps: nominal_fps_for(reference),
    }
}

/// 把参考帧率格式化为 `ffmpeg -r` 接受的字符串（整数帧率去掉 `.0`）。
#[must_use]
pub fn format_frame_rate(fps: f64) -> String {
    let rounded = (fps * 1000.0).round() / 1000.0;
    if (rounded - rounded.round()).abs() < f64::EPSILON {
        format!("{:.0}", rounded.round())
    } else {
        format!("{rounded}")
    }
}

/// 声明式 CFR 归一化参数。
///
/// **仅当**素材判定为 VFR **且** 调用方明确涉及视频导出/拼接时才产生参数；
/// 纯音频任务、标准 CFR 素材、仅探测或预览代理都必须返回空列表
/// （`spec.md` 第 5.1 节第 3 条）。
#[must_use]
pub(crate) fn cfr_args(
    is_vfr: bool,
    involves_video_export: bool,
    nominal_fps: Option<f64>,
) -> Vec<String> {
    if !is_vfr || !involves_video_export {
        return Vec::new();
    }
    let Some(fps) = nominal_fps.filter(|value| value.is_finite() && *value > 0.0) else {
        return Vec::new();
    };
    vec![
        "-fps_mode".to_string(),
        "cfr".to_string(),
        "-r".to_string(),
        format_frame_rate(fps),
    ]
}

// ---------------------------------------------------------------------------
// 预览兼容矩阵与 Proxy 规划（纯函数）
// ---------------------------------------------------------------------------

/// 预览代理规划结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewPlan {
    /// 走白名单直通：`preview_path == source_path`。
    Direct,
    /// 一档极速转封装：视频 `copy`，音频转 `AAC`。
    Remux,
    /// 二档轻量转码：最高 720p，`H.264` + `AAC`。
    Transcode720p,
}

/// 像素格式是否属于 WebView 可保守直通的 `H.264` 白名单（8-bit 4:2:0）。
///
/// 仅 `yuv420p` / `yuvj420p` 返回 `true`；`yuv422p`、`yuv444p`、`nv12`、
/// `nv21`、`yuva420p`、`gray`、任何高位深格式与未知格式一律返回 `false`，
/// 交由二档转码兜底。
#[must_use]
pub fn is_passthrough_pix_fmt(pix_fmt: &str) -> bool {
    let normalized = pix_fmt.trim().to_ascii_lowercase();
    H264_PASSTHROUGH_PIX_FMTS.contains(&normalized.as_str())
}

/// 视频流是否为可直通/可转封装的 8-bit 4:2:0 `H.264`。
#[must_use]
pub fn is_passthrough_h264(video: &VideoStream) -> bool {
    video.codec.eq_ignore_ascii_case("h264")
        && video.pix_fmt.as_deref().is_some_and(is_passthrough_pix_fmt)
}

/// 容器是否属于 MP4/MOV/M4V 家族。
#[must_use]
pub fn is_mp4_family_container(container: &str) -> bool {
    container
        .split(',')
        .map(str::trim)
        .any(|part| matches!(part, "mp4" | "mov" | "m4v"))
}

/// 音频流是否可直通（缺音轨视为可直通；`AAC` / `MP3` 可直通）。
#[must_use]
pub fn audio_stream_is_direct(info: &ProbeInfo) -> bool {
    match info.audio.as_ref() {
        None => true,
        Some(audio) => matches!(audio.codec.as_str(), "aac" | "mp3"),
    }
}

/// 纯音频素材是否可被 `<audio>` 原生直通（`spec.md` 第 5.2 节音频白名单）。
///
/// 白名单：容器 `mp3` / `m4a`(=`mp4` 家族) / `wav`，编码 `mp3` / `aac` / `pcm_*`。
#[must_use]
pub fn audio_is_directly_playable(info: &ProbeInfo) -> bool {
    let Some(audio) = info.audio.as_ref() else {
        return false;
    };
    let container_ok = info
        .container
        .split(',')
        .map(str::trim)
        .any(|part| matches!(part, "mp3" | "wav" | "wave" | "mp4" | "mov" | "m4a"));
    let codec_ok = audio.codec == "mp3" || audio.codec == "aac" || audio.codec.starts_with("pcm_");
    container_ok && codec_ok
}

/// 依据探测结果规划预览代理档位。
///
/// * 8-bit 4:2:0 `H.264`（`yuv420p` / `yuvj420p`）+ MP4 家族容器 + 无音轨或
///   `AAC`/`MP3`：直通；
/// * 同为该像素白名单内的 `H.264`，但容器/音频不兼容（如 `MKV + H.264 + Opus`）：
///   一档转封装；
/// * 其余视频（`HEVC` / `AV1` / `VP9` / 10-bit `H.264` / `yuv422p` / `yuv444p` /
///   `nv12` / `gray` / 未知像素格式）：二档 720p 转码；
/// * 纯音频：白名单内直通；不兼容时仅做**音频**转封装为 MP4/AAC，
///   绝不生成无意义的视频代理（`spec.md` 第 5.2 节）。
#[must_use]
pub fn plan_preview(info: &ProbeInfo) -> PreviewPlan {
    let Some(video) = info.video.as_ref() else {
        return if audio_is_directly_playable(info) {
            PreviewPlan::Direct
        } else {
            PreviewPlan::Remux
        };
    };

    let passthrough_h264 = is_passthrough_h264(video);
    if is_mp4_family_container(&info.container) && passthrough_h264 && audio_stream_is_direct(info)
    {
        return PreviewPlan::Direct;
    }
    if passthrough_h264 {
        return PreviewPlan::Remux;
    }
    PreviewPlan::Transcode720p
}

/// 把路径转换为 `ffmpeg` 参数（`MediaAsset` 契约本身即 `String` 路径）。
fn path_arg(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// 统一追加进度与静默参数（`spec.md` 第 4.3C 节）。
fn push_progress_flags(args: &mut Vec<String>) {
    args.extend([
        "-progress".to_string(),
        "pipe:1".to_string(),
        "-nostats".to_string(),
        "-loglevel".to_string(),
        "error".to_string(),
    ]);
}

/// 一档：极速转封装参数。
#[must_use]
pub fn remux_args(input: &Path, output: &Path) -> Vec<String> {
    let mut args: Vec<String> = vec![
        "-hide_banner".to_string(),
        "-y".to_string(),
        "-i".to_string(),
        path_arg(input),
        "-map".to_string(),
        "0:v:0?".to_string(),
        "-map".to_string(),
        "0:a:0?".to_string(),
        "-c:v".to_string(),
        "copy".to_string(),
        "-c:a".to_string(),
        "aac".to_string(),
        "-b:a".to_string(),
        PROXY_AUDIO_BITRATE.to_string(),
        "-movflags".to_string(),
        "+faststart".to_string(),
    ];
    push_progress_flags(&mut args);
    args.push(path_arg(output));
    args
}

/// 二档：最高 720p 轻量转码参数。
#[must_use]
pub fn transcode_args(input: &Path, output: &Path, encoder: &str) -> Vec<String> {
    let mut args: Vec<String> = vec![
        "-hide_banner".to_string(),
        "-y".to_string(),
        "-i".to_string(),
        path_arg(input),
        "-map".to_string(),
        "0:v:0?".to_string(),
        "-map".to_string(),
        "0:a:0?".to_string(),
        "-vf".to_string(),
        // 滤镜链内的逗号必须转义，避免被当作滤镜分隔符
        format!("scale=-2:min({PROXY_MAX_HEIGHT}\\,ih)"),
        "-c:v".to_string(),
        encoder.to_string(),
        "-b:v".to_string(),
        PROXY_VIDEO_BITRATE.to_string(),
        "-pix_fmt".to_string(),
        "yuv420p".to_string(),
        "-c:a".to_string(),
        "aac".to_string(),
        "-b:a".to_string(),
        PROXY_AUDIO_BITRATE.to_string(),
        "-movflags".to_string(),
        "+faststart".to_string(),
    ];
    push_progress_flags(&mut args);
    args.push(path_arg(output));
    args
}

/// 16kHz / 16-bit / 单声道 PCM WAV 提取参数。
#[must_use]
pub fn wav_args(input: &Path, output: &Path) -> Vec<String> {
    let mut args: Vec<String> = vec![
        "-hide_banner".to_string(),
        "-y".to_string(),
        "-i".to_string(),
        path_arg(input),
        "-vn".to_string(),
        "-ac".to_string(),
        "1".to_string(),
        "-ar".to_string(),
        "16000".to_string(),
        "-c:a".to_string(),
        "pcm_s16le".to_string(),
    ];
    push_progress_flags(&mut args);
    args.push(path_arg(output));
    args
}

/// 二档转码的编码器尝试顺序：平台硬件编码器优先，软编兜底。
fn transcode_encoder_candidates() -> Vec<String> {
    let mut candidates: Vec<String> = Vec::with_capacity(2);
    if let Some(encoder) = env_check::preferred_hw_encoder() {
        candidates.push(encoder.to_string());
    }
    candidates.push(FALLBACK_ENCODER.to_string());
    candidates
}

// ---------------------------------------------------------------------------
// FFmpeg 进度解析（纯函数）
// ---------------------------------------------------------------------------

/// 解析单行 `-progress pipe:1` 输出中的已处理时长（微秒）。
///
/// 同时接受 `out_time_us` 与 `out_time_ms`：`ffmpeg` 实际对两者都输出
/// **微秒**量纲（`out_time_ms` 为历史命名），因此统一按微秒解释。
/// 非法行、非数字值（如 `N/A`）返回 `None`。
#[must_use]
pub fn parse_progress_us(line: &str) -> Option<u64> {
    let (key, value) = line.trim().split_once('=')?;
    if !matches!(key.trim(), "out_time_us" | "out_time_ms") {
        return None;
    }
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    value.parse::<u64>().ok()
}

/// 把已处理微秒换算为 `0.0..=100.0` 的百分比。
///
/// 零/未知总时长一律返回 `0.0`，绝不产生 `NaN` / `Infinity`。
#[must_use]
pub fn progress_percent_us(out_time_us: u64, expected_duration_ms: u64) -> f32 {
    if expected_duration_ms == 0 {
        return 0.0;
    }
    let total_us = (expected_duration_ms as f64) * 1000.0;
    let percent = (out_time_us as f64) / total_us * 100.0;
    if !percent.is_finite() {
        return 0.0;
    }
    percent.clamp(0.0, 100.0) as f32
}

// ---------------------------------------------------------------------------
// 作业目录与路径安全（纯函数）
// ---------------------------------------------------------------------------

/// `app_cache_dir/jobs/` 根目录。
#[must_use]
pub fn jobs_root(cache_root: &Path) -> PathBuf {
    cache_root.join(JOBS_DIR_NAME)
}

/// 校验 `asset_id` 是否为**单个安全的** UUID 路径分量。
///
/// 拒绝空串、任何路径分隔符、`..`、非 UUID 以及非规范（非小写连字符）形态，
/// 从根本上杜绝路径逃逸（`spec.md` 第 7.1 节）。
fn canonical_asset_id(asset_id: &str) -> Result<String, AppError> {
    if asset_id.trim().is_empty() {
        return Err(AppError::new(
            ErrorCode::InternalIoError,
            "asset_id 为空，拒绝访问作业目录",
        ));
    }
    if asset_id.contains('/') || asset_id.contains('\\') || asset_id.contains("..") {
        return Err(AppError::new(
            ErrorCode::InternalIoError,
            format!("asset_id 含非法路径片段，已拒绝：{asset_id}"),
        ));
    }
    let parsed = uuid::Uuid::parse_str(asset_id).map_err(|_| {
        AppError::new(
            ErrorCode::InternalIoError,
            format!("asset_id 不是合法 UUID，已拒绝：{asset_id}"),
        )
    })?;
    let canonical = parsed.to_string();
    if canonical != asset_id {
        return Err(AppError::new(
            ErrorCode::InternalIoError,
            format!("asset_id 必须为规范小写连字符形态：{asset_id}"),
        ));
    }
    Ok(canonical)
}

/// 计算素材作业目录：`<cache_root>/jobs/<asset_id>/`。
///
/// # Errors
///
/// `asset_id` 非法时返回 [`ErrorCode::InternalIoError`]。
pub fn asset_job_dir(cache_root: &Path, asset_id: &str) -> Result<PathBuf, AppError> {
    let canonical = canonical_asset_id(asset_id)?;
    let root = jobs_root(cache_root);
    let dir = root.join(canonical);
    // 防御性断言：结果必须严格是 jobs 根目录的下一级
    if dir.parent() != Some(root.as_path()) {
        return Err(AppError::new(
            ErrorCode::InternalIoError,
            format!("素材作业目录越界，已拒绝：{}", dir.display()),
        ));
    }
    Ok(dir)
}

/// 预览代理输出路径：`<asset_job_dir>/preview.mp4`。
#[must_use]
pub fn preview_output_path(asset_job_dir: &Path) -> PathBuf {
    asset_job_dir.join(PREVIEW_FILE_NAME)
}

/// 16kHz WAV 输出路径：`<asset_job_dir>/audio_16k.wav`。
#[must_use]
pub fn audio_wav_path(asset_job_dir: &Path) -> PathBuf {
    asset_job_dir.join(AUDIO_WAV_FILE_NAME)
}

/// 删除单个素材作业目录（幂等；目录不存在视为成功）。
///
/// # Errors
///
/// 删除失败（权限、占用等）时返回 [`ErrorCode::InternalIoError`]。
fn remove_job_dir(dir: &Path) -> Result<(), AppError> {
    match std::fs::remove_dir_all(dir) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(AppError::new(
            ErrorCode::InternalIoError,
            format!("清理素材临时目录失败：{}（{error}）", dir.display()),
        )),
    }
}

// ---------------------------------------------------------------------------
// 子进程执行
// ---------------------------------------------------------------------------

/// 有界读取错误管道，仅保留尾部内容，避免管道缓冲区死锁。
async fn read_bounded(mut reader: impl AsyncReadExt + Unpin, limit: usize) -> String {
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

/// 截取 stderr 尾部作为可排障摘要（脱敏由 [`AppError`] 构造时统一完成）。
fn summarize_stderr(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return "（ffmpeg 未输出错误信息）".to_string();
    }
    let tail: String = trimmed.chars().rev().take(STDERR_SUMMARY_CHARS).collect();
    tail.chars().rev().collect::<String>().trim().to_string()
}

/// 执行一次只读取 stdout 的短命令（`ffprobe` 探测）。
async fn run_capture(
    binary: &Path,
    args: &[String],
    failure_code: ErrorCode,
) -> Result<String, AppError> {
    let mut command = Command::new(binary);
    crate::process_guard::hide_console(&mut command);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let output = command.output().await.map_err(|error| {
        AppError::new(
            ErrorCode::EnvBinaryMissing,
            format!("无法启动内置组件 {}：{error}", binary.display()),
        )
    })?;

    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
    }

    Err(AppError::new(
        failure_code,
        format!(
            "{} 退出码 {:?}：{}",
            binary.display(),
            output.status.code(),
            summarize_stderr(&String::from_utf8_lossy(&output.stderr))
        ),
    ))
}

/// 执行一次带进度回调的 `ffmpeg` 命令。
///
/// stdout 按行解析 `-progress pipe:1` 的 `key=value`；stderr 有界并发读取，
/// 避免缓冲区写满导致死锁。本任务**不**实现取消/强杀/节流（属于 `M2-02`）。
async fn run_ffmpeg(
    binary: &Path,
    args: &[String],
    expected_duration_ms: u64,
    failure_code: ErrorCode,
    on_progress: impl FnMut(f32),
) -> Result<(), AppError> {
    let mut command = Command::new(binary);
    crate::process_guard::hide_console(&mut command);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let mut child = command.spawn().map_err(|error| {
        AppError::new(
            ErrorCode::EnvBinaryMissing,
            format!("无法启动内置 ffmpeg：{error}"),
        )
    })?;

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| AppError::new(ErrorCode::InternalIoError, "无法读取 ffmpeg 进度管道"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| AppError::new(ErrorCode::InternalIoError, "无法读取 ffmpeg 错误管道"))?;

    let progress_task = async move {
        let mut on_progress = on_progress;
        let mut lines = BufReader::new(stdout).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            if let Some(elapsed_us) = parse_progress_us(&line) {
                on_progress(progress_percent_us(elapsed_us, expected_duration_ms));
            }
        }
    };
    let stderr_task = async move { read_bounded(stderr, STDERR_CAPTURE_LIMIT).await };

    let ((), stderr_text) = tokio::join!(progress_task, stderr_task);

    let status = child.wait().await.map_err(|error| {
        AppError::new(
            ErrorCode::InternalIoError,
            format!("等待 ffmpeg 退出失败：{error}"),
        )
    })?;

    if status.success() {
        return Ok(());
    }

    Err(AppError::new(
        failure_code,
        format!(
            "ffmpeg 退出码 {:?}：{}",
            status.code(),
            summarize_stderr(&stderr_text)
        ),
    ))
}

// ---------------------------------------------------------------------------
// 探测与代理生成
// ---------------------------------------------------------------------------

/// 调用内置 `ffprobe` 探测媒体元信息。
///
/// # Errors
///
/// 二进制缺失返回 [`ErrorCode::EnvBinaryMissing`]；非零退出、无效 JSON 或
/// 缺少必要媒体流返回 [`ErrorCode::MediaCorrupted`]。
pub async fn probe_file(ffprobe: &Path, input: &Path) -> Result<ProbeInfo, AppError> {
    let args: Vec<String> = vec![
        "-v".to_string(),
        "error".to_string(),
        "-print_format".to_string(),
        "json".to_string(),
        "-show_format".to_string(),
        "-show_streams".to_string(),
        path_arg(input),
    ];
    let text = run_capture(ffprobe, &args, ErrorCode::MediaCorrupted).await?;
    parse_probe_json(&text)
}

/// 生成预览代理（直通时不做任何事）。
async fn encode_preview(
    ffmpeg: &Path,
    plan: PreviewPlan,
    input: &Path,
    output: &Path,
    expected_duration_ms: u64,
) -> Result<(), AppError> {
    match plan {
        PreviewPlan::Direct => Ok(()),
        PreviewPlan::Remux => {
            let args = remux_args(input, output);
            run_ffmpeg(
                ffmpeg,
                &args,
                expected_duration_ms,
                ErrorCode::EncodeFailed,
                |_| {},
            )
            .await
        }
        PreviewPlan::Transcode720p => {
            let mut last_error: Option<AppError> = None;
            for encoder in transcode_encoder_candidates() {
                let args = transcode_args(input, output, &encoder);
                match run_ffmpeg(
                    ffmpeg,
                    &args,
                    expected_duration_ms,
                    ErrorCode::EncodeFailed,
                    |_| {},
                )
                .await
                {
                    Ok(()) => return Ok(()),
                    Err(error) => {
                        tracing::warn!(
                            code = error.code.as_str(),
                            encoder = %encoder,
                            detail = %error.detail,
                            "预览代理转码失败，尝试下一个编码器"
                        );
                        last_error = Some(error);
                    }
                }
            }
            Err(last_error.unwrap_or_else(|| {
                AppError::new(
                    ErrorCode::EncodeFailed,
                    "没有可用的 H.264 编码器，无法生成预览代理",
                )
            }))
        }
    }
}

/// 解析应用缓存目录。
fn cache_root(app: &AppHandle) -> Result<PathBuf, AppError> {
    app.path().app_cache_dir().map_err(|error| {
        AppError::new(
            ErrorCode::InternalIoError,
            format!("无法定位应用缓存目录：{error}"),
        )
    })
}

/// 转换为绝对路径，失败时退回原路径（IPC 侧传入的通常是绝对路径）。
fn absolute_path(path: &Path) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

/// 探测媒体并创建素材工作区（`probe_media` 实现）。
///
/// # Errors
///
/// * 文件不存在 → [`ErrorCode::MediaNotFound`]；
/// * 后缀或容器不受支持 → [`ErrorCode::MediaUnsupported`]；
/// * 内置二进制缺失 → [`ErrorCode::EnvBinaryMissing`]；
/// * `ffprobe` 失败 / JSON 非法 / 无任何媒体流 → [`ErrorCode::MediaCorrupted`]；
/// * 代理生成失败 → [`ErrorCode::EncodeFailed`]；
/// * 作业目录创建或写入失败 → [`ErrorCode::InternalIoError`]。
pub async fn probe_media_command(app: &AppHandle, raw_path: &str) -> Result<MediaAsset, AppError> {
    if raw_path.trim().is_empty() {
        return Err(AppError::new(
            ErrorCode::MediaNotFound,
            "传入的媒体路径为空",
        ));
    }

    let input = absolute_path(Path::new(raw_path));

    let metadata = match tokio::fs::metadata(&input).await {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(AppError::new(
                ErrorCode::MediaNotFound,
                format!("文件不存在或已被移动：{}", input.display()),
            ));
        }
        Err(error) => {
            return Err(AppError::new(
                ErrorCode::InternalIoError,
                format!("无法读取文件信息：{}（{error}）", input.display()),
            ));
        }
    };
    if !metadata.is_file() {
        return Err(AppError::new(
            ErrorCode::MediaUnsupported,
            format!("不是普通文件：{}", input.display()),
        ));
    }

    classify_extension(&input)?;

    let ffprobe = env_check::resolve_sidecar(app, BIN_FFPROBE)?;
    let info = probe_file(&ffprobe, &input).await?;

    let kind = if info.video.is_some() {
        MediaKind::Video
    } else if info.audio.is_some() {
        MediaKind::Audio
    } else {
        return Err(corrupted(format!(
            "该文件既无视频流也无音频流：{}",
            input.display()
        )));
    };

    if !container_supported(kind, &info.container) {
        return Err(AppError::new(
            ErrorCode::MediaUnsupported,
            format!("不支持的容器格式：{}", info.container),
        ));
    }

    let (is_vfr, nominal_fps) = match (kind, info.video.as_ref()) {
        (MediaKind::Video, Some(video)) => {
            let assessment = assess_frame_rate(video.r_frame_rate, video.avg_frame_rate);
            (assessment.is_vfr, Some(assessment.nominal_fps))
        }
        _ => (false, None),
    };

    let asset_id = uuid::Uuid::new_v4().to_string();
    let source_path = path_arg(&input);
    let plan = plan_preview(&info);

    let (needs_proxy, preview_path) = match plan {
        PreviewPlan::Direct => (false, source_path.clone()),
        _ => {
            let ffmpeg = env_check::resolve_sidecar(app, BIN_FFMPEG)?;
            let job_dir = asset_job_dir(&cache_root(app)?, &asset_id)?;
            tokio::fs::create_dir_all(&job_dir).await.map_err(|error| {
                AppError::new(
                    ErrorCode::InternalIoError,
                    format!("无法创建素材作业目录 {}：{error}", job_dir.display()),
                )
            })?;

            let output = preview_output_path(&job_dir);
            let encoded = encode_preview(&ffmpeg, plan, &input, &output, info.duration_ms).await;
            if let Err(error) = encoded {
                // 失败时不留半成品目录，避免产生不可播放的预览路径
                let _ = tokio::fs::remove_dir_all(&job_dir).await;
                return Err(error);
            }

            let completed = tokio::fs::metadata(&output)
                .await
                .is_ok_and(|meta| meta.is_file() && meta.len() > 0);
            if !completed {
                let _ = tokio::fs::remove_dir_all(&job_dir).await;
                return Err(AppError::new(
                    ErrorCode::EncodeFailed,
                    format!("预览代理未生成有效文件：{}", output.display()),
                ));
            }

            (true, path_arg(&output))
        }
    };

    let file_name = input
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| source_path.clone());

    Ok(MediaAsset {
        id: asset_id,
        source_path,
        file_name,
        file_size_bytes: metadata.len(),
        kind,
        duration_ms: info.duration_ms,
        container: info.container.clone(),
        video_codec: info.video.as_ref().map(|video| video.codec.clone()),
        audio_codec: info.audio.as_ref().map(|audio| audio.codec.clone()),
        width: info.video.as_ref().and_then(|video| video.width),
        height: info.video.as_ref().and_then(|video| video.height),
        sample_rate: info.audio.as_ref().and_then(|audio| audio.sample_rate),
        channels: info.audio.as_ref().and_then(|audio| audio.channels),
        is_vfr,
        nominal_fps,
        needs_proxy,
        preview_path,
    })
}

/// 释放素材对应的临时作业目录（`release_asset` 实现）。
///
/// 只接受 `asset_id`（绝不接受任意文件系统路径），目录不存在时幂等成功。
///
/// # Errors
///
/// `asset_id` 非法或删除失败时返回 [`ErrorCode::InternalIoError`]。
pub async fn release_asset_command(app: &AppHandle, asset_id: &str) -> Result<(), AppError> {
    let job_dir = asset_job_dir(&cache_root(app)?, asset_id)?;
    remove_job_dir(&job_dir)
}

// ---------------------------------------------------------------------------
// 16kHz WAV 提取
// ---------------------------------------------------------------------------

/// 提取 16kHz / 16-bit / 单声道 PCM WAV，供 VAD 与 ASR 复用。
///
/// 输出固定为 `<asset_job_dir>/audio_16k.wav`；已存在且为有效普通文件时
/// 直接复用缓存，避免重复提取。
///
/// # Errors
///
/// * 无音轨 → [`ErrorCode::MediaNoAudioStream`]；
/// * 内置二进制缺失 → [`ErrorCode::EnvBinaryMissing`]；
/// * 转码失败 → [`ErrorCode::EncodeFailed`]；
/// * 目录创建失败 → [`ErrorCode::InternalIoError`]。
pub(crate) async fn extract_audio_16k(
    app: &AppHandle,
    source: &Path,
    asset_job_dir: &Path,
    has_audio_stream: bool,
    expected_duration_ms: u64,
    on_progress: impl FnMut(f32),
) -> Result<PathBuf, AppError> {
    if !has_audio_stream {
        return Err(AppError::new(
            ErrorCode::MediaNoAudioStream,
            format!("素材没有音频流，无法提取 16kHz WAV：{}", source.display()),
        ));
    }

    let output = audio_wav_path(asset_job_dir);
    if tokio::fs::metadata(&output)
        .await
        .is_ok_and(|meta| meta.is_file() && meta.len() > 0)
    {
        return Ok(output);
    }

    let ffmpeg = env_check::resolve_sidecar(app, BIN_FFMPEG)?;
    tokio::fs::create_dir_all(asset_job_dir)
        .await
        .map_err(|error| {
            AppError::new(
                ErrorCode::InternalIoError,
                format!("无法创建素材作业目录 {}：{error}", asset_job_dir.display()),
            )
        })?;

    let args = wav_args(source, &output);
    run_ffmpeg(
        &ffmpeg,
        &args,
        expected_duration_ms,
        ErrorCode::EncodeFailed,
        on_progress,
    )
    .await?;

    if !tokio::fs::metadata(&output)
        .await
        .is_ok_and(|meta| meta.is_file() && meta.len() > 0)
    {
        return Err(AppError::new(
            ErrorCode::EncodeFailed,
            format!("16kHz WAV 未生成有效文件：{}", output.display()),
        ));
    }

    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::SystemTime;

    // -----------------------------------------------------------------
    // 测试夹具
    // -----------------------------------------------------------------

    const MP4_VIDEO_JSON: &str = r#"{
        "streams": [
            {
                "codec_type": "video",
                "codec_name": "h264",
                "pix_fmt": "yuv420p",
                "width": 1920,
                "height": 1080,
                "r_frame_rate": "30/1",
                "avg_frame_rate": "30/1"
            },
            {
                "codec_type": "audio",
                "codec_name": "aac",
                "sample_rate": "48000",
                "channels": 2
            }
        ],
        "format": {
            "format_name": "mov,mp4,m4a,3gp,3g2,mj2",
            "duration": "62.400000"
        }
    }"#;

    const MKV_VIDEO_JSON: &str = r#"{
        "streams": [
            {
                "codec_type": "video",
                "codec_name": "h264",
                "pix_fmt": "yuv420p",
                "width": 1280,
                "height": 720,
                "r_frame_rate": "25/1",
                "avg_frame_rate": "25/1"
            },
            {
                "codec_type": "audio",
                "codec_name": "opus",
                "sample_rate": "48000",
                "channels": 2
            }
        ],
        "format": {
            "format_name": "matroska,webm",
            "duration": "12.500000"
        }
    }"#;

    fn unique_temp_dir(tag: &str) -> Option<PathBuf> {
        let dir = std::env::temp_dir().join(format!(
            "voxtrim-media-io-{tag}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .map(|elapsed| elapsed.as_nanos())
                .unwrap_or_default()
        ));
        std::fs::create_dir_all(&dir).ok()?;
        Some(dir)
    }

    fn probe_from(json: &str) -> ProbeInfo {
        match parse_probe_json(json) {
            Ok(info) => info,
            Err(error) => panic!("夹具 JSON 必须可解析：{error}"),
        }
    }

    // -----------------------------------------------------------------
    // 5.1 ffprobe JSON 解析
    // -----------------------------------------------------------------

    #[test]
    fn parse_mp4_video_fills_all_fields() {
        let info = probe_from(MP4_VIDEO_JSON);

        assert_eq!(info.container, "mov,mp4,m4a,3gp,3g2,mj2");
        assert_eq!(info.duration_ms, 62_400);

        let video = info.video.as_ref().expect("必须解析出视频流");
        assert_eq!(video.codec, "h264");
        assert_eq!(video.pix_fmt.as_deref(), Some("yuv420p"));
        assert_eq!(video.width, Some(1920));
        assert_eq!(video.height, Some(1080));
        assert_eq!(video.r_frame_rate, Some(30.0));
        assert_eq!(video.avg_frame_rate, Some(30.0));

        let audio = info.audio.as_ref().expect("必须解析出音频流");
        assert_eq!(audio.codec, "aac");
        assert_eq!(audio.sample_rate, Some(48_000));
        assert_eq!(audio.channels, Some(2));
    }

    #[test]
    fn parse_mkv_video_reads_matroska_container() {
        let info = probe_from(MKV_VIDEO_JSON);

        assert_eq!(info.container, "matroska,webm");
        assert_eq!(info.duration_ms, 12_500);
        assert_eq!(info.video.as_ref().map(|v| v.codec.as_str()), Some("h264"));
        assert_eq!(info.audio.as_ref().map(|a| a.codec.as_str()), Some("opus"));
        assert!(
            container_supported(MediaKind::Video, &info.container),
            "matroska 必须属于受支持容器"
        );
    }

    #[test]
    fn parse_audio_only_has_no_video_stream() {
        let json = r#"{
            "streams": [
                {"codec_type": "audio", "codec_name": "mp3", "sample_rate": "44100", "channels": 2}
            ],
            "format": {"format_name": "mp3", "duration": "180.250000"}
        }"#;
        let info = probe_from(json);

        assert!(info.video.is_none(), "纯音频不得解析出视频流");
        assert_eq!(info.duration_ms, 180_250);
        assert_eq!(info.audio.as_ref().map(|a| a.channels), Some(Some(2)));
        assert!(container_supported(MediaKind::Audio, &info.container));
    }

    #[test]
    fn parse_video_without_audio_stream_is_allowed() {
        let json = r#"{
            "streams": [
                {
                    "codec_type": "video",
                    "codec_name": "h264",
                    "pix_fmt": "yuv420p",
                    "width": 640,
                    "height": 360,
                    "r_frame_rate": "25/1",
                    "avg_frame_rate": "25/1"
                }
            ],
            "format": {"format_name": "mov,mp4,m4a,3gp,3g2,mj2", "duration": "5.000000"}
        }"#;
        let info = probe_from(json);

        assert!(info.video.is_some(), "无音轨视频必须能正常探测");
        assert!(info.audio.is_none(), "不得虚构音频流");
        assert_eq!(info.duration_ms, 5_000);
    }

    #[test]
    fn parse_skips_attached_picture_cover_art() {
        let json = r#"{
            "streams": [
                {
                    "codec_type": "video",
                    "codec_name": "mjpeg",
                    "pix_fmt": "yuvj420p",
                    "width": 600,
                    "height": 600,
                    "disposition": {"attached_pic": 1}
                },
                {"codec_type": "audio", "codec_name": "mp3", "sample_rate": "44100", "channels": 2}
            ],
            "format": {"format_name": "mp3", "duration": "10.000000"}
        }"#;
        let info = probe_from(json);

        assert!(
            info.video.is_none(),
            "封面图（attached_pic）不得被当成视频轨道"
        );
        assert!(info.audio.is_some());
    }

    #[test]
    fn duration_conversion_rounds_to_integer_millis() {
        let json = r#"{
            "streams": [{"codec_type": "audio", "codec_name": "aac"}],
            "format": {"format_name": "mov,mp4,m4a,3gp,3g2,mj2", "duration": "1.000400"}
        }"#;
        assert_eq!(probe_from(json).duration_ms, 1_000);

        let json = r#"{
            "streams": [{"codec_type": "audio", "codec_name": "aac"}],
            "format": {"format_name": "mov,mp4,m4a,3gp,3g2,mj2", "duration": "0.5"}
        }"#;
        assert_eq!(probe_from(json).duration_ms, 500);
    }

    #[test]
    fn duration_numeric_form_is_accepted() {
        let json = r#"{
            "streams": [{"codec_type": "audio", "codec_name": "aac"}],
            "format": {"format_name": "mov,mp4,m4a,3gp,3g2,mj2", "duration": 3}
        }"#;
        assert_eq!(probe_from(json).duration_ms, 3_000);
    }

    #[test]
    fn missing_or_invalid_duration_is_corrupted() {
        for duration in [None, Some("\"N/A\""), Some("\"-1.0\""), Some("\"nan\"")] {
            let format = match duration {
                Some(value) => format!(r#"{{"format_name": "mp3", "duration": {value}}}"#),
                None => r#"{"format_name": "mp3"}"#.to_string(),
            };
            let json = format!(
                r#"{{"streams": [{{"codec_type": "audio", "codec_name": "mp3"}}], "format": {format}}}"#
            );
            let error = parse_probe_json(&json).expect_err("缺失/非法时长必须报错");
            assert_eq!(error.code, ErrorCode::MediaCorrupted);
        }
    }

    #[test]
    fn invalid_json_is_corrupted() {
        let error = parse_probe_json("not json at all").expect_err("非法 JSON 必须报错");
        assert_eq!(error.code, ErrorCode::MediaCorrupted);
        assert!(!error.retryable);
    }

    #[test]
    fn missing_streams_section_is_corrupted() {
        let json = r#"{"format": {"format_name": "mp3", "duration": "1.0"}}"#;
        let error = parse_probe_json(json).expect_err("缺少 streams 必须报错");
        assert_eq!(error.code, ErrorCode::MediaCorrupted);
    }

    #[test]
    fn missing_format_name_is_corrupted() {
        let json = r#"{"streams": [], "format": {"duration": "1.0"}}"#;
        let error = parse_probe_json(json).expect_err("缺少 format_name 必须报错");
        assert_eq!(error.code, ErrorCode::MediaCorrupted);
    }

    #[test]
    fn video_stream_without_codec_name_is_corrupted() {
        let json = r#"{
            "streams": [{"codec_type": "video", "width": 640, "height": 360}],
            "format": {"format_name": "mov,mp4,m4a,3gp,3g2,mj2", "duration": "1.0"}
        }"#;
        let error = parse_probe_json(json).expect_err("视频流缺少 codec_name 必须报错");
        assert_eq!(error.code, ErrorCode::MediaCorrupted);
    }

    #[test]
    fn seconds_to_millis_saturates_and_rejects_illegal_values() {
        assert_eq!(seconds_to_millis(0.0), Some(0));
        assert_eq!(seconds_to_millis(1.5), Some(1_500));
        assert_eq!(seconds_to_millis(-0.1), None);
        assert_eq!(seconds_to_millis(f64::NAN), None);
        assert_eq!(seconds_to_millis(f64::INFINITY), None);
        assert_eq!(
            seconds_to_millis(f64::MAX),
            Some(u64::MAX),
            "超大值必须饱和而非溢出/panic"
        );
    }

    // -----------------------------------------------------------------
    // 5.2 VFR 判定与 nominal_fps
    // -----------------------------------------------------------------

    #[test]
    fn parse_frame_rate_handles_fraction_and_decimal() {
        assert_eq!(parse_frame_rate("30000/1001"), Some(30000.0 / 1001.0));
        assert_eq!(parse_frame_rate("30/1"), Some(30.0));
        assert_eq!(parse_frame_rate(" 29.97 "), Some(29.97));
        assert_eq!(parse_frame_rate("24"), Some(24.0));
    }

    #[test]
    fn parse_frame_rate_rejects_invalid_values() {
        for raw in ["", "   ", "0/0", "30/0", "abc", "0", "-30", "30/-1", "NaN"] {
            assert_eq!(parse_frame_rate(raw), None, "非法帧率 {raw:?} 必须被拒绝");
        }
    }

    #[test]
    fn ntsc_rates_are_not_flagged_as_vfr() {
        for (r, avg) in [
            (30000.0 / 1001.0, 30000.0 / 1001.0),
            (29.97, 29.97),
            (24000.0 / 1001.0, 24000.0 / 1001.0),
            (59.94, 59.94),
        ] {
            let assessment = assess_frame_rate(Some(r), Some(avg));
            assert!(!assessment.is_vfr, "NTSC 邻域帧率 {r} 不得判为 VFR");
        }
    }

    #[test]
    fn exact_one_and_a_half_percent_is_not_vfr_but_above_is() {
        // 恰好 1.5%：60 与 59.1 → 0.9 / 60 = 0.015，严格大于才判 VFR
        let boundary = assess_frame_rate(Some(60.0), Some(59.1));
        assert!(!boundary.is_vfr, "恰好 1.5% 偏差不得判为 VFR");

        // 61 与 60 → 1 / 61 ≈ 1.64% > 1.5%
        let above = assess_frame_rate(Some(61.0), Some(60.0));
        assert!(above.is_vfr, "超过 1.5% 偏差必须判为 VFR");
    }

    #[test]
    fn non_standard_rates_are_flagged_as_vfr() {
        for fps in [18.7, 43.2, 15.0, 120.0] {
            let assessment = assess_frame_rate(Some(fps), Some(fps));
            assert!(assessment.is_vfr, "非标准帧率 {fps} 必须判为 VFR");
        }
    }

    #[test]
    fn nominal_fps_aligns_upward_to_standard_ladder() {
        assert_eq!(nominal_fps_for(23.976), 24.0);
        assert_eq!(nominal_fps_for(24.0), 24.0);
        assert_eq!(nominal_fps_for(25.0), 25.0);
        assert_eq!(nominal_fps_for(29.97), 30.0);
        assert_eq!(nominal_fps_for(30.0), 30.0);
        assert_eq!(nominal_fps_for(43.2), 50.0);
        assert_eq!(nominal_fps_for(18.7), 24.0);
        assert_eq!(nominal_fps_for(59.94), 60.0);
    }

    #[test]
    fn nominal_fps_is_clamped_to_sixty() {
        assert_eq!(nominal_fps_for(90.0), 60.0);
        assert_eq!(nominal_fps_for(120.0), 60.0);
        assert_eq!(nominal_fps_for(f64::MAX), 60.0);
    }

    #[test]
    fn invalid_frame_rate_falls_back_to_thirty_without_panic() {
        let assessment = assess_frame_rate(None, None);
        assert!(!assessment.is_vfr);
        assert_eq!(assessment.nominal_fps, FALLBACK_NOMINAL_FPS);
        assert_eq!(nominal_fps_for(0.0), FALLBACK_NOMINAL_FPS);
        assert_eq!(nominal_fps_for(-30.0), FALLBACK_NOMINAL_FPS);
        assert_eq!(nominal_fps_for(f64::NAN), FALLBACK_NOMINAL_FPS);
    }

    #[test]
    fn pure_audio_never_triggers_normalization() {
        let info = probe_from(
            r#"{
                "streams": [{"codec_type": "audio", "codec_name": "mp3", "sample_rate": "44100", "channels": 2}],
                "format": {"format_name": "mp3", "duration": "10.0"}
            }"#,
        );
        assert!(info.video.is_none(), "纯音频不应有视频流");
        // 探测阶段对纯音频不计算帧率：is_vfr = false、nominal_fps = None
        assert!(!cfr_args(false, true, None)
            .iter()
            .any(|arg| arg == "-fps_mode"));
    }

    #[test]
    fn cfr_args_only_for_vfr_video_export() {
        let args = cfr_args(true, true, Some(30.0));
        assert_eq!(args, vec!["-fps_mode", "cfr", "-r", "30"]);

        assert!(
            cfr_args(true, false, Some(30.0)).is_empty(),
            "仅探测/预览代理不得触发 CFR 归一化"
        );
        assert!(
            cfr_args(false, true, Some(30.0)).is_empty(),
            "标准 CFR 素材不得触发归一化重编码"
        );
        assert!(
            cfr_args(true, true, None).is_empty(),
            "缺少参考帧率时不得臆造 CFR 参数"
        );
    }

    #[test]
    fn format_frame_rate_trims_integer_suffix() {
        assert_eq!(format_frame_rate(30.0), "30");
        assert_eq!(format_frame_rate(60.0), "60");
        assert_eq!(format_frame_rate(29.97), "29.97");
    }

    // -----------------------------------------------------------------
    // 5.3 Proxy 兼容矩阵
    // -----------------------------------------------------------------

    #[test]
    fn mp4_h264_aac_goes_direct() {
        let info = probe_from(MP4_VIDEO_JSON);
        assert_eq!(plan_preview(&info), PreviewPlan::Direct);
    }

    #[test]
    fn mp4_h264_without_audio_goes_direct() {
        let info = probe_from(
            r#"{
                "streams": [
                    {"codec_type": "video", "codec_name": "h264", "pix_fmt": "yuv420p", "width": 640, "height": 360,
                     "r_frame_rate": "25/1", "avg_frame_rate": "25/1"}
                ],
                "format": {"format_name": "mov,mp4,m4a,3gp,3g2,mj2", "duration": "5.0"}
            }"#,
        );
        assert_eq!(plan_preview(&info), PreviewPlan::Direct);
    }

    #[test]
    fn mkv_h264_opus_needs_remux() {
        let info = probe_from(MKV_VIDEO_JSON);
        assert_eq!(plan_preview(&info), PreviewPlan::Remux);

        let args = remux_args(
            Path::new("D:/in/episode.mkv"),
            Path::new("C:/cache/jobs/a/preview.mp4"),
        );
        let joined = args.join(" ");
        assert!(joined.contains("-c:v copy"), "一档必须视频流直接拷贝");
        assert!(joined.contains("-c:a aac"), "一档必须把 Opus 转 AAC");
        assert!(joined.contains("-map 0:v:0?"));
        assert!(joined.contains("-map 0:a:0?"));
        assert!(joined.contains("-movflags +faststart"));
        assert!(joined.contains("-progress pipe:1"));
        assert!(joined.contains("-nostats"));
        assert!(joined.contains("-loglevel error"));
    }

    #[test]
    fn mp4_hevc_needs_transcode() {
        let info = probe_from(
            r#"{
                "streams": [
                    {"codec_type": "video", "codec_name": "hevc", "pix_fmt": "yuv420p", "width": 1920, "height": 1080,
                     "r_frame_rate": "30/1", "avg_frame_rate": "30/1"},
                    {"codec_type": "audio", "codec_name": "aac", "sample_rate": "48000", "channels": 2}
                ],
                "format": {"format_name": "mov,mp4,m4a,3gp,3g2,mj2", "duration": "30.0"}
            }"#,
        );
        assert_eq!(plan_preview(&info), PreviewPlan::Transcode720p);

        let args = transcode_args(
            Path::new("D:/in/hevc.mp4"),
            Path::new("C:/cache/jobs/a/preview.mp4"),
            "libopenh264",
        );
        let joined = args.join(" ");
        assert!(
            joined.contains("-vf scale=-2:min(720\\,ih)"),
            "必须限制最高 720p"
        );
        assert!(joined.contains("-c:v libopenh264"));
        assert!(joined.contains("-b:v 1500k"));
        assert!(joined.contains("-c:a aac"));
        assert!(joined.contains("-b:a 128k"));
        assert!(joined.contains("-pix_fmt yuv420p"));
        assert!(joined.contains("-progress pipe:1"));
        assert!(joined.contains("-nostats"));
    }

    #[test]
    fn ten_bit_h264_needs_transcode_not_passthrough() {
        let info = probe_from(
            r#"{
                "streams": [
                    {"codec_type": "video", "codec_name": "h264", "pix_fmt": "yuv420p10le", "width": 3840, "height": 2160,
                     "r_frame_rate": "30/1", "avg_frame_rate": "30/1"},
                    {"codec_type": "audio", "codec_name": "aac", "sample_rate": "48000", "channels": 2}
                ],
                "format": {"format_name": "mov,mp4,m4a,3gp,3g2,mj2", "duration": "30.0"}
            }"#,
        );
        assert_eq!(
            plan_preview(&info),
            PreviewPlan::Transcode720p,
            "10-bit H.264 不得直通，也不得只转封装"
        );
    }

    #[test]
    fn mp4_h264_yuv422p_must_be_transcoded() {
        let info = probe_from(
            r#"{
                "streams": [
                    {"codec_type": "video", "codec_name": "h264", "pix_fmt": "yuv422p", "width": 1920, "height": 1080,
                     "r_frame_rate": "30/1", "avg_frame_rate": "30/1"},
                    {"codec_type": "audio", "codec_name": "aac", "sample_rate": "48000", "channels": 2}
                ],
                "format": {"format_name": "mov,mp4,m4a,3gp,3g2,mj2", "duration": "30.0"}
            }"#,
        );
        assert_eq!(
            plan_preview(&info),
            PreviewPlan::Transcode720p,
            "MP4 + H.264 + yuv422p 虽为 8-bit，WebView 兼容性不可保证，必须二档转码"
        );
    }

    #[test]
    fn mp4_h264_non_420_chroma_formats_all_transcode() {
        for pix_fmt in ["yuv422p", "yuv444p", "nv12", "nv21", "yuva420p", "gray"] {
            let json = format!(
                r#"{{
                    "streams": [
                        {{"codec_type": "video", "codec_name": "h264", "pix_fmt": "{pix_fmt}",
                          "width": 1280, "height": 720, "r_frame_rate": "30/1", "avg_frame_rate": "30/1"}},
                        {{"codec_type": "audio", "codec_name": "aac", "sample_rate": "48000", "channels": 2}}
                    ],
                    "format": {{"format_name": "mov,mp4,m4a,3gp,3g2,mj2", "duration": "10.0"}}
                }}"#
            );
            let info = probe_from(&json);
            assert_eq!(
                plan_preview(&info),
                PreviewPlan::Transcode720p,
                "{pix_fmt} 不得直通或仅转封装"
            );
        }
    }

    #[test]
    fn unknown_pixel_format_is_conservatively_transcoded() {
        let info = probe_from(
            r#"{
                "streams": [
                    {"codec_type": "video", "codec_name": "h264", "width": 640, "height": 360,
                     "r_frame_rate": "25/1", "avg_frame_rate": "25/1"}
                ],
                "format": {"format_name": "mov,mp4,m4a,3gp,3g2,mj2", "duration": "5.0"}
            }"#,
        );
        assert_eq!(
            plan_preview(&info),
            PreviewPlan::Transcode720p,
            "缺少 pix_fmt 时无法确认位深，必须走转码兜底"
        );
    }

    #[test]
    fn mkv_h264_with_aac_still_needs_remux() {
        let info = probe_from(
            r#"{
                "streams": [
                    {"codec_type": "video", "codec_name": "h264", "pix_fmt": "yuv420p", "width": 1280, "height": 720,
                     "r_frame_rate": "30/1", "avg_frame_rate": "30/1"},
                    {"codec_type": "audio", "codec_name": "aac", "sample_rate": "48000", "channels": 2}
                ],
                "format": {"format_name": "matroska,webm", "duration": "10.0"}
            }"#,
        );
        assert_eq!(
            plan_preview(&info),
            PreviewPlan::Remux,
            "MKV 容器本身即不兼容 <video>，需转封装"
        );
    }

    #[test]
    fn audio_only_goes_direct_without_proxy() {
        let info = probe_from(
            r#"{
                "streams": [{"codec_type": "audio", "codec_name": "aac", "sample_rate": "44100", "channels": 2}],
                "format": {"format_name": "mov,mp4,m4a,3gp,3g2,mj2", "duration": "10.0"}
            }"#,
        );
        assert_eq!(
            plan_preview(&info),
            PreviewPlan::Direct,
            "纯音频不得生成无意义的视频代理"
        );
    }

    #[test]
    fn audio_whitelist_covers_mp3_m4a_and_wav() {
        for (container, codec) in [
            ("mp3", "mp3"),
            ("mov,mp4,m4a,3gp,3g2,mj2", "aac"),
            ("wav", "pcm_s16le"),
        ] {
            let json = format!(
                r#"{{"streams": [{{"codec_type": "audio", "codec_name": "{codec}"}}],
                    "format": {{"format_name": "{container}", "duration": "10.0"}}}}"#
            );
            let info = probe_from(&json);
            assert_eq!(
                plan_preview(&info),
                PreviewPlan::Direct,
                "{container} + {codec} 应直通"
            );
        }
    }

    #[test]
    fn audio_outside_whitelist_is_remuxed_not_transcoded() {
        let info = probe_from(
            r#"{
                "streams": [{"codec_type": "audio", "codec_name": "opus", "sample_rate": "48000", "channels": 2}],
                "format": {"format_name": "matroska,webm", "duration": "10.0"}
            }"#,
        );
        assert_eq!(
            plan_preview(&info),
            PreviewPlan::Remux,
            "不兼容音频容器需转封装，但不得走视频二档转码"
        );
        assert!(!audio_is_directly_playable(&info));
    }

    #[test]
    fn pix_fmt_whitelist_only_accepts_eight_bit_420() {
        for fmt in ["yuv420p", "yuvj420p", "YUV420P", " yuvj420p "] {
            assert!(is_passthrough_pix_fmt(fmt), "{fmt} 应属于可直通白名单");
        }
        for fmt in [
            "yuv422p",
            "yuvj422p",
            "yuv444p",
            "yuvj444p",
            "nv12",
            "nv21",
            "yuva420p",
            "gray",
            "gray8",
            "yuv420p10le",
            "p010le",
            "yuv420p16le",
            "yuv422p10le",
            "",
        ] {
            assert!(!is_passthrough_pix_fmt(fmt), "{fmt} 不得直通");
        }
    }

    #[test]
    fn wav_args_pin_pcm_16k_mono() {
        let args = wav_args(
            Path::new("D:/in/clip.mp4"),
            Path::new("C:/cache/jobs/a/audio_16k.wav"),
        );
        let joined = args.join(" ");
        assert!(joined.contains("-vn"), "必须丢弃视频流");
        assert!(joined.contains("-ac 1"), "必须单声道");
        assert!(joined.contains("-ar 16000"), "必须 16kHz");
        assert!(joined.contains("-c:a pcm_s16le"), "必须 16-bit PCM");
        assert!(joined.contains("-progress pipe:1"));
    }

    // -----------------------------------------------------------------
    // 5.4 FFmpeg 进度解析
    // -----------------------------------------------------------------

    #[test]
    fn progress_parses_out_time_us_and_ms() {
        assert_eq!(parse_progress_us("out_time_us=1500000"), Some(1_500_000));
        assert_eq!(parse_progress_us("out_time_ms=1500000"), Some(1_500_000));
        assert_eq!(parse_progress_us("  out_time_us = 42 \n"), Some(42));
    }

    #[test]
    fn progress_ignores_irrelevant_or_invalid_lines() {
        for line in [
            "frame=120",
            "progress=continue",
            "out_time_us=",
            "out_time_us=N/A",
            "out_time_us=abc",
            "out_time_us=-5",
            "no_equals_sign",
            "",
        ] {
            assert_eq!(parse_progress_us(line), None, "{line:?} 不应产生进度值");
        }
    }

    #[test]
    fn percent_covers_zero_half_and_overshoot() {
        assert_eq!(progress_percent_us(0, 10_000), 0.0);
        assert!((progress_percent_us(5_000_000, 10_000) - 50.0).abs() < f32::EPSILON);
        assert_eq!(
            progress_percent_us(20_000_000, 10_000),
            100.0,
            "超出总时长必须夹紧到 100%"
        );
    }

    #[test]
    fn percent_is_safe_for_unknown_duration() {
        let value = progress_percent_us(1_000_000, 0);
        assert_eq!(value, 0.0);
        assert!(value.is_finite(), "零总时长不得产生 NaN/Infinity");
        assert_eq!(progress_percent_us(u64::MAX, 0), 0.0);
        assert!(progress_percent_us(u64::MAX, 1).is_finite());
    }

    // -----------------------------------------------------------------
    // 5.5 路径安全与作业目录
    // -----------------------------------------------------------------

    #[test]
    fn asset_job_dir_stays_under_jobs_root() {
        let cache = Path::new("C:/Users/demo/AppData/Local/com.voxtrim.desktop/cache");
        let jobs = jobs_root(cache);
        let id = "3f2504e0-4f89-11d3-9a0c-0305e82c3301";

        let dir = asset_job_dir(cache, id).expect("合法 UUID 必须可解析");
        assert_eq!(dir.parent(), Some(jobs.as_path()));
        assert_eq!(dir.file_name().and_then(|name| name.to_str()), Some(id));
    }

    #[test]
    fn asset_job_dir_rejects_illegal_ids() {
        let cache = Path::new("C:/cache");
        for bad in [
            "",
            "   ",
            "..",
            "../escape",
            "..\\escape",
            "a/b",
            "a\\b",
            "not-a-uuid",
            "3F2504E0-4F89-11D3-9A0C-0305E82C3301",
        ] {
            let error = asset_job_dir(cache, bad).expect_err("非法 asset_id 必须被拒绝");
            assert_eq!(error.code, ErrorCode::InternalIoError, "{bad:?} 应被拒绝");
        }
    }

    #[test]
    fn preview_and_wav_paths_live_in_asset_job_dir() {
        let job_dir = Path::new("C:/cache/jobs/3f2504e0-4f89-11d3-9a0c-0305e82c3301");
        assert_eq!(job_dir.join("preview.mp4"), preview_output_path(job_dir));
        assert_eq!(job_dir.join("audio_16k.wav"), audio_wav_path(job_dir));
    }

    #[test]
    fn release_of_missing_dir_is_idempotent() {
        let Some(root) = unique_temp_dir("release") else {
            return;
        };
        let job_dir = root
            .join("jobs")
            .join("3f2504e0-4f89-11d3-9a0c-0305e82c3301");
        std::fs::create_dir_all(&job_dir).ok();
        std::fs::write(job_dir.join("preview.mp4"), b"partial").ok();

        assert!(remove_job_dir(&job_dir).is_ok(), "首次释放必须成功");
        assert!(!job_dir.exists(), "目录必须被彻底删除");
        assert!(
            remove_job_dir(&job_dir).is_ok(),
            "重复释放必须幂等成功（不存在的目录视为已完成）"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn release_does_not_touch_sibling_asset_dirs() {
        let Some(root) = unique_temp_dir("siblings") else {
            return;
        };
        let keep_id = "0f8fad5b-d9cb-469f-a165-70867728950e";
        let drop_id = "3f2504e0-4f89-11d3-9a0c-0305e82c3301";
        let keep_dir = asset_job_dir(&root, keep_id).expect("合法 UUID");
        let drop_dir = asset_job_dir(&root, drop_id).expect("合法 UUID");

        std::fs::create_dir_all(&keep_dir).ok();
        std::fs::create_dir_all(&drop_dir).ok();
        std::fs::write(keep_dir.join("preview.mp4"), b"keep").ok();

        assert!(remove_job_dir(&drop_dir).is_ok());
        assert!(!drop_dir.exists());
        assert!(
            keep_dir.join("preview.mp4").is_file(),
            "不得误删其他素材目录"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn classify_extension_is_case_insensitive() {
        assert_eq!(
            classify_extension(Path::new("D:/x/A.MP4")),
            Ok(SupportedContainer::Video)
        );
        assert_eq!(
            classify_extension(Path::new("D:/x/a.Mkv")),
            Ok(SupportedContainer::Video)
        );
        assert_eq!(
            classify_extension(Path::new("D:/x/a.WaV")),
            Ok(SupportedContainer::Audio)
        );

        for bad in ["D:/x/a.flv", "D:/x/a.gif", "D:/x/no_ext"] {
            let error = classify_extension(Path::new(bad)).expect_err("不支持后缀必须报错");
            assert_eq!(error.code, ErrorCode::MediaUnsupported);
        }
    }

    #[test]
    fn container_support_matrix() {
        assert!(container_supported(
            MediaKind::Video,
            "mov,mp4,m4a,3gp,3g2,mj2"
        ));
        assert!(container_supported(MediaKind::Video, "matroska,webm"));
        assert!(!container_supported(MediaKind::Video, "mp3"));
        assert!(container_supported(MediaKind::Audio, "mp3"));
        assert!(container_supported(MediaKind::Audio, "wav"));
        assert!(!container_supported(MediaKind::Audio, "flv"));
    }
}
