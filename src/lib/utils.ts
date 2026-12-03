import { clsx, type ClassValue } from "clsx";
import { twMerge } from "tailwind-merge";

/**
 * shadcn/ui 标准类名合并工具：先按条件拼接，再用 tailwind-merge 消解冲突类。
 */
export function cn(...inputs: ClassValue[]): string {
  return twMerge(clsx(inputs));
}

/**
 * 字节数格式化为人类可读大小（1024 进制）。
 *
 * `0` / 负数 / 非有限数一律返回 `"0 B"`；`B` 级取整，其余保留一位小数。
 */
export function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) {
    return "0 B";
  }
  const units = ["B", "KB", "MB", "GB", "TB"] as const;
  let value = bytes;
  let unitIndex = 0;
  while (value >= 1024 && unitIndex < units.length - 1) {
    value /= 1024;
    unitIndex += 1;
  }
  const unit = units[unitIndex];
  return unitIndex === 0 ? `${Math.round(value)} B` : `${value.toFixed(1)} ${unit}`;
}
