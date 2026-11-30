//! 系统凭据常量与密钥脱敏辅助。
//!
//! 严格对齐 `docs/spec.md` 第 7.2 节：
//! 外部 Whisper API Key 唯一存储于
//! `keyring::Entry::new("com.voxtrim.app", "remote_whisper_api_key")`。
//!
//! 依赖方向：`secrets -> error`（单向）。本模块直接复用
//! [`crate::error::sanitize_detail`] 作为全局唯一的脱敏实现，
//! **严禁**重复实现第二份脱敏逻辑，也不得反向让 `error` 依赖 `secrets`
//! （否则构成循环依赖）。
//!
//! 真实 `keyring` crate 的读写封装由 `M1-03` 补齐。

use crate::error::sanitize_detail;

/// 系统凭据库中的服务名（与应用标识 `com.voxtrim.app` 保持一致）。
pub const KEYRING_SERVICE: &str = "com.voxtrim.app";

/// 系统凭据库中的账户名（外部 Whisper 兼容 API Key）。
pub const REMOTE_API_KEY_ACCOUNT: &str = "remote_whisper_api_key";

/// 掩码占位符。
const MASK: &str = "***";

/// 可安全展示的最短密钥字符数：短于此长度的密钥一律全掩码，避免泄露几乎全部内容。
const MIN_VISIBLE_CHARS: usize = 12;

/// 提示串首尾各自保留的字符数。
const HINT_EDGE_CHARS: usize = 4;

/// 生成可安全展示的密钥提示串（如 `sk-a***mnop` 或 `***`）。
///
/// 仅保留首尾各 4 个字符用于用户辨认「填的是哪把 Key」，中间全部掩码。
/// 过短的密钥、空字符串与纯空白一律返回纯掩码。
///
/// # 示例
///
/// ```text
/// mask_secret_hint("sk-abcdefghijklmnop") // "sk-a***mnop"
/// mask_secret_hint("short")               // "***"
/// mask_secret_hint("")                    // "***"
/// ```
#[must_use]
pub fn mask_secret_hint(secret: &str) -> String {
    let trimmed = secret.trim();
    // 按 `char` 而非字节切分，保证多字节字符不会被拦腰截断。
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() < MIN_VISIBLE_CHARS {
        return MASK.to_string();
    }

    let prefix: String = chars[..HINT_EDGE_CHARS].iter().collect();
    let suffix: String = chars[chars.len() - HINT_EDGE_CHARS..].iter().collect();
    format!("{prefix}{MASK}{suffix}")
}

/// 对任意文本执行凭据脱敏（`crate::error::sanitize_detail` 的语义化重导出）。
///
/// 供日志器与 `models` / `subtitle` 等模块以「凭据视角」调用，
/// 实际逻辑仍由 `error` 模块单点维护。
#[must_use]
pub fn redact(text: &str) -> String {
    sanitize_detail(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyring_constants_match_spec() {
        assert_eq!(KEYRING_SERVICE, "com.voxtrim.app");
        assert_eq!(REMOTE_API_KEY_ACCOUNT, "remote_whisper_api_key");
    }

    #[test]
    fn mask_hint_keeps_short_prefix_and_suffix() {
        let masked = mask_secret_hint("sk-abcdefghijklmnop");
        assert_eq!(masked, "sk-a***mnop");
        assert!(!masked.contains("efghijkl"), "中间部分必须被掩码：{masked}");
    }

    #[test]
    fn mask_hint_fully_masks_short_secret() {
        assert_eq!(mask_secret_hint("short"), "***");
        assert_eq!(mask_secret_hint(""), "***");
        assert_eq!(mask_secret_hint("   "), "***");
    }

    #[test]
    fn mask_hint_handles_multibyte_without_panic() {
        let masked = mask_secret_hint("密钥密钥密钥密钥密钥密钥");
        assert!(masked.contains("***"));
        // 只要不 panic 且不含完整原文即可
        assert!(!masked.contains("密钥密钥密钥密钥密钥密钥"));
    }

    #[test]
    fn redact_reuses_error_sanitizer() {
        let redacted = redact("Authorization: Bearer sk-live-SECRETVALUE9876");
        assert!(!redacted.contains("SECRETVALUE9876"));
        assert!(redacted.contains("***"));
        // 与 error::sanitize_detail 行为完全一致（单一实现）
        assert_eq!(
            redacted,
            crate::error::sanitize_detail("Authorization: Bearer sk-live-SECRETVALUE9876")
        );
    }

    #[test]
    fn redact_keeps_plain_text() {
        let text = "模型下载完成，SHA256 校验通过。";
        assert_eq!(redact(text), text);
    }
}
