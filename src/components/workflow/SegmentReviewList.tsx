/**
 * 「气口待删确认卡片列表」共用组件（`M3-02a`）。
 *
 * 由「气口切除」Step 2（`M2-06b`）抽取而来，「口播一条龙」Step 2 复用同一套交互：
 * 保守度切换、点击试听前后 1 秒、单段反转保留/删除、一键全部恢复、删除统计。
 *
 * 边界：
 * - 核心内容区为纯净冷白实底，严禁 `backdrop-filter` / 半透明背景 / 内联动态 `style`；
 * - 严禁自绘波形、时间线轨道或片段进度条（`docs/spec.md` §4.1 v1.0 非目标红线）；
 * - 试听切片与保留/删除语义分别委托后端切片命令与父组件回调，本组件不改其契约。
 */

import { useState } from "react";
import type { JSX } from "react";
import {
  CheckCircle2,
  Loader2,
  RotateCcw,
  Scissors,
  Volume2,
} from "lucide-react";

import { renderAuditionClip, toMediaSrc } from "@/lib/tauri";
import { cn } from "@/lib/utils";
import type { CutConservatism, CutDetectConfig, CutSegment } from "@/types/ipc";

const DEFAULT_CUT_CONFIG: CutDetectConfig = {
  conservatism: "balanced",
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

interface SegmentReviewListProps {
  /** 待确认的分段列表（后端 VAD 原始顺序）。 */
  segments: CutSegment[];
  /** 当前素材 ID，用于生成试听切片。 */
  assetId: string;
  /** 检测进行中。 */
  detecting: boolean;
  /** 检测失败的用户可读文案；`null` 表示无错误。 */
  error: string | null;
  /**
   * 检测失败是否可重试（取自 `AppError.retryable`）。
   * 无音轨等硬约束为 `false`，此时不渲染「重试」按钮。默认 `true`。
   */
  errorRetryable?: boolean;
  /** 以指定保守度重新检测（保守度切换与错误重试共用）。 */
  onDetect: (config: CutDetectConfig) => void;
  /** 翻转单个片段的保留/删除状态。 */
  onToggleKeep: (id: string) => void;
  /** 全部恢复为默认状态（语音保留、静音删除）。 */
  onRestoreAll: () => void;
}

export function SegmentReviewList({
  segments,
  assetId,
  detecting,
  error,
  errorRetryable = true,
  onDetect,
  onToggleKeep,
  onRestoreAll,
}: SegmentReviewListProps): JSX.Element {
  const [conservatism, setConservatism] =
    useState<CutConservatism>(DEFAULT_CUT_CONFIG.conservatism);
  const [auditioningId, setAuditioningId] = useState<string | null>(null);

  const removedSegments = segments.filter((segment) => !segment.keep);
  const removedCount = removedSegments.length;
  const removedMs = removedSegments.reduce(
    (sum, segment) => sum + (segment.endMs - segment.startMs),
    0,
  );

  const handleConservatismChange = (value: CutConservatism): void => {
    setConservatism(value);
    onDetect({ ...DEFAULT_CUT_CONFIG, conservatism: value });
  };

  const handleAudition = async (segment: CutSegment): Promise<void> => {
    if (auditioningId !== null) return; // 单实例，防叠音
    setAuditioningId(segment.id);
    try {
      const path = await renderAuditionClip(
        assetId,
        segment.startMs,
        segment.endMs,
      );
      const audio = new Audio(toMediaSrc(path));
      await audio.play();
    } catch (err) {
      console.warn("试听片段失败", { segmentId: segment.id, err });
    } finally {
      setAuditioningId(null);
    }
  };

  return (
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
          onClick={onRestoreAll}
          className="inline-flex items-center gap-1.5 rounded-md border border-border px-3 py-1.5 text-sm text-muted-foreground hover:text-foreground"
        >
          <RotateCcw aria-hidden="true" className="size-3.5" />
          全部恢复
        </button>
      </div>

      {detecting ? (
        <div className="flex items-center gap-2 py-8 text-sm text-muted-foreground">
          <Loader2 aria-hidden="true" className="size-4 animate-spin" />
          正在识别气口…
        </div>
      ) : error !== null ? (
        // 错误提示为纯实底，无 backdrop-filter
        <div className="flex flex-col gap-3 rounded-lg border border-red-500/40 bg-background p-4">
          <p className="text-sm text-red-600 dark:text-red-400">{error}</p>
          {errorRetryable && (
            <button
              type="button"
              onClick={() =>
                onDetect({ ...DEFAULT_CUT_CONFIG, conservatism: conservatism })
              }
              className="inline-flex w-fit items-center gap-1.5 rounded-md border border-red-500/40 px-3 py-1.5 text-sm text-red-600 hover:bg-red-50 dark:text-red-400 dark:hover:bg-red-900/20"
            >
              <RotateCcw aria-hidden="true" className="size-3.5" />
              重试
            </button>
          )}
        </div>
      ) : segments.length === 0 ? (
        <p className="py-6 text-sm text-muted-foreground">
          暂无片段，切换保守度可重新识别。
        </p>
      ) : (
        <ul className="flex flex-col gap-2">
          {segments.map((segment, index) => (
            <li key={segment.id}>
              <div
                role="button"
                tabIndex={0}
                onClick={() => {
                  void handleAudition(segment);
                }}
                onKeyDown={(event) => {
                  if (event.key === "Enter" || event.key === " ") {
                    event.preventDefault();
                    void handleAudition(segment);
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
                  {auditioningId === segment.id ? (
                    <Loader2
                      aria-hidden="true"
                      className="size-3.5 animate-spin text-muted-foreground"
                    />
                  ) : (
                    <Volume2
                      aria-hidden="true"
                      className="size-3.5 text-muted-foreground"
                    />
                  )}
                  <button
                    type="button"
                    onClick={(event) => {
                      event.stopPropagation();
                      onToggleKeep(segment.id);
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
  );
}

export default SegmentReviewList;
