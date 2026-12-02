/**
 * Step 2「单点确认」：气口切除 / 字幕提取 / 视频瘦身 三套面板（`M2-06b`）。
 *
 * 边界：
 * - 顶部播放器**仅使用原生 `<video>` / `<audio>` 控件**，不自绘波形、片段条或时间线；
 * - 核心内容区（播放器、片段卡片、字幕表单）为纯净冷白实底，严禁毛玻璃；
 * - 所有 IPC 均经 `lib/tauri.ts` 封装，组件内不直接 `invoke`。
 */

import { useEffect, useRef, useState } from "react";
import { CheckCircle2, Loader2, RotateCcw, Scissors, Volume2 } from "lucide-react";

import { renderAuditionClip, toMediaSrc } from "@/lib/tauri";
import { useAppStore } from "@/stores/appStore";
import { cn } from "@/lib/utils";
import type {
  AsrEngineKind,
  CutConservatism,
  SubtitleStyleId,
} from "@/types/ipc";

type SingleModuleWorkflow = "cut" | "subtitle" | "compress";

interface SingleModuleStep2Props {
  workflow: SingleModuleWorkflow;
}

const DEFAULT_CUT_CONFIG = {
  conservatism: "balanced" as CutConservatism,
  minSpeechMs: 250,
  mergeGapMs: 300,
};

const CONSERVATISM_OPTIONS: readonly {
  value: CutConservatism;
  label: string;
  hint: string;
}[] = [
  { value: "conservative", label: "保守", hint: "少切，保留更多停顿" },
  { value: "balanced", label: "均衡", hint: "推荐，兼顾自然与紧凑" },
  { value: "tight", label: "紧凑", hint: "多切，节奏更利落" },
];

const STYLE_OPTIONS: readonly {
  value: SubtitleStyleId;
  label: string;
  description: string;
}[] = [
  { value: "classicWhiteOutline", label: "经典白描边", description: "白字黑边，通用清晰" },
  { value: "softBoxDark", label: "柔光暗底框", description: "半透暗底，沉浸观感" },
];

const COMPRESS_OPTIONS: readonly {
  value: "original" | "wechat25MB" | "social100MB";
  label: string;
  hint: string;
}[] = [
  { value: "original", label: "原画直出", hint: "保持原画质，不重编码" },
  {
    value: "wechat25MB",
    label: "< 25 MB 微信直发",
    hint: `预估 ${(23_592_960 / 1_048_576).toFixed(0)} MB 以内`,
  },
  {
    value: "social100MB",
    label: "< 100 MB 社交高清",
    hint: `预估 ${(94_371_840 / 1_048_576).toFixed(0)} MB 以内`,
  },
];

/** 毫秒 → `mm:ss.d`（十分之一秒）。 */
function formatTimecode(ms: number): string {
  const totalTenths = Math.floor(ms / 100);
  const tenths = totalTenths % 10;
  const totalSeconds = Math.floor(ms / 1000);
  const seconds = totalSeconds % 60;
  const minutes = Math.floor(totalSeconds / 60);
  const pad = (n: number): string => String(n).padStart(2, "0");
  return `${pad(minutes)}:${pad(seconds)}.${tenths}`;
}

/** 毫秒 → 秒（保留一位小数）。 */
function toSecondsLabel(ms: number): string {
  return (ms / 1000).toFixed(1);
}

export function SingleModuleStep2({ workflow }: SingleModuleStep2Props) {
  const asset = useAppStore((state) => state.asset);
  const settings = useAppStore((state) => state.settings);
  const cutSegments = useAppStore((state) => state.cutSegments);
  const cutDetecting = useAppStore((state) => state.cutDetecting);
  const cutDetectError = useAppStore((state) => state.cutDetectError);
  const detectCutSegments = useAppStore((state) => state.detectCutSegments);
  const toggleSegmentKeep = useAppStore((state) => state.toggleSegmentKeep);
  const restoreAllSegments = useAppStore((state) => state.restoreAllSegments);
  const subtitleConfig = useAppStore((state) => state.subtitleConfig);
  const setSubtitleConfig = useAppStore((state) => state.setSubtitleConfig);
  const compressPreset = useAppStore((state) => state.compressPreset);
  const setCompressPreset = useAppStore((state) => state.setCompressPreset);
  const beginDelivery = useAppStore((state) => state.beginDelivery);

  const [conservatism, setConservatism] =
    useState<CutConservatism>(DEFAULT_CUT_CONFIG.conservatism);
  const detectedAssetRef = useRef<string | null>(null);

  // 首次进入「气口切除」且已有素材时，按均衡档自动检测一次
  useEffect(() => {
    if (workflow !== "cut" || asset === null) {
      return;
    }
    if (detectedAssetRef.current === asset.id) {
      return;
    }
    detectedAssetRef.current = asset.id;
    void detectCutSegments({
      conservatism: DEFAULT_CUT_CONFIG.conservatism,
      minSpeechMs: DEFAULT_CUT_CONFIG.minSpeechMs,
      mergeGapMs: DEFAULT_CUT_CONFIG.mergeGapMs,
    });
  }, [workflow, asset, detectCutSegments]);

  if (asset === null) {
    return null;
  }

  const handleConservatismChange = (value: CutConservatism): void => {
    setConservatism(value);
    void detectCutSegments({
      conservatism: value,
      minSpeechMs: DEFAULT_CUT_CONFIG.minSpeechMs,
      mergeGapMs: DEFAULT_CUT_CONFIG.mergeGapMs,
    });
  };

  const handleAudition = async (
    segmentId: string,
    startMs: number,
    endMs: number,
  ): Promise<void> => {
    try {
      const path = await renderAuditionClip(asset.id, startMs, endMs);
      const audio = new Audio(toMediaSrc(path));
      await audio.play();
    } catch (error) {
      console.warn("试听片段失败", { segmentId, error });
    }
  };

  const removedSegments = cutSegments.filter((segment) => !segment.keep);
  const removedCount = removedSegments.length;
  const removedMs = removedSegments.reduce(
    (sum, segment) => sum + (segment.endMs - segment.startMs),
    0,
  );

  return (
    <div className="container mx-auto max-w-3xl px-6 py-8">
      <header className="mb-4 flex items-center justify-between">
        <div>
          <p className="text-xs font-medium uppercase tracking-wide text-muted-foreground">
            Step 2 / 3
          </p>
          <h1 className="mt-1 text-xl font-semibold text-foreground">
            单点确认
          </h1>
        </div>
      </header>

      {/* 播放器：原生控件，冷白实底 */}
      <div className="mb-6">
        {asset.kind === "video" ? (
          <video
            controls
            src={toMediaSrc(asset.previewPath)}
            className="w-full rounded-lg bg-black"
          />
        ) : (
          <audio
            controls
            src={toMediaSrc(asset.previewPath)}
            className="w-full rounded-lg"
          />
        )}
        <p className="mt-2 truncate text-xs text-muted-foreground">
          {asset.fileName}
        </p>
        {asset.videoCodec !== null && asset.needsProxy && (
          <p className="mt-1 text-xs text-amber-600 dark:text-amber-400">
            该格式已自动生成轻量预览，导出不受影响
          </p>
        )}
      </div>

      {workflow === "cut" && (
        <section className="rounded-xl border border-border bg-card p-5">
          <div className="mb-4 flex flex-wrap items-center justify-between gap-3">
            <div className="inline-flex rounded-lg border border-border p-0.5">
              {CONSERVATISM_OPTIONS.map((option) => (
                <button
                  key={option.value}
                  type="button"
                  onClick={() => handleConservatismChange(option.value)}
                  className={cn(
                    "rounded-md px-3 py-1.5 text-sm transition-colors",
                    conservatism === option.value
                      ? "bg-primary text-primary-foreground"
                      : "text-muted-foreground hover:text-foreground",
                  )}
                  title={option.hint}
                >
                  {option.label}
                </button>
              ))}
            </div>
            <button
              type="button"
              onClick={restoreAllSegments}
              className="inline-flex items-center gap-1.5 rounded-md border border-border px-3 py-1.5 text-sm text-muted-foreground hover:text-foreground"
            >
              <RotateCcw aria-hidden="true" className="size-3.5" />
              全部恢复
            </button>
          </div>

          {cutDetecting ? (
            <div className="flex items-center gap-2 py-8 text-sm text-muted-foreground">
              <Loader2 aria-hidden="true" className="size-4 animate-spin" />
              正在识别气口…
            </div>
          ) : cutDetectError !== null ? (
            // 错误提示为纯实底，无 backdrop-filter
            <div className="flex flex-col gap-3 rounded-lg border border-red-500/40 bg-background p-4">
              <p className="text-sm text-red-600 dark:text-red-400">
                {cutDetectError}
              </p>
              <button
                type="button"
                onClick={() => handleConservatismChange(conservatism)}
                className="inline-flex w-fit items-center gap-1.5 rounded-md border border-red-500/40 px-3 py-1.5 text-sm text-red-600 hover:bg-red-50 dark:text-red-400 dark:hover:bg-red-900/20"
              >
                <RotateCcw aria-hidden="true" className="size-3.5" />
                重试
              </button>
            </div>
          ) : cutSegments.length === 0 ? (
            <p className="py-6 text-sm text-muted-foreground">
              暂无片段，切换保守度可重新识别。
            </p>
          ) : (
            <ul className="flex flex-col gap-2">
              {cutSegments.map((segment, index) => (
                <li key={segment.id}>
                  <div
                    role="button"
                    tabIndex={0}
                    onClick={() => {
                      void handleAudition(
                        segment.id,
                        segment.startMs,
                        segment.endMs,
                      );
                    }}
                    onKeyDown={(event) => {
                      if (event.key === "Enter" || event.key === " ") {
                        event.preventDefault();
                        void handleAudition(
                          segment.id,
                          segment.startMs,
                          segment.endMs,
                        );
                      }
                    }}
                    className="flex items-center gap-3 rounded-lg border border-border bg-background px-3 py-2 hover:border-primary/60"
                  >
                    <span className="w-10 shrink-0 text-xs font-medium text-muted-foreground">
                      #{index + 1}
                    </span>
                    <span className="w-32 shrink-0 font-mono text-xs text-foreground">
                      {formatTimecode(segment.startMs)}–{formatTimecode(segment.endMs)}
                    </span>
                    <span
                      className={cn(
                        "shrink-0 rounded-full px-2 py-0.5 text-[11px]",
                        segment.kind === "speech"
                          ? "bg-emerald-100 text-emerald-700 dark:bg-emerald-900/40 dark:text-emerald-300"
                          : "bg-muted text-muted-foreground",
                      )}
                    >
                      {segment.kind === "speech" ? "语音" : "静音"}
                    </span>
                    <span className="ml-auto flex items-center gap-2">
                      <Volume2
                        aria-hidden="true"
                        className="size-3.5 text-muted-foreground"
                      />
                      <button
                        type="button"
                        onClick={(event) => {
                          event.stopPropagation();
                          toggleSegmentKeep(segment.id);
                        }}
                        className={cn(
                          "inline-flex items-center gap-1 rounded-md border px-2 py-1 text-xs",
                          segment.keep
                            ? "border-emerald-300 bg-emerald-50 text-emerald-700 dark:border-emerald-800 dark:bg-emerald-900/30 dark:text-emerald-300"
                            : "border-red-300 bg-red-50 text-red-700 dark:border-red-800 dark:bg-red-900/30 dark:text-red-300",
                        )}
                      >
                        {segment.keep ? (
                          <>
                            <CheckCircle2 aria-hidden="true" className="size-3" />
                            保留
                          </>
                        ) : (
                          <>
                            <Scissors aria-hidden="true" className="size-3" />
                            删除
                          </>
                        )}
                      </button>
                    </span>
                  </div>
                </li>
              ))}
            </ul>
          )}

          <p className="mt-4 text-sm text-muted-foreground">
            将删除 {removedCount} 段，共 {toSecondsLabel(removedMs)} 秒
          </p>
        </section>
      )}

      {workflow === "subtitle" && (
        <section className="flex flex-col gap-5 rounded-xl border border-border bg-card p-5">
          <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
            <label className="flex flex-col gap-1 text-sm">
              <span className="text-muted-foreground">识别引擎</span>
              <select
                value={subtitleConfig.engine}
                onChange={(event) =>
                  setSubtitleConfig({
                    engine: event.target.value as AsrEngineKind,
                  })
                }
                className="rounded-md border border-border bg-background px-3 py-2 text-sm text-foreground"
              >
                <option value="localSherpa">本地 Sherpa</option>
                <option value="remoteWhisper">远程 Whisper</option>
              </select>
            </label>
            <label className="flex flex-col gap-1 text-sm">
              <span className="text-muted-foreground">模型 ID</span>
              <input
                type="text"
                value={subtitleConfig.modelId ?? ""}
                placeholder={settings?.defaultModelId ?? ""}
                onChange={(event) =>
                  setSubtitleConfig({
                    modelId:
                      event.target.value === "" ? null : event.target.value,
                  })
                }
                className="rounded-md border border-border bg-background px-3 py-2 text-sm text-foreground"
              />
            </label>
            <label className="flex flex-col gap-1 text-sm">
              <span className="text-muted-foreground">语言</span>
              <input
                type="text"
                value={subtitleConfig.language}
                onChange={(event) =>
                  setSubtitleConfig({ language: event.target.value })
                }
                className="rounded-md border border-border bg-background px-3 py-2 text-sm text-foreground"
              />
            </label>
          </div>

          <div className="flex flex-wrap gap-5">
            <label className="inline-flex items-center gap-2 text-sm text-foreground">
              <input
                type="checkbox"
                checked={subtitleConfig.exportSrt}
                onChange={(event) =>
                  setSubtitleConfig({ exportSrt: event.target.checked })
                }
              />
              导出 SRT
            </label>
            <label className="inline-flex items-center gap-2 text-sm text-foreground">
              <input
                type="checkbox"
                checked={subtitleConfig.exportTxt}
                onChange={(event) =>
                  setSubtitleConfig({ exportTxt: event.target.checked })
                }
              />
              导出 TXT
            </label>
            <label className="inline-flex items-center gap-2 text-sm text-foreground">
              <input
                type="checkbox"
                checked={subtitleConfig.burnIn}
                onChange={(event) =>
                  setSubtitleConfig({ burnIn: event.target.checked })
                }
              />
              烧录硬字幕
            </label>
          </div>

          <div>
            <p className="mb-2 text-sm text-muted-foreground">字幕样式</p>
            <div className="grid grid-cols-2 gap-3">
              {STYLE_OPTIONS.map((style) => (
                <button
                  key={style.value}
                  type="button"
                  onClick={() => setSubtitleConfig({ styleId: style.value })}
                  className={cn(
                    "rounded-lg border p-4 text-left transition-colors",
                    subtitleConfig.styleId === style.value
                      ? "border-primary ring-2 ring-primary/30"
                      : "border-border hover:border-primary/50",
                  )}
                >
                  <span
                    className={cn(
                      "mb-2 flex h-12 items-center justify-center rounded-md text-sm font-semibold",
                      style.value === "classicWhiteOutline"
                        ? "bg-neutral-800 text-white [text-shadow:0_1px_2px_rgba(0,0,0,0.9)]"
                        : "bg-neutral-700/80 text-neutral-50",
                    )}
                  >
                    字幕预览
                  </span>
                  <span className="block text-sm font-medium text-foreground">
                    {style.label}
                  </span>
                  <span className="block text-xs text-muted-foreground">
                    {style.description}
                  </span>
                </button>
              ))}
            </div>
          </div>
        </section>
      )}

      {workflow === "compress" && (
        <section className="flex flex-col gap-4">
          <div className="grid grid-cols-1 gap-3 sm:grid-cols-3">
            {COMPRESS_OPTIONS.map((option) => (
              <button
                key={option.value}
                type="button"
                onClick={() => setCompressPreset(option.value)}
                className={cn(
                  "rounded-xl border p-5 text-left transition-colors",
                  compressPreset === option.value
                    ? "border-primary ring-2 ring-primary/30 bg-card"
                    : "border-border bg-card hover:border-primary/50",
                )}
              >
                <span className="block text-base font-semibold text-foreground">
                  {option.label}
                </span>
                <span className="mt-1 block text-xs text-muted-foreground">
                  {option.hint}
                </span>
              </button>
            ))}
          </div>
        </section>
      )}

      <div className="mt-8 flex justify-end">
        <button
          type="button"
          onClick={beginDelivery}
          className="rounded-lg bg-primary px-5 py-2 text-sm font-medium text-primary-foreground hover:opacity-90"
        >
          下一步
        </button>
      </div>
    </div>
  );
}

export default SingleModuleStep2;
