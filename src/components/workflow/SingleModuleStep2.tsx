/**
 * Step 2「单点确认」：气口切除 / 字幕提取 / 视频瘦身 三套面板（`M2-06b`）。
 *
 * 边界：
 * - 顶部播放器**仅使用原生 `<video>` / `<audio>` 控件**，不自绘波形、片段条或时间线；
 * - 核心内容区（播放器、片段卡片、字幕表单）为纯净冷白实底，严禁毛玻璃；
 * - 所有 IPC 均经 `lib/tauri.ts` 封装，组件内不直接 `invoke`。
 */

import { useEffect, useRef } from "react";

import { toMediaSrc } from "@/lib/tauri";
import { useAppStore } from "@/stores/appStore";
import { cn } from "@/lib/utils";
import { SegmentReviewList } from "@/components/workflow/SegmentReviewList";
import { ErrorAlertCard } from "@/components/common/ErrorAlertCard";
import type { AppError, AsrEngineKind, SubtitleStyleId } from "@/types/ipc";

type SingleModuleWorkflow = "cut" | "subtitle" | "compress";

interface SingleModuleStep2Props {
  workflow: SingleModuleWorkflow;
}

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

export function SingleModuleStep2({ workflow }: SingleModuleStep2Props) {
  const asset = useAppStore((state) => state.asset);
  const settings = useAppStore((state) => state.settings);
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
  const beginDelivery = useAppStore((state) => state.beginDelivery);
  const clearAsset = useAppStore((state) => state.clearAsset);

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
      conservatism: "balanced",
      minSpeechMs: 250,
      mergeGapMs: 300,
    });
  }, [workflow, asset, detectCutSegments]);

  if (asset === null) {
    return null;
  }

  // 字幕提取必须有音轨：视频且无音轨时在 Step 2 直接给出不可重试的错误卡，
  // 避免用户一路点到「开始任务」才被同步失败吞掉（后端 start_job 会 reject）。
  const subtitleNoAudio =
    workflow === "subtitle" && asset.kind !== "audio" && asset.audioCodec === null;
  const noAudioError: AppError = {
    code: "MEDIA_NO_AUDIO_STREAM",
    userMessage: "该文件不含音频轨道，无法提取字幕。",
    detail: "",
    retryable: false,
  };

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

      {workflow === "cut" && asset !== null && (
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
      )}

      {subtitleNoAudio && (
        <div className="mb-6">
          <ErrorAlertCard
            error={noAudioError}
            onDismiss={() => {
              void clearAsset();
            }}
          />
        </div>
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

      <div className="mt-8 flex items-center justify-between">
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
          onClick={beginDelivery}
          disabled={subtitleNoAudio}
          className="rounded-lg bg-primary px-5 py-2 text-sm font-medium text-primary-foreground hover:opacity-90 disabled:cursor-not-allowed disabled:opacity-50"
        >
          下一步
        </button>
      </div>
    </div>
  );
}

export default SingleModuleStep2;
