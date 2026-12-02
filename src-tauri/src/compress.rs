//! `compress`：目标体积码率/分辨率自适应计算器、编码策略抽象与「视频瘦身」单点闭环（`M2-05`）。
//!
//! 严格对齐 `docs/spec.md` 第 5.4 节与 `docs/plan.md` 的 `M2-05`：
//!
//! * **纯逻辑可单测**：预算常量、音频/视频码率阶梯、短边分辨率上限与 `scale` 滤镜
//!   表达式全部是纯函数，单元测试不依赖任何真实二进制或音视频样本。
//! * **策略可扩展**：编码器顺序由 [`VideoEncoder`] 策略 Trait 决定，
//!   [`HardwareFirstEncoder`] 内在调用 [`crate::env_check::preferred_hw_encoder`]
//!   实现「平台硬件优先、`libopenh264` 软编兜底」，为 v1.x NVENC 留足扩展位。
//! * **零系统 `PATH` 依赖**：`ffmpeg` 由 IPC 层经 [`crate::env_check::resolve_sidecar`]
//!   解析为绝对路径后传入。
//! * **受管子进程**：一律经 [`TaskProcessGuard`] 启动，取消时强杀整棵进程树，
//!   杜绝僵尸进程（AGENTS.md 第 3.2 节）。
//!
//! 健壮性约束（AGENTS.md 第 6.1 节）：生产路径严禁 `.unwrap()` / `.expect()` /
//! `panic!()` / `todo!()`。`-c copy` 与 GPL 编码器（`libx264` / `libx265`）一律禁用。

use std::path::{Path, PathBuf};
use std::process::Stdio;

use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

use crate::domain::{CompressPreset, JobResult, JobStage, MediaAsset, MediaKind, TaskRequest};
use crate::env_check;
use crate::error::{AppError, ErrorCode};
use crate::media_io;
use crate::process_guard::TaskProcessGuard;
use crate::task_runner::TaskContext;

// ---------------------------------------------------------------------------
// 目标体积预算常量（单位：字节）
// ---------------------------------------------------------------------------

/// 微信 25MB 目标体积预算。
pub const WECHAT_25MB_BUDGET_BYTES: u64 = 23_592_960;

/// 社交平台 100MB 目标体积预算。
pub const SOCIAL_100MB_BUDGET_BYTES: u64 = 94_371_840;

/// 视频码率下限（低于此值画质不可接受，宁可变大也不继续压）。
pub const MIN_VIDEO_BPS: u64 = 150_000;

/// 视频码率上限（`Original` 档与任何预算下的封顶值）。
pub const MAX_VIDEO_BPS: u64 = 8_000_000;

/// 软编兜底编码器（BSD 协议，非 GPL）。
const FALLBACK_ENCODER: &str = "libopenh264";

/// 有界 stderr 读取上限，防止子进程写满管道导致死锁。
const STDERR_CAPTURE_LIMIT: usize = 64 * 1024;

/// 诊断尾部保留字符数。
const DIAGNOSTIC_TAIL_CHARS: usize = 400;

/// 同名导出文件尝试上限。
const MAX_OUTPUT_NAME_ATTEMPTS: u32 = 100;

// ---------------------------------------------------------------------------
// 目标体积计算器（纯函数）
// ---------------------------------------------------------------------------

/// 各预设的目标体积预算；`Original` 表示不限制体积。
#[must_use]
pub fn budget_bytes(preset: CompressPreset) -> Option<u64> {
    match preset {
        CompressPreset::Original => None,
        CompressPreset::Wechat25MB => Some(WECHAT_25MB_BUDGET_BYTES),
        CompressPreset::Social100MB => Some(SOCIAL_100MB_BUDGET_BYTES),
    }
}

/// 根据总码率选择音频码率（`>=450k → 128k`、`250k..450k → 96k`、否则 `64k`）。
#[must_use]
pub fn audio_bps_for(total_bps: u64) -> u64 {
    if total_bps >= 450_000 {
        128_000
    } else if total_bps >= 250_000 {
        96_000
    } else {
        64_000
    }
}

/// 从总码率中扣除音频码率得到视频码率，并夹紧到 [`MIN_VIDEO_BPS`]..=[`MAX_VIDEO_BPS`]。
#[must_use]
pub fn video_bps_for(total_bps: u64, audio_bps: u64) -> u64 {
    total_bps
        .saturating_sub(audio_bps)
        .clamp(MIN_VIDEO_BPS, MAX_VIDEO_BPS)
}

/// 按视频码率档位给出短边分辨率上限；`>=1_800_000` 档返回 `None`（保持原分辨率）。
#[must_use]
pub fn short_side_cap(video_bps: u64) -> Option<u32> {
    if video_bps >= 1_800_000 {
        None
    } else if video_bps >= 900_000 {
        Some(720)
    } else if video_bps >= 450_000 {
        Some(540)
    } else {
        Some(480)
    }
}

/// 生成只降不升的 `scale` 滤镜表达式；短边已不高于上限时返回 `None`。
///
/// 表达式与横竖屏无关：
/// `scale='if(gt(iw,ih),-2,min(TARGET,iw))':'if(gt(iw,ih),min(TARGET,ih),-2)'`。
#[must_use]
pub fn scale_filter(width: u32, height: u32, cap: Option<u32>) -> Option<String> {
    let target = cap?;
    if width.min(height) <= target {
        return None;
    }
    Some(format!(
        "scale='if(gt(iw,ih),-2,min({target},iw))':'if(gt(iw,ih),min({target},ih),-2)'"
    ))
}

/// 解析实际生效的短边上限。
///
/// * `>=1_800_000` 档「保持原分辨率，最高 1080p」：仅当源短边 `> 1080` 时封顶 `1080`；
/// * 其余档位直接采用 [`short_side_cap`] 的结果。
fn resolve_cap(video_bps: u64, src_short_side: u32) -> Option<u32> {
    match short_side_cap(video_bps) {
        Some(cap) => Some(cap),
        None if video_bps >= 1_800_000 && src_short_side > 1080 => Some(1080),
        None => None,
    }
}

/// 一次「视频瘦身」的完整参数计划。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompressPlan {
    /// 选用的预设。
    pub preset: CompressPreset,
    /// 目标体积预算；`Original` 为 `None`。
    pub budget_bytes: Option<u64>,
    /// 目标总码率（视频 + 音频）。
    pub total_bps: u64,
    /// 音频码率。
    pub audio_bps: u64,
    /// 视频码率。
    pub video_bps: u64,
    /// 生效的短边分辨率上限。
    pub short_side_cap: Option<u32>,
    /// `scale` 滤镜表达式；无需缩放时为 `None`。
    pub scale_filter: Option<String>,
}

/// 依据预设、输出时长与源分辨率计算完整的压缩计划。
#[must_use]
pub fn plan_compress(
    preset: CompressPreset,
    out_duration_ms: u64,
    src_width: u32,
    src_height: u32,
) -> CompressPlan {
    let budget = budget_bytes(preset);
    let total_bps = match budget {
        // `u128` 中间量防溢出；时长兜底 `max(1000)` 避免除零。
        Some(bytes) => {
            let numerator = u128::from(bytes) * 8 * 1000;
            let denominator = u128::from(out_duration_ms.max(1000));
            u64::try_from(numerator / denominator).unwrap_or(u64::MAX)
        }
        None => MAX_VIDEO_BPS,
    };
    let audio_bps = audio_bps_for(total_bps);
    let video_bps = if budget.is_none() {
        MAX_VIDEO_BPS
    } else {
        video_bps_for(total_bps, audio_bps)
    };
    let short_side_cap = if budget.is_none() {
        None
    } else {
        resolve_cap(video_bps, src_width.min(src_height))
    };
    let scale = short_side_cap.and_then(|cap| scale_filter(src_width, src_height, Some(cap)));

    CompressPlan {
        preset,
        budget_bytes: budget,
        total_bps,
        audio_bps,
        video_bps,
        short_side_cap,
        scale_filter: scale,
    }
}

// ---------------------------------------------------------------------------
// 编码策略 Trait 与实现
// ---------------------------------------------------------------------------

/// 编码策略：仅决定候选编码器顺序，实际降级重试由 [`run_compress_job`] 统一实现。
pub trait VideoEncoder: Send + Sync {
    /// 策略可读名称（日志与排障用）。
    fn name(&self) -> &'static str;

    /// 按优先级排列的编码器候选列表。
    fn candidates(&self) -> Vec<&'static str>;
}

/// 平台硬件编码器优先、`libopenh264` 软编兜底。
#[derive(Debug, Default, Clone, Copy)]
pub struct HardwareFirstEncoder;

impl VideoEncoder for HardwareFirstEncoder {
    fn name(&self) -> &'static str {
        "hardware-first"
    }

    fn candidates(&self) -> Vec<&'static str> {
        let mut candidates: Vec<&'static str> = Vec::with_capacity(2);
        if let Some(encoder) = env_check::preferred_hw_encoder() {
            candidates.push(encoder);
        }
        candidates.push(FALLBACK_ENCODER);
        candidates
    }
}

/// 仅使用 `libopenh264` 纯软编（无视硬件能力）。
#[derive(Debug, Default, Clone, Copy)]
pub struct OpenH264Encoder;

impl VideoEncoder for OpenH264Encoder {
    fn name(&self) -> &'static str {
        "open264"
    }

    fn candidates(&self) -> Vec<&'static str> {
        vec![FALLBACK_ENCODER]
    }
}

// ---------------------------------------------------------------------------
// 参数构建（纯函数）
// ---------------------------------------------------------------------------

/// 构建一次目标体积转码的完整 `ffmpeg` 参数向量。
///
/// * `-vf` 仅在计划含缩放时出现；
/// * `cfr_args` 由 [`media_io::cfr_args`] 产生，原样追加（CFR 素材为空）；
/// * 统一 `-progress pipe:1 -nostats -loglevel error`；
/// * 输入直接指向原始素材，绝不使用预览代理。
#[must_use]
pub fn build_compress_args(
    input: &Path,
    output: &Path,
    encoder: &str,
    plan: &CompressPlan,
    cfr_args: &[String],
) -> Vec<String> {
    let mut args: Vec<String> = vec![
        "-hide_banner".to_string(),
        "-y".to_string(),
        "-i".to_string(),
        path_text(input),
    ];

    if let Some(filter) = &plan.scale_filter {
        args.push("-vf".to_string());
        args.push(filter.clone());
    }

    args.extend(cfr_args.iter().cloned());

    let maxrate = u64::try_from(u128::from(plan.video_bps) * 125 / 100).unwrap_or(u64::MAX);
    let bufsize = u64::try_from(u128::from(plan.video_bps) * 2).unwrap_or(u64::MAX);

    args.push("-c:v".to_string());
    args.push(encoder.to_string());
    args.push("-b:v".to_string());
    args.push(plan.video_bps.to_string());
    args.push("-maxrate".to_string());
    args.push(maxrate.to_string());
    args.push("-bufsize".to_string());
    args.push(bufsize.to_string());
    args.push("-pix_fmt".to_string());
    args.push("yuv420p".to_string());
    args.push("-c:a".to_string());
    args.push("aac".to_string());
    args.push("-b:a".to_string());
    args.push(plan.audio_bps.to_string());
    args.push("-movflags".to_string());
    args.push("+faststart".to_string());
    args.push("-progress".to_string());
    args.push("pipe:1".to_string());
    args.push("-nostats".to_string());
    args.push("-loglevel".to_string());
    args.push("error".to_string());
    args.push(path_text(output));
    args
}

// ---------------------------------------------------------------------------
// 校验与路径
// ---------------------------------------------------------------------------

/// 把路径转成可传入 `ffmpeg` 的 UTF-8 字符串（对非 UTF-8 路径做有损替换）。
fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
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

/// 计算不覆盖既有文件（也不等于素材原文件）的导出路径。
fn resolve_output_path(
    dir: &Path,
    base: &str,
    extension: &str,
    source: &Path,
) -> Result<PathBuf, AppError> {
    let source_key = path_text(source);
    for attempt in 0..=MAX_OUTPUT_NAME_ATTEMPTS {
        let name = if attempt == 0 {
            format!("{base}.{extension}")
        } else {
            format!("{base}_{attempt}.{extension}")
        };
        let candidate = dir.join(&name);
        let is_source = path_text(&candidate).eq_ignore_ascii_case(&source_key);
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

// ---------------------------------------------------------------------------
// 受管 ffmpeg 执行（与 `subtitle` / `vad_cut` 同一模式；二者私有实现，不得跨模块调用）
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
            Err(AppError::new(ErrorCode::TaskCancelled, "视频瘦身任务已被取消"))
        }
        outcome = body => outcome,
    }
}

// ---------------------------------------------------------------------------
// 「视频瘦身」单点闭环
// ---------------------------------------------------------------------------

/// 执行单点「视频瘦身」作业。
///
/// `ffmpeg` 由 IPC 层经 [`crate::env_check::resolve_sidecar`] 解析（[`TaskContext`]
/// 不携带 `AppHandle`，此处绝不伪造句柄或回退系统 `PATH`）。
///
/// 阶段映射：`Probing(5%)` → `PreparingMedia(15%)` → `Rendering(25%~90%)` →
/// `Finalizing(95%)`。只读取原始素材、只写目标导出目录。
///
/// # Errors
///
/// * 非视频素材或缺少视频编码 → [`ErrorCode::MediaUnsupported`]；
/// * 导出文件名非法 / 目录创建失败 → [`ErrorCode::InternalIoError`]；
/// * 全部编码器失败 → [`ErrorCode::EncodeFailed`]（逐个尝试后汇总）；
/// * 取消 → [`ErrorCode::TaskCancelled`]（立即上抛，不吞并）。
pub async fn run_compress_job(
    ctx: TaskContext,
    request: &TaskRequest,
    asset: &MediaAsset,
    ffmpeg: &Path,
    strategy: &dyn VideoEncoder,
) -> Result<JobResult, AppError> {
    ctx.reporter()
        .report(JobStage::Probing, 5.0, "正在校验素材信息...");

    if asset.kind != MediaKind::Video || asset.video_codec.is_none() {
        return Err(AppError::with_message(
            ErrorCode::MediaUnsupported,
            "视频瘦身仅支持视频素材",
            format!(
                "素材 {} 不是可压缩的视频（kind={:?}）",
                asset.id, asset.kind
            ),
        ));
    }
    validate_output_base_name(&request.output_base_name)?;

    let preset = request
        .compress
        .as_ref()
        .map(|config| config.preset)
        .ok_or_else(|| {
            AppError::new(
                ErrorCode::InternalIoError,
                "该执行分支要求携带压缩配置（compress）",
            )
        })?;

    let output_dir = PathBuf::from(&request.output_dir);
    tokio::fs::create_dir_all(&output_dir)
        .await
        .map_err(|error| {
            AppError::new(
                ErrorCode::InternalIoError,
                format!("无法创建导出目录 {}：{error}", output_dir.display()),
            )
        })?;

    let source = PathBuf::from(&asset.source_path);
    let output = resolve_output_path(&output_dir, request.output_base_name.trim(), "mp4", &source)?;

    ctx.reporter()
        .report(JobStage::PreparingMedia, 15.0, "正在计算目标码率...");

    let src_width = asset.width.unwrap_or(0);
    let src_height = asset.height.unwrap_or(0);
    let plan = plan_compress(preset, asset.duration_ms, src_width, src_height);
    let cfr_args = media_io::cfr_args(asset.is_vfr, true, asset.nominal_fps);

    ctx.reporter()
        .report(JobStage::Rendering, 25.0, "正在压缩视频...");

    let cancel = ctx.cancel_token();
    let guard = ctx.processes();
    let reporter = ctx.reporter();
    let mut last_error: Option<AppError> = None;
    let mut succeeded = false;

    for encoder in strategy.candidates() {
        let args = build_compress_args(&source, &output, encoder, &plan, &cfr_args);
        let outcome = run_managed_ffmpeg(
            &guard,
            ffmpeg,
            &args,
            asset.duration_ms,
            &cancel,
            |percent| {
                reporter.report(
                    JobStage::Rendering,
                    25.0 + percent.clamp(0.0, 100.0) * 0.65,
                    "正在压缩视频...",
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
                    strategy = strategy.name(),
                    encoder = %encoder,
                    detail = %error.detail,
                    "视频瘦身转码失败，尝试下一个编码器"
                );
                last_error = Some(error);
            }
        }
    }

    if !succeeded {
        return Err(last_error.unwrap_or_else(|| {
            AppError::new(
                ErrorCode::EncodeFailed,
                format!("视频瘦身未产出有效成片：{}", output.display()),
            )
        }));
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
        output_media_path: Some(path_text(&output)),
        output_srt_path: None,
        output_txt_path: None,
        output_size_bytes: tokio::fs::metadata(&output)
            .await
            .map(|meta| meta.len())
            .ok(),
        final_duration_ms: asset.duration_ms,
        elapsed_ms: ctx.elapsed_ms(),
        subtitle_cues: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const MB: u64 = 1_000_000;

    // -----------------------------------------------------------------
    // 1. 预算常量
    // -----------------------------------------------------------------

    #[test]
    fn budget_constants_match_spec() {
        assert_eq!(budget_bytes(CompressPreset::Wechat25MB), Some(23_592_960));
        assert_eq!(budget_bytes(CompressPreset::Social100MB), Some(94_371_840));
        assert_eq!(budget_bytes(CompressPreset::Original), None);
    }

    // -----------------------------------------------------------------
    // 2. 音频阶梯边界
    // -----------------------------------------------------------------

    #[test]
    fn audio_bitrate_ladder_boundaries() {
        assert_eq!(audio_bps_for(249_999), 64_000);
        assert_eq!(audio_bps_for(250_000), 96_000);
        assert_eq!(audio_bps_for(449_999), 96_000);
        assert_eq!(audio_bps_for(450_000), 128_000);
    }

    // -----------------------------------------------------------------
    // 3. 视频码率
    // -----------------------------------------------------------------

    #[test]
    fn video_bitrate_clamps_and_subtracts() {
        // 相减后低于下限 → 抬到 150k
        assert_eq!(video_bps_for(200_000, 128_000), 150_000);
        // 相减后高于上限 → 封顶 8M
        assert_eq!(video_bps_for(100 * MB, 128_000), 8_000_000);
        // 常规值正常相减
        assert_eq!(video_bps_for(2_000_000, 128_000), 1_872_000);
        // 总码率低于音频码率 → saturating_sub 归零后抬起
        assert_eq!(video_bps_for(50_000, 128_000), 150_000);
    }

    // -----------------------------------------------------------------
    // 4. 极端时长
    // -----------------------------------------------------------------

    #[test]
    fn extreme_durations_guard_division_and_clamps() {
        let zero = plan_compress(CompressPreset::Wechat25MB, 0, 1920, 1080);
        assert_eq!(zero.total_bps, 188_743_680);
        assert_eq!(zero.video_bps, 8_000_000);

        let half = plan_compress(CompressPreset::Wechat25MB, 500, 1920, 1080);
        assert_eq!(half.total_bps, 188_743_680);
        assert_eq!(half.video_bps, 8_000_000);

        // 10 小时：码率保底 150k，分辨率落到 480 档
        let long = plan_compress(CompressPreset::Wechat25MB, 36_000_000, 1920, 1080);
        assert_eq!(long.video_bps, 150_000);
        assert_eq!(long.short_side_cap, Some(480));
    }

    // -----------------------------------------------------------------
    // 5. 分辨率阶梯（四档边界两侧）
    // -----------------------------------------------------------------

    #[test]
    fn short_side_cap_ladder() {
        assert_eq!(short_side_cap(1_799_999), Some(720));
        assert_eq!(short_side_cap(1_800_000), None);

        assert_eq!(short_side_cap(899_999), Some(540));
        assert_eq!(short_side_cap(900_000), Some(720));

        assert_eq!(short_side_cap(449_999), Some(480));
        assert_eq!(short_side_cap(450_000), Some(540));
    }

    #[test]
    fn scale_filter_drops_when_source_already_small() {
        // 源短边 640 <= cap 720 → 不缩放
        assert_eq!(scale_filter(1280, 640, Some(720)), None);
        // 源短边 1080 > cap 720 → 缩放
        assert!(scale_filter(1920, 1080, Some(720)).is_some());
        // 无上限 → 不缩放
        assert_eq!(scale_filter(3840, 2160, None), None);
    }

    #[test]
    fn high_bitrate_keeps_resolution_capped_at_1080() {
        // 4K 源 + 高码率档 → 封顶 1080
        let uhd = plan_compress(CompressPreset::Wechat25MB, 60_000, 2560, 1440);
        assert!(uhd.video_bps >= 1_800_000);
        assert_eq!(uhd.short_side_cap, Some(1080));
        assert!(uhd.scale_filter.is_some());

        // 1080p 源 + 同档 → 保持原分辨率
        let fhd = plan_compress(CompressPreset::Wechat25MB, 60_000, 1920, 1080);
        assert!(fhd.video_bps >= 1_800_000);
        assert_eq!(fhd.short_side_cap, None);
        assert_eq!(fhd.scale_filter, None);
    }

    // -----------------------------------------------------------------
    // 6. scale 表达式
    // -----------------------------------------------------------------

    #[test]
    fn scale_expression_is_orientation_agnostic_and_unquoted_twice() {
        let landscape = scale_filter(1920, 1080, Some(720)).expect("landscape 1080p 应触发缩放");
        assert!(landscape.contains("if(gt(iw,ih),-2,min(720,iw))"));
        assert!(landscape.contains("if(gt(iw,ih),min(720,ih),-2)"));

        let portrait = scale_filter(1080, 1920, Some(720)).expect("portrait 应触发缩放");
        assert!(portrait.contains("if(gt(iw,ih),-2,min(720,iw))"));
        assert!(portrait.contains("if(gt(iw,ih),min(720,ih),-2)"));

        // 单引号成对出现，不得出现空的双重单引号
        assert!(!landscape.contains("''"));
        assert!(!portrait.contains("''"));
    }

    // -----------------------------------------------------------------
    // 7. 编码参数
    // -----------------------------------------------------------------

    fn sample_plan(scale: Option<String>) -> CompressPlan {
        CompressPlan {
            preset: CompressPreset::Wechat25MB,
            budget_bytes: Some(WECHAT_25MB_BUDGET_BYTES),
            total_bps: 3_145_728,
            audio_bps: 128_000,
            video_bps: 3_017_728,
            short_side_cap: None,
            scale_filter: scale,
        }
    }

    fn args_containing(args: &[String], flag: &str) -> bool {
        args.iter().any(|item| item == flag)
    }

    #[test]
    fn build_args_contains_unified_encoding_params() {
        let plan = sample_plan(None);
        let args = build_compress_args(
            Path::new("C:/in/source.mov"),
            Path::new("C:/out/result.mp4"),
            "h264_mf",
            &plan,
            &[],
        );

        assert!(args_containing(&args, "-b:v"));
        assert!(args_containing(&args, "-maxrate"));
        assert!(args_containing(&args, "-bufsize"));
        assert!(args_containing(&args, "-pix_fmt"));
        assert!(args_containing(&args, "-movflags"));
        assert!(args_containing(&args, "-c:a"));
        assert!(args_containing(&args, "-progress"));
        assert!(args.iter().any(|item| item == "yuv420p"));
        assert!(args.iter().any(|item| item == "+faststart"));
        assert!(args.iter().any(|item| item == "aac"));
        assert!(args.iter().any(|item| item == "pipe:1"));
        // maxrate = video_bps * 1.25 向下取整；bufsize = video_bps * 2
        assert_eq!(
            args[args.iter().position(|i| i == "-maxrate").unwrap() + 1],
            "3772160"
        );
        assert_eq!(
            args[args.iter().position(|i| i == "-bufsize").unwrap() + 1],
            "6035456"
        );
        // 输入指向原始素材
        assert_eq!(
            args[args.iter().position(|i| i == "-i").unwrap() + 1],
            "C:/in/source.mov"
        );
    }

    #[test]
    fn build_args_omits_vf_without_scale_and_includes_cfr() {
        let plan = sample_plan(None);
        let no_cfr = build_compress_args(
            Path::new("in.mov"),
            Path::new("out.mp4"),
            "libopenh264",
            &plan,
            &[],
        );
        assert!(!args_containing(&no_cfr, "-vf"));

        let cfr = vec![
            "-fps_mode".to_string(),
            "cfr".to_string(),
            "-r".to_string(),
            "30".to_string(),
        ];
        let with_cfr = build_compress_args(
            Path::new("in.mov"),
            Path::new("out.mp4"),
            "libopenh264",
            &plan,
            &cfr,
        );
        assert!(args_containing(&with_cfr, "-fps_mode"));
        assert!(with_cfr.iter().any(|item| item == "cfr"));

        // 带缩放时出现 -vf
        let scaled = sample_plan(Some(
            "scale='if(gt(iw,ih),-2,min(720,iw))':'if(gt(iw,ih),min(720,ih),-2)'".to_string(),
        ));
        let with_vf = build_compress_args(
            Path::new("in.mov"),
            Path::new("out.mp4"),
            "libopenh264",
            &scaled,
            &[],
        );
        assert!(args_containing(&with_vf, "-vf"));
    }

    // -----------------------------------------------------------------
    // 8. 编码器候选
    // -----------------------------------------------------------------

    #[test]
    fn hardware_first_candidates_order() {
        let candidates = HardwareFirstEncoder.candidates();
        assert_eq!(candidates.last(), Some(&"libopenh264"));
        if cfg!(target_os = "windows") {
            assert_eq!(candidates.first(), Some(&"h264_mf"));
        } else if cfg!(target_os = "macos") {
            assert_eq!(candidates.first(), Some(&"h264_videotoolbox"));
        }
    }

    #[test]
    fn open264_candidates_only_software() {
        let candidates = OpenH264Encoder.candidates();
        assert_eq!(candidates, vec!["libopenh264"]);
    }

    // -----------------------------------------------------------------
    // 9. plan_compress 端到端（手算后写死）
    // -----------------------------------------------------------------

    #[test]
    fn plan_compress_end_to_end_wechat_60s_1080p() {
        let plan = plan_compress(CompressPreset::Wechat25MB, 60_000, 1920, 1080);
        assert_eq!(plan.preset, CompressPreset::Wechat25MB);
        assert_eq!(plan.budget_bytes, Some(23_592_960));
        // 23_592_960 * 8 * 1000 / 60_000 = 3_145_728
        assert_eq!(plan.total_bps, 3_145_728);
        assert_eq!(plan.audio_bps, 128_000);
        assert_eq!(plan.video_bps, 3_017_728);
        assert_eq!(plan.short_side_cap, None);
        assert_eq!(plan.scale_filter, None);
    }
}
