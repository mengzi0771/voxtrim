//! 核心领域数据契约与 IPC 数据结构（Rust ↔ TypeScript 1:1 对齐）。
//!
//! 严格对齐 `docs/spec.md` 第 2.1 / 2.2 / 2.3 节与第 3.1 / 3.2 节：
//! * 所有跨 IPC 边界的结构体与枚举统一标注 `#[serde(rename_all = "camelCase")]`；
//! * 时间基准统一为整数毫秒 `u64`（TypeScript 侧 `number`），禁止使用浮点秒数。
//!
//! 本模块仅承载纯数据结构，不含任何业务逻辑、OS 路径或环境变量读取。

use serde::{Deserialize, Serialize};

use crate::error::AppError;

// ---------------------------------------------------------------------------
// 2.1 媒体资产与片段结构
// ---------------------------------------------------------------------------

/// 媒体类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MediaKind {
    /// 含视频轨的媒体。
    Video,
    /// 纯音频媒体。
    Audio,
}

/// 一次导入/探测后的媒体资产快照。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaAsset {
    /// UUID v4，对应本次导入/探测工作区标识。
    pub id: String,
    /// 原始文件绝对路径。
    pub source_path: String,
    /// 文件名（含扩展名）。
    pub file_name: String,
    /// 文件字节数。
    pub file_size_bytes: u64,
    /// 媒体类型。
    pub kind: MediaKind,
    /// 媒体总时长（毫秒）。
    pub duration_ms: u64,
    /// `ffprobe` 的 `format_name`，如 `"mov,mp4,m4a..."` / `"matroska,webm"`。
    pub container: String,
    /// 视频编码，如 `"h264"` / `"hevc"` / `"av1"`。
    pub video_codec: Option<String>,
    /// 音频编码，如 `"aac"` / `"mp3"` / `"opus"`。
    pub audio_codec: Option<String>,
    /// 视频宽度（像素）。
    pub width: Option<u32>,
    /// 视频高度（像素）。
    pub height: Option<u32>,
    /// 音频采样率（Hz）。
    pub sample_rate: Option<u32>,
    /// 音频声道数。
    pub channels: Option<u8>,
    /// 是否判定为可变帧率（VFR）。
    pub is_vfr: bool,
    /// 归一化目标参考帧率，如 `30.0` / `60.0`。
    pub nominal_fps: Option<f64>,
    /// 是否因容器/编码不兼容而额外生成了预览代理。
    pub needs_proxy: bool,
    /// 前端 `<video>` / `<audio>` 实际播放路径（兼容素材即等于 `source_path`）。
    pub preview_path: String,
}

/// 片段类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SegmentKind {
    /// 语音片段。
    Speech,
    /// 静音/气口片段。
    Silence,
}

/// 气口切除的单个时间片段。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CutSegment {
    /// 片段标识。
    pub id: String,
    /// 起始时间（毫秒）。
    pub start_ms: u64,
    /// 结束时间（毫秒）。
    pub end_ms: u64,
    /// 片段类型。
    pub kind: SegmentKind,
    /// `true` = 保留至成片；`false` = 将被切除（默认 `Speech = true`、`Silence = false`）。
    pub keep: bool,
}

/// 单条字幕。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubtitleCue {
    /// 从 1 开始递增（匹配 SRT 规范）。
    pub index: u32,
    /// 起始时间（毫秒）。
    pub start_ms: u64,
    /// 结束时间（毫秒）。
    pub end_ms: u64,
    /// 字幕文本。
    pub text: String,
}

// ---------------------------------------------------------------------------
// 2.2 任务入参（单点 & 一条龙统一契约）
// ---------------------------------------------------------------------------

/// 气口切除保守度预设。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CutConservatism {
    /// 保守：仅切超长明显停顿。
    Conservative,
    /// 均衡（默认）。
    Balanced,
    /// 紧凑：高密度口播。
    Tight,
}

/// VAD 检测参数。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CutDetectConfig {
    /// 保守度预设。
    pub conservatism: CutConservatism,
    /// 有效人声最短时长（毫秒），默认 `250`；过短杂音不视为有效人声。
    pub min_speech_ms: u64,
    /// 相邻语音合并间隔阈值（毫秒），默认 `300`；小于此值的间隔自动合并。
    pub merge_gap_ms: u64,
}

/// 用户在卡片界面确认/恢复后的最终片段列表。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CutConfig {
    /// 最终片段列表。
    pub segments: Vec<CutSegment>,
}

/// ASR 引擎类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AsrEngineKind {
    /// 默认：本地 `sherpa-onnx`（SenseVoice / Whisper ONNX）。
    LocalSherpa,
    /// 可选兜底：外部 Whisper 兼容 API。
    RemoteWhisper,
}

/// 硬字幕样式标识（首版严格限定 2 套）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SubtitleStyleId {
    /// 默认：白字黑描边微阴影（1080p 下字号自适应）。
    ClassicWhiteOutline,
    /// 备选：半透明深底白字（适合浅色杂乱背景）。
    SoftBoxDark,
}

/// 字幕提取与烧录参数。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubtitleConfig {
    /// 识别引擎。
    pub engine: AsrEngineKind,
    /// 本地模式指定的模型 ID；`None` 时使用已配置的默认模型。
    pub model_id: Option<String>,
    /// 语种，默认 `"auto"` / `"zh"`。
    pub language: String,
    /// 是否导出 `.srt`。
    pub export_srt: bool,
    /// 是否导出 `.txt`。
    pub export_txt: bool,
    /// 是否烧录硬字幕（仅 `Video` 有效，`Audio` 输入自动忽略）。
    pub burn_in: bool,
    /// 硬字幕样式。
    pub style_id: SubtitleStyleId,
}

/// 目标体积压缩预设。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CompressPreset {
    /// 原画/高画质直出（仅在需要切气口/烧录字幕时按高码率标准重编码）。
    Original,
    /// 目标体积 `< 25 MB`（按 22.5 MiB 安全预算计算）。
    Wechat25MB,
    /// 目标体积 `< 100 MB`（按 90 MiB 安全预算计算）。
    Social100MB,
}

/// 压缩参数。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompressConfig {
    /// 压缩预设。
    pub preset: CompressPreset,
}

/// 统一任务入参，单点与「口播一条龙」共用同一契约。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskRequest {
    /// 作业标识。
    pub job_id: String,
    /// 素材标识。
    pub asset_id: String,
    /// 导出目录绝对路径。
    pub output_dir: String,
    /// 导出文件前缀（不含扩展名）。
    pub output_base_name: String,
    /// `Some` 表示执行气口切除。
    pub cut: Option<CutConfig>,
    /// `Some` 表示执行字幕提取（及可选烧录）。
    pub subtitle: Option<SubtitleConfig>,
    /// `Some` 表示执行压缩策略（一条龙与单点压缩必传）。
    pub compress: Option<CompressConfig>,
}

// ---------------------------------------------------------------------------
// 2.3 管线执行流与进度/结果契约
// ---------------------------------------------------------------------------

/// 作业阶段，用于进度推流与全局百分比映射。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum JobStage {
    /// 媒体探测。
    Probing,
    /// 提取 16kHz WAV / 生成 Proxy / 按需 VFR 归一化。
    PreparingMedia,
    /// VAD 气口检测。
    DetectingVad,
    /// 语音识别。
    Transcribing,
    /// 单次合并转码（片段拼接 + 可选 ASS 硬字幕 + 可选目标体积压缩）。
    Rendering,
    /// 收尾落盘与目录清理。
    Finalizing,
}

/// 作业进度（`voxtrim://job-progress` 事件负载）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobProgress {
    /// 作业标识。
    pub job_id: String,
    /// 当前阶段。
    pub stage: JobStage,
    /// 全局进度百分比，取值 `0.0..=100.0`。
    pub percent: f32,
    /// 预计剩余秒数；未知时为 `None`。
    pub eta_seconds: Option<u64>,
    /// 面向用户的中文简短状态。
    pub message: String,
}

/// 作业成功结果（`voxtrim://job-finished` 事件负载）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobResult {
    /// 作业标识。
    pub job_id: String,
    /// 成片输出路径。
    pub output_media_path: Option<String>,
    /// `.srt` 输出路径。
    pub output_srt_path: Option<String>,
    /// `.txt` 输出路径。
    pub output_txt_path: Option<String>,
    /// 成片字节数。
    pub output_size_bytes: Option<u64>,
    /// 成片总时长（毫秒）。
    pub final_duration_ms: u64,
    /// 作业总耗时（毫秒）。
    pub elapsed_ms: u64,
    /// 供前端展示结果摘要的字幕条目。
    pub subtitle_cues: Vec<SubtitleCue>,
}

// ---------------------------------------------------------------------------
// 3.1 / 3.2 IPC 契约补充结构
// ---------------------------------------------------------------------------

/// 启动自检报告（`check_environment` 返回值，对齐 `docs/spec.md` 第 4.2 节）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvironmentReport {
    /// 内置 `ffmpeg` 是否可用。
    pub ffmpeg_ready: bool,
    /// 内置 `ffprobe` 是否可用。
    pub ffprobe_ready: bool,
    /// 是否检测到 GPL 传染组件（为 `true` 时必须阻断任何音视频导出）。
    pub gpl_violation: bool,
    /// `libass`（`ass` 滤镜）是否可用。
    pub libass_ready: bool,
    /// `libopenh264` 软编兜底是否可用。
    pub openh264_ready: bool,
    /// 随包内置 OFL 中文字体是否存在。
    pub bundled_font_ready: bool,
    /// 可用的硬件编码器名称，如 `"h264_mf"` / `"h264_videotoolbox"`。
    pub hw_encoder: Option<String>,
    /// `sherpa-onnx` VAD CLI 是否可用。
    pub vad_binary_ready: bool,
    /// `sherpa-onnx` 离线 ASR CLI 是否可用。
    pub asr_binary_ready: bool,
    /// 面向用户的待处理问题清单（已本地化中文描述）。
    pub issues: Vec<String>,
}

/// 单个模型的本地状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ModelState {
    /// 尚未下载。
    NotDownloaded,
    /// 下载中。
    Downloading,
    /// 已就绪（SHA256 校验通过）。
    Ready,
    /// 校验失败。
    ChecksumFailed,
}

/// 模型清单中的单项状态（`list_models` 返回值）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelStatus {
    /// 模型标识，如 `"silero-vad-v5"`。
    pub model_id: String,
    /// 面向用户展示的名称。
    pub display_name: String,
    /// 当前本地状态。
    pub state: ModelState,
    /// 已占用磁盘字节数；未下载时为 `None`。
    pub installed_bytes: Option<u64>,
    /// 清单声明的完整字节数。
    pub expected_bytes: u64,
}

/// 模型下载进度（`voxtrim://model-progress` 事件负载）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelDownloadProgress {
    /// 模型标识。
    pub model_id: String,
    /// 当前状态。
    pub state: ModelState,
    /// 已下载字节数。
    pub downloaded_bytes: u64,
    /// 总字节数。
    pub total_bytes: u64,
    /// 百分比，取值 `0.0..=100.0`。
    pub percent: f32,
}

/// 作业失败事件负载（`voxtrim://job-failed`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobFailedEvent {
    /// 作业标识。
    pub job_id: String,
    /// 结构化错误（`detail` 已脱敏）。
    pub error: AppError,
}

/// 作业取消事件负载（`voxtrim://job-cancelled`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobCancelledEvent {
    /// 作业标识。
    pub job_id: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    fn sample_asset() -> MediaAsset {
        MediaAsset {
            id: "asset-0001".to_string(),
            source_path: "D:/samples/cfr_speech_short.mp4".to_string(),
            file_name: "cfr_speech_short.mp4".to_string(),
            file_size_bytes: 8_734_208,
            kind: MediaKind::Video,
            duration_ms: 62_400,
            container: "mov,mp4,m4a,3gp,3g2,mj2".to_string(),
            video_codec: Some("h264".to_string()),
            audio_codec: Some("aac".to_string()),
            width: Some(1920),
            height: Some(1080),
            sample_rate: Some(48_000),
            channels: Some(2),
            is_vfr: false,
            nominal_fps: Some(30.0),
            needs_proxy: false,
            preview_path: "D:/samples/cfr_speech_short.mp4".to_string(),
        }
    }

    fn sample_request() -> TaskRequest {
        TaskRequest {
            job_id: "job-0001".to_string(),
            asset_id: "asset-0001".to_string(),
            output_dir: "D:/out".to_string(),
            output_base_name: "cfr_speech_short_clean".to_string(),
            cut: Some(CutConfig {
                segments: vec![
                    CutSegment {
                        id: "seg-1".to_string(),
                        start_ms: 0,
                        end_ms: 3200,
                        kind: SegmentKind::Speech,
                        keep: true,
                    },
                    CutSegment {
                        id: "seg-2".to_string(),
                        start_ms: 3200,
                        end_ms: 4300,
                        kind: SegmentKind::Silence,
                        keep: false,
                    },
                ],
            }),
            subtitle: Some(SubtitleConfig {
                engine: AsrEngineKind::LocalSherpa,
                model_id: None,
                language: "auto".to_string(),
                export_srt: true,
                export_txt: true,
                burn_in: true,
                style_id: SubtitleStyleId::ClassicWhiteOutline,
            }),
            compress: Some(CompressConfig {
                preset: CompressPreset::Wechat25MB,
            }),
        }
    }

    #[test]
    fn media_asset_json_keys_are_camel_case() {
        let value: Value =
            serde_json::to_value(sample_asset()).expect("MediaAsset 应可序列化为 JSON");

        assert_eq!(value["sourcePath"], "D:/samples/cfr_speech_short.mp4");
        assert_eq!(value["fileSizeBytes"], json!(8_734_208_u64));
        assert_eq!(value["fileName"], "cfr_speech_short.mp4");
        assert_eq!(value["durationMs"], json!(62_400_u64));
        assert_eq!(value["isVfr"], false);
        assert_eq!(value["previewPath"], "D:/samples/cfr_speech_short.mp4");
        assert_eq!(value["kind"], "video", "枚举需按 camelCase 序列化");

        assert!(
            value.get("source_path").is_none(),
            "不得出现 snake_case 键名"
        );
        assert!(value.get("file_size_bytes").is_none());
    }

    #[test]
    fn media_asset_roundtrip_preserves_all_fields() {
        let asset = sample_asset();
        let json = serde_json::to_string(&asset).expect("应可序列化");
        let restored: MediaAsset = serde_json::from_str(&json).expect("应可反序列化");
        assert_eq!(restored, asset);
    }

    #[test]
    fn task_request_json_keys_and_roundtrip() {
        let request = sample_request();
        let value: Value = serde_json::to_value(&request).expect("TaskRequest 应可序列化");

        assert_eq!(value["jobId"], "job-0001");
        assert_eq!(value["assetId"], "asset-0001");
        assert_eq!(value["outputDir"], "D:/out");
        assert_eq!(value["outputBaseName"], "cfr_speech_short_clean");
        assert_eq!(value["compress"]["preset"], "wechat25MB");
        assert_eq!(value["cut"]["segments"][1]["kind"], "silence");
        assert_eq!(value["subtitle"]["styleId"], "classicWhiteOutline");
        assert_eq!(value["subtitle"]["engine"], "localSherpa");

        assert!(
            value.get("output_base_name").is_none(),
            "不得出现 snake_case 键名"
        );

        let json = serde_json::to_string(&request).expect("应可序列化");
        let restored: TaskRequest = serde_json::from_str(&json).expect("应可反序列化");
        assert_eq!(restored, request);
    }

    #[test]
    fn job_progress_json_keys_and_roundtrip() {
        let progress = JobProgress {
            job_id: "job-0001".to_string(),
            stage: JobStage::Rendering,
            percent: 42.5,
            eta_seconds: Some(18),
            message: "正在压制成片并烧录字幕...".to_string(),
        };

        let value: Value = serde_json::to_value(&progress).expect("JobProgress 应可序列化");
        assert_eq!(value["jobId"], "job-0001");
        assert_eq!(value["stage"], "rendering");
        assert_eq!(value["etaSeconds"], json!(18_u64));
        assert_eq!(value["message"], "正在压制成片并烧录字幕...");
        assert!(value.get("job_id").is_none(), "不得出现 snake_case 键名");
        assert!(value.get("eta_seconds").is_none());

        let json = serde_json::to_string(&progress).expect("应可序列化");
        let restored: JobProgress = serde_json::from_str(&json).expect("应可反序列化");
        assert_eq!(restored, progress);
    }

    #[test]
    fn job_result_roundtrip() {
        let result = JobResult {
            job_id: "job-0001".to_string(),
            output_media_path: Some("D:/out/final.mp4".to_string()),
            output_srt_path: Some("D:/out/final.srt".to_string()),
            output_txt_path: None,
            output_size_bytes: Some(23_000_000),
            final_duration_ms: 58_200,
            elapsed_ms: 91_400,
            subtitle_cues: vec![SubtitleCue {
                index: 1,
                start_ms: 0,
                end_ms: 1800,
                text: "大家好，我是主播。".to_string(),
            }],
        };
        let json = serde_json::to_string(&result).expect("应可序列化");
        let restored: JobResult = serde_json::from_str(&json).expect("应可反序列化");
        assert_eq!(restored, result);
    }

    #[test]
    fn environment_report_json_keys() {
        let report = EnvironmentReport {
            ffmpeg_ready: true,
            ffprobe_ready: true,
            gpl_violation: false,
            libass_ready: true,
            openh264_ready: true,
            bundled_font_ready: true,
            hw_encoder: Some("h264_mf".to_string()),
            vad_binary_ready: true,
            asr_binary_ready: false,
            issues: vec!["缺少本地语音识别模型".to_string()],
        };
        let value: Value = serde_json::to_value(&report).expect("应可序列化");
        assert_eq!(value["ffmpegReady"], true);
        assert_eq!(value["gplViolation"], false);
        assert_eq!(value["hwEncoder"], "h264_mf");
        assert_eq!(value["asrBinaryReady"], false);
        assert!(value.get("ffmpeg_ready").is_none());

        let json = serde_json::to_string(&report).expect("应可序列化");
        let restored: EnvironmentReport = serde_json::from_str(&json).expect("应可反序列化");
        assert_eq!(restored, report);
    }

    #[test]
    fn model_state_serializes_camel_case() {
        assert_eq!(
            serde_json::to_string(&ModelState::NotDownloaded).expect("应可序列化"),
            "\"notDownloaded\""
        );
        assert_eq!(
            serde_json::to_string(&ModelState::ChecksumFailed).expect("应可序列化"),
            "\"checksumFailed\""
        );
    }

    #[test]
    fn job_failed_event_carries_app_error_camel_case() {
        let event = JobFailedEvent {
            job_id: "job-0001".to_string(),
            error: AppError::new(crate::error::ErrorCode::EncodeFailed, "h264_mf 初始化失败"),
        };
        let value: Value = serde_json::to_value(&event).expect("应可序列化");
        assert_eq!(value["jobId"], "job-0001");
        assert_eq!(value["error"]["code"], "ENCODE_FAILED");
        assert_eq!(value["error"]["retryable"], true);
    }
}
