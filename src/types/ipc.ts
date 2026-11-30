/**
 * VoxTrim 强类型 IPC 契约（Rust ↔ TypeScript 1:1 对齐）。
 *
 * 权威来源：`src-tauri/src/domain.rs`、`src-tauri/src/error.rs`、
 * `src-tauri/src/config_store.rs`。
 *
 * 约定：
 * - 字段名一律 camelCase（对应 Rust 侧 `#[serde(rename_all = "camelCase")]`）；
 * - 时间基准一律 `number`（对应 Rust `u64` 毫秒），禁止使用浮点秒数；
 * - 枚举一律小写驼峰字面量联合类型（对应 Rust 枚举变体的 camelCase 序列化）；
 * - 可空字段使用 `| null`（对应 Rust `Option<T>`），**不使用** `undefined`。
 *
 * 铁律（AGENTS.md 第 6.2 节）：本文件严禁出现 `any` 或 `@ts-ignore`。
 */

/* -------------------------------------------------------------------------- */
/* 2.1 媒体资产与片段结构                                                      */
/* -------------------------------------------------------------------------- */

export type MediaKind = "video" | "audio";

export interface MediaAsset {
  id: string;
  sourcePath: string;
  fileName: string;
  fileSizeBytes: number;
  kind: MediaKind;
  durationMs: number;
  container: string;
  videoCodec: string | null;
  audioCodec: string | null;
  width: number | null;
  height: number | null;
  sampleRate: number | null;
  channels: number | null;
  isVfr: boolean;
  nominalFps: number | null;
  needsProxy: boolean;
  previewPath: string;
}

export type SegmentKind = "speech" | "silence";

export interface CutSegment {
  id: string;
  startMs: number;
  endMs: number;
  kind: SegmentKind;
  keep: boolean;
}

export interface SubtitleCue {
  index: number;
  startMs: number;
  endMs: number;
  text: string;
}

/* -------------------------------------------------------------------------- */
/* 2.2 任务入参（单点 & 一条龙统一契约）                                        */
/* -------------------------------------------------------------------------- */

export type CutConservatism = "conservative" | "balanced" | "tight";

export interface CutDetectConfig {
  conservatism: CutConservatism;
  minSpeechMs: number;
  mergeGapMs: number;
}

export interface CutConfig {
  segments: CutSegment[];
}

export type AsrEngineKind = "localSherpa" | "remoteWhisper";

export type SubtitleStyleId = "classicWhiteOutline" | "softBoxDark";

export interface SubtitleConfig {
  engine: AsrEngineKind;
  modelId: string | null;
  language: string;
  exportSrt: boolean;
  exportTxt: boolean;
  burnIn: boolean;
  styleId: SubtitleStyleId;
}

export type CompressPreset = "original" | "wechat25MB" | "social100MB";

export interface CompressConfig {
  preset: CompressPreset;
}

export interface TaskRequest {
  jobId: string;
  assetId: string;
  outputDir: string;
  outputBaseName: string;
  cut: CutConfig | null;
  subtitle: SubtitleConfig | null;
  compress: CompressConfig | null;
}

/* -------------------------------------------------------------------------- */
/* 2.3 管线执行流与进度/结果契约                                                */
/* -------------------------------------------------------------------------- */

export type JobStage =
  | "probing"
  | "preparingMedia"
  | "detectingVad"
  | "transcribing"
  | "rendering"
  | "finalizing";

export interface JobProgress {
  jobId: string;
  stage: JobStage;
  percent: number;
  etaSeconds: number | null;
  message: string;
}

export interface JobResult {
  jobId: string;
  outputMediaPath: string | null;
  outputSrtPath: string | null;
  outputTxtPath: string | null;
  outputSizeBytes: number | null;
  finalDurationMs: number;
  elapsedMs: number;
  subtitleCues: SubtitleCue[];
}

/* -------------------------------------------------------------------------- */
/* 6.1 结构化错误（spec.md 第 6.1 节全部 16 个错误码）                          */
/* -------------------------------------------------------------------------- */

export type ErrorCode =
  | "ENV_BINARY_MISSING"
  | "ENV_GPL_VIOLATION"
  | "MEDIA_NOT_FOUND"
  | "MEDIA_UNSUPPORTED"
  | "MEDIA_CORRUPTED"
  | "MEDIA_NO_AUDIO_STREAM"
  | "MODEL_MISSING"
  | "MODEL_DOWNLOAD_FAILED"
  | "MODEL_CHECKSUM_MISMATCH"
  | "INFER_TIMEOUT"
  | "INFER_REMOTE_AUTH_FAILED"
  | "INFER_REMOTE_RATE_LIMIT"
  | "ENCODE_FAILED"
  | "TASK_BUSY"
  | "TASK_CANCELLED"
  | "INTERNAL_IO_ERROR";

export interface AppError {
  code: ErrorCode;
  userMessage: string;
  detail: string;
  retryable: boolean;
}

/* -------------------------------------------------------------------------- */
/* 3.1 / 3.2 环境自检、配置与模型状态                                          */
/* -------------------------------------------------------------------------- */

export interface EnvironmentReport {
  ffmpegReady: boolean;
  ffprobeReady: boolean;
  gplViolation: boolean;
  libassReady: boolean;
  openh264Ready: boolean;
  bundledFontReady: boolean;
  hwEncoder: string | null;
  vadBinaryReady: boolean;
  asrBinaryReady: boolean;
  issues: string[];
}

export type ThemeMode = "system" | "light" | "dark";

export interface AppSettings {
  schemaVersion: number;
  theme: ThemeMode;
  reduceTransparency: boolean;
  defaultOutputDir: string | null;
  preferredMirror: string | null;
  defaultAsrEngine: AsrEngineKind;
  defaultModelId: string;
  remoteApiBaseUrl: string | null;
  remoteApiModel: string | null;
  hasRemoteApiKey: boolean;
}

/**
 * 配置补丁：仅提交用户实际改动过的字段。
 *
 * 注意：`defaultOutputDir` / `preferredMirror` / `remoteApiBaseUrl` /
 * `remoteApiModel` 传入空白字符串表示「清除该设置」（Rust 侧归一为 `None`）。
 */
export interface AppSettingsPatch {
  theme?: ThemeMode;
  reduceTransparency?: boolean;
  defaultOutputDir?: string;
  preferredMirror?: string;
  defaultAsrEngine?: AsrEngineKind;
  defaultModelId?: string;
  remoteApiBaseUrl?: string;
  remoteApiModel?: string;
}

export type ModelState =
  | "notDownloaded"
  | "downloading"
  | "ready"
  | "checksumFailed";

export interface ModelStatus {
  modelId: string;
  displayName: string;
  state: ModelState;
  installedBytes: number | null;
  expectedBytes: number;
}

export interface ModelDownloadProgress {
  modelId: string;
  state: ModelState;
  downloadedBytes: number;
  totalBytes: number;
  percent: number;
}

/* -------------------------------------------------------------------------- */
/* 3.2 事件负载                                                                */
/* -------------------------------------------------------------------------- */

export interface JobFailedEvent {
  jobId: string;
  error: AppError;
}

export interface JobCancelledEvent {
  jobId: string;
}

/* -------------------------------------------------------------------------- */
/* 前端本地视图模型（非 IPC 契约，仅用于 UI 壳子）                              */
/* -------------------------------------------------------------------------- */

/** 4+1 导航入口标识。 */
export type WorkflowId = "oneStop" | "cut" | "subtitle" | "compress" | "settings";
