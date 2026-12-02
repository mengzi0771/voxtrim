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

import { create } from "zustand";

import {
  cancelJob as cancelJobIpc,
  checkEnvironment,
  detectVadSegments,
  getSettings,
  probeMedia,
  releaseAsset,
  startJob as startJobIpc,
} from "@/lib/tauri";
import type {
  AppError,
  AppSettings,
  CompressPreset,
  CutDetectConfig,
  CutSegment,
  EnvironmentReport,
  JobProgress,
  JobResult,
  MediaAsset,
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

  jobId: null,
  jobProgress: null,
  jobResult: null,
  jobError: null,
  jobPhase: "idle",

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
    set({ cutDetecting: true, cutDetectError: null });
    try {
      const segments = await detectVadSegments(asset.id, config);
      set({ cutSegments: segments, cutDetecting: false, cutDetectError: null });
    } catch (error) {
      console.warn("气口检测失败", error);
      set({ cutDetecting: false, cutDetectError: toErrorMessage(error) });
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
