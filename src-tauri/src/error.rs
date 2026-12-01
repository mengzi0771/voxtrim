//! 统一结构化错误体系（零内部依赖叶子模块）。
//!
//! 严格对齐 `docs/spec.md` 第 6.1 节：
//! * [`ErrorCode`] 1:1 覆盖全部 16 个机器可读错误码，序列化为 `SCREAMING_SNAKE_CASE`；
//! * [`AppError`] 序列化为 `camelCase`，含面向用户的中文提示与可脱敏的排障详情；
//! * [`sanitize_detail`] 为全局唯一的日志/详情脱敏实现（`secrets` 模块直接复用，
//!   避免出现第二份脱敏逻辑与本模块产生循环依赖）。
//!
//! 本模块不依赖 crate 内任何其他模块，亦不引入外部正则库（保持零新增依赖）。

use serde::{Deserialize, Serialize};
use std::fmt;

/// 机器可读错误码，序列化后与 `docs/spec.md` 第 6.1 节的字符串完全一致。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ErrorCode {
    /// 内置 Sidecar 或内置字体缺失/无执行权限。
    EnvBinaryMissing,
    /// 自检发现 FFmpeg 含 GPL 组件。
    EnvGplViolation,
    /// 输入文件不存在或已被移动。
    MediaNotFound,
    /// 不支持的后缀或容器格式。
    MediaUnsupported,
    /// `ffprobe` 解析失败或媒体头损坏。
    MediaCorrupted,
    /// 尝试切气口/提取字幕但视频无音轨。
    MediaNoAudioStream,
    /// 未下载所需的 VAD 或 ASR 模型。
    ModelMissing,
    /// 网络断开或镜像源超时。
    ModelDownloadFailed,
    /// 下载完成后 SHA256 校验失败。
    ModelChecksumMismatch,
    /// 单次本地或远程推理超过保护阈值。
    InferTimeout,
    /// 外部 Whisper API 返回 401/403。
    InferRemoteAuthFailed,
    /// 外部 Whisper API 返回 429 或配额不足。
    InferRemoteRateLimit,
    /// 硬件编码及兜底软编均失败。
    EncodeFailed,
    /// 已有任务运行中时发起新任务。
    TaskBusy,
    /// 用户主动触发取消。
    TaskCancelled,
    /// 磁盘已满、输出目录无写权限等 IO 错误。
    InternalIoError,
}

impl ErrorCode {
    /// 全部 16 个错误码，便于遍历做一致性断言。
    pub const ALL: [ErrorCode; 16] = [
        ErrorCode::EnvBinaryMissing,
        ErrorCode::EnvGplViolation,
        ErrorCode::MediaNotFound,
        ErrorCode::MediaUnsupported,
        ErrorCode::MediaCorrupted,
        ErrorCode::MediaNoAudioStream,
        ErrorCode::ModelMissing,
        ErrorCode::ModelDownloadFailed,
        ErrorCode::ModelChecksumMismatch,
        ErrorCode::InferTimeout,
        ErrorCode::InferRemoteAuthFailed,
        ErrorCode::InferRemoteRateLimit,
        ErrorCode::EncodeFailed,
        ErrorCode::TaskBusy,
        ErrorCode::TaskCancelled,
        ErrorCode::InternalIoError,
    ];

    /// 与 serde `SCREAMING_SNAKE_CASE` 序列化结果严格一致的静态字符串。
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            ErrorCode::EnvBinaryMissing => "ENV_BINARY_MISSING",
            ErrorCode::EnvGplViolation => "ENV_GPL_VIOLATION",
            ErrorCode::MediaNotFound => "MEDIA_NOT_FOUND",
            ErrorCode::MediaUnsupported => "MEDIA_UNSUPPORTED",
            ErrorCode::MediaCorrupted => "MEDIA_CORRUPTED",
            ErrorCode::MediaNoAudioStream => "MEDIA_NO_AUDIO_STREAM",
            ErrorCode::ModelMissing => "MODEL_MISSING",
            ErrorCode::ModelDownloadFailed => "MODEL_DOWNLOAD_FAILED",
            ErrorCode::ModelChecksumMismatch => "MODEL_CHECKSUM_MISMATCH",
            ErrorCode::InferTimeout => "INFER_TIMEOUT",
            ErrorCode::InferRemoteAuthFailed => "INFER_REMOTE_AUTH_FAILED",
            ErrorCode::InferRemoteRateLimit => "INFER_REMOTE_RATE_LIMIT",
            ErrorCode::EncodeFailed => "ENCODE_FAILED",
            ErrorCode::TaskBusy => "TASK_BUSY",
            ErrorCode::TaskCancelled => "TASK_CANCELLED",
            ErrorCode::InternalIoError => "INTERNAL_IO_ERROR",
        }
    }

    /// 是否适合直接向用户提供「重试」动作（对齐 `docs/spec.md` 第 6.1 节表格）。
    #[must_use]
    pub fn is_retryable(self) -> bool {
        match self {
            ErrorCode::ModelMissing
            | ErrorCode::ModelDownloadFailed
            | ErrorCode::ModelChecksumMismatch
            | ErrorCode::InferTimeout
            | ErrorCode::InferRemoteRateLimit
            | ErrorCode::EncodeFailed
            | ErrorCode::TaskBusy
            | ErrorCode::InternalIoError => true,
            ErrorCode::EnvBinaryMissing
            | ErrorCode::EnvGplViolation
            | ErrorCode::MediaNotFound
            | ErrorCode::MediaUnsupported
            | ErrorCode::MediaCorrupted
            | ErrorCode::MediaNoAudioStream
            | ErrorCode::InferRemoteAuthFailed
            | ErrorCode::TaskCancelled => false,
        }
    }

    /// 面向非专业用户的中文默认提示与操作建议（对齐 `docs/spec.md` 第 6.1 节模板）。
    #[must_use]
    pub fn default_user_message(self) -> &'static str {
        match self {
            ErrorCode::EnvBinaryMissing => "软件核心组件缺失或受损，请重新安装 VoxTrim。",
            ErrorCode::EnvGplViolation => {
                "检测到不合规的音视频组件构建，已停止运行以保障协议合规。"
            }
            ErrorCode::MediaNotFound => "找不到原文件，可能已被移动或删除，请重新拖入。",
            ErrorCode::MediaUnsupported => {
                "暂不支持该文件格式，请使用 MP4、MOV、MKV 或 MP3/M4A/WAV。"
            }
            ErrorCode::MediaCorrupted => {
                "文件已损坏或无法读取媒体信息，请尝试先用播放器修复后重试。"
            }
            ErrorCode::MediaNoAudioStream => "该视频不包含音频轨道，无法进行气口识别或字幕提取。",
            ErrorCode::ModelMissing => "尚未准备本地语音识别模型，请先前往“模型与设置”完成下载。",
            ErrorCode::ModelDownloadFailed => {
                "模型下载中断，已保留已下载进度，请检查网络或切换镜像源重试。"
            }
            ErrorCode::ModelChecksumMismatch => {
                "模型文件校验失败，可能下载不完整或源异常，请重新下载。"
            }
            ErrorCode::InferTimeout => "语音识别处理超时，建议关闭其他高负载应用或分段处理后重试。",
            ErrorCode::InferRemoteAuthFailed => {
                "外部 API 密钥无效或已过期，请在“模型与设置”中重新检查。"
            }
            ErrorCode::InferRemoteRateLimit => {
                "外部 API 请求受限或额度不足，请稍后重试或切换回本地模型。"
            }
            ErrorCode::EncodeFailed => "视频压制失败，请尝试切换导出路径或检查磁盘剩余空间。",
            ErrorCode::TaskBusy => "当前已有任务正在处理中，请等待完成或先取消当前任务。",
            ErrorCode::TaskCancelled => "任务已取消，临时文件已清理。",
            ErrorCode::InternalIoError => "无法写入输出文件，请检查目标文件夹权限与磁盘剩余空间。",
        }
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 脱敏占位符。
const MASK: &str = "***";

/// 判断字节是否属于凭据令牌字符集（ASCII）。
fn is_secret_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'+' | b'/' | b'=' | b'~')
}

/// 从 `start` 起扫描连续令牌字符，返回结束位置（独占）。
fn scan_token_end(bytes: &[u8], start: usize) -> usize {
    let mut index = start;
    while index < bytes.len() && is_secret_byte(bytes[index]) {
        index += 1;
    }
    index
}

/// 判断 `index` 处的匹配是否处于词首（前一字节不是字母数字，避免误伤 `task-runner`）。
fn is_word_start(bytes: &[u8], index: usize) -> bool {
    if index == 0 {
        return true;
    }
    match bytes.get(index - 1) {
        Some(previous) => !previous.is_ascii_alphanumeric(),
        None => true,
    }
}

/// 跳过行内空白。
fn skip_blanks(bytes: &[u8], start: usize) -> usize {
    let mut index = start;
    while index < bytes.len() && (bytes[index] == b' ' || bytes[index] == b'\t') {
        index += 1;
    }
    index
}

/// 收集需要被替换为掩码的字节区间。
fn collect_secret_ranges(input: &str, lower: &str) -> Vec<(usize, usize)> {
    let source = input.as_bytes();
    let probe = lower.as_bytes();
    let mut ranges: Vec<(usize, usize)> = Vec::new();

    // 1) `Bearer <token>`（大小写不敏感）
    for (index, _) in lower.match_indices("bearer") {
        if !is_word_start(probe, index) {
            continue;
        }
        let after = index + "bearer".len();
        let token_start = skip_blanks(probe, after);
        let token_end = scan_token_end(source, token_start);
        if token_end > token_start {
            ranges.push((token_start, token_end));
        }
    }

    // 2) `sk-<token>`（大小写不敏感，含 `sk-proj-...` 等派生形态）
    for (index, _) in lower.match_indices("sk-") {
        if !is_word_start(probe, index) {
            continue;
        }
        let token_start = index + "sk-".len();
        let token_end = scan_token_end(source, token_start);
        if token_end > token_start {
            ranges.push((token_start, token_end));
        }
    }

    // 3) `api_key=<token>` / `api-key: <token>` / `apikey=<token>`
    for pattern in ["api_key", "api-key", "apikey"] {
        for (index, _) in lower.match_indices(pattern) {
            if !is_word_start(probe, index) {
                continue;
            }
            let mut cursor = skip_blanks(probe, index + pattern.len());
            match probe.get(cursor) {
                Some(b'=') | Some(b':') => cursor += 1,
                _ => continue,
            }
            cursor = skip_blanks(probe, cursor);
            // 允许被引号包裹的值
            while matches!(probe.get(cursor), Some(b'"') | Some(b'\'')) {
                cursor += 1;
            }
            let token_end = scan_token_end(source, cursor);
            if token_end > cursor {
                ranges.push((cursor, token_end));
            }
        }
    }

    ranges
}

/// 合并重叠区间，保证重建文本时不会因区间嵌套而重复替换。
fn merge_ranges(mut ranges: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    if ranges.is_empty() {
        return ranges;
    }
    ranges.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(ranges.len());
    for (start, end) in ranges {
        match merged.last_mut() {
            Some(last) if start <= last.1 => {
                if end > last.1 {
                    last.1 = end;
                }
            }
            _ => merged.push((start, end)),
        }
    }
    merged
}

/// 对任意文本做凭据脱敏，自动掩码 `Bearer <token>`、`sk-<token>`、`api_key=<token>`。
///
/// 该函数是全局唯一的脱敏实现：`AppError` 构造、日志输出与 `secrets` 模块均复用它。
/// 普通文本（不含上述特征片段）原样返回，不做任何改写。
#[must_use]
pub fn sanitize_detail(input: &str) -> String {
    // `to_ascii_lowercase` 仅改写 ASCII 字母，字节长度与非 ASCII 内容保持不变，
    // 因此可安全地把小写副本上的匹配位置映射回原始字符串的字节偏移。
    let lower = input.to_ascii_lowercase();
    let ranges = merge_ranges(collect_secret_ranges(input, &lower));
    if ranges.is_empty() {
        return input.to_string();
    }

    let mut output = String::with_capacity(input.len());
    let mut cursor = 0usize;
    for (start, end) in ranges {
        // 扫描位置均落在 ASCII 字节边界上，切片天然安全。
        output.push_str(&input[cursor..start]);
        output.push_str(MASK);
        cursor = end;
    }
    output.push_str(&input[cursor..]);
    output
}

/// 统一结构化错误，跨 Tauri IPC 边界以 `camelCase` 序列化。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppError {
    /// 机器可读错误码。
    pub code: ErrorCode,
    /// 面向非专业用户的中文清晰说明与操作建议。
    pub user_message: String,
    /// 已脱敏的底层上下文，仅用于日志与排障复制。
    pub detail: String,
    /// 是否可重试。
    pub retryable: bool,
}

impl AppError {
    /// 以错误码的默认中文提示与默认可重试策略构造错误，`detail` 强制自动脱敏。
    #[must_use]
    pub fn new(code: ErrorCode, detail: impl Into<String>) -> Self {
        Self {
            code,
            user_message: code.default_user_message().to_string(),
            detail: sanitize_detail(&detail.into()),
            retryable: code.is_retryable(),
        }
    }

    /// 使用自定义用户提示构造错误，`detail` 同样强制自动脱敏。
    #[must_use]
    pub fn with_message(
        code: ErrorCode,
        user_message: impl Into<String>,
        detail: impl Into<String>,
    ) -> Self {
        Self {
            code,
            user_message: user_message.into(),
            detail: sanitize_detail(&detail.into()),
            retryable: code.is_retryable(),
        }
    }
}

impl fmt::Display for AppError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "[{}] {} | detail: {}",
            self.code.as_str(),
            self.user_message,
            self.detail
        )
    }
}

impl std::error::Error for AppError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_code_serde_matches_as_str() {
        for code in ErrorCode::ALL {
            let json = serde_json::to_string(&code).expect("ErrorCode 应可序列化");
            assert_eq!(
                json,
                format!("\"{}\"", code.as_str()),
                "ErrorCode {code:?} 的 serde 输出必须与 as_str() 一致"
            );
        }
    }

    #[test]
    fn error_code_covers_all_sixteen_codes() {
        assert_eq!(
            ErrorCode::ALL.len(),
            16,
            "必须 1:1 覆盖 spec 第 6.1 节 16 个错误码"
        );
    }

    #[test]
    fn error_code_retryable_matches_spec_table() {
        // spec 表格中 retryable = true 的 8 个错误码
        for code in [
            ErrorCode::ModelMissing,
            ErrorCode::ModelDownloadFailed,
            ErrorCode::ModelChecksumMismatch,
            ErrorCode::InferTimeout,
            ErrorCode::InferRemoteRateLimit,
            ErrorCode::EncodeFailed,
            ErrorCode::TaskBusy,
            ErrorCode::InternalIoError,
        ] {
            assert!(code.is_retryable(), "{code:?} 在 spec 中应为可重试");
        }
        // spec 表格中 retryable = false 的 8 个错误码
        for code in [
            ErrorCode::EnvBinaryMissing,
            ErrorCode::EnvGplViolation,
            ErrorCode::MediaNotFound,
            ErrorCode::MediaUnsupported,
            ErrorCode::MediaCorrupted,
            ErrorCode::MediaNoAudioStream,
            ErrorCode::InferRemoteAuthFailed,
            ErrorCode::TaskCancelled,
        ] {
            assert!(!code.is_retryable(), "{code:?} 在 spec 中应为不可重试");
        }
    }

    #[test]
    fn sanitize_masks_bearer_token() {
        let raw = "HTTP 401 from upstream: Authorization: Bearer eyJhbGciOiJIUzI1NiJ9.payload.sig";
        let sanitized = sanitize_detail(raw);
        assert!(
            !sanitized.contains("eyJhbGciOiJIUzI1NiJ9"),
            "原始 token 不得残留：{sanitized}"
        );
        assert!(
            sanitized.contains("Bearer ***"),
            "应保留 Bearer 前缀并掩码：{sanitized}"
        );
        assert!(
            sanitized.contains("HTTP 401 from upstream"),
            "普通文本不得受损：{sanitized}"
        );
    }

    #[test]
    fn sanitize_bearer_is_case_insensitive() {
        let sanitized = sanitize_detail("authorization: bearer sk-abc123def456ghi789");
        assert!(
            !sanitized.contains("abc123def456ghi789"),
            "大小写变体同样必须脱敏：{sanitized}"
        );
        assert!(sanitized.contains("***"));
    }

    #[test]
    fn sanitize_masks_sk_key() {
        let raw = "openai client init failed: key=sk-proj-9fA8bC7dE6fG5hI4jK3l";
        let sanitized = sanitize_detail(raw);
        assert!(
            !sanitized.contains("9fA8bC7dE6fG5hI4jK3l"),
            "sk- 密钥不得残留：{sanitized}"
        );
        assert!(
            sanitized.contains("sk-***"),
            "应保留 sk- 前缀并掩码：{sanitized}"
        );
    }

    #[test]
    fn sanitize_masks_api_key_assignment() {
        let sanitized =
            sanitize_detail("request failed url=https://api.example.com?api_key=TOPSECRETVALUE123");
        assert!(
            !sanitized.contains("TOPSECRETVALUE123"),
            "api_key 值不得残留：{sanitized}"
        );
        assert!(
            sanitized.contains("api_key=***"),
            "应保留键名并掩码：{sanitized}"
        );
    }

    #[test]
    fn sanitize_keeps_ordinary_text_intact() {
        let raw = "ffmpeg 转码失败：任务坐标 task-runner 阶段 Rendering，耗时 1234 ms。";
        assert_eq!(sanitize_detail(raw), raw, "不含凭据的普通文本必须原样保留");
    }

    #[test]
    fn app_error_serializes_camel_case_and_screaming_code() {
        let error = AppError::new(
            ErrorCode::EnvGplViolation,
            "ffmpeg -version 含 --enable-gpl",
        );
        let value: serde_json::Value =
            serde_json::to_value(&error).expect("AppError 应可序列化为 JSON");

        assert_eq!(
            value["code"], "ENV_GPL_VIOLATION",
            "code 必须为 SCREAMING_SNAKE_CASE"
        );
        assert_eq!(
            value["userMessage"],
            "检测到不合规的音视频组件构建，已停止运行以保障协议合规。"
        );
        assert_eq!(value["retryable"], false);
        assert!(
            value.get("user_message").is_none(),
            "不得出现 snake_case 键名"
        );
    }

    #[test]
    fn app_error_auto_sanitizes_detail_on_construction() {
        let error = AppError::new(
            ErrorCode::InferRemoteAuthFailed,
            "POST /v1/audio/transcriptions Authorization: Bearer sk-live-REALKEY0123456789",
        );
        assert!(
            !error.detail.contains("REALKEY0123456789"),
            "构造时必须自动脱敏：{}",
            error.detail
        );
        assert!(error.detail.contains("***"));
        assert!(!error.retryable);
    }

    #[test]
    fn app_error_with_message_keeps_custom_message_and_sanitizes() {
        let error = AppError::with_message(
            ErrorCode::ModelMissing,
            "请先下载模型。",
            "lookup failed for api_key=PLAINTEXTVALUE",
        );
        assert_eq!(error.user_message, "请先下载模型。");
        assert!(!error.detail.contains("PLAINTEXTVALUE"));
        assert!(error.retryable);
    }

    #[test]
    fn app_error_display_contains_code_and_message() {
        let error = AppError::new(ErrorCode::TaskCancelled, "user pressed cancel");
        let rendered = error.to_string();
        assert!(rendered.contains("TASK_CANCELLED"));
        assert!(rendered.contains("任务已取消，临时文件已清理。"));
    }
}
