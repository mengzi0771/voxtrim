/**
 * 「口播一条龙」Step 2「串联确认」面板（`M3-02b`）。
 *
 * 边界：
 * - 气口卡片完全复用 [`SegmentReviewList`](@/components/workflow/SegmentReviewList)，
 *   本文件**不复制**任何卡片、试听或保守度逻辑；
 * - 字幕细节复用既有 `subtitleConfig`，瘦身复用既有 `compressPreset`，
 *   仅额外持有「是否生成字幕 / 是否视频瘦身」两个串联开关；
 * - 顶部播放器仅使用原生 `<video>` / `<audio>` 控件，不自绘波形或时间线；
 * - 所有区块为纯净冷白实底（`bg-card` / `bg-background`），严禁毛玻璃与内联动态样式。
 */

import { useEffect, useRef } from "react";
import type { JSX } from "react";

import { toMediaSrc } from "@/lib/tauri";
import { useAppStore } from "@/stores/appStore";
import { cn } from "@/lib/utils";
import { SegmentReviewList } from "@/components/workflow/SegmentReviewList";
import type { AsrEngineKind, SubtitleStyleId } from "@/types/ipc";

/** 字幕样式 2 选 1（与「字幕提取」单点面板保持一致的文案与示意）。 */
const STYLE_OPTIONS: readonly {
  value: SubtitleStyleId;
  label: string;
  description: string;
}[] = [
  { value: "classicWhiteOutline", label: "经典白描边", description: "白字黑边，通用清晰" },
  { value: "softBoxDark", label: "柔光暗底框", description: "半透暗底，沉浸观感" },
];

/**
 * 瘦身三档预设（文案与 `SingleModuleStep2.tsx` 完全对齐）。
 *
 * 说明：`original` 在一条龙管线中表示「不设体积上限」，但仍会随串联渲染重编码一次。
 */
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

export function OneStopStep2(): JSX.Element | null {
  const asset = useAppStore((state) => state.asset);
  const cutSegments = useAppStore((state) => state.cutSegments);
  const cutDetecting = useAppStore((state) => state.cutDetecting);
  const cutDetectError = useAppStore((state) => state.cutDetectError);
  const cutDetectRetryable = useAppStore((state) => state.cutDetectRetryable);
  const detectCutSegments = useAppStore((state) => state.detectCutSegments);
  const toggleSegmentKeep = useAppStore((state) => state.toggleSegmentKeep);
  const restoreAllSegments = useAppStore((state) => state.restoreAllSegments);
  const subtitleConfig = useAppStore((state) => state.subtitleConfig);
  const setSubtitleConfig = useAppStore((state) => state.setSubtitleConfig);
  const compressPreset = useAppStore((state) => state.compressPreset);
  const setCompressPreset = useAppStore((state) => state.setCompressPreset);
  const subtitleEnabled = useAppStore((state) => state.oneStopSubtitleEnabled);
  const compressEnabled = useAppStore((state) => state.oneStopCompressEnabled);
  const setSubtitleEnabled = useAppStore(
    (state) => state.setOneStopSubtitleEnabled,
  );
  const setCompressEnabled = useAppStore(
    (state) => state.setOneStopCompressEnabled,
  );
  const beginDelivery = useAppStore((state) => state.beginDelivery);
  const clearAsset = useAppStore((state) => state.clearAsset);

  const detectedAssetRef = useRef<string | null>(null);

  // 进入即按均衡档自动检测一次（与「气口切除」单点一致）
  useEffect(() => {
    if (asset === null) {
      return;
    }
    if (detectedAssetRef.current === asset.id) {
      return;
    }
    detectedAssetRef.current = asset.id;
    void detectCutSegments({
      conservatism: "balanced",
      minSpeechMs: 250,
      mergeGapMs: 300,
    });
  }, [asset, detectCutSegments]);

  if (asset === null) {
    return null;
  }

  const hasKept = cutSegments.some((segment) => segment.keep);
  const subtitleReady =
    !subtitleEnabled ||
    subtitleConfig.burnIn ||
    subtitleConfig.exportSrt ||
    subtitleConfig.exportTxt;
  const canProceed =
    hasKept && (subtitleEnabled || compressEnabled) && subtitleReady;

  return (
    <div className="container mx-auto max-w-3xl px-6 py-8">
      <header className="mb-4">
        <p className="text-xs font-medium uppercase tracking-wide text-muted-foreground">
          Step 2 / 3
        </p>
        <h1 className="mt-1 text-xl font-semibold text-foreground">
          口播一条龙确认
        </h1>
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

      {/* 区块 1：气口卡片（共用组件，禁止复制卡片逻辑） */}
      <SegmentReviewList
        segments={cutSegments}
        assetId={asset.id}
        detecting={cutDetecting}
        error={cutDetectError}
        errorRetryable={cutDetectRetryable}
        onDetect={detectCutSegments}
        onToggleKeep={toggleSegmentKeep}
        onRestoreAll={restoreAllSegments}
      />

      {/* 区块 2：字幕 */}
      <section className="mt-5 flex flex-col gap-4 rounded-xl border border-border bg-card p-5">
        <label className="inline-flex items-center gap-2 text-sm font-medium text-foreground">
          <input
            type="checkbox"
            checked={subtitleEnabled}
            onChange={(event) => setSubtitleEnabled(event.target.checked)}
          />
          生成字幕
        </label>

        {subtitleEnabled && (
          <div className="flex flex-col gap-4">
            <div className="grid grid-cols-1 gap-4 sm:grid-cols-3">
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
                  onChange={(event) =>
                    setSubtitleConfig({
                      modelId: event.target.value === "" ? null : event.target.value,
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
          </div>
        )}
      </section>

      {/* 区块 3：视频瘦身 */}
      <section className="mt-5 flex flex-col gap-4 rounded-xl border border-border bg-card p-5">
        <label className="inline-flex items-center gap-2 text-sm font-medium text-foreground">
          <input
            type="checkbox"
            checked={compressEnabled}
            onChange={(event) => setCompressEnabled(event.target.checked)}
          />
          视频瘦身
        </label>

        {compressEnabled && (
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
        )}
      </section>

      {/* 底部操作区 */}
      <div className="mt-8 flex flex-col gap-2">
        {!hasKept && (
          <p className="text-xs text-amber-600 dark:text-amber-400">
            请至少保留一段语音后再交付。
          </p>
        )}
        {subtitleEnabled && !subtitleReady && (
          <p className="text-xs text-amber-600 dark:text-amber-400">
            已开启字幕，请至少选择「导出 SRT」「导出 TXT」或「烧录硬字幕」之一。
          </p>
        )}
        {!subtitleEnabled && !compressEnabled && (
          <p className="text-xs text-amber-600 dark:text-amber-400">
            请至少开启「生成字幕」或「视频瘦身」之一。
          </p>
        )}

        <div className="flex items-center justify-between">
          <button
            type="button"
            onClick={() => {
              void clearAsset();
            }}
            className="inline-flex items-center gap-1.5 rounded-lg border border-border px-4 py-2 text-sm text-foreground hover:border-primary/60"
          >
            上一步 · 更换素材
          </button>
          <button
            type="button"
            disabled={!canProceed}
            onClick={beginDelivery}
            className={cn(
              "rounded-lg px-5 py-2 text-sm font-medium",
              canProceed
                ? "bg-primary text-primary-foreground hover:opacity-90"
                : "cursor-not-allowed bg-muted text-muted-foreground",
            )}
          >
            下一步
          </button>
        </div>
      </div>
    </div>
  );
}

export default OneStopStep2;
