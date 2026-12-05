/**
 * Step 1「拖拽入场」：媒体拖放探测（`M2-06b`）。
 *
 * 边界：
 * - 拖放路径来源为 Tauri v2 原生 `onDragDropEvent`（`@tauri-apps/api/webview`），
 *   浏览器 `DataTransfer` 在 Tauri v2 下不携带本地路径；
 * - 点击选择走 Rust `pick_media_file` 原生文件框（`tauri-plugin-dialog`），拿到真实
 *   本地绝对路径；浏览器 `<input type="file">` 只能拿到伪造路径，已弃用；
 * - 探测结果写入全局 store，由 `App.tsx` 切换到 Step 2。
 *
 * 视觉：拖拽高亮框属 Liquid Glass 白名单；`reduceTransparency` 时降级纯实底。
 */

import { useCallback, useEffect, useState } from "react";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { FileAudio, FileVideo, Loader2, Upload, X } from "lucide-react";

import { useAppStore } from "@/stores/appStore";
import { pickMediaFile } from "@/lib/tauri";
import { cn } from "@/lib/utils";
import type { MediaAsset, MediaKind } from "@/types/ipc";

type AcceptKind = "video" | "audio" | "both";

interface DropZoneStepProps {
  /** 允许的媒体类型。 */
  accept: AcceptKind;
  /** 探测成功回调（可选）。 */
  onProbed?: (asset: MediaAsset) => void;
}

const VIDEO_EXTS = ["mp4", "mov", "mkv", "avi", "webm", "m4v", "wmv", "flv"];
const AUDIO_EXTS = ["mp3", "wav", "m4a", "aac", "flac", "ogg", "wma"];

function extensionsFor(accept: AcceptKind): string[] {
  if (accept === "video") {
    return VIDEO_EXTS;
  }
  if (accept === "audio") {
    return AUDIO_EXTS;
  }
  return [...VIDEO_EXTS, ...AUDIO_EXTS];
}

function extensionOf(path: string): string {
  const dot = path.lastIndexOf(".");
  if (dot < 0 || dot === path.length - 1) {
    return "";
  }
  return path.slice(dot + 1).toLowerCase();
}

function kindOf(asset: MediaAsset): MediaKind {
  return asset.kind;
}

export function DropZoneStep({ accept, onProbed }: DropZoneStepProps) {
  const probeAsset = useAppStore((state) => state.probeAsset);
  const clearAsset = useAppStore((state) => state.clearAsset);
  const asset = useAppStore((state) => state.asset);
  const assetLoading = useAppStore((state) => state.assetLoading);
  const assetError = useAppStore((state) => state.assetError);
  const reduceTransparency = useAppStore((state) => state.reduceTransparency);

  const [dragActive, setDragActive] = useState(false);
  const [hint, setHint] = useState<string | null>(null);

  const handlePath = useCallback(
    (path: string) => {
      const allowed = extensionsFor(accept);
      const ext = extensionOf(path);
      if (!allowed.includes(ext)) {
        setHint(`不支持的格式 .${ext || "未知"}，请选择 ${allowed.join(" / ")}`);
        return;
      }
      setHint(null);
      void probeAsset(path);
    },
    [accept, probeAsset],
  );

  // 点击区域 → 原生文件选择框（拿真实本地绝对路径）
  const handleBrowse = useCallback(async () => {
    try {
      const path = await pickMediaFile();
      if (path !== null) {
        handlePath(path);
      }
    } catch {
      setHint("无法打开文件选择框，请直接拖拽文件到此处");
    }
  }, [handlePath]);

  // 原生拖放事件（Tauri v2 提供 paths）
  useEffect(() => {
    let disposed = false;
    let unlisten: (() => void) | undefined;

    getCurrentWebview()
      .onDragDropEvent((event) => {
        const payload = event.payload;
        if (payload.type === "enter" || payload.type === "over") {
          setDragActive(true);
          return;
        }
        if (payload.type === "leave") {
          setDragActive(false);
          return;
        }
        if (payload.type === "drop") {
          setDragActive(false);
          const first = payload.paths[0];
          if (first !== undefined) {
            handlePath(first);
          }
        }
      })
      .then((fn) => {
        if (disposed) {
          fn();
        } else {
          unlisten = fn;
        }
      })
      .catch((error: unknown) => {
        console.warn("原生拖放监听不可用，回退文件选择", error);
      });

    return () => {
      disposed = true;
      if (unlisten !== undefined) {
        unlisten();
      }
    };
  }, [handlePath]);

  // 阻止 WebView 默认「打开文件」行为
  useEffect(() => {
    const prevent = (event: DragEvent): void => {
      event.preventDefault();
    };
    window.addEventListener("dragover", prevent);
    window.addEventListener("drop", prevent);
    return () => {
      window.removeEventListener("dragover", prevent);
      window.removeEventListener("drop", prevent);
    };
  }, []);

  // 探测成功回调
  useEffect(() => {
    if (asset !== null && onProbed !== undefined) {
      onProbed(asset);
    }
  }, [asset, onProbed]);

  const isVideoAsset = asset !== null && kindOf(asset) === "video";
  const glassClass = reduceTransparency
    ? "bg-card"
    : "bg-card/70 backdrop-blur-sm";

  return (
    <div className="container mx-auto max-w-3xl px-6 py-10">
      <header className="mb-6">
        <p className="text-xs font-medium uppercase tracking-wide text-muted-foreground">
          Step 1 / 3
        </p>
        <h1 className="mt-1 text-xl font-semibold text-foreground">拖拽入场</h1>
        <p className="mt-1 text-sm text-muted-foreground">
          将媒体文件拖入下方区域，或点击选择文件。
        </p>
      </header>

      <div
        role="button"
        tabIndex={0}
        onClick={() => {
          void handleBrowse();
        }}
        onKeyDown={(event) => {
          if (event.key === "Enter" || event.key === " ") {
            event.preventDefault();
            void handleBrowse();
          }
        }}
        className={cn(
          "flex flex-col items-center justify-center gap-3 rounded-xl border-2 border-dashed px-8 py-16 text-center transition-colors",
          glassClass,
          dragActive
            ? "border-primary ring-2 ring-primary/40"
            : "border-border hover:border-primary/60",
        )}
      >
        {assetLoading ? (
          <>
            <Loader2 aria-hidden="true" className="size-8 animate-spin text-primary" />
            <p className="text-sm font-medium text-foreground">正在分析媒体…</p>
            {asset !== null && asset.needsProxy && (
              <p className="text-xs text-muted-foreground">正在生成预览…</p>
            )}
          </>
        ) : (
          <>
            <Upload aria-hidden="true" className="size-8 text-muted-foreground" />
            <p className="text-sm font-medium text-foreground">
              拖拽文件到此处
            </p>
            <p className="text-xs text-muted-foreground">
              {accept === "video"
                ? "支持 MP4 / MOV / MKV 等视频格式"
                : accept === "audio"
                  ? "支持 MP3 / WAV / M4A 等音频格式"
                  : "支持视频与音频格式"}
            </p>
          </>
        )}
      </div>

      {hint !== null && (
        <p className="mt-3 text-sm text-amber-600 dark:text-amber-400">{hint}</p>
      )}

      {assetError !== null && (
        <p role="alert" className="mt-3 text-sm text-red-600 dark:text-red-400">
          {assetError}
        </p>
      )}

      {asset !== null && !assetLoading && (
        <div className="mt-6 flex items-center gap-3 rounded-lg border border-border bg-card px-4 py-3">
          {isVideoAsset ? (
            <FileVideo aria-hidden="true" className="size-5 text-primary" />
          ) : (
            <FileAudio aria-hidden="true" className="size-5 text-primary" />
          )}
          <div className="min-w-0 flex-1">
            <p className="truncate text-sm font-medium text-foreground">
              {asset.fileName}
            </p>
            {asset.videoCodec !== null && asset.needsProxy && (
              <p className="text-xs text-muted-foreground">
                该格式已自动生成轻量预览，导出不受影响
              </p>
            )}
          </div>
          <button
            type="button"
            onClick={(event) => {
              event.stopPropagation();
              void clearAsset();
            }}
            className="inline-flex items-center gap-1 rounded-md border border-border px-2 py-1 text-xs text-muted-foreground hover:text-foreground"
          >
            <X aria-hidden="true" className="size-3" />
            移除
          </button>
        </div>
      )}
    </div>
  );
}

export default DropZoneStep;
