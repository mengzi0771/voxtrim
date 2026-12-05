/**
 * VoxTrim 全局状态（Zustand）。
 *
 * 职责边界：
 * - 持有环境自检报告、应用设置与当前激活工作流（`M1-04`）；
 * - 派生 `reduceTransparency`（用户设置 ∪ 系统偏好），并监听系统偏好变化；
 * - 承载「三大独立单点模块」的素材与任务切片（`M2-06b`，按用户裁决扩展本 store）。
 *
 * 事件订阅**不在本 store 内注册**：由 `App.tsx` 的 `useEffect` 统一订阅四个任务
 * 事件并 `dispatch` 到本 store（见 `App.tsx`）。
 *
 * 铁律（AGENTS.md 第 6.2 节）：严禁 `any` / `@ts-ignore`。
 */

import type { UnlistenFn } from "@tauri-apps/api/event";
import { create } from "zustand";

import {
  cancelJob as cancelJobIpc,
  cancelModelDownload as cancelModelDownloadApi,
  checkEnvironment,
  deleteModel as deleteModelApi,
  detectVadSegments,
  downloadModel as downloadModelApi,
  getSettings,
  listModels as listModelsApi,
  onModelProgress,
  probeMedia,
  releaseAsset,
  setRemoteApiKey as setRemoteApiKeyApi,
  startJob as startJobIpc,
  updateSettings as updateSettingsApi,
} from "@/lib/tauri";
import type {
  AppError,
  AppSettings,
  AppSettingsPatch,
  CompressPreset,
  CutDetectConfig,
  CutSegment,
  EnvironmentReport,
  JobProgress,
  JobResult,
  MediaAsset,
  ModelDownloadProgress,
  ModelStatus,
  SubtitleConfig,
  TaskRequest,
  WorkflowId,
} from "@/types/ipc";

/** 任务终态/运行态（前端视图状态，与后端事件联动）。 */
export type JobPhase = "idle" | "running" | "success" | "failed" | "cancelled";

/** 系统「减弱透明效果」媒体查询。 */
const REDUCE_TRANSPARENCY_QUERY = "(prefers-reduced-transparency: reduce)";

/** 「字幕提取」默认配置（引擎与模型在加载设置后按默认值补齐）。 */
const DEFAULT_SUBTITLE_CONFIG: SubtitleConfig = {
  engine: "localSherpa",
  modelId: null,
  language: "zh",
  exportSrt: true,
  exportTxt: false,
  burnIn: false,
  styleId: "classicWhiteOutline",
};

/**
 * 读取系统「减弱透明」偏好。
 *
 * 部分 WebView 版本不支持该媒体特性（`matchMedia` 返回的 `matches` 恒为
 * `false`），此时静默视为「未开启」，由用户设置开关兜底。
 */
function systemPrefersReducedTransparency(): boolean {
  if (typeof window === "undefined" || typeof window.matchMedia !== "function") {
    return false;
  }
  return window.matchMedia(REDUCE_TRANSPARENCY_QUERY).matches;
}

/**
 * 由「用户设置」与「系统偏好」共同推导最终是否减弱透明效果。
 *
 * 任一为真即降级（AGENTS.md 第 4.2 节 / spec 第 8.3 节）。
 */
export function deriveReduceTransparency(
  settings: AppSettings | null,
  systemPrefers: boolean,
): boolean {
  return (settings?.reduceTransparency ?? false) || systemPrefers;
}

/** `unknown` 是否为普通对象（用于类型守卫前置判断）。 */
function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null;
}

/**
 * `AppError` 结构化错误类型守卫。
 *
 * IPC 抛出的错误是 `unknown`，必须收窄后才能读取 `userMessage`（AGENTS.md 第 6.2 节）。
 */
export function isAppError(value: unknown): value is AppError {
  if (!isRecord(value)) {
    return false;
  }
  return (
    typeof value.code === "string" &&
    typeof value.userMessage === "string" &&
    typeof value.detail === "string" &&
    typeof value.retryable === "boolean"
  );
}

/** 将任意 `unknown` 错误转换为可展示文案。 */
export function toErrorMessage(error: unknown): string {
  if (isAppError(error)) {
    return error.userMessage;
  }
  if (error instanceof Error) {
    return error.message;
  }
  return String(error);
}

interface AppState {
  /** 环境自检报告；未完成自检时为 `null`。 */
  envReport: EnvironmentReport | null;
  /** 环境自检进行中。 */
  envChecking: boolean;
  /** 环境自检失败时的错误文案（用于 UI 提示）。 */
  envError: string | null;
  /** 当前激活的 4+1 工作流；`null` 表示尚未选择。 */
  activeWorkflow: WorkflowId | null;
  /** 应用设置；加载完成前为 `null`。 */
  settings: AppSettings | null;
  /** 设置加载中。 */
  settingsLoading: boolean;
  /** 设置加载失败时的错误文案。 */
  settingsError: string | null;
  /** 最终是否减弱透明效果（用户设置 ∪ 系统偏好）。 */
  reduceTransparency: boolean;

  /* ------------------------------- 素材切片 ------------------------------- */
  /** 已探测成功的媒体素材；`null` 表示尚未入场。 */
  asset: MediaAsset | null;
  /** 媒体探测进行中。 */
  assetLoading: boolean;
  /** 媒体探测失败文案。 */
  assetError: string | null;

  /* ----------------------------- 气口切除切片 ----------------------------- */
  /** VAD 检测出的分段列表。 */
  cutSegments: CutSegment[];
  /** 气口检测进行中。 */
  cutDetecting: boolean;
  /** 气口检测失败的用户可读文案；成功后清空。 */
  cutDetectError: string | null;
  /** 气口检测失败是否可重试（取自 `AppError.retryable`，无音轨等硬约束为 false）。 */
  cutDetectRetryable: boolean;

  /* ------------------------------- 任务切片 ------------------------------- */
  /** 当前运行中任务的 `jobId`。 */
  jobId: string | null;
  /** 最近一次进度事件。 */
  jobProgress: JobProgress | null;
  /** 任务成功结果。 */
  jobResult: JobResult | null;
  /** 任务失败的结构化错误。 */
  jobError: AppError | null;
  /** 任务视图状态。 */
  jobPhase: JobPhase;

  /* ------------------------------ 模型管理 ------------------------------ */
  /** 清单中全部模型状态（顺序与后端 `MODEL_MANIFEST` 一致）。 */
  models: ModelStatus[];
  /** 模型列表加载中。 */
  modelsLoading: boolean;
  /** 模型操作错误（面向用户的中文提示）。 */
  modelsError: string | null;
  /** 按 `modelId` 索引的实时下载进度（仅 `downloading` 期间存在）。 */
  modelProgress: Record<string, ModelDownloadProgress>;

  /** 拉取全部模型状态。 */
  loadModels: () => Promise<void>;
  /** 启动下载（命令立即返回，进度走事件）。 */
  startModelDownload: (modelId: string) => Promise<void>;
  /** 取消下载并保留 `.part` 以便续传。 */
  requestCancelModelDownload: (modelId: string) => Promise<void>;
  /** 删除本地模型文件释放磁盘。 */
  removeModel: (modelId: string) => Promise<void>;
  /** 合并一条下载进度事件（局部更新，不整体替换）。 */
  applyModelProgress: (progress: ModelDownloadProgress) => void;

  /* ------------------------------ 设置写入 ------------------------------ */
  /** 提交设置补丁；成功返回 `true` 并同步 `settings`。 */
  updateSettings: (patch: AppSettingsPatch) => Promise<boolean>;
  /** 写入外部 API Key（空串表示清除）；成功返回 `true`。 */
  saveRemoteApiKey: (apiKey: string) => Promise<boolean>;

  /* ------------------------- Step2 → Step3 闸门与草稿 ------------------------- */
  /** 是否已从 Step 2 进入 Step 3（交付页预填表单）。 */
  deliverStep: boolean;
  /** 「字幕提取」当前草稿配置（供 Step 3 组装 `TaskRequest`）。 */
  subtitleConfig: SubtitleConfig;
  /** 「视频瘦身」当前预设（供 Step 3 组装 `TaskRequest`）。 */
  compressPreset: CompressPreset;
  /** 「口播一条龙」是否生成字幕（默认开启）。 */
  oneStopSubtitleEnabled: boolean;
  /** 「口播一条龙」是否做视频瘦身（默认开启）。 */
  oneStopCompressEnabled: boolean;

  /** 导出目录（初始由 `settings.defaultOutputDir` 派生，可被用户覆盖）。 */
  outputDir: string | null;

  /** 切换当前激活工作流。 */
  setActiveWorkflow: (workflow: WorkflowId | null) => void;
  /** 触发环境自检。 */
  loadEnvReport: () => Promise<void>;
  /** 加载应用设置。 */
  loadSettings: () => Promise<void>;
  /** 同步系统「减弱透明」偏好变化。 */
  setSystemPrefersReducedTransparency: (prefers: boolean) => void;

  /** 探测媒体素材（切换时先释放旧素材）。 */
  probeAsset: (path: string) => Promise<void>;
  /** 清理并移除当前素材。 */
  clearAsset: () => Promise<void>;
  /** 运行 VAD 气口检测，结果写入 `cutSegments`。 */
  detectCutSegments: (config: CutDetectConfig) => Promise<void>;
  /** 翻转单个片段的「保留 / 删除」状态。 */
  toggleSegmentKeep: (id: string) => void;
  /** 全部恢复为默认保留状态（语音保留、静音删除）。 */
  restoreAllSegments: () => void;

  /** 启动后台任务（失败含 `TASK_BUSY` 时写 `jobError` 并保持 `idle`）。 */
  startJob: (request: TaskRequest) => Promise<void>;
  /** 取消当前运行中任务。 */
  cancelJob: () => Promise<void>;
  /** 复位任务状态为 `idle`。 */
  resetJob: () => void;
  /** 清除当前任务错误（不影响任务阶段与其余任务状态）。 */
  clearJobError: () => void;

  /** 从 Step 2 进入 Step 3 交付页。 */
  beginDelivery: () => void;
  /** 更新「字幕提取」草稿配置。 */
  setSubtitleConfig: (patch: Partial<SubtitleConfig>) => void;
  /** 更新「视频瘦身」预设。 */
  setCompressPreset: (preset: CompressPreset) => void;
  /** 切换一条龙的字幕开关。 */
  setOneStopSubtitleEnabled: (enabled: boolean) => void;
  /** 切换一条龙的瘦身开关。 */
  setOneStopCompressEnabled: (enabled: boolean) => void;
  /** 覆盖导出目录。 */
  setOutputDir: (dir: string) => void;
}

export const useAppStore = create<AppState>((set, get) => ({
  envReport: null,
  envChecking: false,
  envError: null,
  activeWorkflow: null,
  settings: null,
  settingsLoading: false,
  settingsError: null,
  reduceTransparency: false,

  asset: null,
  assetLoading: false,
  assetError: null,
  cutSegments: [],
  cutDetecting: false,
  cutDetectError: null,
  cutDetectRetryable: true,

  jobId: null,
  jobProgress: null,
  jobResult: null,
  jobError: null,
  jobPhase: "idle",

  models: [],
  modelsLoading: false,
  modelsError: null,
  modelProgress: {},

  deliverStep: false,
  subtitleConfig: { ...DEFAULT_SUBTITLE_CONFIG },
  compressPreset: "original",
  oneStopSubtitleEnabled: true,
  oneStopCompressEnabled: true,
  outputDir: null,

  setActiveWorkflow: (workflow) => {
    // 切换工作流时复位交付闸门与整个任务视图，避免上一入口的终态串扰
    // （否则切到「口播一条龙」会因 jobPhase !== "idle" 直接掉进 Step 3 结果页）。
    // 素材（`asset`）与气口分段跨入口保留，属用户已投入的上下文，不在此清理。
    set({
      activeWorkflow: workflow,
      deliverStep: false,
      jobId: null,
      jobProgress: null,
      jobResult: null,
      jobError: null,
      jobPhase: "idle",
    });
  },

  loadEnvReport: async () => {
    set({ envChecking: true, envError: null });
    try {
      const report = await checkEnvironment();
      set({ envReport: report, envChecking: false });
    } catch (error) {
      // 自检命令本身失败（如 Tauri 路径 API 故障）时才走到这里；
      // 环境不完整属正常结果，由 report.issues 表达。
      set({
        envChecking: false,
        envError: error instanceof Error ? error.message : String(error),
      });
    }
  },

  loadSettings: async () => {
    set({ settingsLoading: true, settingsError: null });
    try {
      const settings = await getSettings();
      set((state) => ({
        settings,
        settingsLoading: false,
        reduceTransparency: deriveReduceTransparency(
          settings,
          systemPrefersReducedTransparency(),
        ),
        // 初始导出目录由设置派生；用户已覆盖则保留用户选择。
        outputDir: state.outputDir === null ? settings.defaultOutputDir : state.outputDir,
      }));
    } catch (error) {
      set({
        settingsLoading: false,
        settingsError: error instanceof Error ? error.message : String(error),
      });
    }
  },

  setSystemPrefersReducedTransparency: (prefers) => {
    set({
      reduceTransparency: deriveReduceTransparency(get().settings, prefers),
    });
  },

  probeAsset: async (path) => {
    const previous = get().asset;
    if (previous !== null) {
      try {
        await releaseAsset(previous.id);
      } catch (error) {
        console.warn("释放旧素材失败，继续探测新素材", error);
      }
    }

    set({ assetLoading: true, assetError: null });
    try {
      const asset = await probeMedia(path);
      set({
        asset,
        assetLoading: false,
        assetError: null,
        cutSegments: [],
        cutDetectError: null,
        cutDetectRetryable: true,
        jobResult: null,
        jobError: null,
        jobProgress: null,
        jobId: null,
        jobPhase: "idle",
        deliverStep: false,
      });
    } catch (error) {
      set({ assetLoading: false, assetError: toErrorMessage(error) });
    }
  },

  clearAsset: async () => {
    const current = get().asset;
    if (current === null) {
      set({
        asset: null,
        cutSegments: [],
        cutDetectError: null,
        cutDetectRetryable: true,
        jobPhase: "idle",
        deliverStep: false,
      });
      return;
    }
    try {
      await releaseAsset(current.id);
      set({
        asset: null,
        cutSegments: [],
        cutDetectError: null,
        cutDetectRetryable: true,
        jobPhase: "idle",
        deliverStep: false,
      });
    } catch (error) {
      console.warn("移除素材失败", error);
    }
  },

  detectCutSegments: async (config) => {
    const asset = get().asset;
    if (asset === null) {
      return;
    }
    set({ cutDetecting: true, cutDetectError: null, cutDetectRetryable: true });
    try {
      const segments = await detectVadSegments(asset.id, config);
      set({
        cutSegments: segments,
        cutDetecting: false,
        cutDetectError: null,
        cutDetectRetryable: true,
      });
    } catch (error) {
      console.warn("气口检测失败", error);
      set({
        cutDetecting: false,
        cutDetectError: toErrorMessage(error),
        cutDetectRetryable: isAppError(error) ? error.retryable : false,
      });
    }
  },

  toggleSegmentKeep: (id) => {
    set((state) => ({
      cutSegments: state.cutSegments.map((segment) =>
        segment.id === id ? { ...segment, keep: !segment.keep } : segment,
      ),
    }));
  },

  restoreAllSegments: () => {
    set((state) => ({
      cutSegments: state.cutSegments.map((segment) => ({
        ...segment,
        keep: segment.kind === "speech",
      })),
    }));
  },

  startJob: async (request) => {
    try {
      const jobId = await startJobIpc(request);
      set({
        jobId,
        jobProgress: null,
        jobResult: null,
        jobError: null,
        jobPhase: "running",
      });
    } catch (error) {
      const jobError: AppError = isAppError(error)
        ? error
        : {
            code: "INTERNAL_IO_ERROR",
            userMessage: toErrorMessage(error),
            detail: "",
            retryable: false,
          };
      set({ jobError, jobPhase: "idle" });
    }
  },

  cancelJob: async () => {
    const jobId = get().jobId;
    if (jobId === null) {
      return;
    }
    try {
      await cancelJobIpc(jobId);
    } catch (error) {
      console.warn("取消任务失败", error);
    }
  },

  resetJob: () => {
    set({
      jobId: null,
      jobProgress: null,
      jobResult: null,
      jobError: null,
      jobPhase: "idle",
      deliverStep: false,
    });
  },

  clearJobError: () => {
    set({ jobError: null });
  },

  loadModels: async () => {
    set({ modelsLoading: true, modelsError: null });
    try {
      const models = await listModelsApi();
      set({ models, modelsLoading: false });
    } catch (error) {
      set({
        modelsLoading: false,
        modelsError: error instanceof Error ? error.message : String(error),
      });
    }
  },

  startModelDownload: async (modelId) => {
    set({ modelsError: null });
    try {
      const mirror = get().settings?.preferredMirror ?? undefined;
      await downloadModelApi(modelId, mirror ?? undefined);
      // 后端已同步发射 Downloading 事件；此处仅确保列表状态不滞后。
      set((state) => ({
        models: state.models.map((model) =>
          model.modelId === modelId && model.state !== "ready"
            ? { ...model, state: "downloading" }
            : model,
        ),
      }));
    } catch (error) {
      set({
        modelsError: error instanceof Error ? error.message : String(error),
      });
      void get().loadModels();
    }
  },

  requestCancelModelDownload: async (modelId) => {
    set({ modelsError: null });
    try {
      await cancelModelDownloadApi(modelId);
      set((state) => {
        const next = { ...state.modelProgress };
        delete next[modelId];
        return { modelProgress: next };
      });
      void get().loadModels();
    } catch (error) {
      set({
        modelsError: error instanceof Error ? error.message : String(error),
      });
    }
  },

  removeModel: async (modelId) => {
    set({ modelsError: null });
    try {
      await deleteModelApi(modelId);
      set((state) => {
        const next = { ...state.modelProgress };
        delete next[modelId];
        return { modelProgress: next };
      });
      void get().loadModels();
    } catch (error) {
      set({
        modelsError: error instanceof Error ? error.message : String(error),
      });
    }
  },

  applyModelProgress: (progress) => {
    set((state) => {
      const nextProgress = { ...state.modelProgress };

      if (progress.state === "downloading") {
        nextProgress[progress.modelId] = progress;
      } else {
        // ready / checksumFailed / notDownloaded：清掉进度条数据。
        delete nextProgress[progress.modelId];
      }

      const nextModels = state.models.map((model) => {
        if (model.modelId !== progress.modelId) {
          return model;
        }
        if (progress.state === "ready") {
          return {
            ...model,
            state: "ready" as const,
            installedBytes: progress.totalBytes,
          };
        }
        if (progress.state === "checksumFailed") {
          return { ...model, state: "checksumFailed" as const };
        }
        return { ...model, state: progress.state };
      });

      return { models: nextModels, modelProgress: nextProgress };
    });
  },

  updateSettings: async (patch) => {
    set({ settingsError: null });
    try {
      const settings = await updateSettingsApi(patch);
      set((state) => ({
        settings,
        reduceTransparency: deriveReduceTransparency(
          settings,
          systemPrefersReducedTransparency(),
        ),
        // 仅在用户本次改动默认导出目录时同步；否则保留会话内用户选择。
        outputDir:
          patch.defaultOutputDir === undefined
            ? state.outputDir
            : settings.defaultOutputDir,
      }));
      return true;
    } catch (error) {
      set({
        settingsError: error instanceof Error ? error.message : String(error),
      });
      return false;
    }
  },

  saveRemoteApiKey: async (apiKey) => {
    set({ settingsError: null });
    try {
      await setRemoteApiKeyApi(apiKey);
      // 重新拉取以刷新 `hasRemoteApiKey`（严禁在前端自行推断）。
      await get().loadSettings();
      return true;
    } catch (error) {
      set({
        settingsError: error instanceof Error ? error.message : String(error),
      });
      return false;
    }
  },

  beginDelivery: () => {
    set({ deliverStep: true });
  },

  setSubtitleConfig: (patch) => {
    set((state) => ({ subtitleConfig: { ...state.subtitleConfig, ...patch } }));
  },

  setCompressPreset: (preset) => {
    set({ compressPreset: preset });
  },

  setOneStopSubtitleEnabled: (enabled) => {
    set({ oneStopSubtitleEnabled: enabled });
  },

  setOneStopCompressEnabled: (enabled) => {
    set({ oneStopCompressEnabled: enabled });
  },

  setOutputDir: (dir) => {
    set({ outputDir: dir });
  },
}));

/**
 * 注册系统「减弱透明」偏好变化监听。
 *
 * 返回清理函数；不支持该媒体特性时返回空函数。
 */
export function subscribeReduceTransparencyPreference(): () => void {
  if (typeof window === "undefined" || typeof window.matchMedia !== "function") {
    return () => {
      /* 环境不支持，无需清理 */
    };
  }

  const query = window.matchMedia(REDUCE_TRANSPARENCY_QUERY);
  const handler = (event: MediaQueryListEvent): void => {
    useAppStore.getState().setSystemPrefersReducedTransparency(event.matches);
  };

  query.addEventListener("change", handler);
  return () => {
    query.removeEventListener("change", handler);
  };
}

/** 模型下载进度订阅句柄（模块级单例）。 */
let modelProgressUnlisten: UnlistenFn | null = null;
/** 是否有订阅请求在途（防止并发重复绑定）。 */
let modelProgressPending = false;
/** 代际计数：`stop` 后递增，使在途 `.then` 立即自我注销。 */
let modelProgressGeneration = 0;

/**
 * 幂等注册模型下载进度监听。
 *
 * 重复调用无副作用；须与 [`stopModelProgressSubscription`] 成对使用。
 */
export function ensureModelProgressSubscription(): void {
  if (modelProgressUnlisten !== null || modelProgressPending) {
    return;
  }
  modelProgressPending = true;
  const generation = modelProgressGeneration;

  void onModelProgress((progress) => {
    useAppStore.getState().applyModelProgress(progress);
  })
    .then((unlisten) => {
      modelProgressPending = false;
      if (generation !== modelProgressGeneration) {
        // 订阅途中已被 stop：立即注销，避免泄漏。
        unlisten();
        return;
      }
      modelProgressUnlisten = unlisten;
    })
    .catch((error: unknown) => {
      modelProgressPending = false;
      console.warn("模型下载进度订阅失败", error);
    });
}

/**
 * 注销模型下载进度监听；未注册时幂等。
 */
export function stopModelProgressSubscription(): void {
  modelProgressGeneration += 1;
  modelProgressPending = false;
  if (modelProgressUnlisten !== null) {
    modelProgressUnlisten();
    modelProgressUnlisten = null;
  }
}
