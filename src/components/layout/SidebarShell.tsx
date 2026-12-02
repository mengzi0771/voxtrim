/**
 * 4+1 侧边导航壳子（`spec.md` 第 8.1、8.3 节 / AGENTS.md 第 4 节）。
 *
 * # 视觉铁律
 *
 * - **左侧导航容器**是 Liquid Glass 白名单区：允许 `backdrop-blur` + 1px 高光描边
 *   + 低透底色；当 `reduceTransparency` 为 `true` 时降级为纯实底表面
 *   （移除 `backdrop-filter` 与透明底色）。
 * - **右侧核心内容区（`<main>`）严禁任何 `backdrop-filter` 或半透明背景**，
 *   始终为冷白实底（浅色 `#F8FAFC` / 深色 `#181A20`），确保未来视频预览零偏色。
 *
 * # 边界
 *
 * 本组件仅提供导航与 3 步线性骨架占位，**不含任何业务逻辑**；
 * 真实工作流组件由 `M2`/`M3` 替换。
 */

import type { ReactNode } from "react";
import { useMemo } from "react";
import type { LucideIcon } from "lucide-react";
import {
  Captions,
  PackageCheck,
  Scissors,
  Settings,
  Workflow,
} from "lucide-react";

import { cn } from "@/lib/utils";
import type { WorkflowId } from "@/types/ipc";

/** 单个导航入口定义。 */
interface NavEntry {
  id: WorkflowId;
  label: string;
  description: string;
  icon: LucideIcon;
}

/** 4 个直达工作流（顺序与 spec 第 8.1 节一致）。 */
const WORKFLOW_ENTRIES: readonly NavEntry[] = [
  {
    id: "oneStop",
    label: "口播一条龙",
    description: "切气口 · 出字幕 · 烧录压缩",
    icon: Workflow,
  },
  {
    id: "cut",
    label: "气口切除",
    description: "识别停顿并一键切除",
    icon: Scissors,
  },
  {
    id: "subtitle",
    label: "字幕提取",
    description: "生成 SRT / TXT 或烧录",
    icon: Captions,
  },
  {
    id: "compress",
    label: "视频瘦身",
    description: "按目标体积智能压缩",
    icon: PackageCheck,
  },
];

/** 底部设置入口（第 5 项）。 */
const SETTINGS_ENTRY: NavEntry = {
  id: "settings",
  label: "模型与设置",
  description: "模型下载 · 主题 · 凭据",
  icon: Settings,
};

/** 3 步线性流的固定骨架文案（spec 第 8.2 节）。 */
const STEP_SKELETON: readonly { step: string; title: string; hint: string }[] = [
  { step: "Step 1", title: "拖拽入场", hint: "文件拖放 / 选择，自动探测与预览准备" },
  { step: "Step 2", title: "卡片确认", hint: "片段试听微调、字幕与压缩参数确认" },
  { step: "Step 3", title: "一键交付", hint: "导出目录选择、进度展示与结果卡片" },
];

interface SidebarShellProps {
  /** 当前激活的工作流；`null` 表示尚未选择。 */
  activeWorkflow: WorkflowId | null;
  /** 切换工作流回调。 */
  onSelectWorkflow: (workflow: WorkflowId) => void;
  /** 是否减弱透明效果（用户设置 ∪ 系统偏好）。 */
  reduceTransparency: boolean;
  /** 右侧核心内容区内容。 */
  children: ReactNode;
}

/**
 * 导航按钮：Liquid Glass 白名单内元素。
 *
 * `reduceTransparency` 为真时移除模糊与透明底色，降级为纯实底。
 */
function NavButton({
  entry,
  active,
  reduceTransparency,
  onSelect,
}: {
  entry: NavEntry;
  active: boolean;
  reduceTransparency: boolean;
  onSelect: (workflow: WorkflowId) => void;
}) {
  const Icon = entry.icon;

  return (
    <button
      type="button"
      onClick={() => {
        onSelect(entry.id);
      }}
      aria-current={active ? "page" : undefined}
      className={cn(
        "group flex w-full items-start gap-3 rounded-lg px-3 py-2.5 text-left transition-colors",
        "focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring",
        active
          ? "bg-primary/10 text-primary"
          : "text-muted-foreground hover:bg-muted hover:text-foreground",
        // 透明特性仅在允许玻璃效果时启用
        !reduceTransparency && "duration-200",
      )}
    >
      <Icon
        aria-hidden="true"
        className={cn(
          "mt-0.5 size-4 shrink-0",
          active ? "text-primary" : "text-muted-foreground group-hover:text-foreground",
        )}
      />
      <span className="flex min-w-0 flex-col">
        <span className="text-sm font-medium leading-5">{entry.label}</span>
        <span className="truncate text-xs leading-4 text-muted-foreground">
          {entry.description}
        </span>
      </span>
    </button>
  );
}

/**
 * 右侧工作区的 3 步线性骨架占位。
 *
 * 仅作结构示意，不含真实交互；`M2`/`M3` 将以真实组件替换。
 *
 * `M2-06c` 起仅服务 `oneStop` 占位，三个单点入口已由真实三步流替代；`M3-01` 接入后移除。
 */
function WorkflowSkeleton({ entry }: { entry: NavEntry }) {
  const Icon = entry.icon;

  return (
    <section className="flex h-full flex-col gap-6 p-8">
      <header className="flex flex-col gap-1">
        <div className="flex items-center gap-2 text-primary">
          <Icon aria-hidden="true" className="size-5" />
          <h1 className="text-xl font-semibold tracking-tight text-foreground">
            {entry.label}
          </h1>
        </div>
        <p className="text-sm text-muted-foreground">{entry.description}</p>
      </header>

      <ol className="grid gap-3 md:grid-cols-3">
        {STEP_SKELETON.map((item) => (
          <li
            key={item.step}
            // 核心内容区：纯实底，无 backdrop-filter、无半透明背景
            className="flex flex-col gap-2 rounded-xl border border-border bg-card p-5"
          >
            <span className="text-xs font-medium uppercase tracking-wide text-muted-foreground">
              {item.step}
            </span>
            <span className="text-base font-semibold text-card-foreground">
              {item.title}
            </span>
            <span className="text-xs leading-5 text-muted-foreground">
              {item.hint}
            </span>
          </li>
        ))}
      </ol>
    </section>
  );
}

/**
 * 「模型与设置」占位面板。
 *
 * 设置不是 3 步线性流，故单独渲染一个纯实底占位，
 * 真实面板由 `M3-03` 的 `SettingsView.tsx` 替换。
 */
function SettingsPlaceholder({ entry }: { entry: NavEntry }) {
  const Icon = entry.icon;

  return (
    <section className="flex h-full flex-col gap-6 p-8">
      <header className="flex flex-col gap-1">
        <div className="flex items-center gap-2 text-primary">
          <Icon aria-hidden="true" className="size-5" />
          <h1 className="text-xl font-semibold tracking-tight text-foreground">
            {entry.label}
          </h1>
        </div>
        <p className="text-sm text-muted-foreground">
          模型下载与校验 · 主题与减弱透明 · 外部 API 凭据
        </p>
      </header>

      <div className="flex flex-col gap-3 rounded-xl border border-border bg-card p-5">
        <span className="text-sm font-semibold text-card-foreground">
          设置面板占位
        </span>
        <span className="text-xs leading-5 text-muted-foreground">
          模型清单、镜像源、API Key 安全表单、主题切换与「减弱透明效果」开关
          将在 M3-03 接入。当前已具备强类型 IPC 契约与全局状态，可直接对接。
        </span>
      </div>
    </section>
  );
}

/**
 * 4+1 应用外壳：左侧导航 + 右侧冷白实底内容区。
 */
export function SidebarShell({
  activeWorkflow,
  onSelectWorkflow,
  reduceTransparency,
  children,
}: SidebarShellProps) {
  const activeEntry = useMemo<NavEntry | null>(() => {
    if (activeWorkflow === null) {
      return null;
    }
    if (activeWorkflow === SETTINGS_ENTRY.id) {
      return SETTINGS_ENTRY;
    }
    return WORKFLOW_ENTRIES.find((entry) => entry.id === activeWorkflow) ?? null;
  }, [activeWorkflow]);

  return (
    <div className="flex h-full w-full overflow-hidden bg-background text-foreground">
      {/*
        左侧导航容器 —— Liquid Glass 白名单区。
        减弱透明时降级为纯实底：去掉 backdrop-blur 与半透明底色。
      */}
      <nav
        aria-label="主导航"
        className={cn(
          "flex w-60 shrink-0 flex-col justify-between border-r border-border p-3",
          reduceTransparency
            ? "bg-card"
            : "border-white/40 bg-card/70 backdrop-blur-md dark:border-white/10 dark:bg-card/60",
        )}
      >
        <div className="flex flex-col gap-1">
          <div className="flex items-center gap-2 px-3 pb-2 pt-1">
            <span className="flex size-7 items-center justify-center rounded-md bg-primary text-primary-foreground">
              <Scissors aria-hidden="true" className="size-4" />
            </span>
            <span className="text-sm font-semibold tracking-tight">VoxTrim</span>
          </div>

          {WORKFLOW_ENTRIES.map((entry) => (
            <NavButton
              key={entry.id}
              entry={entry}
              active={activeWorkflow === entry.id}
              reduceTransparency={reduceTransparency}
              onSelect={onSelectWorkflow}
            />
          ))}
        </div>

        <div className="flex flex-col gap-1 border-t border-border pt-2">
          <NavButton
            entry={SETTINGS_ENTRY}
            active={activeWorkflow === SETTINGS_ENTRY.id}
            reduceTransparency={reduceTransparency}
            onSelect={onSelectWorkflow}
          />
        </div>
      </nav>

      {/*
        右侧核心内容区 —— 严禁 backdrop-filter / 半透明背景。
        `bg-background` 已由 index.css 定义为冷白实底（深色模式为纯实底深灰）。
      */}
      <main className="flex min-w-0 flex-1 flex-col overflow-y-auto bg-background">
        {children}
        {activeWorkflow === null && (
          <div className="flex h-full flex-col items-center justify-center gap-2 p-8 text-center">
            <h1 className="text-xl font-semibold tracking-tight">VoxTrim</h1>
            <p className="text-sm text-muted-foreground">
              口播视频气口切除 · 字幕提取 · 视频瘦身
            </p>
            <p className="text-xs text-muted-foreground">
              请从左侧选择一个功能入口开始
            </p>
          </div>
        )}
        {activeWorkflow === SETTINGS_ENTRY.id && (
          <SettingsPlaceholder entry={SETTINGS_ENTRY} />
        )}
        {activeWorkflow !== null &&
          activeWorkflow !== SETTINGS_ENTRY.id &&
          activeWorkflow === "oneStop" &&
          activeEntry !== null && <WorkflowSkeleton entry={activeEntry} />}
      </main>
    </div>
  );
}

export default SidebarShell;
