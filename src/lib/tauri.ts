/**
 * 强类型 Tauri IPC 调用封装。
 *
 * 所有 16 个命令与 `src-tauri/src/commands.rs` 中的函数一一对应
 * （Rust `snake_case` 函数名 → TS `camelCase` 函数名）。
 *
 * 铁律（AGENTS.md 第 6.2 节 / spec 第 3 节）：
 * - 严禁 `any` 与 `@ts-ignore`；
 * - `invoke` / `listen` 一律显式标注泛型，保证返回值与事件负载类型对齐；
 * - 参数对象键名必须与 Rust 命令入参名严格一致（Tauri 按参数名反序列化）。
 */

import { convertFileSrc, invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";

import type {
  AppSettings,
  AppSettingsPatch,
  CutDetectConfig,
  CutSegment,
  EnvironmentReport,
  JobCancelledEvent,
  JobFailedEvent,
  JobProgress,
  JobResult,
  MediaAsset,
  ModelDownloadProgress,
  ModelStatus,
  TaskRequest,
} from "@/types/ipc";

/* -------------------------------------------------------------------------- */
/* Commands（spec.md 第 3.1 节全部 16 个）                                     */
/* -------------------------------------------------------------------------- */

/**
 * 将本地绝对路径转换为 `asset:` 协议 URL，供 `<video>` / `<audio>` 直接播放。
 *
 * `M2-06a` 已在 `probe_media` 时把素材与预览代理的父目录动态放行到 asset scope，
 * 因此 `previewPath` 与试听切片路径均可被 WebView 加载。
 */
export const toMediaSrc = (path: string): string => convertFileSrc(path);

/** 打开系统原生目录选择框，用户取消时返回 `null`。 */
export const pickOutputDir = (): Promise<string | null> =>
  invoke<string | null>("pick_output_dir");

/** 打开系统原生文件选择框选择媒体文件，用户取消时返回 `null`。 */
export const pickMediaFile = (): Promise<string | null> =>
  invoke<string | null>("pick_media_file");

/** 校验内置 Sidecar、LGPL 合规、硬件编码可用性与内置字体。 */
export const checkEnvironment = (): Promise<EnvironmentReport> =>
  invoke<EnvironmentReport>("check_environment");

/** 探测媒体信息，创建 `asset_id` 对应工作区。 */
export const probeMedia = (path: string): Promise<MediaAsset> =>
  invoke<MediaAsset>("probe_media", { path });

/** 用户移除素材或切换文件时立即清理其预览代理等临时目录。 */
export const releaseAsset = (assetId: string): Promise<void> =>
  invoke<void>("release_asset", { assetId });

/** 提取 16kHz WAV（复用缓存）并运行本地 VAD，返回分段列表。 */
export const detectVadSegments = (
  assetId: string,
  config: CutDetectConfig,
): Promise<CutSegment[]> =>
  invoke<CutSegment[]>("detect_vad_segments", { assetId, config });

/** 截取目标删减点前后各 1 秒的试听切片，返回本地路径。 */
export const renderAuditionClip = (
  assetId: string,
  startMs: number,
  endMs: number,
): Promise<string> =>
  invoke<string>("render_audition_clip", { assetId, startMs, endMs });

/** 校验参数并启动后台单活任务，返回 `job_id`。 */
export const startJob = (request: TaskRequest): Promise<string> =>
  invoke<string>("start_job", { request });

/** 触发取消并执行进程树强杀与临时目录回收。 */
export const cancelJob = (jobId: string): Promise<void> =>
  invoke<void>("cancel_job", { jobId });

/** 返回清单中所有模型状态与磁盘占用。 */
export const listModels = (): Promise<ModelStatus[]> =>
  invoke<ModelStatus[]>("list_models");

/** 异步启动断点续传下载 + SHA256 校验。 */
export const downloadModel = (
  modelId: string,
  mirrorUrl?: string,
): Promise<void> =>
  invoke<void>("download_model", { modelId, mirrorUrl });

/** 中止下载并保留 `.part` 文件以便下次续传。 */
export const cancelModelDownload = (modelId: string): Promise<void> =>
  invoke<void>("cancel_model_download", { modelId });

/** 删除本地模型目录释放空间。 */
export const deleteModel = (modelId: string): Promise<void> =>
  invoke<void>("delete_model", { modelId });

/** 返回脱敏配置（含 `hasRemoteApiKey`，严禁包含明文 Key）。 */
export const getSettings = (): Promise<AppSettings> =>
  invoke<AppSettings>("get_settings");

/** 更新并落盘配置，返回更新后的完整设置。 */
export const updateSettings = (
  patch: AppSettingsPatch,
): Promise<AppSettings> => invoke<AppSettings>("update_settings", { patch });

/** 通过系统凭据库安全写入（空字符串视为清除）。 */
export const setRemoteApiKey = (apiKey: string): Promise<void> =>
  invoke<void>("set_remote_api_key", { apiKey });

/** 在 Explorer / Finder 中选中目标产物。 */
export const revealInFolder = (path: string): Promise<void> =>
  invoke<void>("reveal_in_folder", { path });

/* -------------------------------------------------------------------------- */
/* Events（spec.md 第 3.2 节全部 5 个）                                        */
/* -------------------------------------------------------------------------- */

/** 事件名常量，避免各处手写字符串造成拼写漂移。 */
export const EVENT_JOB_PROGRESS = "voxtrim://job-progress";
export const EVENT_JOB_FINISHED = "voxtrim://job-finished";
export const EVENT_JOB_FAILED = "voxtrim://job-failed";
export const EVENT_JOB_CANCELLED = "voxtrim://job-cancelled";
export const EVENT_MODEL_PROGRESS = "voxtrim://model-progress";

/** 任务进度（阶段切换立即发射；同阶段内节流 ≥ 150ms）。 */
export const onJobProgress = (
  callback: (progress: JobProgress) => void,
): Promise<UnlistenFn> =>
  listen<JobProgress>(EVENT_JOB_PROGRESS, (event) => {
    callback(event.payload);
  });

/** 任务成功落盘并清理完临时目录后发射。 */
export const onJobFinished = (
  callback: (result: JobResult) => void,
): Promise<UnlistenFn> =>
  listen<JobResult>(EVENT_JOB_FINISHED, (event) => {
    callback(event.payload);
  });

/** 任务因错误终止且清理完临时目录后发射。 */
export const onJobFailed = (
  callback: (event: JobFailedEvent) => void,
): Promise<UnlistenFn> =>
  listen<JobFailedEvent>(EVENT_JOB_FAILED, (event) => {
    callback(event.payload);
  });

/** 取消流程全部完成后发射。 */
export const onJobCancelled = (
  callback: (event: JobCancelledEvent) => void,
): Promise<UnlistenFn> =>
  listen<JobCancelledEvent>(EVENT_JOB_CANCELLED, (event) => {
    callback(event.payload);
  });

/** 模型下载进度（节流 ≥ 150ms）与校验结果状态变更。 */
export const onModelProgress = (
  callback: (progress: ModelDownloadProgress) => void,
): Promise<UnlistenFn> =>
  listen<ModelDownloadProgress>(EVENT_MODEL_PROGRESS, (event) => {
    callback(event.payload);
  });
