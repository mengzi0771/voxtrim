/**
 * Step 3「一键交付」：导出目录 / 文件名、任务进度与结果卡片（`M2-06b`）。
 *
 * 边界：
 * - 表单与结果卡片为核心内容区，保持纯净冷白实底；
 * - 仅居中进度胶囊使用 Liquid Glass（`reduceTransparency` 时降级实底）；
 * - 目录选择、文件夹定位分别经 `pickOutputDir` / `revealInFolder` 封装。
 * - 任务失败统一经 `ErrorAlertCard` 呈现结构化错误码与脱敏排障详情。
 */

import { useEffect, useState } from "react";
import {
  CheckCircle2,
  FolderOpen,
  Loader2,
  RotateCcw,
  X,
} from "lucide-react";

import { pickOutputDir, revealInFolder } from "@/lib/tauri";
import { ErrorAlertCard } from "@/components/common/ErrorAlertCard";
import { useAppStore } from "@/stores/appStore";
import { cn } from "@/lib/utils";
import type { JobStage, TaskRequest } from "@/types/ipc";

type DeliveryWorkflow = "cut" | "subtitle" | "compress" | "oneStop";

interface DeliveryStepProps {
  workflow: DeliveryWorkflow;
  buildRequest: (outputDir: string, outputBaseName: string) => TaskRequest;
}

const WORKFLOW_TITLE: Record<DeliveryWorkflow, string> = {
  cut: "气口切除",
  subtitle: "字幕提取",
  compress: "视频瘦身",
  oneStop: "口播一条龙",
};

const STAGE_LABEL: Record<JobStage, string> = {
  probing: "分析中",
  preparingMedia: "准备媒体",
  detectingVad: "识别气口",
  transcribing: "转写中",
  rendering: "导出中",
  finalizing: "收尾",
};

function stripExtension(name: string): string {
  const dot = name.lastIndexOf(".");
  return dot > 0 ? name.slice(0, dot) : name;
}

function formatSize(bytes: number | null): string {
  if (bytes === null) {
    return "—";
  }
  return `${(bytes / 1_048_576).toFixed(1)} MB`;
}

function formatDurationMs(ms: number): string {
  const totalSeconds = Math.max(0, Math.round(ms / 1000));
  const seconds = totalSeconds % 60;
  const minutes = Math.floor(totalSeconds / 60);
  return `${String(minutes).padStart(2, "0")}:${String(seconds).padStart(2, "0")}`;
}

function formatEta(seconds: number | null): string {
  if (seconds === null) {
    return "计算中";
  }
  return formatDurationMs(seconds * 1000);
}

/** 毫秒 → `mm:ss.d`（字幕时间轴用）。 */
function formatCueTime(ms: number): string {
  const totalSeconds = Math.floor(ms / 1000);
  const tenths = Math.floor(ms / 100) % 10;
  const seconds = totalSeconds % 60;
  const minutes = Math.floor(totalSeconds / 60);
  const pad = (n: number): string => String(n).padStart(2, "0");
  return `${pad(minutes)}:${pad(seconds)}.${tenths}`;
}

/**
 * 百分比 → 静态 Tailwind 宽度类（每 5% 一档）。
 *
 * 使用静态字面量数组而非内联 `style`，满足「禁止内联动态样式」硬约束。
 */
const WIDTH_CLASSES: readonly string[] = [
  "w-0",
  "w-[5%]",
  "w-[10%]",
  "w-[15%]",
  "w-[20%]",
  "w-[25%]",
  "w-[30%]",
  "w-[35%]",
  "w-[40%]",
  "w-[45%]",
  "w-[50%]",
  "w-[55%]",
  "w-[60%]",
  "w-[65%]",
  "w-[70%]",
  "w-[75%]",
  "w-[80%]",
  "w-[85%]",
  "w-[90%]",
  "w-[95%]",
  "w-full",
];

function percentToWidthClass(percent: number): string {
  const bucketed = Math.round(Math.max(0, Math.min(100, percent)) / 5);
  return WIDTH_CLASSES[bucketed] ?? "w-0";
}

export function DeliveryStep({ workflow, buildRequest }: DeliveryStepProps) {
  const asset = useAppStore((state) => state.asset);
  const settings = useAppStore((state) => state.settings);
  const outputDir = useAppStore((state) => state.outputDir);
  const setOutputDir = useAppStore((state) => state.setOutputDir);
  const jobPhase = useAppStore((state) => state.jobPhase);
  const jobProgress = useAppStore((state) => state.jobProgress);
  const jobResult = useAppStore((state) => state.jobResult);
  const jobError = useAppStore((state) => state.jobError);
  const startJob = useAppStore((state) => state.startJob);
  const cancelJob = useAppStore((state) => state.cancelJob);
  const resetJob = useAppStore((state) => state.resetJob);
  const clearAsset = useAppStore((state) => state.clearAsset);
  const setActiveWorkflow = useAppStore((state) => state.setActiveWorkflow);
  const clearJobError = useAppStore((state) => state.clearJobError);
  const reduceTransparency = useAppStore((state) => state.reduceTransparency);

  const [baseName, setBaseName] = useState<string>(() =>
    stripExtension(asset?.fileName ?? ""),
  );

  // 素材切换后同步默认导出名
  useEffect(() => {
    if (asset !== null) {
      setBaseName(stripExtension(asset.fileName));
    }
  }, [asset]);

  // 导出目录兜底：从设置默认值派生
  useEffect(() => {
    if (outputDir === null && settings?.defaultOutputDir != null) {
      setOutputDir(settings.defaultOutputDir);
    }
  }, [outputDir, settings, setOutputDir]);

  if (asset === null) {
    return null;
  }

  const effectiveDir = outputDir ?? settings?.defaultOutputDir ?? "";
  const trimmedName = baseName.trim();
  const nameInvalid =
    trimmedName === "" ||
    trimmedName.includes("/") ||
    trimmedName.includes("\\") ||
    trimmedName.includes("..");
  const canStart = !nameInvalid && effectiveDir !== "" && jobPhase === "idle";

  const handlePickDir = async (): Promise<void> => {
    try {
      const picked = await pickOutputDir();
      if (picked !== null) {
        setOutputDir(picked);
      }
    } catch (error) {
      console.warn("选择导出目录失败", error);
    }
  };

  const handleStart = (): void => {
    if (!canStart) {
      return;
    }
    void startJob(buildRequest(effectiveDir, trimmedName));
  };

  // 重试前置校验：仅检查参数有效性，与 jobPhase 无关
  const canRetryNow = !nameInvalid && effectiveDir !== "";

  const handleRetry = (): void => {
    if (!canRetryNow) {
      return;
    }
    if (jobPhase === "failed") {
      resetJob();
    }
    void startJob(buildRequest(effectiveDir, trimmedName));
  };

  const handleOpenSettings = (): void => {
    setActiveWorkflow("settings");
  };

  const handleReveal = (path: string): void => {
    void revealInFolder(path).catch((error: unknown) => {
      console.warn("打开所在文件夹失败", error);
    });
  };

  const glassClass = reduceTransparency
    ? "bg-card"
    : "bg-card/70 backdrop-blur-sm";

  const isRunning = jobPhase === "running";

  return (
    <div className="container mx-auto max-w-3xl px-6 py-8">
      <header className="mb-6">
        <p className="text-xs font-medium uppercase tracking-wide text-muted-foreground">
          Step 3 / 3 · {WORKFLOW_TITLE[workflow]}
        </p>
        <h1 className="mt-1 text-xl font-semibold text-foreground">一键交付</h1>
      </header>

      {jobPhase === "idle" && (
        <section className="flex flex-col gap-5 rounded-xl border border-border bg-card p-5">
          <div className="flex flex-col gap-1 text-sm">
            <span className="text-muted-foreground">导出目录</span>
            <div className="flex gap-2">
              <input
                type="text"
                readOnly
                value={effectiveDir}
                placeholder="尚未选择导出目录"
                className="min-w-0 flex-1 rounded-md border border-border bg-background px-3 py-2 text-sm text-foreground"
              />
              <button
                type="button"
                onClick={() => {
                  void handlePickDir();
                }}
                className="shrink-0 rounded-md border border-border px-3 py-2 text-sm text-foreground hover:border-primary/60"
              >
                选择
              </button>
              <button
                type="button"
                onClick={() => {
                  if (settings?.defaultOutputDir != null) {
                    setOutputDir(settings.defaultOutputDir);
                  }
                }}
                className="shrink-0 rounded-md border border-border px-3 py-2 text-sm text-muted-foreground hover:text-foreground"
              >
                恢复默认
              </button>
            </div>
          </div>

          <label className="flex flex-col gap-1 text-sm">
            <span className="text-muted-foreground">导出文件名</span>
            <input
              type="text"
              value={baseName}
              onChange={(event) => setBaseName(event.target.value)}
              className={cn(
                "rounded-md border bg-background px-3 py-2 text-sm text-foreground",
                nameInvalid ? "border-red-500" : "border-border",
              )}
            />
            {nameInvalid && (
              <span className="text-xs text-red-600 dark:text-red-400">
                名称不能为空，且不得包含 / \ 或 ..
              </span>
            )}
          </label>

          {effectiveDir === "" && (
            <p className="text-xs text-amber-600 dark:text-amber-400">
              请先选择导出目录
            </p>
          )}

          <div className="flex justify-end">
            <button
              type="button"
              disabled={!canStart}
              onClick={handleStart}
              className={cn(
                "rounded-lg px-6 py-2 text-sm font-medium",
                canStart
                  ? "bg-primary text-primary-foreground hover:opacity-90"
                  : "cursor-not-allowed bg-muted text-muted-foreground",
              )}
            >
              开始
            </button>
          </div>
        </section>
      )}

      {/* 启动即失败（如 TASK_BUSY）：jobPhase 仍为 idle，必须单独渲染 */}
      {jobPhase === "idle" && jobError !== null && (
        <ErrorAlertCard
          error={jobError}
          onRetry={handleRetry}
          onOpenSettings={handleOpenSettings}
          onDismiss={clearJobError}
        />
      )}

      {isRunning && (
        <div className="flex flex-col items-center gap-4 py-6">
          <div
            className={cn(
              "flex min-w-[16rem] flex-col gap-2 rounded-2xl border border-border px-6 py-4",
              glassClass,
            )}
          >
            <div className="flex items-center gap-2">
              <Loader2 aria-hidden="true" className="size-4 animate-spin text-primary" />
              <span className="text-sm font-medium text-foreground">
                {jobProgress !== null
                  ? STAGE_LABEL[jobProgress.stage]
                  : "准备中"}
              </span>
              <span className="ml-auto font-mono text-sm text-muted-foreground">
                {jobProgress !== null
                  ? `${jobProgress.percent.toFixed(0)}%`
                  : "0%"}
              </span>
            </div>
            <div className="h-1.5 overflow-hidden rounded-full bg-muted">
              <div
                className={cn(
                  "h-full rounded-full bg-primary transition-[width] duration-300",
                  percentToWidthClass(jobProgress?.percent ?? 0),
                )}
              />
            </div>
            <div className="flex items-center justify-between text-xs text-muted-foreground">
              <span>
                剩余{" "}
                {formatEta(jobProgress !== null ? jobProgress.etaSeconds : null)}
              </span>
              <button
                type="button"
                onClick={() => {
                  void cancelJob();
                }}
                className="inline-flex items-center gap-1 text-red-600 hover:underline dark:text-red-400"
              >
                <X aria-hidden="true" className="size-3" />
                取消
              </button>
            </div>
          </div>
        </div>
      )}

      {jobPhase === "success" && jobResult !== null && (
        <section className="flex flex-col gap-3 rounded-xl border border-border bg-card p-5">
          <div className="flex items-center gap-2 text-emerald-600 dark:text-emerald-400">
            <CheckCircle2 aria-hidden="true" className="size-5" />
            <span className="text-sm font-semibold">已完成</span>
          </div>
          <dl className="grid grid-cols-2 gap-2 text-sm">
            <dt className="text-muted-foreground">体积</dt>
            <dd className="text-foreground">
              {formatSize(jobResult.outputSizeBytes)}
            </dd>
            <dt className="text-muted-foreground">耗时</dt>
            <dd className="text-foreground">
              {formatDurationMs(jobResult.elapsedMs)}
            </dd>
          </dl>
          <ul className="flex flex-col gap-1.5 text-sm">
            {[
              jobResult.outputMediaPath,
              jobResult.outputSrtPath,
              jobResult.outputTxtPath,
            ]
              .filter((path): path is string => path !== null)
              .map((path) => (
                <li key={path} className="flex items-center gap-2">
                  <span className="min-w-0 flex-1 truncate text-muted-foreground">
                    {path}
                  </span>
                  <button
                    type="button"
                    onClick={() => handleReveal(path)}
                    className="inline-flex shrink-0 items-center gap-1 rounded-md border border-border px-2 py-1 text-xs text-foreground hover:border-primary/60"
                  >
                    <FolderOpen aria-hidden="true" className="size-3" />
                    打开所在文件夹
                  </button>
                </li>
              ))}
          </ul>
          {jobResult.subtitleCues.length > 0 && (
            <div className="flex flex-col gap-1.5 rounded-lg border border-border bg-background p-3">
              <p className="text-xs font-medium text-foreground">
                字幕共 {jobResult.subtitleCues.length} 条
              </p>
              <ul className="flex flex-col gap-1">
                {jobResult.subtitleCues.slice(0, 5).map((cue) => (
                  <li key={cue.index} className="flex gap-2 text-xs text-muted-foreground">
                    <span className="w-24 shrink-0 font-mono">
                      {formatCueTime(cue.startMs)}–{formatCueTime(cue.endMs)}
                    </span>
                    <span className="min-w-0 flex-1 truncate text-foreground">{cue.text}</span>
                  </li>
                ))}
              </ul>
              {jobResult.subtitleCues.length > 5 && (
                <p className="text-xs text-muted-foreground">仅预览前 5 条，完整内容见导出的字幕文件</p>
              )}
            </div>
          )}
          <div className="flex justify-end gap-2">
            <button
              type="button"
              onClick={() => {
                void clearAsset();
              }}
              className="inline-flex items-center gap-1.5 rounded-lg border border-border px-4 py-2 text-sm text-foreground hover:border-primary/60"
            >
              换个素材
            </button>
            <button
              type="button"
              onClick={resetJob}
              className="inline-flex items-center gap-1.5 rounded-lg border border-border px-4 py-2 text-sm text-foreground hover:border-primary/60"
            >
              <RotateCcw aria-hidden="true" className="size-3.5" />
              再来一次
            </button>
          </div>
        </section>
      )}

      {jobPhase === "failed" && jobError !== null && (
        <ErrorAlertCard
          error={jobError}
          onRetry={handleRetry}
          onOpenSettings={handleOpenSettings}
          onDismiss={resetJob}
        />
      )}

      {jobPhase === "cancelled" && (
        <section className="flex flex-col gap-3 rounded-xl border border-border bg-card p-5">
          <p className="text-sm text-foreground">已取消，临时文件已清理</p>
          <div className="flex justify-end gap-2">
            <button
              type="button"
              onClick={() => {
                void clearAsset();
              }}
              className="inline-flex items-center gap-1.5 rounded-lg border border-border px-4 py-2 text-sm text-foreground hover:border-primary/60"
            >
              换个素材
            </button>
            <button
              type="button"
              onClick={resetJob}
              className="inline-flex items-center gap-1.5 rounded-lg border border-border px-4 py-2 text-sm text-foreground hover:border-primary/60"
            >
              <RotateCcw aria-hidden="true" className="size-3.5" />
              再来一次
            </button>
          </div>
        </section>
      )}
    </div>
  );
}

export default DeliveryStep;
