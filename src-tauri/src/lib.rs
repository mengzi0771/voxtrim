//! VoxTrim Tauri v2 应用入口。
//!
//! 当前已落地：
//! * [`error`]：结构化 `AppError` / `ErrorCode`（16 个错误码）与唯一脱敏实现；
//! * [`domain`]：核心领域与 IPC 数据契约（`camelCase` + 毫秒整数时间基准）；
//! * [`config_store`]：`AppSettings` / `AppSettingsPatch` 与 `config.json` 持久化；
//! * [`secrets`]：系统凭据读写封装与密钥掩码辅助；
//! * [`env_check`]：Sidecar 查找与 LGPL 合规自检（`M1-03b`）；
//! * [`ffmpeg_runner`]：受管 FFmpeg 子进程唯一执行出口（`M3-01a`）；
//! * [`media_io`]：媒体探测、按需 VFR 规划、预览代理与 16kHz WAV 提取（`M2-01`）；
//! * [`pipeline`]：「口播一条龙」联合渲染参数装配（`M3-01b-1`）；
//! * [`task_runner`]：单活状态机、受管进程树与进度节流（`M2-02`）；
//! * [`vad_cut`]：Silero VAD 检测、分段合并/缓冲、试听切片与无爆音拼接（`M2-03`）；
//! * [`subtitle`]：`AsrEngine` 抽象、本地/远程适配器、SRT/TXT/ASS 生成与硬字幕烧录（`M2-04`）；
//! * [`compress`]：目标体积码率/分辨率自适应计算器与编码策略抽象（`M2-05`）；
//! * [`models`]：模型清单、断点续传下载、SHA256 校验与删除（`M3-03a`）；
//! * [`commands`]：16 个 Tauri IPC 命令（含 `M2-06a` 的 `pick_output_dir`）与冷启动清道夫
//!   （`M1-03b` / `M2-01`～`M2-05` / `M2-06a` / `M3-03a`）。
//!
//! 健壮性约束（AGENTS.md 第 6.1 节）：本文件及所有生产代码路径
//! 严禁出现 `.unwrap()`、`.expect()`、`panic!()`、`todo!()`。

use std::sync::Arc;

use tauri::{Manager, WindowEvent};

pub mod commands;
pub mod compress;
pub mod config_store;
pub mod domain;
pub mod env_check;
pub mod ffmpeg_runner;
pub mod error;
pub mod media_io;
pub mod models;
pub mod pipeline;
pub mod process_guard;
pub mod secrets;
pub mod subtitle;
pub mod task_runner;
pub mod vad_cut;

/// 初始化结构化日志（`fmt` 输出到 stderr）。
///
/// v1 仅需最小可用日志；正式滚动文件日志（`app_log_dir`、单文件 5 MB 保留 3 份）
/// 留待 `M3` 补齐。重复初始化失败（如测试环境已设置全局订阅者）时静默忽略。
fn init_tracing() {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));

    // 已存在全局订阅者时 `try_init` 返回 Err，此处无需处理
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .try_init();
}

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
    init_tracing();

    tauri::Builder::default()
        // 原生目录选择框插件（`M2-06a`）：提供 `DialogExt` 与 `pick_output_dir` 底座。
        // 必须位于 `.setup` 之前完成插件初始化并托管 `Dialog` 状态。
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            // 冷启动清道夫：无条件清空 app_cache_dir/jobs/ 下的历史残留。
            // 清理失败仅告警，绝不阻断启动。
            let removed = commands::cold_start_scavenger(app.handle());
            // 单活任务运行器：全局唯一，由 Tauri State 托管（M2-02）。
            app.manage(Arc::new(task_runner::TaskRunner::for_app(
                app.handle().clone(),
            )));
            // 进程内素材注册表：随进程生命周期，不落盘（M2-03）。
            app.manage(Arc::new(vad_cut::MediaRegistry::new()));
            // 模型下载取消注册表：`modelId -> CancellationToken`（M3-03a）。
            app.manage(Arc::new(models::ModelDownloads::new()));
            tracing::info!(removed, "VoxTrim 启动初始化完成");
            Ok(())
        })
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                let runner = window
                    .state::<Arc<task_runner::TaskRunner>>()
                    .inner()
                    .clone();
                match runner.close_gate() {
                    task_runner::CloseGate::Allow => {}
                    task_runner::CloseGate::Wait => {
                        // 取消流程已在收尾：继续保持阻止，避免重入
                        api.prevent_close();
                    }
                    task_runner::CloseGate::StartCancel => {
                        // 存在运行任务：先阻止关闭，再在异步任务里完成
                        // 「取消 → 强杀 → wait → 清理 → 复位」，完成后再放行退出。
                        // 严禁在主事件线程上 block_on 异步取消。
                        api.prevent_close();
                        let window = window.clone();
                        tauri::async_runtime::spawn(async move {
                            let outcome = runner.cancel_active_for_close().await;
                            if let Some(Err(error)) = outcome {
                                tracing::warn!(
                                    code = error.code.as_str(),
                                    detail = %error.detail,
                                    "窗口关闭前的任务取消未能完整成功，仍放行退出"
                                );
                            }
                            if let Err(error) = window.close() {
                                tracing::warn!(%error, "取消收尾后关闭窗口失败");
                            }
                        });
                    }
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            commands::check_environment,
            commands::probe_media,
            commands::release_asset,
            commands::detect_vad_segments,
            commands::render_audition_clip,
            commands::start_job,
            commands::cancel_job,
            commands::list_models,
            commands::download_model,
            commands::cancel_model_download,
            commands::delete_model,
            commands::get_settings,
            commands::update_settings,
            commands::set_remote_api_key,
            commands::reveal_in_folder,
            commands::pick_output_dir,
            commands::pick_media_file,
        ])
        .run(tauri::generate_context!())
}
