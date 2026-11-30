//! VoxTrim Tauri v2 应用入口。
//!
//! 当前已落地（`M1-02`）：
//! * [`error`]：结构化 `AppError` / `ErrorCode`（16 个错误码）与唯一脱敏实现；
//! * [`domain`]：核心领域与 IPC 数据契约（`camelCase` + 毫秒整数时间基准）；
//! * [`config_store`]：`AppSettings` / `AppSettingsPatch` 与向后兼容默认值；
//! * [`secrets`]：系统凭据常量与密钥掩码辅助。
//!
//! 尚未实现（留待各自原子任务）：`media_io` / `vad_cut` / `subtitle` /
//! `compress` / `task_runner` / `models`。
//!
//! 健壮性约束（AGENTS.md 第 6.1 节）：本文件及所有生产代码路径
//! 严禁出现 `.unwrap()`、`.expect()`、`panic!()`、`todo!()`。

pub mod config_store;
pub mod domain;
pub mod error;
pub mod secrets;

/// 构建并运行 Tauri 应用容器。
///
/// 返回 `Err` 表示窗口/事件循环初始化失败，由 `main.rs` 打印后以非零码退出。
///
/// # Errors
///
/// 当 Tauri 运行时初始化失败（如 WebView 不可用、窗口创建失败）时返回
/// [`tauri::Error`]。
#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() -> Result<(), tauri::Error> {
    tauri::Builder::default().run(tauri::generate_context!())
}
