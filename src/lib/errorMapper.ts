/**
 * 结构化错误展示映射（`M3-04a`）。
 *
 * # 职责
 *
 * 本模块是 16 个 `ErrorCode` 到中文展示文案的**唯一映射点**：
 * 卡片标题（`title`）、处置建议（`guidance`）与「前往模型与设置」入口
 * （`showSettingsEntry`）均在此集中定义，组件层不得自行拼接或覆盖。
 *
 * # 权威边界
 *
 * `retryable` 由后端权威给出（`AppError.retryable`），本模块**不重复定义**该语义：
 * 映射表 `PRESENTATIONS` 只承载展示类字段，「重试」按钮是否出现只能由
 * `error.retryable` 决定。同时，本模块也不使用后端 `userMessage` 覆盖文案。
 *
 * # 纯函数
 *
 * 无任何 React 或运行环境依赖，仅做确定性数据变换，便于推理与复用。
 */

import type { AppError, ErrorCode } from "@/types/ipc";

/** 排障详情脱敏后的最大展示长度（含省略号前的截断字符数）。 */
export const DETAIL_MAX_LENGTH = 400;

/** 单个错误码的展示呈现（不含 `retryable`，该语义由后端权威给出）。 */
export interface ErrorPresentation {
  /** 卡片主标题，简短名词短语（≤ 12 字） */
  readonly title: string;
  /** 面向非专业用户的一句话处置建议 */
  readonly guidance: string;
  /** 是否给出「前往模型与设置」入口 */
  readonly showSettingsEntry: boolean;
}

/** 组装后的错误视图，供 `ErrorAlertCard` 直接渲染。 */
export interface ErrorView {
  readonly code: ErrorCode;
  readonly title: string;
  readonly guidance: string;
  readonly showSettingsEntry: boolean;
  readonly canRetry: boolean;
  readonly sanitizedDetail: string;
}

/**
 * 16 个错误码的展示映射。
 *
 * 使用 `Record<ErrorCode, ErrorPresentation>` 标注是本模块唯一可用的穷尽性保障：
 * 遗漏任意错误码时 `tsc` 会直接报错（仓库暂无测试框架）。
 */
export const PRESENTATIONS: Record<ErrorCode, ErrorPresentation> = {
  ENV_BINARY_MISSING: {
    title: "核心组件缺失",
    guidance: "内置的音视频组件或字体不完整，请重新安装 VoxTrim。",
    showSettingsEntry: false,
  },
  ENV_GPL_VIOLATION: {
    title: "组件协议不合规",
    guidance: "检测到含 GPL 组件的音视频构建，已停止处理以保障协议合规。",
    showSettingsEntry: false,
  },
  MEDIA_NOT_FOUND: {
    title: "找不到原文件",
    guidance: "源文件可能已被移动或删除，请重新拖入素材。",
    showSettingsEntry: false,
  },
  MEDIA_UNSUPPORTED: {
    title: "格式暂不支持",
    guidance: "请改用 MP4、MOV、MKV 或 MP3/M4A/WAV 素材。",
    showSettingsEntry: false,
  },
  MEDIA_CORRUPTED: {
    title: "文件无法读取",
    guidance: "媒体信息解析失败，请先用播放器确认文件可正常播放后重试。",
    showSettingsEntry: false,
  },
  MEDIA_NO_AUDIO_STREAM: {
    title: "素材没有音轨",
    guidance: "该文件不含音频，无法做气口识别或字幕提取。",
    showSettingsEntry: false,
  },
  MODEL_MISSING: {
    title: "缺少本地模型",
    guidance: "请先在「模型与设置」下载所需的语音识别模型。",
    showSettingsEntry: true,
  },
  MODEL_DOWNLOAD_FAILED: {
    title: "模型下载中断",
    guidance: "已保留下载进度，请检查网络或更换镜像源后继续。",
    showSettingsEntry: true,
  },
  MODEL_CHECKSUM_MISMATCH: {
    title: "模型校验失败",
    guidance: "模型文件不完整或来源异常，请在「模型与设置」重新下载。",
    showSettingsEntry: true,
  },
  INFER_TIMEOUT: {
    title: "识别处理超时",
    guidance: "建议关闭其他高负载应用，或缩短素材后重试。",
    showSettingsEntry: false,
  },
  INFER_REMOTE_AUTH_FAILED: {
    title: "外部接口鉴权失败",
    guidance: "密钥无效或已过期，请在「模型与设置」重新填写。",
    showSettingsEntry: true,
  },
  INFER_REMOTE_RATE_LIMIT: {
    title: "外部接口受限",
    guidance: "请求频率或额度受限，可稍后重试或改用本地模型。",
    showSettingsEntry: true,
  },
  ENCODE_FAILED: {
    title: "导出编码失败",
    guidance: "硬件编码与软件兜底均未成功，请更换导出目录或检查磁盘空间。",
    showSettingsEntry: false,
  },
  TASK_BUSY: {
    title: "已有任务在处理",
    guidance: "当前有任务正在处理，请等待完成或先取消。",
    showSettingsEntry: false,
  },
  TASK_CANCELLED: {
    title: "任务已取消",
    guidance: "临时文件已清理，可重新发起。",
    showSettingsEntry: false,
  },
  INTERNAL_IO_ERROR: {
    title: "写入失败",
    guidance: "请检查输出目录权限与磁盘剩余空间。",
    showSettingsEntry: false,
  },
};

/**
 * 未知错误码的兜底呈现。
 *
 * `isAppError`（`src/stores/appStore.ts`）只校验 `code` 为字符串，不校验其是否属于
 * 当前 `ErrorCode` 联合；后端新增错误码而本表未同步时，`PRESENTATIONS[code]` 运行期
 * 为 `undefined`。此处兜底保证卡片永远可渲染，绝不因映射缺失而白屏。
 */
const UNKNOWN_CODE_PRESENTATION: ErrorPresentation = {
  title: "未知错误",
  guidance: "请重试一次；若持续出现，请展开并复制排障详情后反馈。",
  showSettingsEntry: false,
};

/** 需从排障详情中剔除的行模式（panic / 回溯 / Rust 环境变量）。 */
const NOISE_LINE_PATTERNS: readonly RegExp[] = [
  /^thread '.*' panicked at/,
  /^stack backtrace:/,
  /^\s*\d+:\s+0x[0-9a-f]{6,}/,
  /RUST_BACKTRACE/,
];

/** Windows 绝对路径（盘符开头）。 */
const WINDOWS_PATH_PATTERN = /[A-Za-z]:\\[^\s"'<>|]+/g;

/** POSIX 常见绝对路径前缀。 */
const POSIX_PATH_PATTERN = /(?:\/Users|\/home|\/var|\/tmp)(?:\/[^\s"'<>|]*)*/g;

/**
 * 脱敏并截断后端排障详情。
 *
 * 步骤（按序执行）：
 * 1. 去首尾空白，空串直接返回 `""`；
 * 2. 按行拆分，丢弃 panic / 回溯 / `RUST_BACKTRACE` 噪声行；
 * 3. 重新拼接后把绝对路径替换为 `«路径»`；
 * 4. 再次去首尾空白，超长则截断至 `DETAIL_MAX_LENGTH` 并追加 `…`；
 * 5. 若结果为空，返回占位提示。
 */
export function sanitizeDetail(detail: string): string {
  const trimmed = detail.trim();
  if (trimmed === "") {
    return "";
  }

  const keptLines = trimmed
    .split(/\r?\n/)
    .filter(
      (line) => !NOISE_LINE_PATTERNS.some((pattern) => pattern.test(line)),
    );
  if (keptLines.length === 0) {
    return "（后端未提供额外排障信息）";
  }

  const joined = keptLines
    .join("\n")
    .replace(WINDOWS_PATH_PATTERN, "«路径»")
    .replace(POSIX_PATH_PATTERN, "«路径»")
    .trim();
  if (joined === "") {
    return "（后端未提供额外排障信息）";
  }

  if (joined.length > DETAIL_MAX_LENGTH) {
    return `${joined.slice(0, DETAIL_MAX_LENGTH)}…`;
  }
  return joined;
}

/**
 * 将结构化错误组装为可直接渲染的 `ErrorView`。
 *
 * - `canRetry` 直接取 `error.retryable`（后端权威语义）；
 * - `sanitizedDetail` 取 `sanitizeDetail(error.detail)`；
 * - 不使用 `error.userMessage` 覆盖 `title` / `guidance`。
 */
export function presentError(error: AppError): ErrorView {
  // 以 string 索引视图读取，如实表达"运行期可能缺失"（类型层面 Record<ErrorCode,_> 不含 undefined）
  const known: Record<string, ErrorPresentation | undefined> = PRESENTATIONS;
  const presentation = known[error.code] ?? UNKNOWN_CODE_PRESENTATION;
  return {
    code: error.code,
    title: presentation.title,
    guidance: presentation.guidance,
    showSettingsEntry: presentation.showSettingsEntry,
    canRetry: error.retryable,
    sanitizedDetail: sanitizeDetail(error.detail),
  };
}
