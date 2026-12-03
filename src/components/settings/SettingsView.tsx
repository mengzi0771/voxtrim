/**
 * 「模型与设置」面板（`M3-03b`，`spec.md` 第 8.3 节）。
 *
 * # 职责
 *
 * - 模型管理：展示清单状态、启动/取消下载、删除本地模型；
 * - 下载镜像源：受控输入 + 保存（空串表示清除）；
 * - 外观：主题三选一 + 「减弱透明效果」开关；
 * - 外部 Whisper 兼容 API：地址、模型名与系统凭据库中的 API Key。
 *
 * # 视觉铁律（AGENTS.md 第 4.2 节）
 *
 * 设置面板属**核心内容区**，必须保持纯实底（`bg-background` / `bg-card`），
 * 严禁模糊滤镜或任何半透明背景。
 *
 * # 安全铁律（AGENTS.md 第 5.4 节）
 *
 * API Key 明文只存在于局部 `keyDraft` state，不写入存储、不进日志。
 */

import { useEffect, useRef, useState } from "react";
import type { JSX } from "react";
import { Eye, EyeOff } from "lucide-react";

import { cn, formatBytes } from "@/lib/utils";
import { useAppStore } from "@/stores/appStore";
import type { ModelState, ThemeMode } from "@/types/ipc";

/** 模型状态徽标文案与配色（仅使用 Tailwind token 与语义色）。 */
const MODEL_STATE_BADGE: Record<
  ModelState,
  { label: string; className: string }
> = {
  notDownloaded: { label: "未下载", className: "bg-muted text-muted-foreground" },
  downloading: { label: "下载中", className: "bg-primary/10 text-primary" },
  ready: {
    label: "已就绪",
    className: "bg-emerald-500/10 text-emerald-600 dark:text-emerald-400",
  },
  checksumFailed: {
    label: "校验失败",
    className: "bg-red-500/10 text-red-600 dark:text-red-400",
  },
};

/** 主题三选一。 */
const THEME_OPTIONS: readonly { value: ThemeMode; label: string }[] = [
  { value: "system", label: "跟随系统" },
  { value: "light", label: "浅色" },
  { value: "dark", label: "深色" },
];

/** 删除确认自动复位延时（毫秒）。 */
const CONFIRM_RESET_MS = 3000;

/** 保存成功提示停留时长（毫秒）。 */
const SAVED_HINT_MS = 2000;

export function SettingsView(): JSX.Element {
  const models = useAppStore((state) => state.models);
  const modelsLoading = useAppStore((state) => state.modelsLoading);
  const modelsError = useAppStore((state) => state.modelsError);
  const modelProgress = useAppStore((state) => state.modelProgress);
  const loadModels = useAppStore((state) => state.loadModels);
  const startModelDownload = useAppStore((state) => state.startModelDownload);
  const requestCancelModelDownload = useAppStore(
    (state) => state.requestCancelModelDownload,
  );
  const removeModel = useAppStore((state) => state.removeModel);

  const settings = useAppStore((state) => state.settings);
  const settingsError = useAppStore((state) => state.settingsError);
  const updateSettings = useAppStore((state) => state.updateSettings);
  const saveRemoteApiKey = useAppStore((state) => state.saveRemoteApiKey);

  /** 正在执行请求的模型 ID（用于禁用按钮）。 */
  const [busyModelId, setBusyModelId] = useState<string | null>(null);
  /** 待二次确认删除的模型 ID。 */
  const [confirmDeleteModelId, setConfirmDeleteModelId] = useState<
    string | null
  >(null);

  /** 镜像源输入草稿。 */
  const [mirrorDraft, setMirrorDraft] = useState<string>(
    settings?.preferredMirror ?? "",
  );
  /** 保存成功提示。 */
  const [savedHint, setSavedHint] = useState<string | null>(null);
  /** 设置项请求进行中的字段名。 */
  const [busyField, setBusyField] = useState<string | null>(null);

  /** 外部 API 地址 / 模型名草稿。 */
  const [baseUrlDraft, setBaseUrlDraft] = useState<string>(
    settings?.remoteApiBaseUrl ?? "",
  );
  const [apiModelDraft, setApiModelDraft] = useState<string>(
    settings?.remoteApiModel ?? "",
  );
  /** API Key 明文草稿（唯一持有处）。 */
  const [keyDraft, setKeyDraft] = useState<string>("");
  const [keyVisible, setKeyVisible] = useState(false);
  const [confirmClearKey, setConfirmClearKey] = useState(false);

  // 设置首次加载完成时回填草稿；后续保存引起的 settings 变更不再覆盖用户输入
  const draftsInitializedRef = useRef(false);
  useEffect(() => {
    if (settings === null || draftsInitializedRef.current) {
      return;
    }
    draftsInitializedRef.current = true;
    setMirrorDraft(settings.preferredMirror ?? "");
    setBaseUrlDraft(settings.remoteApiBaseUrl ?? "");
    setApiModelDraft(settings.remoteApiModel ?? "");
  }, [settings]);

  // 删除确认 3 秒后自动复位
  useEffect(() => {
    if (confirmDeleteModelId === null) {
      return () => {
        /* 无需清理 */
      };
    }
    const timer = setTimeout(() => {
      setConfirmDeleteModelId(null);
    }, CONFIRM_RESET_MS);
    return () => {
      clearTimeout(timer);
    };
  }, [confirmDeleteModelId]);

  // 保存成功提示定时清除
  useEffect(() => {
    if (savedHint === null) {
      return () => {
        /* 无需清理 */
      };
    }
    const timer = setTimeout(() => {
      setSavedHint(null);
    }, SAVED_HINT_MS);
    return () => {
      clearTimeout(timer);
    };
  }, [savedHint]);

  const handleModelAction = async (
    modelId: string,
    action: (id: string) => Promise<void>,
  ): Promise<void> => {
    setBusyModelId(modelId);
    try {
      await action(modelId);
    } finally {
      setBusyModelId(null);
    }
  };

  const handleDeleteClick = (modelId: string): void => {
    if (confirmDeleteModelId !== modelId) {
      setConfirmDeleteModelId(modelId);
      return;
    }
    setConfirmDeleteModelId(null);
    void handleModelAction(modelId, removeModel);
  };

  const handleSaveMirror = async (): Promise<void> => {
    setBusyField("mirror");
    const ok = await updateSettings({ preferredMirror: mirrorDraft.trim() });
    setBusyField(null);
    if (ok) {
      setSavedHint("镜像源已保存");
    }
  };

  const handleSaveRemoteEndpoint = async (): Promise<void> => {
    setBusyField("remote");
    const ok = await updateSettings({
      remoteApiBaseUrl: baseUrlDraft.trim(),
      remoteApiModel: apiModelDraft.trim(),
    });
    setBusyField(null);
    if (ok) {
      setSavedHint("地址与模型已保存");
    }
  };

  const handleSaveKey = async (): Promise<void> => {
    const trimmed = keyDraft.trim();
    if (trimmed.length === 0) {
      // 空串 = 清除已存 Key，必须二次确认。
      if (!confirmClearKey) {
        setConfirmClearKey(true);
        return;
      }
    }
    setBusyField("key");
    const ok = await saveRemoteApiKey(trimmed);
    setBusyField(null);
    if (ok) {
      setKeyDraft("");
      setKeyVisible(false);
      setConfirmClearKey(false);
      setSavedHint(trimmed.length === 0 ? "已清除 API Key" : "API Key 已保存");
    }
  };

  const handleThemeChange = async (theme: ThemeMode): Promise<void> => {
    setBusyField("theme");
    await updateSettings({ theme });
    setBusyField(null);
  };

  const handleReduceTransparencyChange = async (
    next: boolean,
  ): Promise<void> => {
    setBusyField("reduceTransparency");
    await updateSettings({ reduceTransparency: next });
    setBusyField(null);
  };

  const hasRemoteApiKey = settings?.hasRemoteApiKey === true;
  const keySaveDisabled =
    busyField === "key" || (keyDraft.trim().length === 0 && !hasRemoteApiKey);

  return (
    <section className="flex h-full flex-col gap-8 p-8">
      <header className="flex flex-col gap-1">
        <h1 className="text-xl font-semibold tracking-tight text-foreground">
          模型与设置
        </h1>
        <p className="text-sm text-muted-foreground">
          本地模型 · 下载镜像 · 外观 · 外部 API 凭据
        </p>
      </header>

      {/* ① 模型管理 */}
      <section className="flex flex-col gap-4">
        <header className="flex flex-col gap-1">
          <h2 className="text-base font-semibold text-foreground">模型管理</h2>
          <p className="text-xs text-muted-foreground">
            本地 ASR / VAD 模型，断点续传 + SHA256 校验
          </p>
        </header>

        {modelsError !== null && (
          <div
            role="alert"
            className="flex items-center justify-between gap-4 rounded-lg border border-red-500/30 bg-red-500/5 px-4 py-3"
          >
            <p className="text-xs leading-5 text-red-600 dark:text-red-400">
              {modelsError}
            </p>
            <button
              type="button"
              onClick={() => {
                void loadModels();
              }}
              className="shrink-0 rounded-md border border-border px-3 py-1 text-xs text-foreground hover:bg-muted"
            >
              重试
            </button>
          </div>
        )}

        {modelsLoading && models.length === 0 && (
          <p className="text-xs text-muted-foreground">正在读取模型状态…</p>
        )}

        {!modelsLoading && models.length === 0 && modelsError === null && (
          <p className="text-xs text-muted-foreground">尚未获取到模型清单</p>
        )}

        <div className="flex flex-col gap-3">
          {models.map((model) => {
            const badge = MODEL_STATE_BADGE[model.state];
            const progress = modelProgress[model.modelId];
            const busy = busyModelId === model.modelId;
            const rawPercent = progress?.percent;
            const percent =
              rawPercent === undefined
                ? null
                : Math.min(100, Math.max(0, rawPercent));

            return (
              <div
                key={model.modelId}
                className="flex flex-col gap-3 rounded-xl border border-border bg-card p-5"
              >
                <div className="flex items-start justify-between gap-3">
                  <span className="text-sm font-semibold text-card-foreground">
                    {model.displayName}
                  </span>
                  <span
                    className={cn(
                      "shrink-0 rounded-full px-2 py-0.5 text-xs font-medium",
                      badge.className,
                    )}
                  >
                    {badge.label}
                  </span>
                </div>

                <p className="text-xs text-muted-foreground">
                  {formatBytes(model.expectedBytes)}
                  {model.installedBytes !== null &&
                    ` · 已安装 ${formatBytes(model.installedBytes)}`}
                </p>

                {model.state === "downloading" && (
                  <div className="flex flex-col gap-1.5">
                    {percent === null ? (
                      <p className="text-xs text-muted-foreground">
                        下载中（可续传）
                      </p>
                    ) : (
                      <>
                        <div className="h-1.5 w-full overflow-hidden rounded-full bg-muted">
                          <div
                            className="h-full rounded-full bg-primary transition-[width] duration-200"
                            style={{ width: `${percent}%` }}
                          />
                        </div>
                        <p className="text-xs text-muted-foreground">
                          {percent.toFixed(0)}%
                        </p>
                      </>
                    )}
                  </div>
                )}

                <div className="flex flex-wrap gap-2">
                  {(model.state === "notDownloaded" ||
                    model.state === "checksumFailed") && (
                    <button
                      type="button"
                      disabled={busy}
                      onClick={() => {
                        void handleModelAction(
                          model.modelId,
                          startModelDownload,
                        );
                      }}
                      className={cn(
                        "rounded-lg px-4 py-1.5 text-xs font-medium",
                        busy
                          ? "cursor-not-allowed bg-muted text-muted-foreground"
                          : "bg-primary text-primary-foreground hover:opacity-90",
                      )}
                    >
                      下载
                    </button>
                  )}

                  {model.state === "downloading" && (
                    <button
                      type="button"
                      disabled={busy}
                      onClick={() => {
                        void handleModelAction(
                          model.modelId,
                          requestCancelModelDownload,
                        );
                      }}
                      className={cn(
                        "rounded-lg border border-border px-4 py-1.5 text-xs font-medium text-foreground",
                        busy
                          ? "cursor-not-allowed text-muted-foreground"
                          : "hover:bg-muted",
                      )}
                    >
                      取消
                    </button>
                  )}

                  {model.state === "ready" && (
                    <button
                      type="button"
                      disabled={busy}
                      onClick={() => handleDeleteClick(model.modelId)}
                      className={cn(
                        "rounded-lg border border-border px-4 py-1.5 text-xs font-medium text-red-600 dark:text-red-400",
                        busy
                          ? "cursor-not-allowed text-muted-foreground"
                          : "hover:bg-muted",
                      )}
                    >
                      {confirmDeleteModelId === model.modelId
                        ? "确认删除"
                        : "删除"}
                    </button>
                  )}
                </div>
              </div>
            );
          })}
        </div>
      </section>

      {/* ② 下载镜像源 */}
      <section className="flex flex-col gap-3">
        <header className="flex flex-col gap-1">
          <h2 className="text-base font-semibold text-foreground">下载镜像源</h2>
          <p className="text-xs text-muted-foreground">
            留空则使用 GitHub 直连；填写后优先走镜像
          </p>
        </header>

        <div className="flex flex-col gap-2 sm:flex-row sm:items-center">
          <input
            type="text"
            aria-label="下载镜像源地址"
            value={mirrorDraft}
            placeholder="https://hf-mirror.com"
            onChange={(event) => {
              setMirrorDraft(event.target.value);
            }}
            className="flex-1 rounded-md border border-border bg-background px-3 py-2 text-sm text-foreground"
          />
          <button
            type="button"
            disabled={busyField === "mirror"}
            onClick={() => {
              void handleSaveMirror();
            }}
            className={cn(
              "rounded-lg px-4 py-2 text-sm font-medium",
              busyField === "mirror"
                ? "cursor-not-allowed bg-muted text-muted-foreground"
                : "bg-primary text-primary-foreground hover:opacity-90",
            )}
          >
            {busyField === "mirror" ? "保存中…" : "保存"}
          </button>
        </div>
        <p className="text-xs text-muted-foreground">
          留空并保存将清除已配置的镜像源。
        </p>
      </section>

      {/* ③ 外观 */}
      <section className="flex flex-col gap-3">
        <h2 className="text-base font-semibold text-foreground">外观</h2>

        <div className="flex flex-col gap-2">
          <p className="text-xs text-muted-foreground">主题</p>
          <div className="inline-flex w-fit overflow-hidden rounded-lg border border-border">
            {THEME_OPTIONS.map((option) => {
              const active = (settings?.theme ?? "system") === option.value;
              return (
                <button
                  key={option.value}
                  type="button"
                  aria-pressed={active}
                  disabled={busyField === "theme"}
                  onClick={() => {
                    void handleThemeChange(option.value);
                  }}
                  className={cn(
                    "px-4 py-2 text-sm font-medium transition-colors",
                    active
                      ? "bg-primary text-primary-foreground"
                      : "bg-background text-muted-foreground hover:bg-muted",
                  )}
                >
                  {option.label}
                </button>
              );
            })}
          </div>
        </div>

        <div className="flex flex-col gap-1">
          <label className="inline-flex items-center gap-2 text-sm text-foreground">
            <input
              type="checkbox"
              checked={settings?.reduceTransparency ?? false}
              disabled={busyField === "reduceTransparency"}
              onChange={(event) => {
                void handleReduceTransparencyChange(event.target.checked);
              }}
            />
            减弱透明效果
          </label>
          <p className="text-xs text-muted-foreground">
            系统已开启「减弱透明」偏好时，本开关无法关闭该效果。
          </p>
        </div>
      </section>

      {/* ④ 外部 Whisper 兼容 API */}
      <section className="flex flex-col gap-3">
        <header className="flex flex-col gap-1">
          <h2 className="text-base font-semibold text-foreground">
            外部 Whisper 兼容 API
          </h2>
          <p className="text-xs text-muted-foreground">
            可选；仅在识别引擎选择「远程 Whisper」时使用
          </p>
        </header>

        <label className="flex flex-col gap-1 text-sm">
          <span className="text-muted-foreground">Base URL</span>
          <input
            type="text"
            value={baseUrlDraft}
            placeholder="https://api.example.com/v1"
            onChange={(event) => {
              setBaseUrlDraft(event.target.value);
            }}
            className="rounded-md border border-border bg-background px-3 py-2 text-sm text-foreground"
          />
        </label>

        <label className="flex flex-col gap-1 text-sm">
          <span className="text-muted-foreground">模型名</span>
          <input
            type="text"
            value={apiModelDraft}
            placeholder="whisper-1"
            onChange={(event) => {
              setApiModelDraft(event.target.value);
            }}
            className="rounded-md border border-border bg-background px-3 py-2 text-sm text-foreground"
          />
        </label>

        <div className="flex justify-start">
          <button
            type="button"
            disabled={busyField === "remote"}
            onClick={() => {
              void handleSaveRemoteEndpoint();
            }}
            className={cn(
              "rounded-lg px-4 py-2 text-sm font-medium",
              busyField === "remote"
                ? "cursor-not-allowed bg-muted text-muted-foreground"
                : "bg-primary text-primary-foreground hover:opacity-90",
            )}
          >
            {busyField === "remote" ? "保存中…" : "保存地址与模型"}
          </button>
        </div>

        <div className="flex flex-col gap-1 text-sm">
          <span className="text-muted-foreground">API Key</span>
          <div className="flex items-center gap-2">
            <input
              type={keyVisible ? "text" : "password"}
              aria-label="外部 API Key"
              autoComplete="off"
              spellCheck={false}
              value={keyDraft}
              placeholder={
                hasRemoteApiKey ? "已保存（留空则保持不变）" : "未设置"
              }
              onChange={(event) => {
                setKeyDraft(event.target.value);
                setConfirmClearKey(false);
              }}
              className="flex-1 rounded-md border border-border bg-background px-3 py-2 text-sm text-foreground"
            />
            <button
              type="button"
              aria-label={keyVisible ? "隐藏 API Key" : "显示 API Key"}
              onClick={() => {
                setKeyVisible((visible) => !visible);
              }}
              className="rounded-md border border-border p-2 text-muted-foreground hover:bg-muted"
            >
              {keyVisible ? (
                <EyeOff aria-hidden="true" className="size-4" />
              ) : (
                <Eye aria-hidden="true" className="size-4" />
              )}
            </button>
          </div>
          <p className="text-xs text-muted-foreground">
            Key 通过系统凭据库加密保存，不会写入配置文件。
          </p>
        </div>

        <div className="flex flex-col gap-1">
          <div className="flex justify-start">
            <button
              type="button"
              disabled={keySaveDisabled}
              onClick={() => {
                void handleSaveKey();
              }}
              className={cn(
                "rounded-lg px-4 py-2 text-sm font-medium",
                keySaveDisabled
                  ? "cursor-not-allowed bg-muted text-muted-foreground"
                  : "bg-primary text-primary-foreground hover:opacity-90",
              )}
            >
              {busyField === "key"
                ? "保存中…"
                : confirmClearKey
                  ? "确认清除已保存 Key"
                  : "保存 Key"}
            </button>
          </div>
          {confirmClearKey && (
            <p className="text-xs text-red-600 dark:text-red-400">
              再次点击将删除系统中已保存的 API Key。
            </p>
          )}
        </div>
      </section>

      {settingsError !== null && (
        <p
          role="alert"
          className="text-xs text-red-600 dark:text-red-400"
        >
          设置保存失败：{settingsError}
        </p>
      )}

      {savedHint !== null && (
        <p role="status" className="text-xs text-muted-foreground">
          {savedHint}
        </p>
      )}
    </section>
  );
}

export default SettingsView;
