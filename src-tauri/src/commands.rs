//! Tauri IPC 命令实现（对齐 `docs/spec.md` 第 3.1 节全部 15 个 Command）。
//!
//! # 落地范围
//!
//! * **真实实现**：`check_environment`、`get_settings`、`update_settings`、
//!   `set_remote_api_key`、`reveal_in_folder`、`probe_media` 与 `release_asset`
//!   （`M2-01` 接入 [`crate::media_io`]），以及冷启动清道夫
//!   [`cold_start_scavenger`]。
//! * **占位桩**：VAD、字幕、任务调度与模型管理相关的 8 个命令，
//!   统一返回 [`ErrorCode::InternalIoError`] 并附带明确的中文说明，
//!   保证 IPC 签名完备、前端可先行对接（真实实现由 `M2`/`M3` 各原子任务接入）。
//!
//! # 铁律
//!
//! * 所有命令统一返回 `Result<T, AppError>`（AGENTS.md 第 6.2 节）；
//! * 生产路径严禁 `.unwrap()` / `.expect()` / `panic!()` / `todo!()`；
//! * 凭据库故障**不得**让设置面板整体不可用 —— 按降级策略处理并记 `warn` 日志。

use std::path::Path;
use std::sync::Arc;

use tauri::path::BaseDirectory;
use tauri::{AppHandle, Manager, State};

use crate::config_store::{self, AppSettings, AppSettingsPatch};
use crate::domain::{
    CutDetectConfig, CutSegment, EnvironmentReport, MediaAsset, ModelStatus, TaskRequest,
};
use crate::env_check::{self, BIN_FFMPEG};
use crate::error::{AppError, ErrorCode};
use crate::media_io;
use crate::secrets;
use crate::task_runner::{
    BoxJobFuture, CancelReport, JobExecutor, JobRequest, TaskContext, TaskRunner,
};
use crate::vad_cut::{self, MediaRegistry};

/// 占位桩统一错误文案。
const NOT_IMPLEMENTED: &str = "该功能尚未实现，将在后续任务中接入";

/// 构造「功能尚未实现」错误。
fn not_implemented() -> AppError {
    AppError::with_message(
        ErrorCode::InternalIoError,
        NOT_IMPLEMENTED,
        "M1-03b 仅注册 IPC 命令桩，具体实现在后续原子任务中接入。",
    )
}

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
// 占位桩（M2 / M3 接入）
// ---------------------------------------------------------------------------

/// 探测媒体信息并创建素材工作区（`M2-01` 接入，`M2-03` 登记进程内注册表）。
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
    // 登记成功后才算「可用素材」：释放后立即失效，防止已释放素材启动任务
    registry.register(asset.clone());
    Ok(asset)
}

/// 释放素材对应的临时工作目录并注销注册表（`M2-01` / `M2-03`）。
///
/// 只接受 `asset_id`，绝不接受任意文件系统路径；先注销再清理目录，
/// 因此清理过程中该素材已无法被任何任务取用。目录不存在时幂等成功。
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
/// 返回切片文件的绝对路径，前端可直接交给 `<audio>` 播放。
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
    vad_cut::render_audition_clip_command(&app, &asset, start_ms, end_ms).await
}

/// 启动后台单活任务（`M2-02` 接入；`M2-03` 挂载单点气口切除）。
///
/// 首个任务获得执行权，其余并发调用拿到结构化 `TASK_BUSY`。
///
/// # Errors
///
/// * 已有任务运行中或正在取消 → `TASK_BUSY`；
/// * `job_id` 非法或作业目录创建失败 → `INTERNAL_IO_ERROR`；
/// * 素材未登记 → `MEDIA_NOT_FOUND`；
/// * 内置 ffmpeg 缺失 → `ENV_BINARY_MISSING`。
#[tauri::command]
pub async fn start_job(
    app: AppHandle,
    registry: State<'_, Arc<MediaRegistry>>,
    runner: State<'_, Arc<TaskRunner>>,
    request: TaskRequest,
) -> Result<String, AppError> {
    let cache_root = app_cache_dir(&app)?;

    // 仅当请求携带气口切除时走真实执行器；其余组合由占位骨架如实报错。
    let executor: Arc<dyn JobExecutor> = if request.cut.is_some() {
        let asset = vad_cut::require_asset(&registry, &request.asset_id)?;
        let ffmpeg = env_check::resolve_sidecar(&app, BIN_FFMPEG)?;
        Arc::new(CutJobExecutor {
            request: request.clone(),
            asset,
            ffmpeg,
        })
    } else {
        Arc::new(PipelineStageExecutor)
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
// 任务调度骨架（M2-02）
// ---------------------------------------------------------------------------

/// 每个模拟阶段的持续时间（总耗时约 1 秒，足够人工触发取消）。
const MOCK_STAGE_DURATION: std::time::Duration = std::time::Duration::from_millis(300);

/// 本阶段的**调度骨架执行器**：只打通状态机、受管启动器与进度推流。
///
/// 它**不会**产出任何伪造的成片、字幕或成功结果：走完全部阶段后如实返回
/// 「管线尚未实现」错误，避免让前端误以为媒体处理已经可用。
/// 真实的切气口 / ASR / 压缩管线由 `M2-03`～`M3-01` 以新的
/// [`JobExecutor`] 实现接入，直接复用 [`TaskContext`] 提供的
/// 受管子进程启动器与进度上报器。
#[derive(Debug, Default)]
struct PipelineStageExecutor;

impl JobExecutor for PipelineStageExecutor {
    fn execute(&self, ctx: TaskContext) -> BoxJobFuture {
        Box::pin(async move {
            const STAGES: [(crate::domain::JobStage, f32, &str); 3] = [
                (crate::domain::JobStage::Probing, 5.0, "正在校验素材信息..."),
                (
                    crate::domain::JobStage::PreparingMedia,
                    15.0,
                    "正在准备媒体...",
                ),
                (crate::domain::JobStage::Finalizing, 95.0, "正在收尾..."),
            ];

            // 令牌在循环外克隆一次，保证整个执行过程响应同一个取消信号
            let cancel = ctx.cancel_token();

            for (stage, percent, message) in STAGES {
                ctx.reporter().report(stage, percent, message);

                // 每个阶段都可被取消打断：这里响应 CancellationToken，
                // 而不是用不可中断的 sleep 假装可取消。
                tokio::select! {
                    () = cancel.cancelled() => {
                        return Err(AppError::new(
                            ErrorCode::TaskCancelled,
                            "任务已被取消",
                        ));
                    }
                    () = tokio::time::sleep(MOCK_STAGE_DURATION) => {}
                }
            }

            // 如实失败：本阶段不实现真实媒体管线，绝不伪造成功结果。
            Err(AppError::with_message(
                ErrorCode::InternalIoError,
                "媒体处理管线尚未接入，本次任务仅验证调度与取消能力。",
                "M2-02 只提供任务调度骨架；真实管线由 M2-03 起的执行器实现。",
            ))
        })
    }
}

// ---------------------------------------------------------------------------
// 占位桩（M3 接入）
// ---------------------------------------------------------------------------

/// 列出全部模型状态（`M3-03` 接入）。
///
/// # Errors
///
/// 始终返回「尚未实现」错误。
#[tauri::command]
pub async fn list_models() -> Result<Vec<ModelStatus>, AppError> {
    Err(not_implemented())
}

/// 启动模型断点续传下载（`M3-03` 接入）。
///
/// # Errors
///
/// 始终返回「尚未实现」错误。
#[tauri::command]
pub async fn download_model(model_id: String, mirror_url: Option<String>) -> Result<(), AppError> {
    let _ = (model_id, mirror_url);
    Err(not_implemented())
}

/// 取消模型下载并保留 `.part` 以便续传（`M3-03` 接入）。
///
/// # Errors
///
/// 始终返回「尚未实现」错误。
#[tauri::command]
pub async fn cancel_model_download(model_id: String) -> Result<(), AppError> {
    let _ = model_id;
    Err(not_implemented())
}

/// 删除本地模型目录释放空间（`M3-03` 接入）。
///
/// # Errors
///
/// 始终返回「尚未实现」错误。
#[tauri::command]
pub async fn delete_model(model_id: String) -> Result<(), AppError> {
    let _ = model_id;
    Err(not_implemented())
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
