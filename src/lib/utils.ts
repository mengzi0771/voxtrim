import { clsx, type ClassValue } from "clsx";
import { twMerge } from "tailwind-merge";

/**
 * shadcn/ui 标准类名合并工具：先按条件拼接，再用 tailwind-merge 消解冲突类。
 */
export function cn(...inputs: ClassValue[]): string {
  return twMerge(clsx(inputs));
}
