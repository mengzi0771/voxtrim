/**
 * 轻量错误提示条（Step 2 阻塞性错误共用于「气口切除 / 字幕提取 / 口播一条龙」）。
 *
 * 与 `ErrorAlertCard`（`M3-04a`）分工：
 * - `ErrorAlertCard`：任务已启动后的失败，需要错误码、排障详情与设置入口；
 * - 本组件：**进入任务前**的前置校验失败（如素材无音轨），只需一句话说清原因与出口，
 *   避免在核心内容区插入一张大卡片打断 3 步流的节奏。
 *
 * 视觉铁律（AGENTS.md §4.2）：核心内容区纯净实底，严禁 `backdrop-filter` / 半透明。
 */

import type { JSX } from "react";
import { RotateCcw } from "lucide-react";

interface InlineErrorNoticeProps {
  /** 面向非专业用户的一句话说明（一般取 `presentError(error).guidance`）。 */
  message: string;
  /**
   * 传入时才渲染「重试」。
   * 调用方须仅在 `error.retryable === true` 时传入（无音轨等硬约束不可重试）。
   */
  onRetry?: () => void;
}

export function InlineErrorNotice({
  message,
  onRetry,
}: InlineErrorNoticeProps): JSX.Element {
  return (
    <div className="flex flex-wrap items-center justify-between gap-3 rounded-lg border border-red-500/40 bg-background px-3 py-2">
      <p className="text-sm text-red-600 dark:text-red-400">{message}</p>
      {onRetry !== undefined && (
        <button
          type="button"
          onClick={onRetry}
          className="inline-flex shrink-0 items-center gap-1.5 rounded-md border border-red-500/40 px-3 py-1.5 text-sm text-red-600 hover:bg-red-50 dark:text-red-400 dark:hover:bg-red-900/20"
        >
          <RotateCcw aria-hidden="true" className="size-3.5" />
          重试
        </button>
      )}
    </div>
  );
}

export default InlineErrorNotice;