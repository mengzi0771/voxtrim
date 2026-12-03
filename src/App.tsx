/**
 * VoxTrim 应用根组件（`M1-04` UI 壳子 + `M2-06b` 单点三步流）。
 *
 * 职责边界：
 * - 渲染 4+1 侧边导航壳子（[`SidebarShell`](@/components/layout/SidebarShell)）；
 * - 启动时并行触发环境自检与设置加载；
 * - 当 `envReport.gplViolation === true` 时展示全宽红色合规警告横幅；
 * - 监听 `prefers-color-scheme`，按「设置主题 ∪ 系统偏好」同步 `<html>` 的 `dark` 类；
 * - `M2-06b`：为 `cut` / `subtitle` / `compress` 三个单点入口按 `jobPhase` 渲染
 *   Step 1/2/3，并统一订阅四个任务事件派发到 store；
 * - `M3-02b`：为 `oneStop` 入口接入同构三步流（`OneStopStep2` + `DeliveryStep`）。
 *
 * 说明：真实工作流组件通过 `children` 注入；`settings` 入口由
 * [`SettingsView`](@/components/settings/SettingsView) 承载（`M3-03b`）。
 */

import { useEffect } from "react";
import type { ReactNode } from "react";
import { TriangleAlert } from "lucide-react";

import { SidebarShell } from "@/components/layout/SidebarShell";
import { SettingsView } from "@/components/settings/SettingsView";
import { DropZoneStep } from "@/components/workflow/DropZoneStep";
import { OneStopStep2 } from "@/components/workflow/OneStopStep2";
import { SingleModuleStep2 } from "@/components/workflow/SingleModuleStep2";
import { DeliveryStep } from "@/components/workflow/DeliveryStep";
import {
  onJobCancelled,
  onJobFailed,
  onJobFinished,
  onJobProgress,
} from "@/lib/tauri";
import {
  ensureModelProgressSubscription,
  stopModelProgressSubscription,
  subscribeReduceTransparencyPreference,
  useAppStore,
} from "@/stores/appStore";
import type { TaskRequest, ThemeMode, WorkflowId } from "@/types/ipc";

/** `ENV_GPL_VIOLATION` 对应的中文说明（对齐 spec 第 6.1 节 `user_message` 模板）。 */
const GPL_VIOLATION_MESSAGE =
  "检测到不合规的音视频组件构建，已停止运行以保障协议合规。";

/** 系统深色偏好媒体查询。 */
const DARK_SCHEME_QUERY = "(prefers-color-scheme: dark)";

/**
 * 依据「主题设置 ∪ 系统偏好」决定是否启用深色模式。
 *
 * `system` 跟随系统；`light` / `dark` 由用户显式指定。
 */
export function resolveIsDark(theme: ThemeMode, systemPrefersDark: boolean): boolean {
  if (theme === "dark") {
    return true;
  }
  if (theme === "light") {
    return false;
  }
  return systemPrefersDark;
}

/** 读取系统深色偏好（环境不支持媒体查询时视为浅色）。 */
function systemPrefersDark(): boolean {
  if (typeof window === "undefined" || typeof window.matchMedia !== "function") {
    return false;
  }
  return window.matchMedia(DARK_SCHEME_QUERY).matches;
}

/** 在 `<html>` 上增删 `dark` 类，驱动 Tailwind 深色模式。 */
function applyDarkClass(isDark: boolean): void {
  if (typeof document === "undefined") {
    return;
  }
  document.documentElement.classList.toggle("dark", isDark);
}

/**
 * 生成任务 `jobId`。
 *
 * 后端 `validate_job_component` 仅接受 `[A-Za-z0-9_-]` 且 ≤128 字节，
 * `crypto.randomUUID()` 的连字符完全合法；缺省环境回退到 36 进制随机串。
 */
function generateJobId(): string {
  if (
    typeof crypto !== "undefined" &&
    typeof crypto.randomUUID === "function"
  ) {
    return crypto.randomUUID();
  }
  return `job-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 10)}`;
}

function isSingleWorkflow(
  workflow: WorkflowId | null,
): workflow is "cut" | "subtitle" | "compress" {
  if (workflow === null) {
    return false;
  }
  return (
    workflow === "cut" || workflow === "subtitle" || workflow === "compress"
  );
}

function App() {
  const activeWorkflow = useAppStore((state) => state.activeWorkflow);
  const setActiveWorkflow = useAppStore((state) => state.setActiveWorkflow);
  const envReport = useAppStore((state) => state.envReport);
  const envError = useAppStore((state) => state.envError);
  const loadEnvReport = useAppStore((state) => state.loadEnvReport);
  const loadSettings = useAppStore((state) => state.loadSettings);
  const settings = useAppStore((state) => state.settings);
  const settingsError = useAppStore((state) => state.settingsError);
  const reduceTransparency = useAppStore((state) => state.reduceTransparency);

  const asset = useAppStore((state) => state.asset);
  const jobPhase = useAppStore((state) => state.jobPhase);
  const jobResult = useAppStore((state) => state.jobResult);
  const deliverStep = useAppStore((state) => state.deliverStep);
  const cutSegments = useAppStore((state) => state.cutSegments);
  const subtitleConfig = useAppStore((state) => state.subtitleConfig);
  const compressPreset = useAppStore((state) => state.compressPreset);
  const loadModels = useAppStore((state) => state.loadModels);

  // 启动自检与服务加载（并行）
  useEffect(() => {
    void loadEnvReport();
    void loadSettings();
  }, [loadEnvReport, loadSettings]);

  // 系统「减弱透明」偏好变化监听
  useEffect(() => {
    return subscribeReduceTransparencyPreference();
  }, []);

  // 任务事件统一订阅 → 派发到 store（含 jobId 匹配防串扰）
  useEffect(() => {
    let disposed = false;
    const cleanups: Array<() => void> = [];

    const setup = async (): Promise<void> => {
      try {
        const unlisteners = await Promise.all([
          onJobProgress((progress) => {
            const currentId = useAppStore.getState().jobId;
            if (currentId !== null && progress.jobId === currentId) {
              useAppStore.setState({ jobProgress: progress });
            }
          }),
          onJobFinished((result) => {
            const currentId = useAppStore.getState().jobId;
            if (currentId === null || result.jobId !== currentId) {
              return;
            }
            useAppStore.setState({ jobResult: result, jobPhase: "success" });
          }),
          onJobFailed((failed) => {
            const currentId = useAppStore.getState().jobId;
            if (currentId === null || failed.jobId !== currentId) {
              return;
            }
            useAppStore.setState({
              jobError: failed.error,
              jobPhase: "failed",
            });
          }),
          onJobCancelled((event) => {
            const currentId = useAppStore.getState().jobId;
            if (currentId === null || event.jobId !== currentId) {
              return;
            }
            useAppStore.setState({ jobPhase: "cancelled" });
          }),
        ]);

        if (disposed) {
          unlisteners.forEach((unlisten) => unlisten());
        } else {
          cleanups.push(...unlisteners);
        }
      } catch (error) {
        console.warn("任务事件订阅失败", error);
      }
    };

    // 模型下载进度订阅（模块级幂等，与下方 stop 成对）
    ensureModelProgressSubscription();

    void setup();

    return () => {
      disposed = true;
      stopModelProgressSubscription();
      cleanups.forEach((unlisten) => unlisten());
    };
  }, []);

  // 主题同步：设置主题 ∪ 系统 prefers-color-scheme
  const theme: ThemeMode = settings?.theme ?? "system";

  useEffect(() => {
    applyDarkClass(resolveIsDark(theme, systemPrefersDark()));

    if (typeof window === "undefined" || typeof window.matchMedia !== "function") {
      return () => {
        /* 环境不支持媒体查询，无需清理 */
      };
    }

    const query = window.matchMedia(DARK_SCHEME_QUERY);
    const handler = (event: MediaQueryListEvent): void => {
      applyDarkClass(resolveIsDark(theme, event.matches));
    };

    query.addEventListener("change", handler);
    return () => {
      query.removeEventListener("change", handler);
    };
  }, [theme]);

  const activeSingle = isSingleWorkflow(activeWorkflow) ? activeWorkflow : null;
  const activeOneStop = activeWorkflow === "oneStop";
  const activeSettings = activeWorkflow === "settings";

  // 设置页首次打开时拉取模型清单（避免启动即扫描磁盘）
  useEffect(() => {
    if (activeSettings) {
      void loadModels();
    }
  }, [activeSettings, loadModels]);

  /** 可组装 `TaskRequest` 的工作流集合（单点 3 个 + 一条龙）。 */
  type BuildableWorkflow = "cut" | "subtitle" | "compress" | "oneStop";

  /** 组装当前工作流的 `TaskRequest`（在 Step 3 交付时调用）。 */
  const buildRequest =
    (workflow: BuildableWorkflow, assetId: string) =>
    (outputDir: string, outputBaseName: string): TaskRequest => {
      const base = {
        jobId: generateJobId(),
        assetId,
        outputDir,
        outputBaseName,
        cut: null,
        subtitle: null,
        compress: null,
      };
      if (workflow === "oneStop") {
        // 必须用 getState() 读取，避免闭包读到旧的开关/草稿值
        const state = useAppStore.getState();
        return {
          ...base,
          cut: { segments: state.cutSegments },
          subtitle: state.oneStopSubtitleEnabled ? state.subtitleConfig : null,
          compress: state.oneStopCompressEnabled
            ? { preset: state.compressPreset }
            : null,
        };
      }
      if (workflow === "cut") {
        return { ...base, cut: { segments: cutSegments } };
      }
      if (workflow === "subtitle") {
        return { ...base, subtitle: subtitleConfig };
      }
      return { ...base, compress: { preset: compressPreset } };
    };

  /** 渲染单点三步流主体。 */
  const renderSingleWorkflow = (): ReactNode => {
    if (activeSingle === null) {
      return null;
    }

    const showStep3 = jobPhase !== "idle" || jobResult !== null || deliverStep;

    if (showStep3) {
      if (asset === null) {
        return null;
      }
      return (
        <DeliveryStep
          workflow={activeSingle}
          buildRequest={buildRequest(activeSingle, asset.id)}
        />
      );
    }

    if (asset === null) {
      return (
        <DropZoneStep
          accept={activeSingle === "subtitle" ? "both" : "video"}
        />
      );
    }

    return <SingleModuleStep2 workflow={activeSingle} />;
  };

  /** 渲染「口播一条龙」三步流主体。 */
  const renderOneStopWorkflow = (): ReactNode => {
    const showStep3 = jobPhase !== "idle" || jobResult !== null || deliverStep;

    if (showStep3) {
      if (asset === null) {
        return null;
      }
      return (
        <DeliveryStep
          workflow="oneStop"
          buildRequest={buildRequest("oneStop", asset.id)}
        />
      );
    }

    if (asset === null) {
      // 一条龙强制视频：后端 build_pipeline_plan 对无视频轨素材返回 MEDIA_UNSUPPORTED
      return <DropZoneStep accept="video" />;
    }

    return <OneStopStep2 />;
  };

  return (
    <SidebarShell
      activeWorkflow={activeWorkflow}
      onSelectWorkflow={setActiveWorkflow}
      reduceTransparency={reduceTransparency}
    >
      {/* 单点三步流（children 顶部，先于合规横幅） */}
      {activeSingle !== null && renderSingleWorkflow()}

      {/* 一条龙三步流 */}
      {activeOneStop && renderOneStopWorkflow()}

      {/* 设置面板（非 3 步流） */}
      {activeSettings && <SettingsView />}

      {/* 合规警告横幅：全宽、红底，仅在检测到 GPL 违规时出现 */}
      {envReport?.gplViolation === true && (
        <div
          role="alert"
          className="flex w-full items-start gap-3 bg-red-600 px-6 py-3 text-white"
        >
          <TriangleAlert aria-hidden="true" className="mt-0.5 size-4 shrink-0" />
          <div className="flex flex-col gap-0.5">
            <p className="text-sm font-semibold">
              检测到 GPL 组件 · 音视频导出已阻断
            </p>
            <p className="text-xs leading-5 text-red-50">
              {GPL_VIOLATION_MESSAGE}
              错误码：ENV_GPL_VIOLATION
            </p>
          </div>
        </div>
      )}

      {/* 自检/设置失败提示（非阻断） */}
      {(envError !== null || settingsError !== null) && (
        <div
          role="status"
          className="w-full border-b border-border bg-muted px-6 py-2 text-xs text-muted-foreground"
        >
          {envError !== null && <p>环境自检未完成：{envError}</p>}
          {settingsError !== null && <p>设置加载失败：{settingsError}</p>}
        </div>
      )}

      {/* 环境问题清单（待 M0-01 资产就位后应逐步消减） */}
      {envReport !== null && envReport.issues.length > 0 && (
        <div
          role="status"
          className="w-full border-b border-border bg-muted px-6 py-3"
        >
          <p className="mb-1 text-xs font-medium text-foreground">
            环境自检发现 {envReport.issues.length} 项待处理问题
          </p>
          <ul className="list-inside list-disc space-y-0.5 text-xs leading-5 text-muted-foreground">
            {envReport.issues.map((issue) => (
              <li key={issue}>{issue}</li>
            ))}
          </ul>
        </div>
      )}
    </SidebarShell>
  );
}

export default App;
