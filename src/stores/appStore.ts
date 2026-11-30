/**
 * VoxTrim 全局状态（Zustand）。
 *
 * 职责边界（`M1-04`）：
 * - 持有环境自检报告、应用设置与当前激活工作流；
 * - 派生 `reduceTransparency`（用户设置 ∪ 系统偏好），并监听系统偏好变化；
 * - **不承载任何业务逻辑**（媒体探测、任务调度、模型下载均在 `M2`/`M3` 接入）。
 *
 * 铁律（AGENTS.md 第 6.2 节）：严禁 `any` / `@ts-ignore`。
 */

import { create } from "zustand";

import { checkEnvironment, getSettings } from "@/lib/tauri";
import type { AppSettings, EnvironmentReport, WorkflowId } from "@/types/ipc";

/** 系统「减弱透明效果」媒体查询。 */
const REDUCE_TRANSPARENCY_QUERY = "(prefers-reduced-transparency: reduce)";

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

  /** 切换当前激活工作流。 */
  setActiveWorkflow: (workflow: WorkflowId | null) => void;
  /** 触发环境自检。 */
  loadEnvReport: () => Promise<void>;
  /** 加载应用设置。 */
  loadSettings: () => Promise<void>;
  /** 同步系统「减弱透明」偏好变化。 */
  setSystemPrefersReducedTransparency: (prefers: boolean) => void;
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

  setActiveWorkflow: (workflow) => {
    set({ activeWorkflow: workflow });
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
      set({
        settings,
        settingsLoading: false,
        reduceTransparency: deriveReduceTransparency(
          settings,
          systemPrefersReducedTransparency(),
        ),
      });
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
