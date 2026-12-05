/**
 * 结构化错误展示卡片（`M3-04a`）。
 *
 * 统一渲染后端 `AppError`：标题 / 处置建议取自 `errorMapper` 的映射表，
 * `code` 以等宽徽标呈现，排障详情默认折叠，展开后可复制（仅复制脱敏文本）。
 *
 * 视觉铁律（AGENTS.md §4.2）：核心内容区必须纯净实底，卡片固定使用
 * `bg-card`，严禁毛玻璃或半透明背景。
 */

import { useEffect, useRef, useState } from "react";
import type { ReactNode } from "react";
import { AlertCircle, ChevronDown, ChevronUp, Copy } from "lucide-react";

import { presentError } from "@/lib/errorMapper";
import type { AppError } from "@/types/ipc";

/** 复制结果状态：`idle` 未复制 / `copied` 已复制 / `failed` 复制失败。 */
type CopyState = "idle" | "copied" | "failed";

interface ErrorAlertCardProps {
  error: AppError;
  /** 传入且在 error.retryable 为 true 时渲染「重试」 */
  onRetry?: () => void;
  /** 传入且在映射表 showSettingsEntry 为 true 时渲染「前往模型与设置」 */
  onOpenSettings?: () => void;
  /** 传入时渲染「返回」 */
  onDismiss?: () => void;
}

/** 次级按钮样式（沿用 DeliveryStep 现有风格）。 */
const SECONDARY_BUTTON_CLASS =
  "rounded-lg border border-border px-4 py-2 text-sm text-foreground hover:border-primary/60";

/** 主色按钮样式（重试）。 */
const PRIMARY_BUTTON_CLASS =
  "rounded-lg bg-primary px-4 py-2 text-sm font-medium text-primary-foreground hover:opacity-90";

export function ErrorAlertCard(props: ErrorAlertCardProps): ReactNode {
  const { error, onRetry, onOpenSettings, onDismiss } = props;
  const view = presentError(error);
  const detailText = view.sanitizedDetail;

  const [expanded, setExpanded] = useState<boolean>(false);
  const [copyState, setCopyState] = useState<CopyState>("idle");
  const timerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  const clearTimer = (): void => {
    if (timerRef.current !== null) {
      clearTimeout(timerRef.current);
      timerRef.current = null;
    }
  };

  // 组件卸载时清理复制复位定时器，避免在已卸载组件上更新状态。
  useEffect(() => {
    return () => {
      clearTimer();
    };
  }, []);

  // 同一任务重试后错误码 / 详情可能变化，复位复制状态。
  useEffect(() => {
    clearTimer();
    setCopyState("idle");
  }, [error.code, error.detail]);

  const handleCopy = async (): Promise<void> => {
    try {
      const clipboard = navigator.clipboard;
      if (typeof clipboard === "undefined") {
        throw new Error("clipboard unavailable");
      }
      await clipboard.writeText(`${view.code}\n${detailText}`);
      setCopyState("copied");
      clearTimer();
      timerRef.current = setTimeout(() => {
        setCopyState("idle");
        timerRef.current = null;
      }, 1500);
    } catch {
      setCopyState("failed");
    }
  };

  const showRetry = view.canRetry && onRetry !== undefined;
  const showSettings = view.showSettingsEntry && onOpenSettings !== undefined;
  const showDismiss = onDismiss !== undefined;
  // 无底层上下文时（如前端合成的领域错误）不渲染空的「排障详情」折叠区
  const hasDetail = detailText.trim() !== "";

  return (
    <section className="flex flex-col gap-3 rounded-xl border border-red-300 bg-card p-5 dark:border-red-800">
      <div className="flex items-center gap-2">
        <AlertCircle
          aria-hidden="true"
          className="size-5 text-red-600 dark:text-red-400"
        />
        <span className="text-sm font-semibold text-red-600 dark:text-red-400">
          {view.title}
        </span>
        <code className="ml-auto rounded bg-muted px-1.5 py-0.5 font-mono text-[11px] text-muted-foreground">
          {view.code}
        </code>
      </div>

      <p className="text-sm text-foreground">{view.guidance}</p>

      {hasDetail && (
        <div className="flex flex-col gap-2">
          <button
            type="button"
            aria-expanded={expanded}
            onClick={() => {
              setExpanded((value) => !value);
            }}
            className="inline-flex w-fit items-center gap-1 text-xs text-muted-foreground hover:text-foreground"
          >
            {expanded ? (
              <ChevronUp aria-hidden="true" className="size-3.5" />
            ) : (
              <ChevronDown aria-hidden="true" className="size-3.5" />
            )}
            {expanded ? "收起排障详情" : "查看排障详情"}
          </button>

          {expanded && (
            <div className="flex flex-col gap-2">
              <pre className="whitespace-pre-wrap break-all rounded-md border border-border bg-muted/40 p-3 font-mono text-xs leading-5 text-foreground select-text">
                {detailText}
              </pre>
              <div className="flex items-center gap-2">
                <button
                  type="button"
                  onClick={() => {
                    void handleCopy();
                  }}
                  className="inline-flex items-center gap-1 rounded-md border border-border px-3 py-1.5 text-xs text-foreground hover:border-primary/60"
                >
                  <Copy aria-hidden="true" className="size-3.5" />
                  {copyState === "copied" ? "已复制" : "复制排障详情"}
                </button>
                {copyState === "failed" && (
                  <span className="text-xs text-amber-600 dark:text-amber-400">
                    自动复制失败，请手动选中上方文本复制
                  </span>
                )}
              </div>
            </div>
          )}
        </div>
      )}

      {(showRetry || showSettings || showDismiss) && (
        <div className="flex flex-wrap justify-end gap-2">
          {showRetry && onRetry !== undefined && (
            <button
              type="button"
              onClick={onRetry}
              className={PRIMARY_BUTTON_CLASS}
            >
              重试
            </button>
          )}
          {showSettings && onOpenSettings !== undefined && (
            <button
              type="button"
              onClick={onOpenSettings}
              className={SECONDARY_BUTTON_CLASS}
            >
              前往模型与设置
            </button>
          )}
          {showDismiss && onDismiss !== undefined && (
            <button
              type="button"
              onClick={onDismiss}
              className={SECONDARY_BUTTON_CLASS}
            >
              返回
            </button>
          )}
        </div>
      )}
    </section>
  );
}

export default ErrorAlertCard;
