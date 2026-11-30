//! VoxTrim Tauri v2 应用入口。
//!
//! M1-01 阶段仅搭建可编译、可启动的最小容器骨架：
//! 尚未注册任何业务模块（`media_io` / `vad_cut` / `subtitle` / `compress` / `task_runner`）
//! 与 IPC 命令，这些由 M1-02 起的原子任务逐步接入。
//!
//! 健壮性约束（AGENTS.md 第 6.1 节）：本文件及所有生产代码路径
//! 严禁出现 `.unwrap()`、`.expect()`、`panic!()`、`todo!()`。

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
