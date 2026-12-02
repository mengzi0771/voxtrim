//! 「口播一条龙」联合渲染参数装配（`M3-01`）。
//!
//! 本模块是「口播一条龙」的**唯一**参数装配处：只做声明式 `ffmpeg` 参数生成，
//! 不执行任何子进程、不读写任何文件；实际执行器将在后续任务中接入。
//!
//! 三个纯函数分别产出：
//! * [`build_pipeline_plan`]：双 `concat` 计划 + 可选压缩计划的整体装配；
//! * [`build_clean_audio_args`]：供 ASR 使用的 16kHz 单声道 WAV 参数；
//! * [`build_pipeline_render_args`]：**单次**联合转码（拼接 + 可选烧录 + 可选压缩）参数。

use std::path::Path;

use crate::compress::{plan_compress, CompressPlan};
use crate::domain::{MediaAsset, MediaKind, TaskRequest};
use crate::error::{AppError, ErrorCode};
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
}
