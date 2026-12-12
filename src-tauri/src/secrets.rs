//! 系统凭据读写封装与密钥脱敏辅助。
//!
//! 严格对齐 `docs/spec.md` 第 7.2 节：
//! 外部 Whisper API Key 唯一存储于
//! `keyring::Entry::new("com.voxtrim.desktop", "remote_whisper_api_key")`
//! （Windows Credential Manager / macOS Keychain），**严禁**明文落盘。
//!
//! 依赖方向：`secrets -> error`（单向）。本模块直接复用
//! [`crate::error::sanitize_detail`] 作为全局唯一的脱敏实现，
//! **严禁**重复实现第二份脱敏逻辑，也不得反向让 `error` 依赖 `secrets`
//! （否则构成循环依赖）。

use keyring::Entry;

use crate::config_store::AppSettings;
use crate::error::{sanitize_detail, AppError, ErrorCode};

/// 系统凭据库中的服务名（与应用标识 `com.voxtrim.desktop` 保持一致）。
pub const KEYRING_SERVICE: &str = "com.voxtrim.desktop";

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

/// 判定输入是否表示「无凭据」（空或纯空白）。
///
/// 抽成独立纯函数，既统一 `set` / `get` 的判定口径，
/// 也便于在单元测试中覆盖而无需触碰真实系统凭据库。
#[must_use]
pub fn is_blank_secret(api_key: &str) -> bool {
    api_key.trim().is_empty()
}

/// 打开系统凭据库中本应用固定的凭据槽位。
///
/// 单独的构造函数便于上层在测试中替换实现，也便于把构造失败统一收敛为
/// [`AppError`]，避免各处重复处理 `keyring::Error`。
fn open_entry() -> Result<Entry, AppError> {
    Entry::new(KEYRING_SERVICE, REMOTE_API_KEY_ACCOUNT).map_err(|error| {
        AppError::new(
            ErrorCode::InternalIoError,
            format!("无法访问系统凭据库：{error}"),
        )
    })
}

/// 写入外部 Whisper API Key（`set_remote_api_key` 的实现）。
///
/// * 传入空白字符串（含 `""` / `"   "`）→ 视为**清除**已有凭据；
/// * 清除时若系统返回 [`keyring::Error::NoEntry`]，幂等返回 `Ok(())`；
/// * 其余底层错误统一映射为 [`ErrorCode::InternalIoError`]，`detail` 经脱敏处理。
///
/// # Errors
///
/// 系统凭据库不可访问、写入失败或删除失败时返回 [`AppError`]。
pub fn set_remote_api_key(api_key: &str) -> Result<(), AppError> {
    let entry = open_entry()?;
    let trimmed = api_key.trim();

    if is_blank_secret(api_key) {
        return match entry.delete_credential() {
            Ok(()) => Ok(()),
            // 凭据本就不存在，清除语义已达到，幂等返回成功
            Err(keyring::Error::NoEntry) => Ok(()),
            Err(error) => Err(AppError::new(
                ErrorCode::InternalIoError,
                format!("清除系统凭据失败：{error}"),
            )),
        };
    }

    entry.set_password(trimmed).map_err(|error| {
        // `error` 的 Display 可能带出密钥片段，统一走脱敏
        AppError::new(
            ErrorCode::InternalIoError,
            format!("写入系统凭据失败：{error}"),
        )
    })
}

/// 读取外部 Whisper API Key。
///
/// * 凭据不存在（[`keyring::Error::NoEntry`]）→ `Ok(None)`；
/// * 凭据为空或纯空白 → `Ok(None)`；
/// * 其余 → `Ok(Some(secret))`。
///
/// # Errors
///
/// 系统凭据库不可访问或读取失败时返回 [`AppError`]。
pub fn get_remote_api_key() -> Result<Option<String>, AppError> {
    let entry = open_entry()?;
    match entry.get_password() {
        Ok(secret) => {
            if secret.trim().is_empty() {
                Ok(None)
            } else {
                Ok(Some(secret))
            }
        }
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(error) => Err(AppError::new(
            ErrorCode::InternalIoError,
            format!("读取系统凭据失败：{error}"),
        )),
    }
}

/// 是否已配置有效的外部 API Key。
///
/// 基于 [`get_remote_api_key`] 判定，避免与真实读取路径产生行为分歧。
///
/// # Errors
///
/// 系统凭据库不可访问或读取失败时返回 [`AppError`]。
pub fn has_remote_api_key() -> Result<bool, AppError> {
    Ok(get_remote_api_key()?.is_some())
}

/// 将给定的凭据存在性写入配置对象的 `has_remote_api_key` 标识位（纯函数，无 I/O）。
///
/// 与 [`sync_settings_secret_flag`] 分离，使标识位写入逻辑可在单元测试中
/// 覆盖而**无需触碰真实系统凭据库**。
pub fn apply_secret_flag(settings: &mut AppSettings, key_present: bool) {
    settings.has_remote_api_key = key_present;
}

/// 将系统凭据库中的真实状态同步到配置对象的 `has_remote_api_key` 标识位。
///
/// 供 `M1-03b` 的 `get_settings` / `update_settings` 在返回前端前调用：
/// 配置文件中该标识恒为 `false`，**真实状态只能以本次查询结果为准**。
///
/// # Errors
///
/// 系统凭据库不可访问或读取失败时返回 [`AppError`]；此时不应向用户谎报状态。
pub fn sync_settings_secret_flag(settings: &mut AppSettings) -> Result<(), AppError> {
    let key_present = has_remote_api_key()?;
    apply_secret_flag(settings, key_present);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyring_constants_match_spec() {
        assert_eq!(KEYRING_SERVICE, "com.voxtrim.desktop");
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

    // ---------------------------------------------------------------------
    // 空白判定与凭据标识位同步（纯逻辑，不触碰真实系统 Keyring）
    // ---------------------------------------------------------------------

    #[test]
    fn is_blank_secret_detects_empty_and_whitespace() {
        assert!(is_blank_secret(""), "空串应判定为无凭据");
        assert!(is_blank_secret("   "), "空格应判定为无凭据");
        assert!(is_blank_secret("\t\n\r"), "各类空白字符应判定为无凭据");
        assert!(is_blank_secret("  \t \n "), "混合空白应判定为无凭据");
    }

    #[test]
    fn is_blank_secret_rejects_real_key() {
        assert!(
            !is_blank_secret("sk-abcdefghijklmnop"),
            "真实密钥不得判定为空白"
        );
        assert!(
            !is_blank_secret("  sk-abc  "),
            "首尾空白包裹的密钥不得判定为空白"
        );
        assert!(!is_blank_secret("x"));
    }

    #[test]
    fn apply_secret_flag_sets_true_when_key_present() {
        let mut settings = AppSettings::default();
        assert!(!settings.has_remote_api_key, "前置条件：默认未配置");

        apply_secret_flag(&mut settings, true);

        assert!(settings.has_remote_api_key, "存在凭据时应置为 true");
    }

    #[test]
    fn apply_secret_flag_sets_false_when_key_absent() {
        let mut settings = AppSettings {
            has_remote_api_key: true,
            ..AppSettings::default()
        };

        apply_secret_flag(&mut settings, false);

        assert!(!settings.has_remote_api_key, "凭据被清除后应置回 false");
    }

    #[test]
    fn apply_secret_flag_does_not_touch_other_settings() {
        let mut settings = AppSettings::default();
        let before = settings.clone();

        apply_secret_flag(&mut settings, true);

        // 除标识位外其余字段必须保持不变
        assert_eq!(settings.schema_version, before.schema_version);
        assert_eq!(settings.theme, before.theme);
        assert_eq!(settings.reduce_transparency, before.reduce_transparency);
        assert_eq!(settings.default_model_id, before.default_model_id);
        assert_eq!(settings.default_asr_engine, before.default_asr_engine);
        assert_eq!(settings.default_output_dir, before.default_output_dir);
    }

    #[test]
    fn apply_secret_flag_is_idempotent() {
        let mut settings = AppSettings::default();

        apply_secret_flag(&mut settings, true);
        apply_secret_flag(&mut settings, true);
        assert!(settings.has_remote_api_key);

        apply_secret_flag(&mut settings, false);
        apply_secret_flag(&mut settings, false);
        assert!(!settings.has_remote_api_key);
    }

    #[test]
    fn masked_hint_never_reveals_full_secret() {
        // 回归防线：任何长度的密钥都不得在提示串中完整出现
        for secret in [
            "sk-abcdefghijklmnop",
            "short",
            "sk-proj-VeryLongSecretValue_0123456789",
            "中文密钥中文密钥中文密钥中文密钥",
        ] {
            let hint = mask_secret_hint(secret);
            assert!(
                !hint.contains(secret),
                "提示串不得包含完整密钥：secret={secret}, hint={hint}"
            );
            assert!(hint.contains("***"), "提示串必须含掩码标记：{hint}");
        }
    }
}
