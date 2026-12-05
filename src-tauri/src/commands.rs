//! Tauri IPC 命令实现（对齐 `docs/spec.md` 第 3.1 节全部 15 个 Command）。
//!
//! # 落地范围
//!
//! * **真实实现**：`check_environment`、`get_settings`、`update_settings`、
//!   `set_remote_api_key`、`reveal_in_folder`、`probe_media` 与 `release_asset`
//!   （`M2-01` 接入 [`crate::media_io`]），以及冷启动清道夫
//!   [`cold_start_scavenger`]。
//! * **真实实现（模型管理）**：`M3-03a` 接入 [`crate::models`]，落地模型清单、
//!   HTTP Range 断点续传、SHA256 校验与原子落盘。
//!
//! # 铁律
//!
//! * 所有命令统一返回 `Result<T, AppError>`（AGENTS.md 第 6.2 节）；
//! * 生产路径严禁 `.unwrap()` / `.expect()` / `panic!()` / `todo!()`；
//! * 凭据库故障**不得**让设置面板整体不可用 —— 按降级策略处理并记 `warn` 日志。

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tauri::path::BaseDirectory;
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_dialog::DialogExt;

use crate::compress;
use crate::config_store::{self, AppSettings, AppSettingsPatch};
use crate::domain::{
    AsrEngineKind, CutDetectConfig, CutSegment, EnvironmentReport, MediaAsset,
    ModelDownloadProgress, ModelState, ModelStatus, SubtitleConfig, TaskRequest,
};
use crate::env_check::{self, BIN_FFMPEG};
use crate::error::{AppError, ErrorCode};
use crate::media_io;
use crate::models;
use crate::pipeline;
use crate::secrets;
use crate::subtitle::{
    adapter::{
        KeyringApiKeyProvider, RemoteWhisperApiAdapter, ReqwestTransport, SherpaOnnxAsrAdapter,
    },
    AsrEngine, SubtitleJobDeps,
};
use crate::task_runner::{
    BoxJobFuture, CancelReport, JobExecutor, JobRequest, TaskContext, TaskRunner,
};
use crate::vad_cut::{self, MediaRegistry};

/// 把 Tauri 路径解析错误收敛为结构化 [`AppError`]。
fn path_error(context: &str, error: &tauri::Error) -> AppError {
    AppError::new(ErrorCode::InternalIoError, format!("{context}：{error}"))
}

/// 解析 `app_config_dir`。
fn app_config_dir(app: &AppHandle) -> Result<std::path::PathBuf, AppError> {
    app.path()
        .app_config_dir()
        .map_err(|error| path_error("无法定位应用配置目录", &error))
}

/// 解析 `app_cache_dir`（对齐 `docs/spec.md` 第 7.1 节，与冷启动清道夫同源）。
fn app_cache_dir(app: &AppHandle) -> Result<std::path::PathBuf, AppError> {
    app.path()
        .app_cache_dir()
        .map_err(|error| path_error("无法定位应用缓存目录", &error))
}

/// 解析 `app_data_dir`（模型安装与暂存目录的根，与既有 `app_config_dir` 同风格）。
///
/// # Errors
///
/// Tauri 路径 API 不可用时返回 [`ErrorCode::InternalIoError`]。
fn app_data_dir(app: &AppHandle) -> Result<std::path::PathBuf, AppError> {
    app.path()
        .app_data_dir()
        .map_err(|error| path_error("无法定位应用数据目录", &error))
}

/// 按 `model_id` 在清单中查找，未命中返回 [`ErrorCode::ModelMissing`]。
///
/// # Errors
///
/// 清单中不存在该 `model_id` 时返回 [`ErrorCode::ModelMissing`]。
fn find_model_spec(model_id: &str) -> Result<&'static models::ModelSpec, AppError> {
    models::MODEL_MANIFEST
        .iter()
        .find(|spec| spec.id == model_id)
        .ok_or_else(|| {
            AppError::new(
                ErrorCode::ModelMissing,
                format!("未知模型标识：{model_id}"),
            )
        })
}

/// 动态放行本地媒体路径到 Tauri 资源协议 scope（供 WebView 内 `<video>` / `<audio>`
/// 经前端 `convertFileSrc` 加载）。
///
/// 仅对目标文件的**父目录**做单层（`recursive = false`）放行：既能覆盖该文件本身，
/// 又不引入递归通配。放行失败只记录 `tracing::warn!`，**绝不阻断**探测或切片主流程
/// —— 宁可播放器偶发黑屏，也不能让素材导入/试听切片因 scope 问题失败。
///
/// 该 helper 是 `M2-06a` 及后续 `M2-06b` 复用统一口径的唯一入口。
fn allow_media_path(app: &AppHandle, path: &str) {
    let Some(parent) = Path::new(path).parent() else {
        tracing::warn!(path, "媒体路径没有父目录，跳过 asset scope 放行");
        return;
    };
    if let Err(error) = app.asset_protocol_scope().allow_directory(parent, false) {
        tracing::warn!(
            path,
            dir = %parent.display(),
            %error,
            "asset scope 放行失败，预览可能无法加载（已忽略，不阻断主流程）"
        );
    }
}

// ---------------------------------------------------------------------------
// 真实实现
// ---------------------------------------------------------------------------

/// 启动自检：校验内置 Sidecar、LGPL 合规、硬件编码可用性与内置字体。
///
/// # Errors
///
/// 仅在 Tauri 路径 API 不可用时返回错误；环境不完整通过 [`EnvironmentReport`] 表达。
#[tauri::command]
pub async fn check_environment(app: AppHandle) -> Result<EnvironmentReport, AppError> {
    env_check::check_environment(&app).await
}

/// 读取应用设置（`has_remote_api_key` 始终以系统凭据库的实时状态为准）。
///
/// 凭据库访问失败时降级为 `has_remote_api_key = false` 并记录告警，
/// 不让整个设置面板因凭据库故障而不可用。
///
/// # Errors
///
/// 配置文件读取或解析失败时返回 [`AppError`]。
#[tauri::command]
pub async fn get_settings(app: AppHandle) -> Result<AppSettings, AppError> {
    let config_dir = app_config_dir(&app)?;
    let mut settings = config_store::load_settings(&config_dir)?;

    if let Err(error) = secrets::sync_settings_secret_flag(&mut settings) {
        // 降级：不向前端谎报「已配置」，但也不阻断设置面板打开
        tracing::warn!(
            code = error.code.as_str(),
            detail = %error.detail,
            "读取系统凭据失败，hasRemoteApiKey 降级为 false"
        );
        secrets::apply_secret_flag(&mut settings, false);
    }

    Ok(settings)
}

/// 更新应用设置并落盘，返回更新后的完整设置。
///
/// # Errors
///
/// 配置读取或写入失败时返回 [`AppError`]。
#[tauri::command]
pub async fn update_settings(
    app: AppHandle,
    patch: AppSettingsPatch,
) -> Result<AppSettings, AppError> {
    let config_dir = app_config_dir(&app)?;
    let mut settings = config_store::load_settings(&config_dir)?;

    settings.apply_patch(patch);
    config_store::save_settings(&config_dir, &settings)?;

    if let Err(error) = secrets::sync_settings_secret_flag(&mut settings) {
        tracing::warn!(
            code = error.code.as_str(),
            detail = %error.detail,
            "读取系统凭据失败，hasRemoteApiKey 降级为 false"
        );
        secrets::apply_secret_flag(&mut settings, false);
    }

    Ok(settings)
}

/// 写入（或清除）外部 Whisper 兼容 API Key。
///
/// 空字符串表示清除；凭据库故障如实返回错误，由前端弹窗告知用户。
///
/// # Errors
///
/// 系统凭据库不可访问、写入或删除失败时返回 [`AppError`]。
#[tauri::command]
pub async fn set_remote_api_key(api_key: String) -> Result<(), AppError> {
    secrets::set_remote_api_key(&api_key)
}

/// 在系统文件管理器中选中指定路径。
///
/// Windows 使用 `explorer.exe /select,<path>`，macOS 使用 `open -R <path>`。
///
/// # Errors
///
/// 路径不存在，或文件管理器进程启动失败时返回 [`AppError`]。
#[tauri::command]
pub async fn reveal_in_folder(path: String) -> Result<(), AppError> {
    let target = Path::new(&path);
    if !target.exists() {
        return Err(AppError::new(
            ErrorCode::InternalIoError,
            format!("目标路径不存在，无法在文件夹中定位：{path}"),
        ));
    }

    #[cfg(windows)]
    let spawn = {
        let mut command = tokio::process::Command::new("explorer.exe");
        // `/select,` 与路径必须连写为单个参数，explorer 才能正确解析
        command.arg(format!("/select,{}", target.display()));
        command
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
    };

    #[cfg(target_os = "macos")]
    let spawn = {
        let mut command = tokio::process::Command::new("open");
        command
            .arg("-R")
            .arg(target)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
    };

    #[cfg(not(any(windows, target_os = "macos")))]
    let spawn: std::io::Result<std::process::Child> = Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "当前平台不支持在文件管理器中定位",
    ));

    spawn.map(|_| ()).map_err(|error| {
        AppError::new(
            ErrorCode::InternalIoError,
            format!("无法打开文件管理器：{error}"),
        )
    })
}

// ---------------------------------------------------------------------------
// 原生目录选择（M2-06a）
// ---------------------------------------------------------------------------

/// 弹出系统原生目录选择框，返回用户选定的目录绝对路径（用户取消返回 `None`）。
///
/// Windows 下返回的路径保留反斜杠原样，例如 `C:\Users\me\Desktop`。实现采用
/// dialog 插件的**非阻塞回调**形式，并用一次性通道把回调结果桥接回 async 命令，
/// 全程不阻塞 async runtime（**严禁**在 async fn 中直接调用 `blocking_pick_folder`）。
///
/// # Errors
///
/// 目录选择框无法打开（主线程派发失败或回调通道意外关闭），或选择结果无法转换为
/// 本地文件路径时返回 [`ErrorCode::InternalIoError`]。
#[tauri::command]
pub async fn pick_output_dir(app: AppHandle) -> Result<Option<String>, AppError> {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    // dialog 插件内部经 `run_on_main_thread` 派发到主线程，完成后触发回调。
    app.dialog().file().pick_folder(move |folder_path| {
        // 接收端在下方 `receiver.await`；若命令已被放弃则忽略发送失败。
        let _ = sender.send(folder_path);
    });

    let folder = receiver.await.map_err(|_| {
        AppError::with_message(
            ErrorCode::InternalIoError,
            "无法打开目录选择框",
            "目录选择框回调通道意外关闭（事件循环已退出或主线程派发失败）。",
        )
    })?;

    match folder {
        None => Ok(None),
        Some(file_path) => {
            let path = file_path.into_path().map_err(|error| {
                AppError::with_message(
                    ErrorCode::InternalIoError,
                    "无法打开目录选择框",
                    format!("所选目录无法转换为本地文件路径：{error}"),
                )
            })?;
            Ok(Some(path.to_string_lossy().into_owned()))
        }
    }
}

/// 打开原生文件选择框，返回用户选定的媒体文件绝对路径（取消时为 `None`）。
///
/// 与 `pick_folder` 一样经 `run_on_main_thread` 派发，严禁在 async fn 中直接调用
/// 阻塞式 dialog 接口。前端点选文件必须走此命令拿到真实本地路径（浏览器的
/// `<input type="file">` 只能拿到伪造路径，无法传给 Rust 探测）。
///
/// # Errors
///
/// 文件选择框无法打开，或选择结果无法转换为本地文件路径 → [`ErrorCode::InternalIoError`]。
#[tauri::command]
pub async fn pick_media_file(app: AppHandle) -> Result<Option<String>, AppError> {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    app.dialog()
        .file()
        .add_filter(
            "媒体文件",
            &["mp4", "mov", "m4v", "mkv", "webm", "mp3", "m4a", "wav"],
        )
        .pick_file(move |file_path| {
            let _ = sender.send(file_path);
        });

    let picked = receiver.await.map_err(|_| {
        AppError::with_message(
            ErrorCode::InternalIoError,
            "无法打开文件选择框",
            "文件选择框回调通道意外关闭（事件循环已退出或主线程派发失败）。",
        )
    })?;

    match picked {
        None => Ok(None),
        Some(file_path) => {
            let path = file_path.into_path().map_err(|error| {
                AppError::with_message(
                    ErrorCode::InternalIoError,
                    "无法打开文件选择框",
                    format!("所选文件无法转换为本地文件路径：{error}"),
                )
            })?;
            Ok(Some(path.to_string_lossy().into_owned()))
        }
    }
}

// ---------------------------------------------------------------------------
// 占位桩（M2 / M3 接入）
// ---------------------------------------------------------------------------

/// 探测媒体信息并创建素材工作区（`M2-01` 接入，`M2-03` 登记进程内注册表）。
///
/// 探测成功后将 `source_path` 与 `preview_path` 两个文件的父目录动态放行到 asset
/// scope（`M2-06a`），使前端 `convertFileSrc` 能加载本地预览；放行失败仅告警不阻断。
///
/// # Errors
///
/// * 文件不存在 → `MEDIA_NOT_FOUND`；
/// * 后缀/容器不受支持 → `MEDIA_UNSUPPORTED`；
/// * 内置二进制缺失 → `ENV_BINARY_MISSING`；
/// * 探测失败或缺少媒体流 → `MEDIA_CORRUPTED`；
/// * 预览代理生成失败 → `ENCODE_FAILED`；
/// * 作业目录 IO 失败 → `INTERNAL_IO_ERROR`。
#[tauri::command]
pub async fn probe_media(
    app: AppHandle,
    registry: State<'_, Arc<MediaRegistry>>,
    path: String,
) -> Result<MediaAsset, AppError> {
    let asset = media_io::probe_media_command(&app, &path).await?;
    // 动态放行预览所依赖的两个路径（Direct 素材二者相同，重复放行幂等）。
    // 放行失败只告警、不阻断：素材可用性优先于预览可播性。
    allow_media_path(&app, &asset.source_path);
    allow_media_path(&app, &asset.preview_path);
    // 登记成功后才算「可用素材」：释放后立即失效，防止已释放素材启动任务
    registry.register(asset.clone());
    Ok(asset)
}

/// 释放素材对应的临时工作目录并注销注册表（`M2-01` / `M2-03`）。
///
/// 只接受 `asset_id`，绝不接受任意文件系统路径；先注销再清理目录，
/// 因此清理过程中该素材已无法被任何任务取用。目录不存在时幂等成功。
///
/// # Scope 说明
///
/// 此处**不**回撤 asset protocol scope 中已放行的目录：Tauri 2 的 scope 允许列表
/// 随进程生命周期存在、进程退出即失效，回撤既无安全收益，也会引入额外的 API 依赖，
/// 故按设计保持不回撤。
///
/// # Errors
///
/// `asset_id` 非法或目录删除失败时返回 `INTERNAL_IO_ERROR`。
#[tauri::command]
pub async fn release_asset(
    app: AppHandle,
    registry: State<'_, Arc<MediaRegistry>>,
    asset_id: String,
) -> Result<(), AppError> {
    // 先注销：即使后续磁盘清理失败，该素材也不能再启动任务
    let released = registry.release(&asset_id);
    media_io::release_asset_command(&app, &asset_id).await?;
    if released.is_none() {
        tracing::debug!(%asset_id, "释放了未登记的素材（可能已释放过）");
    }
    Ok(())
}

/// 运行 VAD 气口检测（`M2-03` 接入）。
///
/// # Errors
///
/// * 素材未登记或已释放 → `MEDIA_NOT_FOUND`；
/// * 视频无音轨 → `MEDIA_NO_AUDIO_STREAM`；
/// * 缺少内置 VAD 组件 → `ENV_BINARY_MISSING`；
/// * 缺少 Silero 模型 → `MODEL_MISSING`；
/// * 16kHz WAV 提取或检测失败 → `ENCODE_FAILED`。
#[tauri::command]
pub async fn detect_vad_segments(
    app: AppHandle,
    registry: State<'_, Arc<MediaRegistry>>,
    asset_id: String,
    config: CutDetectConfig,
) -> Result<Vec<CutSegment>, AppError> {
    let asset = vad_cut::require_asset(&registry, &asset_id)?;
    vad_cut::detect_vad_segments_command(&app, &asset, &config).await
}

/// 生成目标删减点的试听切片（`M2-03` 接入）。
///
/// 返回切片文件的绝对路径，前端可直接交给 `<audio>` 播放。返回前对该切片文件
/// 动态放行到 asset scope（`M2-06a`）：Direct 素材在 `probe_media` 时作业目录可能
/// 尚未创建，此处必须补放行，否则试听切片无法播放。
///
/// # Errors
///
/// * 素材未登记或已释放 → `MEDIA_NOT_FOUND`；
/// * 视频无音轨 → `MEDIA_NO_AUDIO_STREAM`；
/// * 区间非法或越界 → `INTERNAL_IO_ERROR`；
/// * 切片生成失败 → `ENCODE_FAILED`。
#[tauri::command]
pub async fn render_audition_clip(
    app: AppHandle,
    registry: State<'_, Arc<MediaRegistry>>,
    asset_id: String,
    start_ms: u64,
    end_ms: u64,
) -> Result<String, AppError> {
    let asset = vad_cut::require_asset(&registry, &asset_id)?;
    let clip_path = vad_cut::render_audition_clip_command(&app, &asset, start_ms, end_ms).await?;
    // 切片文件此时已落盘：补放行其父目录（jobs/<asset_id>/），失败仅告警不阻断。
    allow_media_path(&app, &clip_path);
    Ok(clip_path)
}

/// 启动后台单活任务（`M2-02` 接入；`M2-03` 挂载单点气口切除，`M2-04` 挂载字幕提取，
/// `M2-05` 挂载视频瘦身，`M3-01` 挂载「口播一条龙」联合管线）。
///
/// 分派规则：携带 `cut` 且同时携带 `subtitle` / `compress` 时走一条龙联合管线，
/// 否则按 `cut` → `subtitle` → `compress` 的优先级落到对应单点闭环。
///
/// 首个任务获得执行权，其余并发调用拿到结构化 `TASK_BUSY`。
///
/// # Errors
///
/// * 已有任务运行中或正在取消 → `TASK_BUSY`；
/// * `job_id` 非法或作业目录创建失败 → `INTERNAL_IO_ERROR`；
/// * 未指定任何处理模块 → `INTERNAL_IO_ERROR`；
/// * 素材未登记 → `MEDIA_NOT_FOUND`；
/// * 无音轨 → `MEDIA_NO_AUDIO_STREAM`；
/// * 内置 ffmpeg / 字体缺失 → `ENV_BINARY_MISSING`；
/// * 本地 ASR 模型缺失 → `MODEL_MISSING`。
#[tauri::command]
pub async fn start_job(
    app: AppHandle,
    registry: State<'_, Arc<MediaRegistry>>,
    runner: State<'_, Arc<TaskRunner>>,
    request: TaskRequest,
) -> Result<String, AppError> {
    let cache_root = app_cache_dir(&app)?;

    // 一条龙判定必须最先执行，否则 cut + subtitle 会被单点分支吃掉。
    let executor: Arc<dyn JobExecutor> = if pipeline::is_pipeline_request(&request) {
        let (asset, deps) = build_pipeline_deps(&app, &cache_root, &request, &registry).await?;
        Arc::new(PipelineJobExecutor {
            request: request.clone(),
            asset,
            deps,
        })
    } else if request.cut.is_some() {
        let asset = vad_cut::require_asset(&registry, &request.asset_id)?;
        let ffmpeg = env_check::resolve_sidecar(&app, BIN_FFMPEG)?;
        Arc::new(CutJobExecutor {
            request: request.clone(),
            asset,
            ffmpeg,
        })
    } else if request.subtitle.is_some() {
        let (asset, deps) = build_subtitle_deps(&app, &cache_root, &request, &registry).await?;
        Arc::new(SubtitleJobExecutor {
            request: request.clone(),
            asset,
            deps,
        })
    } else if request.compress.is_some() {
        let asset = vad_cut::require_asset(&registry, &request.asset_id)?;
        let ffmpeg = env_check::resolve_sidecar(&app, BIN_FFMPEG)?;
        Arc::new(CompressJobExecutor {
            request: request.clone(),
            asset,
            ffmpeg,
            // v1.0 固定硬件优先；NVENC 等策略可在 v1.x 通过替换该字段接入
            strategy: Arc::new(compress::HardwareFirstEncoder),
        })
    } else {
        return Err(AppError::new(
            ErrorCode::InternalIoError,
            "未指定任何处理模块（cut / subtitle / compress），拒绝启动任务",
        ));
    };

    runner.start(
        JobRequest::from_task_request(&request),
        &cache_root,
        executor,
    )
}

/// 取消正在运行的任务（`M2-02` 接入）。
///
/// `jobId` 必须与当前任务一致；无运行任务时幂等成功。
///
/// # Errors
///
/// * `jobId` 与其他任务不匹配 → `TASK_CANCELLED`；
/// * 子进程未确认退出或作业目录清理失败 → `INTERNAL_IO_ERROR`（不谎报取消成功）。
#[tauri::command]
pub async fn cancel_job(
    runner: State<'_, Arc<TaskRunner>>,
    job_id: String,
) -> Result<(), AppError> {
    // 收尾不完整时 `cancel` 返回结构化错误，此处原样上抛供前端观察，
    // 绝不吞掉 `unreleased_pids` / `cleanup_error`。
    runner.cancel(&job_id).await.map(|_report: CancelReport| ())
}

// ---------------------------------------------------------------------------
// 单点「气口切除」执行器（M2-03）
// ---------------------------------------------------------------------------

/// 真实执行「气口切除」单点闭环的作业执行器。
///
/// 素材快照与 `ffmpeg` 绝对路径都在 IPC 层解析完成（[`crate::task_runner::TaskContext`]
/// 不携带 `AppHandle`），执行期不再触碰任何全局 `PATH` 或环境变量。
struct CutJobExecutor {
    request: TaskRequest,
    asset: MediaAsset,
    ffmpeg: std::path::PathBuf,
}

impl JobExecutor for CutJobExecutor {
    fn execute(&self, ctx: TaskContext) -> BoxJobFuture {
        // 逐字段克隆，避免 future 借用 self 造成生命周期耦合
        let request = self.request.clone();
        let asset = self.asset.clone();
        let ffmpeg = self.ffmpeg.clone();
        Box::pin(async move { vad_cut::run_cut_job(ctx, &request, &asset, &ffmpeg).await })
    }
}

// ---------------------------------------------------------------------------
// 单点「视频瘦身」执行器（M2-05）
// ---------------------------------------------------------------------------

/// 真实执行「视频瘦身」单点闭环的作业执行器。
///
/// 素材快照、`ffmpeg` 绝对路径与编码策略都在 IPC 层解析完成
/// （[`crate::task_runner::TaskContext`] 不携带 `AppHandle`），执行期不再触碰全局 `PATH`。
struct CompressJobExecutor {
    request: TaskRequest,
    asset: MediaAsset,
    ffmpeg: std::path::PathBuf,
    strategy: Arc<dyn compress::VideoEncoder>,
}

impl JobExecutor for CompressJobExecutor {
    fn execute(&self, ctx: TaskContext) -> BoxJobFuture {
        // 逐字段克隆，避免 future 借用 self 造成生命周期耦合
        let request = self.request.clone();
        let asset = self.asset.clone();
        let ffmpeg = self.ffmpeg.clone();
        let strategy = Arc::clone(&self.strategy);
        Box::pin(async move {
            compress::run_compress_job(ctx, &request, &asset, &ffmpeg, strategy.as_ref()).await
        })
    }
}

// ---------------------------------------------------------------------------
// 单点「字幕提取」执行器（M2-04）
// ---------------------------------------------------------------------------

/// 内置离线 ASR CLI 的逻辑名（与 `env_check` 的自检口径一致）。
///
/// `env_check` 中的同名常量为模块私有（本任务边界内不得修改该文件），
/// 因此在 IPC 层按**同一字符串**解析，绝不另造查找规则。
const BIN_ASR: &str = "sherpa-onnx-offline";

/// 随包内置 OFL 中文字体的 Family Name（见 `resources/fonts/SOURCE.md`）。
const BUNDLED_FONT_NAME: &str = "Noto Sans SC";

/// 外部 Whisper 兼容 API 的默认端点（用户未配置 Base URL 时的兜底）。
const DEFAULT_REMOTE_ENDPOINT: &str = "https://api.openai.com/v1/audio/transcriptions";

/// 外部 Whisper 兼容 API 的默认模型名。
const DEFAULT_REMOTE_MODEL: &str = "whisper-1";

/// 真实执行「字幕提取」单点闭环的作业执行器。
///
/// 全部绝对路径（`ffmpeg` / 字体目录 / WAV / 模型目录）与引擎实例都在 IPC 层
/// 解析完成（[`TaskContext`] 不携带 `AppHandle`），执行期不再触碰全局 `PATH`。
struct SubtitleJobExecutor {
    request: TaskRequest,
    asset: MediaAsset,
    deps: SubtitleJobDeps,
}

impl JobExecutor for SubtitleJobExecutor {
    fn execute(&self, ctx: TaskContext) -> BoxJobFuture {
        // 逐字段克隆，避免 future 借用 self 造成生命周期耦合
        let request = self.request.clone();
        let asset = self.asset.clone();
        let deps = SubtitleJobDeps {
            ffmpeg: self.deps.ffmpeg.clone(),
            fonts_dir: self.deps.fonts_dir.clone(),
            font_name: self.deps.font_name.clone(),
            engine: Arc::clone(&self.deps.engine),
            wav_path: self.deps.wav_path.clone(),
        };
        Box::pin(
            async move { crate::subtitle::run_subtitle_job(ctx, &request, &asset, deps).await },
        )
    }
}

/// 依序解析「字幕提取」所需的全部依赖，并回传素材快照（避免重复查注册表）。
///
/// 顺序严格对齐任务书：`require_asset` → `ensure_audio_stream` →
/// `extract_audio_16k`（复用缓存）→ `resolve_sidecar(BIN_FFMPEG)` →
/// `resolve_resource(app, "fonts")` → 本地模型目录 / 远程 API 配置。
///
/// # Errors
///
/// 素材未登记 → `MEDIA_NOT_FOUND`；无音轨 → `MEDIA_NO_AUDIO_STREAM`；
/// 内置 ffmpeg / 字体缺失 → `ENV_BINARY_MISSING`；模型目录缺失 → `MODEL_MISSING`；
/// WAV 提取失败 → `ENCODE_FAILED`；配置读取或客户端初始化失败 → `INTERNAL_IO_ERROR`。
async fn build_subtitle_deps(
    app: &AppHandle,
    cache_root: &Path,
    request: &TaskRequest,
    registry: &MediaRegistry,
) -> Result<(MediaAsset, SubtitleJobDeps), AppError> {
    let asset = vad_cut::require_asset(registry, &request.asset_id)?;
    vad_cut::ensure_audio_stream(&asset)?;

    let job_dir = media_io::asset_job_dir(cache_root, &asset.id)?;
    let wav_path = media_io::extract_audio_16k(
        app,
        Path::new(&asset.source_path),
        &job_dir,
        true,
        asset.duration_ms,
        |_| {},
    )
    .await?;

    let ffmpeg = env_check::resolve_sidecar(app, BIN_FFMPEG)?;

    // 字体目录在解析阶段仅做「尽力定位」：是否必需取自「是否烧录硬字幕」，
    // 绝不静默回退系统字体（真正烧录时由 subtitle / pipeline 强制校验，缺失即报错）。
    let fonts_dir = resolve_fonts_dir(app);

    // 作业级守卫：远程转码与本地 CLI 都需要受管的子进程树强杀能力。
    let guard = Arc::new(crate::process_guard::TaskProcessGuard::new(
        request.job_id.clone(),
    ));

    let config: &SubtitleConfig = request.subtitle.as_ref().ok_or_else(|| {
        AppError::new(
            ErrorCode::InternalIoError,
            "该执行分支要求携带字幕配置（subtitle）",
        )
    })?;

    let engine = build_asr_engine(app, config, guard, &ffmpeg, &job_dir).await?;

    Ok((
        asset,
        SubtitleJobDeps {
            ffmpeg,
            fonts_dir,
            font_name: BUNDLED_FONT_NAME.to_string(),
            engine,
            wav_path,
        },
    ))
}

/// 按字幕配置构造 ASR 引擎实例（单点字幕与一条龙共用）。
///
/// # Errors
///
/// 本地分支：模型目录缺失 → `MODEL_MISSING`；内置 ASR CLI 缺失 → `ENV_BINARY_MISSING`。
/// 远程分支：配置读取失败 → `INTERNAL_IO_ERROR`；HTTP 客户端初始化失败 → `INTERNAL_IO_ERROR`。
async fn build_asr_engine(
    app: &AppHandle,
    config: &SubtitleConfig,
    guard: Arc<crate::process_guard::TaskProcessGuard>,
    ffmpeg: &Path,
    job_dir: &Path,
) -> Result<Arc<dyn AsrEngine>, AppError> {
    let engine: Arc<dyn AsrEngine> = match config.engine {
        AsrEngineKind::LocalSherpa => {
            let model_id = resolve_subtitle_model_id(app, config)?;
            let binary = env_check::resolve_sidecar(app, BIN_ASR)?;
            let model_dir = resolve_asr_model_dir(app, &model_id)?;
            Arc::new(SherpaOnnxAsrAdapter::new(
                binary, model_dir, model_id, guard,
            ))
        }
        AsrEngineKind::RemoteWhisper => {
            let settings = config_store::load_settings(&app_config_dir(app)?)?;
            let endpoint = remote_endpoint(&settings);
            let model = remote_model(&settings);
            let transport = ReqwestTransport::new()?;
            Arc::new(RemoteWhisperApiAdapter::new(
                endpoint,
                model,
                Arc::new(transport),
                Arc::new(KeyringApiKeyProvider),
                ffmpeg.to_path_buf(),
                guard,
                job_dir.to_path_buf(),
            ))
        }
    };
    Ok(engine)
}

/// 解析本次任务使用的本地模型标识。
///
/// 优先级：请求显式指定 → 配置中的默认模型。
fn resolve_subtitle_model_id(app: &AppHandle, config: &SubtitleConfig) -> Result<String, AppError> {
    let explicit = config
        .model_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    if let Some(model_id) = explicit {
        return Ok(model_id.to_string());
    }

    let settings = config_store::load_settings(&app_config_dir(app)?)?;
    let configured = settings.default_model_id.trim();
    if configured.is_empty() {
        return Err(AppError::new(
            ErrorCode::ModelMissing,
            "未指定语音识别模型，且设置中没有默认模型",
        ));
    }
    Ok(configured.to_string())
}

/// 解析本地 ASR 模型目录的绝对路径。
///
/// 顺序与 `resolve_silero_model` 完全同源：
/// `app_data_dir/models/<model_id>/`（生产安装位置，对齐 `docs/spec.md` 第 4.4 节）
/// → 开发期仓库 `tmp/models/<model_id>/`（仅 debug 构建）。
///
/// # Errors
///
/// 两个候选均不存在时返回 [`ErrorCode::ModelMissing`]。
fn resolve_asr_model_dir(app: &AppHandle, model_id: &str) -> Result<std::path::PathBuf, AppError> {
    let mut candidates: Vec<std::path::PathBuf> = Vec::with_capacity(2);
    if let Ok(data_dir) = app.path().app_data_dir() {
        candidates.push(data_dir.join("models").join(model_id));
    }
    #[cfg(debug_assertions)]
    if let Some(manifest_dir) = std::env::var_os("CARGO_MANIFEST_DIR") {
        candidates.push(
            std::path::PathBuf::from(manifest_dir)
                .join("..")
                .join("tmp")
                .join("models")
                .join(model_id),
        );
    }

    candidates
        .into_iter()
        .find(|path| path.is_dir())
        .ok_or_else(|| {
            AppError::new(
                ErrorCode::ModelMissing,
                format!("未找到语音识别模型目录 models/{model_id}，请先在「模型与设置」中完成下载"),
            )
        })
}

/// 从配置推导外部 Whisper 兼容 API 的端点。
///
/// `remoteApiBaseUrl` 既接受完整端点（已含 `/audio/transcriptions`），
/// 也接受 Base URL（如 `https://api.openai.com/v1`），后者自动补齐路径。
fn remote_endpoint(settings: &AppSettings) -> String {
    let base = settings
        .remote_api_base_url
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let Some(base) = base else {
        return DEFAULT_REMOTE_ENDPOINT.to_string();
    };
    let trimmed = base.trim_end_matches('/');
    if trimmed.ends_with("/audio/transcriptions") {
        trimmed.to_string()
    } else {
        format!("{trimmed}/audio/transcriptions")
    }
}

/// 从配置推导远程模型名。
fn remote_model(settings: &AppSettings) -> String {
    settings
        .remote_api_model
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(DEFAULT_REMOTE_MODEL)
        .to_string()
}

// ---------------------------------------------------------------------------
// 「口播一条龙」执行器（M3-01）
// ---------------------------------------------------------------------------

/// 真实执行「口播一条龙」联合管线的作业执行器（`M3-01`）。
///
/// 素材快照与全部绝对路径依赖都在 IPC 层解析完成（[`TaskContext`] 不携带
/// `AppHandle`），执行期不再触碰全局 `PATH`。
struct PipelineJobExecutor {
    request: TaskRequest,
    asset: MediaAsset,
    deps: pipeline::PipelineJobDeps,
}

impl JobExecutor for PipelineJobExecutor {
    fn execute(&self, ctx: TaskContext) -> BoxJobFuture {
        // 逐字段克隆，避免 future 借用 self 造成生命周期耦合
        let request = self.request.clone();
        let asset = self.asset.clone();
        let deps = pipeline::PipelineJobDeps {
            ffmpeg: self.deps.ffmpeg.clone(),
            fonts_dir: self.deps.fonts_dir.clone(),
            font_name: self.deps.font_name.clone(),
            engine: self.deps.engine.as_ref().map(Arc::clone),
        };
        Box::pin(async move { pipeline::run_pipeline_job(ctx, &request, &asset, deps).await })
    }
}

/// 依序解析「口播一条龙」所需的全部依赖，并回传素材快照（避免重复查注册表）。
///
/// 顺序严格对齐任务书：`require_asset` → `ensure_audio_stream` →
/// `resolve_sidecar(BIN_FFMPEG)` → `resolve_resource(app, "fonts")` →
/// （仅携带 `subtitle` 时）作业级守卫 + 作业目录 + ASR 引擎。
///
/// 干净语音 WAV 由 [`pipeline::run_pipeline_job`] 内部用
/// [`pipeline::build_clean_audio_args`] 现场切出，此处**绝不**复用整段素材的
/// 16kHz 音频提取（两者语义不同：一条龙需要「已切除气口」的音频）。
///
/// # Errors
///
/// 素材未登记 → `MEDIA_NOT_FOUND`；无音轨 → `MEDIA_NO_AUDIO_STREAM`；
/// 内置 ffmpeg / 字体缺失 → `ENV_BINARY_MISSING`；模型目录缺失 → `MODEL_MISSING`；
/// 配置读取或客户端初始化失败 → `INTERNAL_IO_ERROR`。
async fn build_pipeline_deps(
    app: &AppHandle,
    cache_root: &Path,
    request: &TaskRequest,
    registry: &MediaRegistry,
) -> Result<(MediaAsset, pipeline::PipelineJobDeps), AppError> {
    let asset = vad_cut::require_asset(registry, &request.asset_id)?;
    vad_cut::ensure_audio_stream(&asset)?;

    let ffmpeg = env_check::resolve_sidecar(app, BIN_FFMPEG)?;

    // 字体目录在解析阶段仅做「尽力定位」：是否必需取自「是否烧录硬字幕」，
    // 绝不静默回退系统字体（真正烧录时由 subtitle / pipeline 强制校验，缺失即报错）。
    let fonts_dir = resolve_fonts_dir(app);

    let engine: Option<Arc<dyn AsrEngine>> = match request.subtitle.as_ref() {
        Some(config) => {
            // 作业级守卫：远程转码与本地 CLI 都需要受管的子进程树强杀能力。
            let guard = Arc::new(crate::process_guard::TaskProcessGuard::new(
                request.job_id.clone(),
            ));
            let job_dir = media_io::asset_job_dir(cache_root, &asset.id)?;
            Some(build_asr_engine(app, config, guard, &ffmpeg, &job_dir).await?)
        }
        None => None,
    };

    Ok((
        asset,
        pipeline::PipelineJobDeps {
            ffmpeg,
            fonts_dir,
            font_name: BUNDLED_FONT_NAME.to_string(),
            engine,
        },
    ))
}

// ---------------------------------------------------------------------------
// 模型管理（M3-03a）
// ---------------------------------------------------------------------------

/// 模型下载进度事件名（前端按 `voxtrim://model-progress` 订阅）。
const EVENT_MODEL_PROGRESS: &str = "voxtrim://model-progress";

/// 发射模型下载进度事件；序列化/派发失败仅告警，不打断下载任务。
fn emit_model_progress(
    app: &AppHandle,
    model_id: &str,
    state: ModelState,
    downloaded_bytes: u64,
    total_bytes: u64,
) {
    let percent = if total_bytes == 0 {
        0.0
    } else {
        (downloaded_bytes as f64 / total_bytes as f64 * 100.0) as f32
    };
    let payload = ModelDownloadProgress {
        model_id: model_id.to_string(),
        state,
        downloaded_bytes,
        total_bytes,
        percent,
    };
    if let Err(error) = app.emit(EVENT_MODEL_PROGRESS, payload) {
        tracing::warn!(%error, "模型下载进度事件发射失败");
    }
}

/// 取回下载取消注册表（`Arc<ModelDownloads>`，由 `lib.rs` 托管）。
fn model_downloads(app: &AppHandle) -> Arc<models::ModelDownloads> {
    app.state::<Arc<models::ModelDownloads>>().inner().clone()
}

/// 列出全部模型状态。
///
/// # Errors
///
/// 无法定位 `app_data_dir` 时返回 [`AppError`]。
#[tauri::command]
pub async fn list_models(app: AppHandle) -> Result<Vec<ModelStatus>, AppError> {
    let root = app_data_dir(&app)?.join("models");
    let statuses: Vec<ModelStatus> = models::MODEL_MANIFEST
        .iter()
        .map(|spec| {
            let (state, installed_bytes) = models::detect_state(&root, spec);
            let expected_bytes = spec.files.iter().map(|file| file.bytes).sum();
            ModelStatus {
                model_id: spec.id.to_string(),
                display_name: spec.display_name.to_string(),
                state,
                installed_bytes,
                expected_bytes,
            }
        })
        .collect();
    Ok(statuses)
}

/// 启动模型断点续传下载（命令立即返回，后台任务持续推进）。
///
/// # Errors
///
/// 未知模型返回 [`ErrorCode::ModelMissing`]；同名下载进行中返回
/// [`ErrorCode::TaskBusy`]；无法定位数据目录或初始化 HTTP 客户端失败时返回对应错误。
#[tauri::command]
pub async fn download_model(
    app: AppHandle,
    model_id: String,
    mirror_url: Option<String>,
) -> Result<(), AppError> {
    let root = app_data_dir(&app)?.join("models");
    let spec = find_model_spec(&model_id)?;

    // 已就绪则幂等返回，不重下。
    if models::detect_state(&root, spec).0 == ModelState::Ready {
        return Ok(());
    }

    let registry = model_downloads(&app);
    let token = match registry.try_begin(&model_id) {
        Some(token) => token,
        None => {
            return Err(AppError::new(
                ErrorCode::TaskBusy,
                "该模型正在下载中，请等待完成或先取消",
            ))
        }
    };

    let client = match reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .build()
    {
        Ok(client) => client,
        Err(error) => {
            registry.remove(&model_id);
            return Err(AppError::new(
                ErrorCode::ModelDownloadFailed,
                format!("初始化 HTTP 客户端失败：{error}"),
            ));
        }
    };

    let total_bytes: u64 = spec.files.iter().map(|file| file.bytes).sum();

    // 进度节流：≥ 150ms 才发射一次；`Fn` 不能直接改状态，用 `Mutex<Option<Instant>>` 承载。
    let progress_app = app.clone();
    let progress_model_id = model_id.clone();
    let last_emit: std::sync::Mutex<Option<Instant>> = std::sync::Mutex::new(None);
    let on_progress = move |downloaded: u64, total: u64| {
        let mut last = match last_emit.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        let now = Instant::now();
        let should_emit = match *last {
            Some(previous) => now.duration_since(previous) >= Duration::from_millis(150),
            None => true,
        };
        if !should_emit {
            return;
        }
        *last = Some(now);
        drop(last);
        emit_model_progress(
            &progress_app,
            &progress_model_id,
            ModelState::Downloading,
            downloaded,
            total,
        );
    };

    emit_model_progress(&app, &model_id, ModelState::Downloading, 0, total_bytes);

    let task_app = app.clone();
    let task_model_id = model_id.clone();
    let task_registry = Arc::clone(&registry);
    tauri::async_runtime::spawn(async move {
        let result = models::download_model(
            &client,
            &root,
            spec,
            mirror_url.as_deref(),
            &token,
            &on_progress,
        )
        .await;
        match result {
            Ok(()) => emit_model_progress(
                &task_app,
                &task_model_id,
                ModelState::Ready,
                total_bytes,
                total_bytes,
            ),
            Err(error) => {
                if error.code == ErrorCode::ModelChecksumMismatch {
                    emit_model_progress(
                        &task_app,
                        &task_model_id,
                        ModelState::ChecksumFailed,
                        0,
                        total_bytes,
                    );
                }
                tracing::warn!(
                    code = error.code.as_str(),
                    detail = %error.detail,
                    model_id = %task_model_id,
                    "模型下载失败"
                );
            }
        }
        task_registry.remove(&task_model_id);
    });

    Ok(())
}

/// 取消模型下载并保留 `.part` 以便续传。
///
/// # Errors
///
/// 当前实现不返回错误；不存在同名下载时幂等成功。
#[tauri::command]
pub async fn cancel_model_download(app: AppHandle, model_id: String) -> Result<(), AppError> {
    model_downloads(&app).cancel(&model_id);
    Ok(())
}

/// 删除本地模型目录释放空间（先取消同名下载，再删除正式与暂存目录）。
///
/// # Errors
///
/// 未知模型返回 [`ErrorCode::ModelMissing`]；目录删除失败返回
/// [`ErrorCode::InternalIoError`]。
#[tauri::command]
pub async fn delete_model(app: AppHandle, model_id: String) -> Result<(), AppError> {
    let spec = find_model_spec(&model_id)?;
    let root = app_data_dir(&app)?.join("models");
    model_downloads(&app).cancel(&model_id);
    models::delete_model(&root, spec).await
}

// ---------------------------------------------------------------------------
// 冷启动清道夫
// ---------------------------------------------------------------------------

/// 冷启动清道夫：无条件清空 `app_cache_dir/jobs/` 下的全部历史残留子目录。
///
/// 对齐 `docs/spec.md` 第 7.1 节：桌面端单机重启后，旧预览与残余中间产物
/// 均视为过期垃圾。目录不存在时幂等忽略；单个子目录删除失败仅记录 `warn`
/// 日志，**不阻断启动**。
///
/// 返回被成功清理的子目录数量，便于日志与测试断言。
pub fn cold_start_scavenger(app: &AppHandle) -> usize {
    let cache_dir = match app.path().app_cache_dir() {
        Ok(dir) => dir,
        Err(error) => {
            tracing::warn!(%error, "无法定位应用缓存目录，跳过冷启动清理");
            return 0;
        }
    };

    let jobs_dir = cache_dir.join("jobs");
    let entries = match std::fs::read_dir(&jobs_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            // 首次启动尚无 jobs 目录，属正常路径
            return 0;
        }
        Err(error) => {
            tracing::warn!(%error, dir = %jobs_dir.display(), "无法读取作业目录，跳过冷启动清理");
            return 0;
        }
    };

    let mut removed = 0usize;
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        // 仅清理目录；jobs/ 下不应存在散落文件，若有则一并清理
        let result = if path.is_dir() {
            std::fs::remove_dir_all(&path)
        } else {
            std::fs::remove_file(&path)
        };
        match result {
            Ok(()) => removed += 1,
            Err(error) => {
                tracing::warn!(%error, path = %path.display(), "清理历史作业残留失败，已跳过");
            }
        }
    }

    if removed > 0 {
        tracing::info!(removed, "冷启动已完成历史作业缓存清理");
    }
    removed
}

/// 保留给后续命令使用的 Resource 路径辅助（当前未导出为命令）。
///
/// 便于 `M2` 各模块复用统一的资源目录解析口径。
#[must_use]
pub fn resolve_resource(app: &AppHandle, relative: &str) -> Option<std::path::PathBuf> {
    app.path().resolve(relative, BaseDirectory::Resource).ok()
}

/// 解析随包内置字体目录（`resources/fonts/`）。
///
/// 开发期优先 `CARGO_MANIFEST_DIR/resources/fonts`（`pnpm tauri dev` 与直接跑
/// `target/debug/voxtrim.exe` 时 Tauri `BaseDirectory::Resource` 指向 `target/debug`，
/// 该目录并无 `fonts/`）；生产期回退 Tauri Resource 下的 `fonts/`。
///
/// 注意：此处**不在解析阶段强制校验目录存在性**——字体是否必需只取决于「是否烧录
/// 硬字幕」，由 `subtitle` / `pipeline` 在真正烧录时判定。避免「只要 SRT/TXT、
/// 不烧录」也被字体缺失阻断。
#[must_use]
fn resolve_fonts_dir(app: &AppHandle) -> std::path::PathBuf {
    if let Some(manifest_dir) = std::env::var_os("CARGO_MANIFEST_DIR") {
        let dev = std::path::PathBuf::from(manifest_dir)
            .join("resources")
            .join("fonts");
        if dev.is_dir() {
            return dev;
        }
    }
    resolve_resource(app, "fonts").unwrap_or_else(|| std::path::PathBuf::from("fonts"))
}
