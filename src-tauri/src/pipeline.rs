//! 「口播一条龙」联合渲染参数装配（`M3-01`）。
//!
//! 本模块是「口播一条龙」的**唯一**参数装配处：只做声明式 `ffmpeg` 参数生成，
//! 不执行任何子进程、不读写任何文件；实际执行器将在后续任务中接入。
//!
//! 三个纯函数分别产出：
//! * [`build_pipeline_plan`]：双 `concat` 计划 + 可选压缩计划的整体装配；
//! * [`build_clean_audio_args`]：供 ASR 使用的 16kHz 单声道 WAV 参数；
//! * [`build_pipeline_render_args`]：**单次**联合转码（拼接 + 可选烧录 + 可选压缩）参数。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::compress::{plan_compress, CompressPlan, VideoEncoder};
use crate::domain::{JobResult, JobStage, MediaAsset, MediaKind, SubtitleCue, TaskRequest};
use crate::error::{AppError, ErrorCode};
use crate::ffmpeg_runner::run_managed_ffmpeg;
use crate::subtitle::{build_ass, build_srt, build_txt, AsrEngine, AsrTranscribeParams};
use crate::task_runner::TaskContext;
use crate::vad_cut::{build_concat_plan, ConcatPlan};

/// 一条龙渲染计划：双 concat 计划 + 可选压缩计划。
pub struct PipelinePlan {
    /// 视频/音视频联合拼接计划（`has_video = true`）。
    pub render_concat: ConcatPlan,
    /// 纯音频拼接计划（`has_video = false`），用于给 ASR 喂干净 WAV。
    pub audio_concat: ConcatPlan,
    /// 切除气口后的成片总时长（两个 concat 计划必须相等）。
    pub final_duration_ms: u64,
    /// 压缩计划；请求未携带 `compress` 时为 `None`。
    pub compress: Option<CompressPlan>,
    /// 素材是否含视频轨。
    pub has_video: bool,
    /// 是否需要烧录硬字幕（`subtitle.burn_in && has_video`）。
    pub burn_in: bool,
    /// 是否需要导出 `.srt`。
    pub export_srt: bool,
    /// 是否需要导出 `.txt`。
    pub export_txt: bool,
}

/// 联合渲染的输入产物路径与编码器。
pub struct PipelineRenderSpec<'a> {
    /// 输入源文件。
    pub input: &'a Path,
    /// 成片输出（`.mp4`）。
    pub output: &'a Path,
    /// 已写入作业目录的 `.ass`；未烧录时为 `None`。
    pub ass_path: Option<&'a Path>,
    /// 内置字体目录；未烧录时为 `None`。
    pub fonts_dir: Option<&'a Path>,
    /// 视频编码器名称（由调用方按 `VideoEncoder::candidates()` 逐个注入）。
    pub encoder: &'a str,
    /// `media_io::cfr_args` 结果（可为空）。
    pub cfr_args: &'a [String],
}

/// 路径的文本表示（非法 UTF-8 用替换符，绝不 panic）。
fn path_arg(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// 依据请求与素材快照装配一条龙计划。
///
/// # Errors
///
/// * 请求未携带 `cut` → [`ErrorCode::InternalIoError`]；
/// * 素材无音频轨 → [`ErrorCode::MediaNoAudioStream`]（复用 [`crate::vad_cut::ensure_audio_stream`]）；
/// * 素材无视频轨 → [`ErrorCode::MediaUnsupported`]；
/// * 双 `concat` 计划时长不一致 → [`ErrorCode::EncodeFailed`]（内部一致性保护）。
pub fn build_pipeline_plan(
    request: &TaskRequest,
    asset: &MediaAsset,
) -> Result<PipelinePlan, AppError> {
    let cut = request.cut.as_ref().ok_or_else(|| {
        AppError::new(
            ErrorCode::InternalIoError,
            "「口播一条龙」要求携带气口切除配置（cut）",
        )
    })?;

    crate::vad_cut::ensure_audio_stream(asset)?;

    let has_video = asset.kind == MediaKind::Video && asset.video_codec.is_some();
    if !has_video {
        return Err(AppError::with_message(
            ErrorCode::MediaUnsupported,
            "「口播一条龙」仅支持含视频轨的素材",
            format!("素材 {} 无视频轨，kind={:?}", asset.id, asset.kind),
        ));
    }

    let render_concat = build_concat_plan(&cut.segments, asset.duration_ms, true)?;
    let audio_concat = build_concat_plan(&cut.segments, asset.duration_ms, false)?;

    if render_concat.final_duration_ms != audio_concat.final_duration_ms {
        return Err(AppError::new(
            ErrorCode::EncodeFailed,
            "音频与视频拼接计划时长不一致，已中止导出",
        ));
    }
    let final_duration_ms = render_concat.final_duration_ms;

    let compress = request.compress.as_ref().map(|config| {
        plan_compress(
            config.preset,
            final_duration_ms,
            asset.width.unwrap_or(0),
            asset.height.unwrap_or(0),
        )
    });

    let subtitle = request.subtitle.as_ref();
    let burn_in = subtitle.is_some_and(|config| config.burn_in);
    let export_srt = subtitle.is_some_and(|config| config.export_srt);
    let export_txt = subtitle.is_some_and(|config| config.export_txt);

    Ok(PipelinePlan {
        render_concat,
        audio_concat,
        final_duration_ms,
        compress,
        has_video,
        burn_in,
        export_srt,
        export_txt,
    })
}

/// 构建「干净语音 16kHz 单声道 WAV」的 ffmpeg 参数（供 ASR 使用）。
///
/// 仅使用 [`ConcatPlan::filter_complex`]（不含任何 `[0:v]` 分支），
/// 输出标签取 [`ConcatPlan::audio_label`]，绝不硬编码。
#[must_use]
pub fn build_clean_audio_args(
    input: &Path,
    output: &Path,
    audio_concat: &ConcatPlan,
) -> Vec<String> {
    vec![
        "-hide_banner".to_string(),
        "-y".to_string(),
        "-i".to_string(),
        path_arg(input),
        "-filter_complex".to_string(),
        audio_concat.filter_complex.clone(),
        "-map".to_string(),
        format!("[{}]", audio_concat.audio_label),
        "-vn".to_string(),
        "-ar".to_string(),
        "16000".to_string(),
        "-ac".to_string(),
        "1".to_string(),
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

/// 构建**单次**联合渲染的 ffmpeg 参数。
///
/// 视频滤镜链以 [`ConcatPlan::video_label`] 为起点，按需串接烧录与缩放，
/// 每个中间标签只出现一次并闭环；音频链无任何追加滤镜。严禁 `-vf` / `-c copy`。
///
/// # Errors
///
/// * `plan.has_video == false` → [`ErrorCode::MediaUnsupported`]；
/// * 需要烧录但缺少 `.ass` 路径或字体目录 → [`ErrorCode::InternalIoError`]。
pub fn build_pipeline_render_args(
    spec: &PipelineRenderSpec<'_>,
    plan: &PipelinePlan,
) -> Result<Vec<String>, AppError> {
    if !plan.has_video {
        return Err(AppError::with_message(
            ErrorCode::MediaUnsupported,
            "「口播一条龙」仅支持含视频轨的素材",
            "build_pipeline_render_args 收到 has_video = false 的计划",
        ));
    }

    let start_label = plan.render_concat.video_label.as_deref().ok_or_else(|| {
        AppError::new(
            ErrorCode::InternalIoError,
            "联合渲染计划缺少视频输出标签",
        )
    })?;
    let audio_label = &plan.render_concat.audio_label;

    let mut video_chain: Vec<String> = Vec::new();
    let mut current = start_label.to_string();

    if plan.burn_in {
        let ass_path = spec.ass_path.ok_or_else(|| {
            AppError::new(
                ErrorCode::InternalIoError,
                "烧录硬字幕缺少 .ass 路径或字体目录",
            )
        })?;
        let fonts_dir = spec.fonts_dir.ok_or_else(|| {
            AppError::new(
                ErrorCode::InternalIoError,
                "烧录硬字幕缺少 .ass 路径或字体目录",
            )
        })?;
        let filter = crate::subtitle::ass_filter(ass_path, fonts_dir);
        video_chain.push(format!("[{current}]{filter}[vburn]"));
        current = "vburn".to_string();
    }

    if let Some(scale) = plan
        .compress
        .as_ref()
        .and_then(|compress| compress.scale_filter.as_deref())
    {
        video_chain.push(format!("[{current}]{scale}[vscaled]"));
        current = "vscaled".to_string();
    }

    let mut full_filter_complex = plan.render_concat.filter_complex.clone();
    if !video_chain.is_empty() {
        full_filter_complex.push(';');
        full_filter_complex.push_str(&video_chain.join(";"));
    }

    let mut args: Vec<String> = vec![
        "-hide_banner".to_string(),
        "-y".to_string(),
        "-i".to_string(),
        path_arg(spec.input),
        "-filter_complex".to_string(),
        full_filter_complex,
        "-map".to_string(),
        format!("[{current}]"),
        "-map".to_string(),
        format!("[{audio_label}]"),
        "-c:v".to_string(),
        spec.encoder.to_string(),
        "-pix_fmt".to_string(),
        "yuv420p".to_string(),
    ];

    if let Some(compress) = plan.compress.as_ref() {
        let video_bps = compress.video_bps;
        let maxrate = u64::try_from(u128::from(video_bps) * 125 / 100).unwrap_or(u64::MAX);
        let bufsize = u64::try_from(u128::from(video_bps) * 2).unwrap_or(u64::MAX);
        args.extend([
            "-b:v".to_string(),
            video_bps.to_string(),
            "-maxrate".to_string(),
            maxrate.to_string(),
            "-bufsize".to_string(),
            bufsize.to_string(),
        ]);
    }

    let audio_bps = plan
        .compress
        .as_ref()
        .map_or(128_000, |compress| compress.audio_bps);

    args.extend([
        "-c:a".to_string(),
        "aac".to_string(),
        "-b:a".to_string(),
        audio_bps.to_string(),
        "-movflags".to_string(),
        "+faststart".to_string(),
    ]);

    args.extend(spec.cfr_args.iter().cloned());

    args.extend([
        "-progress".to_string(),
        "pipe:1".to_string(),
        "-nostats".to_string(),
        "-loglevel".to_string(),
        "error".to_string(),
        path_arg(spec.output),
    ]);

    Ok(args)
}

/// 渲染阶段进度映射：`fraction`（0.0~1.0）→ 50.0~92.0。
#[must_use]
pub fn rendering_percent(fraction: f32) -> f32 {
    50.0 + fraction.clamp(0.0, 1.0) * 42.0
}

// ---------------------------------------------------------------------------
// 一条龙执行器（M3-01b-2）
// ---------------------------------------------------------------------------

/// 「口播一条龙」作业的注入依赖（全部绝对路径，执行期不触碰 `AppHandle` 与 `PATH`）。
pub struct PipelineJobDeps {
    /// 内置 `ffmpeg` 绝对路径。
    pub ffmpeg: PathBuf,
    /// 内置 OFL 字体目录（烧录用 `fontsdir`）。
    pub fonts_dir: PathBuf,
    /// 内置 OFL 字体 Family Name（写入 ASS 样式）。
    pub font_name: String,
    /// ASR 引擎；请求未携带 `subtitle` 时为 `None`。
    pub engine: Option<Arc<dyn AsrEngine>>,
}

/// 判断请求是否应走「口播一条龙」联合管线。
///
/// 规则：携带 `cut` 且**至少再携带** `subtitle` 或 `compress`。
/// 仅 `cut` 的请求仍走单点「气口切除」（产物等价，仅少了字幕/压缩）。
#[must_use]
pub fn is_pipeline_request(request: &TaskRequest) -> bool {
    request.cut.is_some() && (request.subtitle.is_some() || request.compress.is_some())
}

/// 确认目标文件已落盘且非空（与 `subtitle.rs` 的同名私有函数等价）。
///
/// `subtitle.rs` 的 `ensure_written` 是模块私有函数，跨模块不可调用；
/// 此处按宪章允许的唯一重复：保持错误文案逐字一致。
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

/// 写入一个文本产物。
async fn write_text_output(path: &Path, content: &str) -> Result<(), AppError> {
    tokio::fs::write(path, content.as_bytes())
        .await
        .map_err(|error| {
            AppError::new(
                ErrorCode::InternalIoError,
                format!("无法写入字幕文件 {}：{error}", path.display()),
            )
        })?;
    Ok(())
}

/// 执行「口播一条龙」作业：干净语音 WAV → ASR → 单次联合渲染。
///
/// 阶段与进度映射：`Probing(5)` → `PreparingMedia(20 ~ 35)` →
/// `Transcribing(35 ~ 50，仅携带 subtitle)` → `Rendering(50 ~ 92)` → `Finalizing(95)`。
///
/// ASR 的输入是**已经切除过气口**的干净 WAV，因此 [`SubtitleCue`] 的时间轴天然
/// 就是最终成片时间轴，此处**绝不**做任何偏移或缩放。
///
/// # Errors
///
/// * 请求未携带 `cut` / 素材无音视频轨 / 压缩预算异常 → 由 [`build_pipeline_plan`] 如实上抛；
/// * 导出文件名非法或导出目录创建失败 → [`ErrorCode::InternalIoError`]；
/// * 携带 `subtitle` 但缺少 ASR 引擎 → [`ErrorCode::InternalIoError`]；
/// * 干净语音或成片未生成有效文件 → [`ErrorCode::EncodeFailed`]；
/// * 内置字体目录缺失 → [`ErrorCode::EnvBinaryMissing`]；
/// * 取消 → [`ErrorCode::TaskCancelled`]（立即上抛，不降级重试）。
pub async fn run_pipeline_job(
    ctx: TaskContext,
    request: &TaskRequest,
    asset: &MediaAsset,
    deps: PipelineJobDeps,
) -> Result<JobResult, AppError> {
    ctx.reporter()
        .report(JobStage::Probing, 5.0, "正在校验一条龙参数...");

    let plan = build_pipeline_plan(request, asset)?;
    crate::vad_cut::validate_output_base_name(&request.output_base_name)?;

    let subtitle_config = request.subtitle.as_ref();
    if subtitle_config.is_some() && deps.engine.is_none() {
        return Err(AppError::new(
            ErrorCode::InternalIoError,
            "该执行分支要求携带 ASR 引擎（engine）",
        ));
    }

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

    // `plan.has_video` 已由 `build_pipeline_plan` 保证为真，成片恒为 `.mp4`。
    let output = crate::vad_cut::resolve_output_path(
        &output_dir,
        request.output_base_name.trim(),
        "mp4",
        &source,
    )?;

    ctx.reporter()
        .report(JobStage::PreparingMedia, 20.0, "正在切出干净语音...");

    // ---- 阶段一：单次 ffmpeg 切出「已切除气口」的 16kHz 单声道 WAV ----
    let wav_path = ctx.job_dir().join("clean_speech.wav");
    let clean_args = build_clean_audio_args(&source, &wav_path, &plan.audio_concat);
    let cancel = ctx.cancel_token();
    let guard = ctx.processes();

    run_managed_ffmpeg(
        &guard,
        &deps.ffmpeg,
        &clean_args,
        // 切除后的成片时长，不是素材原时长
        plan.final_duration_ms,
        &cancel,
        "口播一条龙任务已被取消",
        |pct| {
            ctx.reporter().report(
                JobStage::PreparingMedia,
                20.0 + pct.clamp(0.0, 100.0) * 0.15,
                "正在切出干净语音...",
            );
        },
    )
    .await?;

    let wav_ready = tokio::fs::metadata(&wav_path)
        .await
        .is_ok_and(|meta| meta.is_file() && meta.len() > 0);
    if !wav_ready {
        return Err(AppError::new(
            ErrorCode::EncodeFailed,
            format!("干净语音未生成有效文件：{}", wav_path.display()),
        ));
    }

    // ---- 阶段二：ASR 识别（可选）----
    let mut cues: Vec<SubtitleCue> = Vec::new();
    let mut output_srt_path: Option<String> = None;
    let mut output_txt_path: Option<String> = None;
    let mut ass_written: Option<PathBuf> = None;

    if let Some(config) = subtitle_config {
        let engine = deps.engine.as_ref().ok_or_else(|| {
            AppError::new(
                ErrorCode::InternalIoError,
                "该执行分支要求携带 ASR 引擎（engine）",
            )
        })?;

        ctx.reporter()
            .report(JobStage::Transcribing, 35.0, "正在识别语音...");

        let params = AsrTranscribeParams {
            engine: config.engine,
            model_id: config.model_id.clone().unwrap_or_default(),
            language: config.language.clone(),
            // 识别的是切除后的音频，必须用切除后时长
            duration_ms: plan.final_duration_ms,
        };
        let on_progress = {
            let reporter = ctx.reporter();
            move |pct: f32| {
                reporter.report(
                    JobStage::Transcribing,
                    35.0 + pct.clamp(0.0, 100.0) * 0.15,
                    "正在识别语音...",
                );
            }
        };

        // 时间轴已处于切除后基准：严禁任何偏移 / 缩放。
        cues = engine.transcribe(&wav_path, &params, &cancel, &on_progress).await?;

        if ctx.is_cancelled() {
            return Err(AppError::new(
                ErrorCode::TaskCancelled,
                "口播一条龙任务已被取消",
            ));
        }

        let base_name = request.output_base_name.trim();
        if plan.export_srt {
            let path = output_dir.join(format!("{base_name}.srt"));
            write_text_output(&path, &build_srt(&cues)).await?;
            ensure_written(&path).await?;
            output_srt_path = Some(path_arg(&path));
        }
        if plan.export_txt {
            let path = output_dir.join(format!("{base_name}.txt"));
            write_text_output(&path, &build_txt(&cues)).await?;
            ensure_written(&path).await?;
            output_txt_path = Some(path_arg(&path));
        }

        if plan.burn_in {
            // 字体目录是硬字幕中文字形的唯一来源：缺失时如实失败（AGENTS.md 5.1）。
            if !deps.fonts_dir.is_dir() {
                return Err(AppError::with_message(
                    ErrorCode::EnvBinaryMissing,
                    "内置字幕字体缺失，请重新安装 VoxTrim。",
                    format!("内置字体目录不存在或不可读：{}", deps.fonts_dir.display()),
                ));
            }
            let ass_path = ctx.job_dir().join("subtitles.ass");
            write_text_output(
                &ass_path,
                &build_ass(&cues, config.style_id, &deps.font_name),
            )
            .await?;
            ensure_written(&ass_path).await?;
            ass_written = Some(ass_path);

            ctx.reporter()
                .report(JobStage::Rendering, 50.0, "正在烧录硬字幕...");
        }
    }

    // ---- 阶段三：单次联合渲染（拼接 + 可选烧录 + 可选压缩）----
    let cfr_args = crate::media_io::cfr_args(asset.is_vfr, true, asset.nominal_fps);
    let mut last_error: Option<AppError> = None;

    for encoder in crate::compress::HardwareFirstEncoder.candidates() {
        let spec = PipelineRenderSpec {
            input: &source,
            output: &output,
            ass_path: ass_written.as_deref(),
            fonts_dir: if plan.burn_in {
                Some(&deps.fonts_dir)
            } else {
                None
            },
            encoder,
            cfr_args: &cfr_args,
        };
        let args = build_pipeline_render_args(&spec, &plan)?;

        let outcome = run_managed_ffmpeg(
            &guard,
            &deps.ffmpeg,
            &args,
            plan.final_duration_ms,
            &cancel,
            "口播一条龙任务已被取消",
            |pct| {
                ctx.reporter().report(
                    JobStage::Rendering,
                    rendering_percent(pct.clamp(0.0, 100.0) / 100.0),
                    "正在合并渲染成片...",
                );
            },
        )
        .await;

        match outcome {
            Ok(()) => {
                last_error = None;
                break;
            }
            // 取消必须立即上抛，绝不降级重试
            Err(error) if error.code == ErrorCode::TaskCancelled => return Err(error),
            Err(error) => {
                tracing::warn!(
                    code = error.code.as_str(),
                    encoder = %encoder,
                    detail = %error.detail,
                    "一条龙联合渲染失败，尝试下一个编码器"
                );
                last_error = Some(error);
            }
        }
    }

    if let Some(error) = last_error {
        return Err(error);
    }

    let output_size = tokio::fs::metadata(&output)
        .await
        .ok()
        .filter(|meta| meta.is_file() && meta.len() > 0)
        .map(|meta| meta.len());
    let Some(output_size) = output_size else {
        return Err(AppError::new(
            ErrorCode::EncodeFailed,
            format!("成片未生成有效文件：{}", output.display()),
        ));
    };

    ctx.reporter()
        .report(JobStage::Finalizing, 95.0, "正在收尾...");

    Ok(JobResult {
        job_id: ctx.job_id().to_string(),
        output_media_path: Some(path_arg(&output)),
        output_srt_path,
        output_txt_path,
        output_size_bytes: Some(output_size),
        final_duration_ms: plan.final_duration_ms,
        elapsed_ms: ctx.elapsed_ms(),
        subtitle_cues: cues,
    })
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::path::Path;

    use super::*;
    use crate::domain::{
        AsrEngineKind, CompressConfig, CompressPreset, CutConfig, CutSegment, SegmentKind,
        SubtitleConfig, SubtitleStyleId,
    };

    fn speech_segments(total_end_ms: u64) -> Vec<CutSegment> {
        vec![
            CutSegment {
                id: "s1".to_string(),
                start_ms: 0,
                end_ms: 1000,
                kind: SegmentKind::Speech,
                keep: true,
            },
            CutSegment {
                id: "s2".to_string(),
                start_ms: 1000,
                end_ms: 2000,
                kind: SegmentKind::Silence,
                keep: false,
            },
            CutSegment {
                id: "s3".to_string(),
                start_ms: 2000,
                end_ms: total_end_ms,
                kind: SegmentKind::Speech,
                keep: true,
            },
        ]
    }

    fn video_asset(duration_ms: u64) -> MediaAsset {
        MediaAsset {
            id: "asset-1".to_string(),
            source_path: "C:/tmp/in.mp4".to_string(),
            file_name: "in.mp4".to_string(),
            file_size_bytes: 1024,
            kind: MediaKind::Video,
            duration_ms,
            container: "mov,mp4".to_string(),
            video_codec: Some("h264".to_string()),
            audio_codec: Some("aac".to_string()),
            width: Some(1920),
            height: Some(1080),
            sample_rate: Some(48000),
            channels: Some(2),
            is_vfr: false,
            nominal_fps: Some(30.0),
            needs_proxy: false,
            preview_path: "C:/tmp/in.mp4".to_string(),
        }
    }

    fn audio_asset() -> MediaAsset {
        let mut asset = video_asset(4000);
        asset.kind = MediaKind::Audio;
        asset.video_codec = None;
        asset.width = None;
        asset.height = None;
        asset
    }

    fn base_request(segments: Vec<CutSegment>) -> TaskRequest {
        TaskRequest {
            job_id: "job-1".to_string(),
            asset_id: "asset-1".to_string(),
            output_dir: "C:/tmp/out".to_string(),
            output_base_name: "result".to_string(),
            cut: Some(CutConfig { segments }),
            subtitle: None,
            compress: None,
        }
    }

    fn subtitle_config(burn_in: bool) -> SubtitleConfig {
        SubtitleConfig {
            engine: AsrEngineKind::LocalSherpa,
            model_id: None,
            language: "zh".to_string(),
            export_srt: true,
            export_txt: false,
            burn_in,
            style_id: SubtitleStyleId::ClassicWhiteOutline,
        }
    }

    fn compress_config(preset: CompressPreset) -> CompressConfig {
        CompressConfig { preset }
    }

    fn render_spec<'a>(
        input: &'a Path,
        output: &'a Path,
        ass_path: Option<&'a Path>,
        fonts_dir: Option<&'a Path>,
    ) -> PipelineRenderSpec<'a> {
        PipelineRenderSpec {
            input,
            output,
            ass_path,
            fonts_dir,
            encoder: "libopenh264",
            cfr_args: &[],
        }
    }

    fn has_pair(args: &[String], first: &str, second: &str) -> bool {
        args.windows(2)
            .any(|window| window[0] == first && window[1] == second)
    }

    fn arg_value<'a>(args: &'a [String], flag: &str) -> &'a str {
        let index = args
            .iter()
            .position(|arg| arg == flag)
            .expect("flag must be present");
        &args[index + 1]
    }

    /// 把一个滤镜子句拆成（输入标签，输出标签）。
    ///
    /// 标签组只能连续出现在子句最前（输入）与最后（输出），滤镜表达式本身不含方括号。
    fn split_labels(clause: &str) -> (Vec<&str>, Vec<&str>) {
        let mut rest = clause;
        let mut inputs: Vec<&str> = Vec::new();
        while let Some(stripped) = rest.strip_prefix('[') {
            match stripped.find(']') {
                Some(end) => {
                    inputs.push(&stripped[..end]);
                    rest = &stripped[end + 1..];
                }
                None => break,
            }
        }
        let mut tail = rest;
        let mut outputs: Vec<&str> = Vec::new();
        while tail.ends_with(']') {
            match tail.rfind('[') {
                Some(open) => {
                    outputs.push(&tail[open + 1..tail.len() - 1]);
                    tail = &tail[..open];
                }
                None => break,
            }
        }
        outputs.reverse();
        (inputs, outputs)
    }

    fn long_scale_plan() -> PipelinePlan {
        let asset = video_asset(122_000);
        let mut request = base_request(speech_segments(122_000));
        request.subtitle = Some(subtitle_config(true));
        request.compress = Some(compress_config(CompressPreset::Wechat25MB));
        build_pipeline_plan(&request, &asset).expect("plan should build")
    }

    #[test]
    fn audio_and_render_concat_durations_match() {
        let asset = video_asset(4000);
        let request = base_request(speech_segments(3500));
        let plan = build_pipeline_plan(&request, &asset).expect("plan should build");

        assert_eq!(plan.render_concat.final_duration_ms, 2500);
        assert_eq!(plan.audio_concat.final_duration_ms, 2500);
        assert_eq!(
            plan.render_concat.final_duration_ms,
            plan.audio_concat.final_duration_ms
        );
        assert_eq!(plan.final_duration_ms, 2500);
    }

    #[test]
    fn audio_concat_has_no_video_branch() {
        let asset = video_asset(4000);
        let request = base_request(speech_segments(3500));
        let plan = build_pipeline_plan(&request, &asset).expect("plan should build");

        assert!(!plan.audio_concat.filter_complex.contains("[0:v]"));
        assert!(plan
            .audio_concat
            .filter_complex
            .contains("concat=n=2:v=0:a=1"));
    }

    #[test]
    fn clean_audio_args_pin_16k_mono_pcm() {
        let asset = video_asset(4000);
        let request = base_request(speech_segments(3500));
        let plan = build_pipeline_plan(&request, &asset).expect("plan should build");

        let args = build_clean_audio_args(
            Path::new("C:/tmp/in.mp4"),
            Path::new("C:/tmp/asr.wav"),
            &plan.audio_concat,
        );

        assert!(has_pair(&args, "-ar", "16000"));
        assert!(has_pair(&args, "-ac", "1"));
        assert!(has_pair(&args, "-c:a", "pcm_s16le"));
        assert!(has_pair(&args, "-map", "[aout]"));
        assert!(!has_pair(&args, "-c", "copy"));
        assert!(!args.iter().any(|arg| arg == "-c:v"));
    }

    #[test]
    fn render_args_are_single_pass() {
        let plan = long_scale_plan();
        let compress = plan.compress.as_ref().expect("compress plan present");
        assert!(
            compress.scale_filter.is_some(),
            "long clip should exercise the scale branch"
        );

        let spec = render_spec(
            Path::new("C:/tmp/in.mp4"),
            Path::new("C:/tmp/out.mp4"),
            Some(Path::new("C:/tmp/sub.ass")),
            Some(Path::new("C:/tmp/fonts")),
        );
        let args = build_pipeline_render_args(&spec, &plan).expect("args should build");

        assert_eq!(
            args.iter().filter(|arg| *arg == "-filter_complex").count(),
            1
        );
        assert!(!args.iter().any(|arg| arg == "-vf"));
        assert!(!has_pair(&args, "-c", "copy"));
    }

    #[test]
    fn render_args_labels_form_closed_chain() {
        let plan = long_scale_plan();
        let spec = render_spec(
            Path::new("C:/tmp/in.mp4"),
            Path::new("C:/tmp/out.mp4"),
            Some(Path::new("C:/tmp/sub.ass")),
            Some(Path::new("C:/tmp/fonts")),
        );
        let args = build_pipeline_render_args(&spec, &plan).expect("args should build");

        let filter_complex = arg_value(&args, "-filter_complex");
        let mut producers: HashMap<&str, usize> = HashMap::new();
        let mut consumers: HashMap<&str, usize> = HashMap::new();
        for clause in filter_complex.split(';') {
            let (inputs, outputs) = split_labels(clause);
            for label in inputs {
                *consumers.entry(label).or_insert(0) += 1;
            }
            for label in outputs {
                *producers.entry(label).or_insert(0) += 1;
            }
        }

        for (label, count) in &producers {
            assert_eq!(*count, 1, "label [{label}] produced {count} times");
        }
        for (label, count) in &consumers {
            if producers.contains_key(label) {
                assert_eq!(*count, 1, "label [{label}] consumed {count} times");
            }
        }

        // 被 -map 引用的两个标签都必须在滤镜图里被定义。
        let mapped_video = arg_value(&args, "-map").trim_matches(|c| c == '[' || c == ']');
        assert!(producers.contains_key(mapped_video));
        assert_eq!(mapped_video, "vscaled");
        assert!(producers.contains_key("aout"));
    }

    #[test]
    fn render_args_carry_compress_bitrate() {
        let plan = long_scale_plan();
        let spec = render_spec(
            Path::new("C:/tmp/in.mp4"),
            Path::new("C:/tmp/out.mp4"),
            Some(Path::new("C:/tmp/sub.ass")),
            Some(Path::new("C:/tmp/fonts")),
        );
        let args = build_pipeline_render_args(&spec, &plan).expect("args should build");

        let video_bps = plan.compress.as_ref().expect("compress").video_bps;
        let maxrate = u64::try_from(u128::from(video_bps) * 125 / 100).expect("fits u64");
        let bufsize = u64::try_from(u128::from(video_bps) * 2).expect("fits u64");

        assert_eq!(arg_value(&args, "-b:v"), video_bps.to_string());
        assert_eq!(arg_value(&args, "-maxrate"), maxrate.to_string());
        assert_eq!(arg_value(&args, "-bufsize"), bufsize.to_string());
    }

    #[test]
    fn render_args_without_compress_use_default_audio_bitrate() {
        let asset = video_asset(4000);
        let request = base_request(speech_segments(3500));
        let plan = build_pipeline_plan(&request, &asset).expect("plan should build");
        let spec = render_spec(
            Path::new("C:/tmp/in.mp4"),
            Path::new("C:/tmp/out.mp4"),
            None,
            None,
        );
        let args = build_pipeline_render_args(&spec, &plan).expect("args should build");

        assert!(!args.iter().any(|arg| arg == "-b:v"));
        assert!(!args.iter().any(|arg| arg == "-maxrate"));
        assert!(!args.iter().any(|arg| arg == "-bufsize"));
        assert!(has_pair(&args, "-b:a", "128000"));
    }

    #[test]
    fn render_args_skip_absent_filters() {
        let asset = video_asset(4000);
        let request = base_request(speech_segments(3500));
        let plan = build_pipeline_plan(&request, &asset).expect("plan should build");
        let spec = render_spec(
            Path::new("C:/tmp/in.mp4"),
            Path::new("C:/tmp/out.mp4"),
            None,
            None,
        );
        let args = build_pipeline_render_args(&spec, &plan).expect("args should build");

        assert_eq!(arg_value(&args, "-filter_complex"), plan.render_concat.filter_complex);
        assert_eq!(arg_value(&args, "-map"), "[vout]");
    }

    #[test]
    fn render_args_reject_audio_only_asset() {
        // 计划装配层：纯音频素材直接拒绝。
        let audio = audio_asset();
        let request = base_request(speech_segments(3500));
        match build_pipeline_plan(&request, &audio) {
            Ok(_) => panic!("audio-only asset must be rejected"),
            Err(error) => assert_eq!(error.code, ErrorCode::MediaUnsupported),
        }

        // 渲染参数层：即便拿到 has_video = false 的计划也必须拒绝，防绕过。
        let audio_concat =
            build_concat_plan(&speech_segments(3500), 4000, false).expect("audio concat");
        let plan = PipelinePlan {
            render_concat: audio_concat.clone(),
            audio_concat,
            final_duration_ms: 2500,
            compress: None,
            has_video: false,
            burn_in: false,
            export_srt: false,
            export_txt: false,
        };
        let spec = render_spec(
            Path::new("C:/tmp/in.mp4"),
            Path::new("C:/tmp/out.mp4"),
            None,
            None,
        );
        match build_pipeline_render_args(&spec, &plan) {
            Ok(_) => panic!("has_video = false plan must be rejected"),
            Err(error) => assert_eq!(error.code, ErrorCode::MediaUnsupported),
        }
    }

    #[test]
    fn rendering_percent_is_monotonic_and_clamped() {
        let approx = |value: f32, expected: f32| (value - expected).abs() < 1e-4;
        assert!(approx(rendering_percent(0.0), 50.0));
        assert!(approx(rendering_percent(1.0), 92.0));
        assert!(approx(rendering_percent(-1.0), 50.0));
        assert!(approx(rendering_percent(2.0), 92.0));

        let samples = [0.0_f32, 0.25, 0.5, 0.75, 1.0];
        for pair in samples.windows(2) {
            assert!(rendering_percent(pair[0]) < rendering_percent(pair[1]));
        }
    }

    // -----------------------------------------------------------------
    // 一条龙分派与执行器（M3-01b-2）
    // -----------------------------------------------------------------

    /// 空请求：三个模块全不携带。
    fn empty_request() -> TaskRequest {
        TaskRequest {
            job_id: "job-1".to_string(),
            asset_id: "asset-1".to_string(),
            output_dir: "C:/tmp/out".to_string(),
            output_base_name: "result".to_string(),
            cut: None,
            subtitle: None,
            compress: None,
        }
    }

    /// 两段保留共 2500ms（0~1000、2000~3500），中间 1000ms 为可切气口。
    fn two_keep_segments() -> Vec<CutSegment> {
        vec![
            CutSegment {
                id: "s1".to_string(),
                start_ms: 0,
                end_ms: 1000,
                kind: SegmentKind::Speech,
                keep: true,
            },
            CutSegment {
                id: "s2".to_string(),
                start_ms: 1000,
                end_ms: 2000,
                kind: SegmentKind::Silence,
                keep: false,
            },
            CutSegment {
                id: "s3".to_string(),
                start_ms: 2000,
                end_ms: 3500,
                kind: SegmentKind::Speech,
                keep: true,
            },
        ]
    }

    #[test]
    fn is_pipeline_request_requires_cut_plus_one() {
        // cut 单开：仍走单点气口切除
        let mut cut_only = empty_request();
        cut_only.cut = Some(CutConfig {
            segments: two_keep_segments(),
        });
        assert!(!is_pipeline_request(&cut_only));

        // cut + subtitle
        let mut cut_subtitle = cut_only.clone();
        cut_subtitle.subtitle = Some(subtitle_config(false));
        assert!(is_pipeline_request(&cut_subtitle));

        // cut + compress
        let mut cut_compress = cut_only.clone();
        cut_compress.compress = Some(compress_config(CompressPreset::Wechat25MB));
        assert!(is_pipeline_request(&cut_compress));

        // subtitle 单开
        let mut subtitle_only = empty_request();
        subtitle_only.subtitle = Some(subtitle_config(false));
        assert!(!is_pipeline_request(&subtitle_only));

        // compress 单开
        let mut compress_only = empty_request();
        compress_only.compress = Some(compress_config(CompressPreset::Wechat25MB));
        assert!(!is_pipeline_request(&compress_only));

        // 全空
        assert!(!is_pipeline_request(&empty_request()));
    }

    #[test]
    fn pipeline_plan_rejects_missing_cut() {
        let asset = video_asset(4000);
        let mut request = empty_request();
        request.subtitle = Some(subtitle_config(true));
        request.compress = Some(compress_config(CompressPreset::Wechat25MB));

        match build_pipeline_plan(&request, &asset) {
            Ok(_) => panic!("缺少 cut 的计划必须被拒绝"),
            Err(error) => assert_eq!(error.code, ErrorCode::InternalIoError),
        }
    }

    #[test]
    fn pipeline_compress_budget_uses_cut_duration() {
        let asset = video_asset(122_000);
        let mut request = empty_request();
        request.cut = Some(CutConfig {
            segments: two_keep_segments(),
        });
        request.compress = Some(compress_config(CompressPreset::Wechat25MB));

        let plan = build_pipeline_plan(&request, &asset).expect("plan should build");
        assert_eq!(plan.final_duration_ms, 2500, "保留 2 段共 2500ms");

        let width = asset.width.unwrap_or(0);
        let height = asset.height.unwrap_or(0);
        let from_cut = plan_compress(CompressPreset::Wechat25MB, 2500, width, height);
        let from_source = plan_compress(CompressPreset::Wechat25MB, 122_000, width, height);

        let compress = plan.compress.as_ref().expect("compress plan present");
        assert_eq!(compress.budget_bytes, from_cut.budget_bytes);
        // `budget_bytes` 与时长无关，真正的判别依据是码率：必须按切除后时长算。
        assert_eq!(compress.video_bps, from_cut.video_bps);
        assert_ne!(
            compress.video_bps, from_source.video_bps,
            "若用素材原时长计算，码率会明显偏低"
        );
        assert_ne!(*compress, from_source);
    }

    #[test]
    fn pipeline_burn_in_requires_ass_and_fonts() {
        let plan = long_scale_plan();
        assert!(plan.burn_in, "该夹具必须处于烧录分支");

        let spec = render_spec(
            Path::new("C:/tmp/in.mp4"),
            Path::new("C:/tmp/out.mp4"),
            None,
            Some(Path::new("C:/tmp/fonts")),
        );
        match build_pipeline_render_args(&spec, &plan) {
            Ok(_) => panic!("burn_in 但缺少 .ass 必须被拒绝"),
            Err(error) => assert_eq!(error.code, ErrorCode::InternalIoError),
        }
    }

    #[test]
    fn pipeline_render_expected_args_carry_cfr_args() {
        let plan = long_scale_plan();
        let cfr_args = vec!["-fps_mode".to_string(), "cfr".to_string()];
        let spec = PipelineRenderSpec {
            input: Path::new("C:/tmp/in.mp4"),
            output: Path::new("C:/tmp/out.mp4"),
            ass_path: Some(Path::new("C:/tmp/sub.ass")),
            fonts_dir: Some(Path::new("C:/tmp/fonts")),
            encoder: "libopenh264",
            cfr_args: &cfr_args,
        };
        let args = build_pipeline_render_args(&spec, &plan).expect("args should build");

        let progress_at = args
            .iter()
            .position(|arg| arg == "-progress")
            .expect("-progress 必须存在");
        for token in &cfr_args {
            let at = args
                .iter()
                .position(|arg| arg == token)
                .unwrap_or_else(|| panic!("缺少 CFR token：{token}"));
            assert!(at < progress_at, "CFR token {token} 必须位于 -progress 之前");
        }
    }

    #[test]
    fn pipeline_render_output_is_single_filter_complex_with_scale() {
        let plan = long_scale_plan();
        assert!(plan.burn_in && plan.compress.is_some());

        let spec = render_spec(
            Path::new("C:/tmp/in.mp4"),
            Path::new("C:/tmp/out.mp4"),
            Some(Path::new("C:/tmp/sub.ass")),
            Some(Path::new("C:/tmp/fonts")),
        );
        let args = build_pipeline_render_args(&spec, &plan).expect("args should build");

        assert_eq!(
            args.iter().filter(|arg| *arg == "-filter_complex").count(),
            1,
            "联合渲染必须只有一条 -filter_complex"
        );
        let filter_complex = arg_value(&args, "-filter_complex");
        assert!(filter_complex.contains("[vscaled]"));
        assert!(has_pair(&args, "-map", "[vscaled]"));
        assert!(!args.iter().any(|arg| arg == "-vf"));
    }
}
