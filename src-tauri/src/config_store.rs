//! 应用配置结构、默认值与向后兼容补丁应用。
//!
//! 严格对齐 `docs/spec.md` 第 7.1 节（`config.json` 字段）与第 3.1 节
//! （`get_settings` / `update_settings` 返回与更新契约）。
//!
//! 本模块只承载**配置数据结构与纯函数补丁应用**，不含任何 OS 文件读写；
//! `app_config_dir/config.json` 的实际持久化由 `M1-03` 接入。
//!
//! 安全红线（AGENTS.md 第 5.4 节）：本模块**严禁**出现明文 API Key 字段，
//! 仅保留 `has_remote_api_key` 标识位；真实密钥由 `secrets` 模块经系统凭据库持有。

use serde::{Deserialize, Serialize};

use crate::domain::AsrEngineKind;

/// 默认模型标识：开箱推荐的 SenseVoice 中文/中英混读模型。
pub const DEFAULT_MODEL_ID: &str = "sherpa-onnx-sense-voice-zh-en-ja-ko-yue-int8";

/// 当前配置 schema 版本。
pub const CURRENT_SCHEMA_VERSION: u32 = 1;

/// 界面主题模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum ThemeMode {
    /// 跟随操作系统。
    #[default]
    System,
    /// 浅色（冷白实底工作区）。
    Light,
    /// 深色（纯实底深灰）。
    Dark,
}

/// 应用配置（`get_settings` 返回值，序列化后即为 `config.json` 内容）。
///
/// `#[serde(default)]` 保证旧版本或缺省字段的 `config.json` 可被向后兼容地反序列化。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AppSettings {
    /// 配置 schema 版本，用于后续迁移。
    pub schema_version: u32,
    /// 界面主题。
    pub theme: ThemeMode,
    /// 是否减弱透明效果（低配集显兜底）。
    pub reduce_transparency: bool,
    /// 默认导出目录；`None` 表示使用系统默认（导出时由用户选择）。
    pub default_output_dir: Option<String>,
    /// 首选模型下载镜像源前缀。
    pub preferred_mirror: Option<String>,
    /// 默认 ASR 引擎。
    pub default_asr_engine: AsrEngineKind,
    /// 默认模型 ID。
    pub default_model_id: String,
    /// 外部 Whisper 兼容 API 的 Base URL。
    pub remote_api_base_url: Option<String>,
    /// 外部 Whisper 兼容 API 的模型名。
    pub remote_api_model: Option<String>,
    /// 是否已配置外部 API Key（**仅标识位，严禁存放明文密钥**）。
    pub has_remote_api_key: bool,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            schema_version: CURRENT_SCHEMA_VERSION,
            theme: ThemeMode::System,
            reduce_transparency: false,
            default_output_dir: None,
            preferred_mirror: None,
            default_asr_engine: AsrEngineKind::LocalSherpa,
            default_model_id: DEFAULT_MODEL_ID.to_string(),
            remote_api_base_url: None,
            remote_api_model: None,
            has_remote_api_key: false,
        }
    }
}

/// 配置补丁（`update_settings` 入参）。
///
/// 所有字段均为 `Option`：`None` 表示「不修改该字段」，`Some` 表示「更新为该值」。
/// 这样前端可以只提交用户实际改动过的项，避免并发覆盖其他设置。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AppSettingsPatch {
    /// 界面主题。
    pub theme: Option<ThemeMode>,
    /// 是否减弱透明效果。
    pub reduce_transparency: Option<bool>,
    /// 默认导出目录。
    pub default_output_dir: Option<String>,
    /// 首选模型下载镜像源前缀。
    pub preferred_mirror: Option<String>,
    /// 默认 ASR 引擎。
    pub default_asr_engine: Option<AsrEngineKind>,
    /// 默认模型 ID。
    pub default_model_id: Option<String>,
    /// 外部 Whisper 兼容 API 的 Base URL。
    pub remote_api_base_url: Option<String>,
    /// 外部 Whisper 兼容 API 的模型名。
    pub remote_api_model: Option<String>,
}

impl AppSettings {
    /// 应用补丁并返回自身可变引用（纯内存操作，不触碰磁盘）。
    ///
    /// # 行为约定
    ///
    /// * 只覆盖补丁中为 `Some` 的字段，`None` 字段保持原值；
    /// * `schema_version` 不接受外部修改，调用后恒为 [`CURRENT_SCHEMA_VERSION`]；
    /// * `has_remote_api_key` 不由补丁驱动，仅由 `secrets` 模块在凭据写入后同步。
    pub fn apply_patch(&mut self, patch: AppSettingsPatch) {
        if let Some(theme) = patch.theme {
            self.theme = theme;
        }
        if let Some(reduce_transparency) = patch.reduce_transparency {
            self.reduce_transparency = reduce_transparency;
        }
        if let Some(default_output_dir) = patch.default_output_dir {
            self.default_output_dir = Some(default_output_dir);
        }
        if let Some(preferred_mirror) = patch.preferred_mirror {
            self.preferred_mirror = Some(preferred_mirror);
        }
        if let Some(default_asr_engine) = patch.default_asr_engine {
            self.default_asr_engine = default_asr_engine;
        }
        if let Some(default_model_id) = patch.default_model_id {
            self.default_model_id = default_model_id;
        }
        if let Some(remote_api_base_url) = patch.remote_api_base_url {
            self.remote_api_base_url = Some(remote_api_base_url);
        }
        if let Some(remote_api_model) = patch.remote_api_model {
            self.remote_api_model = Some(remote_api_model);
        }
        // 补丁不参与版本号变更，始终保持当前 schema 版本
        self.schema_version = CURRENT_SCHEMA_VERSION;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn default_settings_match_spec() {
        let settings = AppSettings::default();
        assert_eq!(settings.schema_version, 1, "schema_version 默认必须为 1");
        assert_eq!(settings.theme, ThemeMode::System, "主题默认跟随系统");
        assert!(!settings.reduce_transparency, "默认不减弱透明效果");
        assert_eq!(settings.default_asr_engine, AsrEngineKind::LocalSherpa);
        assert_eq!(settings.default_model_id, DEFAULT_MODEL_ID);
        assert!(!settings.has_remote_api_key, "默认不得标记为已配置 API Key");
        assert_eq!(settings.default_output_dir, None);
        assert_eq!(settings.preferred_mirror, None);
        assert_eq!(settings.remote_api_base_url, None);
        assert_eq!(settings.remote_api_model, None);
    }

    #[test]
    fn default_settings_contain_no_plaintext_key_field() {
        let value = serde_json::to_value(AppSettings::default()).expect("应可序列化");
        let object = value.as_object().expect("AppSettings 应序列化为对象");
        for field in object.keys() {
            assert!(
                !field.to_lowercase().contains("apikey") || field == "hasRemoteApiKey",
                "配置中不得出现明文密钥字段，发现：{field}"
            );
        }
        assert_eq!(
            object.get("hasRemoteApiKey"),
            Some(&json!(false)),
            "仅允许存在 hasRemoteApiKey 标识位"
        );
    }

    #[test]
    fn settings_json_keys_are_camel_case() {
        let value = serde_json::to_value(AppSettings::default()).expect("应可序列化");
        assert_eq!(value["schemaVersion"], json!(1));
        assert_eq!(value["theme"], "system");
        assert_eq!(value["reduceTransparency"], false);
        assert_eq!(
            value["defaultModelId"],
            "sherpa-onnx-sense-voice-zh-en-ja-ko-yue-int8"
        );
        assert_eq!(value["defaultAsrEngine"], "localSherpa");
        assert!(value.get("schema_version").is_none(), "不得出现 snake_case 键名");
        assert!(value.get("reduce_transparency").is_none());
    }

    #[test]
    fn deserializes_full_settings_roundtrip() {
        let settings = AppSettings {
            schema_version: 1,
            theme: ThemeMode::Dark,
            reduce_transparency: true,
            default_output_dir: Some("D:/out".to_string()),
            preferred_mirror: Some("https://hf-mirror.com".to_string()),
            default_asr_engine: AsrEngineKind::RemoteWhisper,
            default_model_id: "sherpa-onnx-whisper-small".to_string(),
            remote_api_base_url: Some("https://api.example.com/v1".to_string()),
            remote_api_model: Some("whisper-1".to_string()),
            has_remote_api_key: true,
        };
        let json = serde_json::to_string(&settings).expect("应可序列化");
        let restored: AppSettings = serde_json::from_str(&json).expect("应可反序列化");
        assert_eq!(restored, settings);
    }

    #[test]
    fn partial_old_config_deserializes_with_defaults() {
        // 模拟早期版本仅写入少量字段的 config.json
        let legacy = json!({
            "schemaVersion": 1,
            "theme": "dark"
        });
        let settings: AppSettings =
            serde_json::from_value(legacy).expect("缺省字段应能向后兼容补全");

        assert_eq!(settings.theme, ThemeMode::Dark, "已有字段必须被保留");
        assert_eq!(settings.schema_version, 1);
        assert!(!settings.reduce_transparency, "缺失字段回落到默认值");
        assert_eq!(settings.default_asr_engine, AsrEngineKind::LocalSherpa);
        assert_eq!(settings.default_model_id, DEFAULT_MODEL_ID);
        assert!(!settings.has_remote_api_key);
        assert_eq!(settings.default_output_dir, None);
    }

    #[test]
    fn empty_json_deserializes_to_defaults() {
        let settings: AppSettings =
            serde_json::from_value(json!({})).expect("空配置对象应回落到全默认值");
        assert_eq!(settings, AppSettings::default());
    }

    #[test]
    fn apply_patch_updates_only_provided_fields() {
        let mut settings = AppSettings::default();

        settings.apply_patch(AppSettingsPatch {
            theme: Some(ThemeMode::Dark),
            reduce_transparency: Some(true),
            ..AppSettingsPatch::default()
        });

        assert_eq!(settings.theme, ThemeMode::Dark);
        assert!(settings.reduce_transparency);
        // 未提供的字段保持原值
        assert_eq!(settings.default_model_id, DEFAULT_MODEL_ID);
        assert_eq!(settings.default_asr_engine, AsrEngineKind::LocalSherpa);
        assert_eq!(settings.default_output_dir, None);
    }

    #[test]
    fn apply_patch_keeps_values_when_patch_is_empty() {
        let mut settings = AppSettings::default();
        let before = settings.clone();

        settings.apply_patch(AppSettingsPatch::default());

        assert_eq!(settings, before, "空补丁不得改动任何配置");
    }

    #[test]
    fn apply_patch_updates_optional_paths_and_engine() {
        let mut settings = AppSettings::default();

        settings.apply_patch(AppSettingsPatch {
            default_output_dir: Some("D:/exports".to_string()),
            preferred_mirror: Some("https://mirror.example.com".to_string()),
            default_asr_engine: Some(AsrEngineKind::RemoteWhisper),
            default_model_id: Some("sherpa-onnx-whisper-small".to_string()),
            remote_api_base_url: Some("https://api.example.com/v1".to_string()),
            remote_api_model: Some("whisper-1".to_string()),
            ..AppSettingsPatch::default()
        });

        assert_eq!(settings.default_output_dir.as_deref(), Some("D:/exports"));
        assert_eq!(
            settings.preferred_mirror.as_deref(),
            Some("https://mirror.example.com")
        );
        assert_eq!(settings.default_asr_engine, AsrEngineKind::RemoteWhisper);
        assert_eq!(settings.default_model_id, "sherpa-onnx-whisper-small");
        assert_eq!(
            settings.remote_api_base_url.as_deref(),
            Some("https://api.example.com/v1")
        );
        assert_eq!(settings.remote_api_model.as_deref(), Some("whisper-1"));
    }

    #[test]
    fn apply_patch_never_alters_schema_version_or_key_flag() {
        let mut settings = AppSettings {
            has_remote_api_key: true,
            ..AppSettings::default()
        };

        settings.apply_patch(AppSettingsPatch {
            theme: Some(ThemeMode::Light),
            ..AppSettingsPatch::default()
        });

        assert_eq!(settings.schema_version, CURRENT_SCHEMA_VERSION, "版本号不可被补丁篡改");
        assert!(
            settings.has_remote_api_key,
            "has_remote_api_key 只能由 secrets 模块同步，补丁不得清除"
        );
    }

    #[test]
    fn patch_ignores_unknown_fields_for_forward_compatibility() {
        let patch: AppSettingsPatch = serde_json::from_value(json!({
            "theme": "light",
            "futureFieldFromNewerVersion": 42
        }))
        .expect("未知字段应被忽略而非报错");
        assert_eq!(patch.theme, Some(ThemeMode::Light));
        assert_eq!(patch.reduce_transparency, None);
    }
}
