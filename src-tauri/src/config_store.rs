//! 应用配置结构、默认值、向后兼容补丁应用与 `config.json` 持久化。
//!
//! 严格对齐 `docs/spec.md` 第 7.1 节（`config.json` 字段与 `app_config_dir` 布局）
//! 与第 3.1 节（`get_settings` / `update_settings` 返回与更新契约）。
//!
//! 持久化函数一律接收 `config_dir: &Path` 目录参数（内部拼接 [`CONFIG_FILE_NAME`]），
//! 不自行解析 `app_config_dir`：既便于单元测试隔离于临时目录，
//! 也避免本模块直接依赖 Tauri 运行时。OS 目录解析由 `M1-03b` 的 `commands` 负责。
//!
//! 安全红线（AGENTS.md 第 5.4 节）：本模块**严禁**出现明文 API Key 字段，
//! 仅保留 `has_remote_api_key` 标识位；真实密钥由 `secrets` 模块经系统凭据库持有，
//! 因此**落盘副本的该标识位恒为 `false`**（见 [`save_settings`]）。

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::domain::AsrEngineKind;
use crate::error::{AppError, ErrorCode};

/// 默认模型标识：开箱推荐的 SenseVoice 中文/中英混读模型。
pub const DEFAULT_MODEL_ID: &str = "sherpa-onnx-sense-voice-zh-en-ja-ko-yue-int8";

/// 当前配置 schema 版本。
pub const CURRENT_SCHEMA_VERSION: u32 = 1;

/// 配置文件名（位于 `app_config_dir` 下）。
pub const CONFIG_FILE_NAME: &str = "config.json";

/// 临时文件名后缀：先写临时文件再原子重命名，避免写入中途崩溃损坏配置。
const TEMP_FILE_SUFFIX: &str = ".tmp";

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

/// 将补丁中的可选字符串字段归一化：空白字符串视为「清除该项」。
///
/// 前端以空字符串表达「清空该设置」，故 `Some("")` / `Some("   ")` 应还原为 `None`，
/// 而不是把空串写入配置造成后续 `Option` 判断失真。
fn normalize_clearable(value: Option<String>) -> Option<Option<String>> {
    value.map(|text| {
        if text.trim().is_empty() {
            None
        } else {
            Some(text)
        }
    })
}

impl AppSettings {
    /// 应用补丁并返回自身可变引用（纯内存操作，不触碰磁盘）。
    ///
    /// # 行为约定
    ///
    /// * 只覆盖补丁中为 `Some` 的字段，`None` 字段保持原值；
    /// * `default_output_dir` / `preferred_mirror` / `remote_api_base_url` /
    ///   `remote_api_model` 传入空白字符串时**清除为 `None`**（前端清空选项语义）；
    /// * `default_model_id` 传入空字符串时**保持原值不被清空**（默认模型不可为空）；
    /// * `schema_version` 不接受外部修改，调用后恒为 [`CURRENT_SCHEMA_VERSION`]；
    /// * `has_remote_api_key` 不由补丁驱动，仅由 `secrets` 模块在凭据写入后同步。
    pub fn apply_patch(&mut self, patch: AppSettingsPatch) {
        if let Some(theme) = patch.theme {
            self.theme = theme;
        }
        if let Some(reduce_transparency) = patch.reduce_transparency {
            self.reduce_transparency = reduce_transparency;
        }
        if let Some(cleared) = normalize_clearable(patch.default_output_dir) {
            self.default_output_dir = cleared;
        }
        if let Some(cleared) = normalize_clearable(patch.preferred_mirror) {
            self.preferred_mirror = cleared;
        }
        if let Some(default_asr_engine) = patch.default_asr_engine {
            self.default_asr_engine = default_asr_engine;
        }
        // 默认模型不可被空串清空：空/空白补丁值视为「不修改」
        if let Some(default_model_id) = patch.default_model_id {
            if !default_model_id.trim().is_empty() {
                self.default_model_id = default_model_id;
            }
        }
        if let Some(cleared) = normalize_clearable(patch.remote_api_base_url) {
            self.remote_api_base_url = cleared;
        }
        if let Some(cleared) = normalize_clearable(patch.remote_api_model) {
            self.remote_api_model = cleared;
        }
        // 补丁不参与版本号变更，始终保持当前 schema 版本
        self.schema_version = CURRENT_SCHEMA_VERSION;
    }
}

/// 将底层 IO 错误包装为结构化的 [`AppError`]（`INTERNAL_IO_ERROR`）。
fn io_error(context: &str, path: &Path, source: &io::Error) -> AppError {
    AppError::new(
        ErrorCode::InternalIoError,
        format!("{context}（{}）：{source}", path.display()),
    )
}

/// 拼接 `config_dir` 下的 `config.json` 完整路径。
#[must_use]
pub fn config_file_path(config_dir: &Path) -> PathBuf {
    config_dir.join(CONFIG_FILE_NAME)
}

/// 从 `config_dir/config.json` 读取配置。
///
/// # 行为
///
/// * 文件不存在 → 返回 [`AppSettings::default()`]（首次启动的正常路径）；
/// * 文件存在但字段缺失或为旧版本 → 由 `#[serde(default)]` 自动补全；
/// * 读取或解析失败 → 返回 [`AppError`]（`INTERNAL_IO_ERROR`），`detail` 已脱敏；
/// * 反序列化成功后强制把 `schema_version` 归一到 [`CURRENT_SCHEMA_VERSION`]。
///
/// # Errors
///
/// 当配置文件存在却无法读取（权限/占用）或内容不是合法 JSON 时返回错误。
pub fn load_settings(config_dir: &Path) -> Result<AppSettings, AppError> {
    let path = config_file_path(config_dir);
    let raw = match fs::read_to_string(&path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(AppSettings::default());
        }
        Err(error) => {
            return Err(io_error("读取配置文件失败", &path, &error));
        }
    };

    let mut settings: AppSettings = serde_json::from_str(&raw).map_err(|error| {
        AppError::new(
            ErrorCode::InternalIoError,
            format!("解析配置文件失败（{}）：{error}", path.display()),
        )
    })?;

    // 旧版本配置读入后统一切到当前版本，实际迁移逻辑留待 schema 升级时实现
    settings.schema_version = CURRENT_SCHEMA_VERSION;
    Ok(settings)
}

/// 将配置原子写入 `config_dir/config.json`（自动创建目录）。
///
/// # 安全约定
///
/// * 落盘前强制 `schema_version = CURRENT_SCHEMA_VERSION`；
/// * 落盘副本的 `has_remote_api_key` **恒为 `false`** —— 该状态只在运行时
///   由 `secrets` 实时查询后同步到返回给前端的对象，绝不以配置文件为准；
/// * 采用「写临时文件 → 重命名覆盖」两步走，避免写入中途崩溃留下半截 JSON。
///
/// # Errors
///
/// 目录创建、临时文件写入或重命名失败时返回 [`AppError`]（`INTERNAL_IO_ERROR`）。
pub fn save_settings(config_dir: &Path, settings: &AppSettings) -> Result<(), AppError> {
    fs::create_dir_all(config_dir)
        .map_err(|error| io_error("创建配置目录失败", config_dir, &error))?;

    let path = config_file_path(config_dir);
    let temp_path = config_dir.join(format!("{CONFIG_FILE_NAME}{TEMP_FILE_SUFFIX}"));

    // 在独立副本上规范化，绝不改动调用方传入的对象
    let mut persisted = settings.clone();
    persisted.schema_version = CURRENT_SCHEMA_VERSION;
    persisted.has_remote_api_key = false;

    let json = serde_json::to_string_pretty(&persisted).map_err(|error| {
        AppError::new(
            ErrorCode::InternalIoError,
            format!("序列化配置失败：{error}"),
        )
    })?;

    fs::write(&temp_path, json)
        .map_err(|error| io_error("写入临时配置文件失败", &temp_path, &error))?;

    // 同目录重命名在 Windows/macOS 上均为原子替换
    if let Err(error) = fs::rename(&temp_path, &path) {
        // 清理可能残留的临时文件，避免污染配置目录
        let _ = fs::remove_file(&temp_path);
        return Err(io_error("替换配置文件失败", &path, &error));
    }

    Ok(())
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
        assert!(
            value.get("schema_version").is_none(),
            "不得出现 snake_case 键名"
        );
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

        assert_eq!(
            settings.schema_version, CURRENT_SCHEMA_VERSION,
            "版本号不可被补丁篡改"
        );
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

    // ---------------------------------------------------------------------
    // apply_patch 清空语义
    // ---------------------------------------------------------------------

    #[test]
    fn apply_patch_clears_optional_fields_on_blank_input() {
        let mut settings = AppSettings {
            default_output_dir: Some("D:/out".to_string()),
            preferred_mirror: Some("https://mirror.example.com".to_string()),
            remote_api_base_url: Some("https://api.example.com/v1".to_string()),
            remote_api_model: Some("whisper-1".to_string()),
            ..AppSettings::default()
        };

        // 空字符串应清除全部可清空字段
        settings.apply_patch(AppSettingsPatch {
            default_output_dir: Some(String::new()),
            preferred_mirror: Some(String::new()),
            remote_api_base_url: Some(String::new()),
            remote_api_model: Some(String::new()),
            ..AppSettingsPatch::default()
        });

        assert_eq!(
            settings.default_output_dir, None,
            "空串应清除 default_output_dir"
        );
        assert_eq!(
            settings.preferred_mirror, None,
            "空串应清除 preferred_mirror"
        );
        assert_eq!(
            settings.remote_api_base_url, None,
            "空串应清除 remote_api_base_url"
        );
        assert_eq!(
            settings.remote_api_model, None,
            "空串应清除 remote_api_model"
        );
    }

    #[test]
    fn apply_patch_clears_optional_fields_on_whitespace_input() {
        let mut settings = AppSettings {
            default_output_dir: Some("D:/out".to_string()),
            preferred_mirror: Some("https://mirror.example.com".to_string()),
            remote_api_base_url: Some("https://api.example.com/v1".to_string()),
            remote_api_model: Some("whisper-1".to_string()),
            ..AppSettings::default()
        };

        settings.apply_patch(AppSettingsPatch {
            default_output_dir: Some("   ".to_string()),
            preferred_mirror: Some("\t\n".to_string()),
            remote_api_base_url: Some("  \t ".to_string()),
            remote_api_model: Some("\r\n  ".to_string()),
            ..AppSettingsPatch::default()
        });

        assert_eq!(
            settings.default_output_dir, None,
            "纯空白应清除 default_output_dir"
        );
        assert_eq!(
            settings.preferred_mirror, None,
            "纯空白应清除 preferred_mirror"
        );
        assert_eq!(
            settings.remote_api_base_url, None,
            "纯空白应清除 remote_api_base_url"
        );
        assert_eq!(
            settings.remote_api_model, None,
            "纯空白应清除 remote_api_model"
        );
    }

    #[test]
    fn apply_patch_keeps_blank_default_model_id_unchanged() {
        let mut settings = AppSettings::default();
        let original_model = settings.default_model_id.clone();

        settings.apply_patch(AppSettingsPatch {
            default_model_id: Some(String::new()),
            ..AppSettingsPatch::default()
        });
        assert_eq!(
            settings.default_model_id, original_model,
            "空串不得清空 default_model_id"
        );

        settings.apply_patch(AppSettingsPatch {
            default_model_id: Some("   ".to_string()),
            ..AppSettingsPatch::default()
        });
        assert_eq!(
            settings.default_model_id, original_model,
            "纯空白同样不得清空 default_model_id"
        );

        // 非空值仍可正常更新
        settings.apply_patch(AppSettingsPatch {
            default_model_id: Some("sherpa-onnx-whisper-small".to_string()),
            ..AppSettingsPatch::default()
        });
        assert_eq!(settings.default_model_id, "sherpa-onnx-whisper-small");
    }

    #[test]
    fn apply_patch_preserves_non_blank_optional_values() {
        let mut settings = AppSettings::default();

        settings.apply_patch(AppSettingsPatch {
            default_output_dir: Some("D:/exports".to_string()),
            preferred_mirror: Some("https://mirror.example.com".to_string()),
            ..AppSettingsPatch::default()
        });

        assert_eq!(settings.default_output_dir.as_deref(), Some("D:/exports"));
        assert_eq!(
            settings.preferred_mirror.as_deref(),
            Some("https://mirror.example.com")
        );
    }

    // ---------------------------------------------------------------------
    // config.json 持久化（隔离于系统临时目录，绝不触碰真实 app_config_dir）
    // ---------------------------------------------------------------------

    /// 测试专用临时目录守卫：`Drop` 时递归清理，确保不残留测试垃圾。
    ///
    /// 默认根目录为 [`std::env::temp_dir`]；若该路径不可写（例如受限沙箱下
    /// 子进程无法写入系统临时目录），则回退到 `CARGO_MANIFEST_DIR/target/test-tmp`，
    /// 保证测试在任何受控环境下都能跑通，且两种位置均不污染真实 `app_config_dir`。
    struct TempConfigDir {
        path: PathBuf,
    }

    impl TempConfigDir {
        /// 依次尝试候选根目录，返回第一个**真正可写**的。
        ///
        /// 注意：`create_dir_all` 对已存在的目录直接返回 `Ok`，无法据此判断写权限，
        /// 因此必须实际创建并删除一个探针子目录来验证。
        fn writable_root() -> PathBuf {
            let candidates = [
                std::env::temp_dir(),
                // `target/` 已被 .gitignore 忽略，回退到此不会污染仓库
                PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/test-tmp"),
            ];

            for root in candidates {
                let probe = root.join(format!(".write-probe-{}", std::process::id()));
                if fs::create_dir_all(&probe).is_ok() {
                    let _ = fs::remove_dir(&probe);
                    return root;
                }
            }

            // 所有候选均不可写时回退到清单目录下，让后续断言暴露真实环境问题
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/test-tmp")
        }

        fn new(tag: &str) -> Self {
            // 以「进程 id + 纳秒时间戳 + 标签」保证全并行测试下目录唯一
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|elapsed| elapsed.as_nanos())
                .unwrap_or_default();
            let unique = format!("voxtrim-config-test-{}-{tag}-{nanos}", std::process::id());
            let path = Self::writable_root().join(unique);
            Self { path }
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempConfigDir {
        fn drop(&mut self) {
            // 清理失败不影响断言结论，仅尽力回收
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn load_settings_returns_default_when_file_absent() {
        let dir = TempConfigDir::new("absent");
        assert!(
            !dir.path().exists(),
            "前置条件：目录尚不存在，用于模拟首次启动"
        );

        let settings = load_settings(dir.path()).expect("文件不存在应返回默认值而非错误");
        assert_eq!(settings, AppSettings::default());
        assert_eq!(settings.schema_version, 1);
        assert!(!settings.has_remote_api_key);
    }

    #[test]
    fn save_then_load_roundtrip_is_consistent() {
        let dir = TempConfigDir::new("roundtrip");
        let expected = AppSettings {
            schema_version: CURRENT_SCHEMA_VERSION,
            theme: ThemeMode::Dark,
            reduce_transparency: true,
            default_output_dir: Some("D:/exports".to_string()),
            preferred_mirror: Some("https://hf-mirror.com".to_string()),
            default_asr_engine: AsrEngineKind::RemoteWhisper,
            default_model_id: "sherpa-onnx-whisper-small".to_string(),
            remote_api_base_url: Some("https://api.example.com/v1".to_string()),
            remote_api_model: Some("whisper-1".to_string()),
            has_remote_api_key: false,
        };

        save_settings(dir.path(), &expected).expect("保存配置应成功");
        let restored = load_settings(dir.path()).expect("读取配置应成功");

        assert_eq!(restored, expected, "落盘后往返必须完整一致");
    }

    #[test]
    fn save_settings_creates_nested_config_dir() {
        let dir = TempConfigDir::new("nested");
        let nested = dir.path().join("a").join("b").join("c");

        save_settings(&nested, &AppSettings::default()).expect("应自动创建多级目录");
        assert!(config_file_path(&nested).is_file(), "config.json 应已落盘");
    }

    #[test]
    fn save_settings_forces_remote_key_flag_to_false_on_disk() {
        let dir = TempConfigDir::new("keyflag");
        // 即使调用方内存对象声称已配置密钥，落盘副本也必须为 false
        let settings = AppSettings {
            has_remote_api_key: true,
            ..AppSettings::default()
        };

        save_settings(dir.path(), &settings).expect("保存配置应成功");

        let raw = fs::read_to_string(config_file_path(dir.path())).expect("应能读回 config.json");
        let on_disk: serde_json::Value = serde_json::from_str(&raw).expect("落盘内容应为合法 JSON");
        assert_eq!(
            on_disk["hasRemoteApiKey"],
            json!(false),
            "config.json 中 hasRemoteApiKey 必须恒为 false"
        );

        // 且调用方对象不被本次落盘改写
        assert!(
            settings.has_remote_api_key,
            "save_settings 不得修改调用方对象"
        );
    }

    #[test]
    fn save_settings_normalizes_schema_version_on_disk() {
        let dir = TempConfigDir::new("schema");
        let settings = AppSettings {
            schema_version: 999,
            ..AppSettings::default()
        };

        save_settings(dir.path(), &settings).expect("保存配置应成功");

        let raw = fs::read_to_string(config_file_path(dir.path())).expect("应能读回 config.json");
        let on_disk: serde_json::Value = serde_json::from_str(&raw).expect("落盘内容应为合法 JSON");
        assert_eq!(
            on_disk["schemaVersion"],
            json!(CURRENT_SCHEMA_VERSION),
            "落盘 schema_version 必须归一为当前版本"
        );
    }

    #[test]
    fn load_settings_backfills_missing_fields_from_partial_file() {
        let dir = TempConfigDir::new("partial");
        fs::create_dir_all(dir.path()).expect("应能创建测试目录");
        fs::write(
            config_file_path(dir.path()),
            r#"{ "theme": "light", "reduceTransparency": true }"#,
        )
        .expect("应能写入模拟旧版配置");

        let settings = load_settings(dir.path()).expect("旧版配置应可成功读取");
        assert_eq!(settings.theme, ThemeMode::Light, "已有字段保留");
        assert!(settings.reduce_transparency);
        assert_eq!(
            settings.schema_version, CURRENT_SCHEMA_VERSION,
            "缺失版本号归一为当前版本"
        );
        assert_eq!(
            settings.default_model_id, DEFAULT_MODEL_ID,
            "缺失字段回落到默认值"
        );
        assert!(!settings.has_remote_api_key);
    }

    #[test]
    fn load_settings_reports_error_on_corrupted_json() {
        let dir = TempConfigDir::new("corrupt");
        fs::create_dir_all(dir.path()).expect("应能创建测试目录");
        fs::write(config_file_path(dir.path()), "{ this is not json").expect("应能写入损坏内容");

        let error = load_settings(dir.path()).expect_err("损坏的 JSON 必须返回错误");
        assert_eq!(error.code, ErrorCode::InternalIoError);
        assert!(!error.detail.is_empty(), "detail 应包含排障上下文");
        assert!(error.retryable, "IO 错误在 spec 中标记为可重试");
    }

    #[test]
    fn save_settings_leaves_no_temp_file_behind() {
        let dir = TempConfigDir::new("tempfile");
        save_settings(dir.path(), &AppSettings::default()).expect("保存配置应成功");

        let entries = fs::read_dir(dir.path())
            .expect("应能列出配置目录")
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect::<Vec<_>>();

        assert_eq!(
            entries.len(),
            1,
            "目录内应仅剩 config.json，实际：{entries:?}"
        );
        assert_eq!(entries.first().map(String::as_str), Some(CONFIG_FILE_NAME));
    }
}
