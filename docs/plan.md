# VoxTrim 分步实施路线图与原子任务契约 (`docs/plan.md`)

> **文档状态**：阶段四（分步实施路线图）已定稿  
> **上游基线**：[AGENTS.md](../AGENTS.md)（工程宪章与红线）· [docs/intent.md](intent.md)（产品需求与边界）· [docs/spec.md](spec.md)（系统级技术契约）  
> **协作模式**：Gemini（统筹与验收）+ DSH（实现与自测）半自动协作  
> **锁定前端包管理器**：`pnpm`（严格 TypeScript 检查脚本 `pnpm typecheck` 与构建脚本 `pnpm build`）  
> **开源协议**：MIT License（零 GPL 传染）

---

## 0. 执行总则与门禁约定

所有任务严格遵守 [AGENTS.md](../AGENTS.md) 的工程铁律：

1. **单任务改动半径锁死**：除初始脚手架（`M1-01`）外，每个原子任务严格聚焦 **1 个模块或 1 个微闭环**，改动文件数量严格控制在 **≤ 5 个文件**（严禁同时跨越前后端大面积修改）。
2. **先验后写与“同类报错不过三”**：修改既有文件前必须先读取最新文件结构；同一编译/链接/运行报错本地排查不超过 3 轮，超限即停并按《任务执行回执》上报。
3. **二进制与样本防误提交红线**：
   * 外部二进制（`ffmpeg`、`ffprobe`、`sherpa-onnx-*`）与内置大模型权重**严禁入库**。
   * 开发期 `src-tauri/binaries/` 下的可执行二进制文件须在 `M1-01` 纳入 `.gitignore` 忽略范围；测试音视频样本与本地模型统一隔离在 `tmp/`、`models/`（已由 [.gitignore](../.gitignore) 覆盖）。
4. **双端必过门禁（Gate）**：
   * **后端改动任务**必跑：`cargo clippy --all-targets -- -D warnings` 与 `cargo test`。
   * **前端改动任务**必跑：`pnpm typecheck`（即 `tsc --noEmit`，严禁 `any` / `@ts-ignore`）与 `pnpm build`。
   * **原子存档**：每个任务验证全绿后，必须执行一次 `git commit` 存档，方可进入下一个原子任务。

---

## 1. 里程碑拓扑总览

```mermaid
flowchart LR
    M0["M0 沙盒与样本准备"] --> M1["M1 工程骨架与契约底座 (M1-01 ~ M1-04)"]
    M1 --> M2["M2 单点核心模块打通 (M2-01 ~ M2-06)"]
    M2 --> M3["M3 一条龙串联与完整交互 (M3-01 ~ M3-04)"]
    M3 --> M4["M4 合规检查与打包收口 (M4-01 ~ M4-03)"]
```

| 里程碑 | 核心目标 | 原子任务数 | 阶段里程碑出口标准 |
| :--- | :--- | :---: | :--- |
| **M0** | 开发与联调沙盒准备 | 1 项人工前置 | LGPL FFmpeg、原生推理 CLI、OFL 字体与 6 类本地样本就位 |
| **M1** | 工程骨架与契约底座 | 4 个 (`M1-01` ~ `M1-04`) | 前后端编译通过、IPC 类型 1:1 对齐、启动自检与 4+1 壳子可运行 |
| **M2** | 五大核心模块与单点闭环 | 6 个 (`M2-01` ~ `M2-06`) | 「气口切除」「字幕提取」「视频瘦身」三大单点模块各自独立跑通 |
| **M3** | 口播一条龙与完整交互 | 4 个 (`M3-01` ~ `M3-04`) | 单次重编码串联管线、片段试听、模型下载校验与端到端闭环通过 |
| **M4** | 合规审计、低配兼容与发版 | 3 个 (`M4-01` ~ `M4-03`) | 零 GPL 扫描通过、`reduceTransparency` 与软编降级实测通过、Release 打包可用 |

---

## 2. M0：前置准备清单（开发与测试沙盒准备）

> 本阶段为人工/本地环境前置准备，不产生代码改动；须在进入 `M2` 真实音视频与推理联调前全部就位。

### `M0-01` 外部二进制 Sidecar、内置字体与测试样本沙盒准备
* **前置依赖**：仓库基线文件（`AGENTS.md`、`docs/intent.md`、`docs/spec.md`、`.gitignore`）已提交。
* **准备清单与存放规范**：
  1. **LGPL 合规 FFmpeg / FFprobe**（Windows `x86_64-pc-windows-msvc` / macOS `aarch64-apple-darwin` & `x86_64-apple-darwin`）：
     * 必须为纯 **LGPL** 编译构建（**严禁** `--enable-gpl`、`--enable-nonfree`、`libx264`、`libx265`、`libfdk_aac`、`vidstab`）；
     * 必须包含 `libass`（ISC 协议）与 `libopenh264`（BSD 协议，软编兜底），以及平台硬件编码器（Windows `h264_mf` / macOS `h264_videotoolbox`）。
     * 开发期按 Tauri v2 `externalBin` 三元组命名规范预备于 `src-tauri/binaries/`（如 `ffmpeg-x86_64-pc-windows-msvc.exe`、`ffprobe-x86_64-pc-windows-msvc.exe`）。
  2. **预编译 `sherpa-onnx` 原生推理 CLI**：
     * 准备对应平台三元组的 `sherpa-onnx-vad-<target_triple>` 与 `sherpa-onnx-offline-<target_triple>` 可执行文件（ONNX Runtime 动态库/静态链接一并收口于开发期二进制目录，严禁污染全局 `PATH`）。
  3. **OFL 开源中文字体**：
     * 准备 1 套已确认 OFL 协议的简体中文字体文件（如 `NotoSansSC-Bold.otf` 或 `HarmonyOS_Sans_SC_Bold.ttf`），拟存放于 `src-tauri/resources/fonts/`（体积可控且协议允许随源码/资源目录分发，或在打包阶段拉取）。
  4. **测试音视频样本集（严格隔离于 `tmp/samples/`，绝不入库）**：
     * `tmp/samples/cfr_speech_short.mp4`：30～90 秒标准 CFR（30fps，H.264 + AAC）中文口播视频，含 3～5 处明显气口/换气静音与正常语气停顿。
     * `tmp/samples/audio_podcast.m4a`（或 `.wav`）：纯音频口播/会议录音样本（验证音频输入与音频分支导出）。
     * `tmp/samples/vfr_screen_record.mp4`：可变帧率（VFR）手机/桌面录屏样本（`r_frame_rate` 与 `avg_frame_rate` 相对偏差 > 1.5%），用于验证按需 CFR 归一化。
     * `tmp/samples/compat_mkv_hevc.mkv`：`.mkv` 容器样本（建议同时准备一份 `H.264 + Opus` 验证一档极速转封装，以及一份 `HEVC/AV1` 验证二档 720p 预览代理生成）。
     * `tmp/samples/video_no_audio.mp4`：无音轨视频样本（用于验证 `MEDIA_NO_AUDIO_STREAM` 精准拦截）。
     * `tmp/samples/speech_long_over25mb.wav`（可选）：用于验证远程 Whisper API 超 25 MB 自动转码/分段兜底（若联调远程兜底）。
  5. **开发期测试模型（隔离于 `tmp/models/` 或 OS `app_data_dir/models/`）**：
     * `silero-vad-v5`（约 2 MB）
     * `sherpa-onnx-sense-voice-zh-en-ja-ko-yue-int8`（约 230 MB）
* **验收标准**：本地执行合规命令确认 `ffmpeg -version` 不含 `--enable-gpl` / `--enable-nonfree`，且 `tmp/samples/` 与开发二进制均处于 `git status` 未跟踪/忽略状态。

---

## 3. M1：工程骨架与契约底座

### `M1-01` Tauri v2 + React + TypeScript 工程脚手架初始化
* **前置依赖**：无（基于当前基线仓库）。
* **目标与边界**：
  * 使用 `pnpm` 初始化前端工程（React + Vite + TypeScript `strict: true` + Tailwind CSS + shadcn/ui 基础配置 + Zustand + Lucide Icons）与 `src-tauri/` Tauri v2 Rust 骨架。
  * 在 `package.json` 固化 `typecheck`（`tsc --noEmit`）与 `build` 脚本；配置 `tsconfig.json` 严格模式（禁止隐式 `any`）。
  * 在 [.gitignore](../.gitignore) 增补规则，屏蔽 `src-tauri/binaries/` 下的可执行二进制与动态库（如 `*.exe`、`*.dll`、`*.dylib`、`*-msvc`、`*-darwin` 等大体积 Sidecar 产物，仅保留占位说明），彻底防止开发期大文件误提交。
  * **约束**：仅搭建空白最小骨架，**不编写**任何业务逻辑组件或媒体处理代码。
* **改动文件范围**（初始脚手架豁免 5 文件限制，但保持精简）：
  * `.gitignore`
  * `package.json`、`pnpm-lock.yaml`、`tsconfig.json`、`vite.config.ts`、`index.html`
  * `src/main.tsx`、`src/App.tsx`、`src/index.css`（含 Tailwind 基础引入）
  * `src-tauri/Cargo.toml`、`src-tauri/tauri.conf.json`、`src-tauri/build.rs`、`src-tauri/src/main.rs`、`src-tauri/src/lib.rs`
* **必须补齐的单元测试项**：无（脚手架编译验证）。
* **DSH 必跑验证命令**：
  * `pnpm typecheck`
  * `pnpm build`
  * `cargo check --manifest-path src-tauri/Cargo.toml`
  * `cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings`
* **Git 存档节点**：`chore(scaffold): initialize tauri v2, react, ts strict and pnpm workspace (M1-01)`

---

### `M1-02` Rust 后端模块目录骨架、错误体系与核心领域契约
* **前置依赖**：`M1-01` 通过并提交。
* **目标与边界**：
  * 在 `src-tauri/src/` 建立与 [docs/spec.md](spec.md) 第 1.2 节严格对应的模块骨架：`error.rs`、`domain.rs`、`config_store.rs`、`secrets.rs`、`models.rs`、`media_io.rs`、`vad_cut.rs`、`subtitle.rs`、`compress.rs`、`task_runner.rs`（仅保留模块文件与接口占位，不混入复杂 CLI 执行逻辑）。
  * 完整实现 `error.rs`（`AppError`、`ErrorCode` 全部 16 个错误码、日志/detail 脱敏过滤器自动掩码 `Bearer ...` / `sk-...`）与 `domain.rs`（1:1 对齐 `spec.md` 第 2 节全部结构体与枚举，全量标注 `#[serde(rename_all = "camelCase")]` 及毫秒整数 `u64` 时间基准）。
  * 实现 `config_store.rs` 基础结构（`AppSettings` 含 `schemaVersion: 1`、`AppSettingsPatch`）与 `secrets.rs` 脱敏辅助及 `keyring` 服务名常量（`com.voxtrim.app` / `remote_whisper_api_key`）。
  * **严禁**：生产代码出现 `.unwrap()`、`.expect()`、`panic!()`、`todo!()`。
* **改动文件范围**（≤ 5 个主要逻辑单元；空模块占位可先仅在 `lib.rs` 声明已实现模块，未实现模块待各自任务创建或合入单次 `lib.rs` 注册）：
  * `src-tauri/src/lib.rs`（模块导出）
  * `src-tauri/src/error.rs`
  * `src-tauri/src/domain.rs`
  * `src-tauri/src/config_store.rs`
  * `src-tauri/src/secrets.rs`
* **必须补齐的单元测试项**：
  * `error`：`Bearer` / `sk-` 密钥脱敏正则测试、`AppError` JSON 序列化（`camelCase`）测试。
  * `config_store`：`AppSettings` 默认值与缺失字段向后兼容反序列化测试（`schemaVersion: 1`）。
  * `domain`：核心契约结构体（`MediaAsset`、`TaskRequest`、`JobProgress`）序列化/反序列化往返测试。
* **DSH 必跑验证命令**：
  * `cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings`
  * `cargo test --manifest-path src-tauri/Cargo.toml`
* **Git 存档节点**：`feat(backend): add core domain types, AppError sanitizer and config_store schema (M1-02)`

---

### `M1-03` Tauri IPC 命令桩（Stubs）、`check_environment` 合规自检与冷启动清道夫
* **前置依赖**：`M1-02` 通过并提交。
* **目标与边界**：
  * 新增 `src-tauri/src/commands.rs` 与 `src-tauri/src/env_check.rs`（以及 `models.rs` / `task_runner.rs` 等最小占位，控制在 ≤ 5 个改动文件），在 `lib.rs` 注册 `spec.md` 3.1 节**全部 15 个 Tauri Commands**（尚未打通的核心模块命令返回清晰的占位错误或安全默认空结构，确保 IPC 签名完备）。
  * 真实落地 `check_environment`：
    * 按 `spec.md` 4.1 顺序解析内置 Sidecar（严禁回退系统 `PATH`）；
    * 执行 `ffmpeg -version` / `-codecs` / `-filters` 解析，检测 `--enable-gpl`、`--enable-nonfree`、`libx264`、`libx265`、`libfdk_aac`、`vidstab` 并立即拦截返回 `ENV_GPL_VIOLATION`；校验 `ass` 滤镜、`libopenh264` 与内置 OFL 字体存在性；
    * 执行 1 帧空流探测可用硬件编码器（macOS `h264_videotoolbox` / Windows `h264_mf`）。
  * 真实落地 `get_settings` / `update_settings`（写入 `app_config_dir/config.json`）、`set_remote_api_key`（读写 `keyring`）、`reveal_in_folder` 与冷启动 `app_cache_dir/jobs/` 无条件清理清道夫。
* **改动文件范围**（≤ 5 个文件）：
  * `src-tauri/src/lib.rs`
  * `src-tauri/src/commands.rs`
  * `src-tauri/src/env_check.rs`
  * `src-tauri/src/config_store.rs`（补全 OS 路径持久化）
  * `src-tauri/src/secrets.rs`（补全 `keyring` 读写封装）
* **必须补齐的单元测试项**：
  * `env_check`：FFmpeg 版本与编解码器输出字符串解析测试（验证正常 LGPL 构建放行、含 `--enable-gpl` / `libx264` / `libx265` / `libfdk_aac` / `vidstab` 时精确返回 `ENV_GPL_VIOLATION`、缺失 `ass` 或 `libopenh264` 时精确报错）。
* **DSH 必跑验证命令**：
  * `cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings`
  * `cargo test --manifest-path src-tauri/Cargo.toml`
* **Git 存档节点**：`feat(ipc): register command stubs, LGPL env check and cold-start cache scavenger (M1-03)`

---

### `M1-04` 前端强类型 IPC 契约与 4+1 冷白/局部 Liquid Glass UI 壳子
* **前置依赖**：`M1-03` 通过并提交。
* **目标与边界**：
  * 建立与 `spec.md` 第 2、3 节严格 1:1 对齐的 TypeScript 类型文件 `src/types/ipc.ts` 与强类型调用封装 `src/lib/tauri.ts`（**严禁** `any` 或 `@ts-ignore`）。
  * 建立 Zustand 全局状态 `src/stores/appStore.ts`（当前激活工作流、环境检查状态、设置状态、`reduceTransparency` 偏好及全局事件监听绑定）。
  * 搭建符合 `spec.md` 第 8 节规范的 UI 壳子（`src/App.tsx` 与 `src/components/layout/SidebarShell.tsx`）：
    * 左侧 4+1 固定导航（口播一条龙 / 气口切除 / 字幕提取 / 视频瘦身 + 底部模型与设置）；
    * 核心工作区严格使用**冷白实底**（深色模式为纯实底深灰），**严禁半透明背景**；
    * 仅左侧导航容器、拖拽高亮区、悬浮胶囊允许白名单 Liquid Glass，且当 `reduceTransparency` 或系统 `prefers-reduced-transparency: reduce` 生效时全局降级为实底；
    * 每个工作流内展示「Step 1 · 拖拽入场 → Step 2 · 卡片确认 → Step 3 · 一键交付」3 步线性流骨架，启动时调用 `check_environment` 验证与 Rust 桩通信正常。
* **改动文件范围**（≤ 5 个文件）：
  * `src/types/ipc.ts`
  * `src/lib/tauri.ts`
  * `src/stores/appStore.ts`
  * `src/components/layout/SidebarShell.tsx`
  * `src/App.tsx`
* **必须补齐的单元测试项**：无后端单测；前端须通过严格 TS 类型对齐检查与生产构建。
* **DSH 必跑验证命令**：
  * `pnpm typecheck`
  * `pnpm build`
  * `cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings`
* **Git 存档节点**：`feat(ui): add typed IPC layer, Zustand store and 4+1 cool-white/liquid-glass shell (M1-04)`

---

## 4. M2：单点核心模块打通

> 本阶段严格遵循 **“1 个核心领域模块 = 1 个原子任务”**，先逐个打通 Rust 侧五大模块并完成纯逻辑单测，再通过 `M2-06` 接入前端三大单点入口完成独立闭环联调。

### `M2-01` `media_io` 模块打通（探测、按需 VFR 归一化、Proxy 与 16kHz WAV）
* **前置依赖**：`M1-04`、`M0-01`（本地 `ffmpeg`/`ffprobe` 及测试样本就位）。
* **目标与边界**：
  * 实现 `src-tauri/src/media_io.rs`（若拆分建议不超过 3 个内部文件并保持总共改动 ≤ 5 个文件）：
    * 调用内置 `ffprobe` 解析 JSON 元信息；拦截不存在文件（`MEDIA_NOT_FOUND`）、不支持后缀/容器（`MEDIA_UNSUPPORTED`）、损坏流（`MEDIA_CORRUPTED`）。
    * 实现纯逻辑 VFR 判定函数（`r_frame_rate` vs `avg_frame_rate` 分数计算，相对偏差 > 1.5% 或非标准帧率判定 `is_vfr = true`，就近对齐 `[24.0, 25.0, 30.0, 50.0, 60.0]`）；仅在 `is_vfr == true` 且涉及视频导出时才标记/执行 CFR 归一化。
    * 实现兼容白名单判定与 Proxy 降级生成（一档极速转封装 `-c:v copy -c:a aac`；二档 720p 轻量转码兜底至 `app_cache_dir/jobs/<asset_id>/preview.mp4`）。
    * 实现 `16kHz / 16-bit / 单声道` PCM WAV 提取（缓存于 `jobs/<asset_id>/audio_16k.wav`）与无音轨检测（`MEDIA_NO_AUDIO_STREAM`）。
    * 实现 FFmpeg `-progress pipe:1 -nostats -loglevel error` 异步 stdout 进度解析与 `release_asset` 目录清理。
  * 在 `commands.rs` 接通真实 `probe_media` 与 `release_asset`。
* **改动文件范围**（≤ 5 个文件）：
  * `src-tauri/src/media_io.rs`（或 `src-tauri/src/media_io/mod.rs` + `probe.rs`）
  * `src-tauri/src/commands.rs`
  * `src-tauri/src/lib.rs`
* **必须补齐的单元测试项**：
  * `ffprobe` JSON 解析测试（MP4 视频、MKV 视频、纯音频、无音轨视频）；
  * 分数帧率解析与 > 1.5% VFR 边界判定 + `nominal_fps` 档位对齐测试；
  * Proxy 触发矩阵测试（MP4+H264+AAC 直通、`MKV+H264+Opus` 一档转封装、`MP4+HEVC` 二档转码）；
  * FFmpeg `-progress` `out_time_us` 百分比与边界（0 / 超总时长）解析测试。
* **DSH 必跑验证命令**：
  * `cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings`
  * `cargo test --manifest-path src-tauri/Cargo.toml`
* **Git 存档节点**：`feat(media_io): implement ffprobe parsing, VFR detection, proxy generation and WAV extraction (M2-01)`

---

### `M2-02` `task_runner` 安全状态机与子进程树强杀机制打通
* **前置依赖**：`M2-01` 通过并提交。
* **目标与边界**：
  * 实现 `src-tauri/src/task_runner.rs` 及进程树控制辅助 `src-tauri/src/process_guard.rs`：
    * 单活任务状态机（`Idle` → `Running` → `Cancelling` → `Idle`），并发启动直接返回 `TASK_BUSY`。
    * 为所有子进程提供受管启动器：Windows 绑定 Win32 **Job Object**（`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`），取消时调用 `TerminateJobObject`；macOS 使用 `setpgid(0, 0)`，取消时发送 `killpg(pgid, SIGKILL)`。
    * 严格执行 `spec.md` 6.2 节取消时序：锁死状态与 `CancellationToken::cancel()` → 强杀进程树 → `wait()` 带 2000ms 超时等待释放文件锁 → 带短暂退避重试清理 `app_cache_dir/jobs/<job_id>/` → 复位并发射 `voxtrim://job-cancelled`。
    * 绑定 Tauri `CloseRequested` 窗口关闭拦截：存在运行任务时先完成强杀与清理再放行退出。
    * 提供带 **≥ 150ms** 节流保护的 `voxtrim://job-progress`（阶段切换立即发射）及 `job-finished` / `job-failed` 发射器。
  * 在 `commands.rs` 接通 `start_job` / `cancel_job` 调度骨架（可先接入可取消的空跑/长耗时模拟验证状态机与强杀，待后续模块接入具体执行器）。
* **改动文件范围**（≤ 5 个文件）：
  * `src-tauri/src/task_runner.rs`
  * `src-tauri/src/process_guard.rs`
  * `src-tauri/src/commands.rs`
  * `src-tauri/src/lib.rs`
  * `src-tauri/Cargo.toml`（如需引入 `tokio-util` / `windows-sys` 或 `libc` 进程控制依赖）
* **必须补齐的单元测试项**：
  * 状态机单活互斥（`Running` 态拒绝二次启动返回 `TASK_BUSY`）与取消状态迁移测试；
  * 进度推流节流器测试（阶段切换立即放行、同阶段 < 150ms 节流合并）；
  * 真实短生命周期子进程通过 `CancellationToken` 触发强杀并成功清理临时目录的集成单测。
* **DSH 必跑验证命令**：
  * `cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings`
  * `cargo test --manifest-path src-tauri/Cargo.toml`
* **Git 存档节点**：`feat(task_runner): implement single-active state machine, JobObject process kill and progress throttler (M2-02)`

---

### `M2-03` `vad_cut` 模块与「气口切除」后端闭环打通
* **前置依赖**：`M2-02` 通过并提交。
* **目标与边界**：
  * 实现 `src-tauri/src/vad_cut.rs`（含内部 `adapter` 子模块）：
    * 定义 `VadEngine` Trait 与薄封装 `SherpaOnnxVadAdapter`（CLI 参数构造与 stdout 时间区间解析严格隔离在 `adapter` 内部；绑定 `task_runner` 受管子进程与 `CancellationToken`）。
    * 实现核心纯逻辑：按 `CutConservatism`（`Conservative` / `Balanced` / `Tight`）配置 `padding_ms` 扩展并夹紧 `[0, duration_ms]`、合并 `< merge_gap_ms` 间隔、过滤过短杂音 `min_speech_ms`、补全连续的 `Speech` / `Silence` `CutSegment` 序列。
    * 实现 `render_audition_clip`：针对 `[s, e]` 提取 `[max(0, s - 1000), min(dur, e + 1000)]` 极速试听切片至 `jobs/<asset_id>/audition_*.wav`。
    * 实现无爆音拼接滤镜图构建器：基于 `keep == true` 区间生成 `trim`/`setpts` 与 `atrim`/`asetpts` + `10ms` 首尾微 `afade`（含 `len_ms < 30ms` 保护防负值或参数报错）+ `concat`，支持「气口切除」单点视频/纯音频导出。
  * 在 `commands.rs` 接通 `detect_vad_segments`、`render_audition_clip` 及 `task_runner` 纯切气口分支。
* **改动文件范围**（≤ 5 个文件）：
  * `src-tauri/src/vad_cut.rs`
  * `src-tauri/src/vad_cut/adapter.rs`（或合入 `vad_cut` 子模块目录）
  * `src-tauri/src/task_runner.rs`（挂载单点 Cut 执行路径）
  * `src-tauri/src/commands.rs`
* **必须补齐的单元测试项**：
  * VAD `SpeechSpanMs` 缓冲扩展、边界 `[0, duration_ms]` 夹紧、`merge_gap_ms` 合并及 `Silence` 补全测试；
  * 试听区间 `[s - 1000, e + 1000]` 边界夹紧测试；
  * `afade` + `concat` FFmpeg 滤镜图字符串生成测试（涵盖视频+音频、纯音频、`len_ms < 30ms` 跳过淡入淡出保护、全保留/全删空列表防错处理）。
* **DSH 必跑验证命令**：
  * `cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings`
  * `cargo test --manifest-path src-tauri/Cargo.toml`
* **Git 存档节点**：`feat(vad_cut): implement VadEngine, segment merge/padding, audition clip and click-free concat (M2-03)`

---

### `M2-04` `subtitle` 模块与「字幕提取」后端闭环打通
* **前置依赖**：`M2-02` 通过并提交（与 `M2-03` 无强耦合，按序执行）。
* **目标与边界**：
  * 实现 `src-tauri/src/subtitle.rs`（含内部 `adapter` 子模块）：
    * 定义 `AsrEngine` Trait，薄封装 `SherpaOnnxAsrAdapter`（支持 `SenseVoice` 与 `Whisper ONNX` 模型家族参数映射）与 `RemoteWhisperApiAdapter`（从 `secrets` 读取 Key，超 25 MB 自动转码为单声道 64kbps M4A/MP3 或分段上传，映射 401/403 → `INFER_REMOTE_AUTH_FAILED`、429 → `INFER_REMOTE_RATE_LIMIT`）。
    * 实现中文智能断句算法（按标点及建议 ≤ 18 字单行上限切分规范化 `Vec<SubtitleCue>`）。
    * 实现 `.srt`（`HH:MM:SS,mmm`）、`.txt` 纯文本导出，以及 `.ass` 生成器（锁定 `PlayResX: 1920` / `PlayResY: 1080`、内置 OFL 字体名、严格限制 `ClassicWhiteOutline` 与 `SoftBoxDark` 两套样式，提供 Windows `fontsdir` 盘符冒号与反斜杠滤镜转义）。
    * 在 `task_runner` 接入「字幕提取」单点分支（纯提取跳过视频重编码；若开启 `burn_in` 且输入为 `Video` 则执行单次烧录导出）。
* **改动文件范围**（≤ 5 个文件）：
  * `src-tauri/src/subtitle.rs`
  * `src-tauri/src/subtitle/adapter.rs`
  * `src-tauri/src/task_runner.rs`（挂载单点 Subtitle 执行路径）
  * `src-tauri/Cargo.toml`（如需引入 `reqwest` 等 HTTP 客户端用于远程 Whisper API，可复用于后续模型下载）
* **必须补齐的单元测试项**：
  * `.srt` 毫秒时间戳格式化（`HH:MM:SS,mmm`）与 `.txt` 导出测试；
  * `.ass` 头部与两套样式生成、换行/特殊花括号转义、Windows `fontsdir` 路径转义测试；
  * 中文长句按标点与最大字数（≤ 18 字）智能断句及时间戳线性切分测试。
* **DSH 必跑验证命令**：
  * `cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings`
  * `cargo test --manifest-path src-tauri/Cargo.toml`
* **Git 存档节点**：`feat(subtitle): implement AsrEngine adapters, SRT/TXT/ASS generators and burn-in filter (M2-04)`

---

### `M2-05` `compress` 模块与「视频瘦身」后端闭环打通
* **前置依赖**：`M2-02` 通过并提交。
* **目标与边界**：
  * 实现 `src-tauri/src/compress.rs`：
    * 实现目标体积计算器（`Wechat25MB` = `23,592,960` bytes；`Social100MB` = `94,371,840` bytes；`Original` 高画质标准码率）：依据 `out_duration_ms` 与源分辨率计算 `total_bps`、分档 `audio_bps`（128k / 96k / 64k）、`video_bps`（下限 150k / 上限 8M）、自适应偶数缩放阶梯（1080p / 720p / 540p / 480p，只降不升）。
    * 抽象 `VideoEncoder` 策略 Trait 与 `HardwareFirst`（macOS `h264_videotoolbox` / Windows `h264_mf`）→ `libopenh264` 静默降级实现（硬件编码执行失败时自动以 `libopenh264` 重试，均失败才返回 `ENCODE_FAILED`）。
    * 在 `task_runner` 接入「视频瘦身」单点分支（若源视频 `is_vfr == true`，在同一次转码命令中附带 `-fps_mode cfr -r <nominal_fps>` 同步完成，严禁生成额外中间文件）。
* **改动文件范围**（≤ 5 个文件）：
  * `src-tauri/src/compress.rs`
  * `src-tauri/src/task_runner.rs`（挂载单点 Compress 执行路径）
  * `src-tauri/src/lib.rs`（如有策略导出需要）
* **必须补齐的单元测试项**：
  * `Wechat25MB` / `Social100MB` 码率预算推导与 `audio_bps` 阶梯选择测试；
  * 极端短时长（如 `0ms` / `500ms` 触发 `max(1000)` 与 `8_000_000` 封顶）与超长时长（触发 `150_000` 保底与 480p 降档）防溢出边界测试；
  * 横屏/竖屏偶数像素 `scale` 滤镜表达式及“只降不升”约束测试。
* **DSH 必跑验证命令**：
  * `cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings`
  * `cargo test --manifest-path src-tauri/Cargo.toml`
* **Git 存档节点**：`feat(compress): implement target-size bitrate calculator, resolution ladder and encoder fallback (M2-05)`

---

### `M2-06` 前端三大独立单点模块三步流接入与联调
* **前置依赖**：`M2-03`、`M2-04`、`M2-05` 均已通过并提交。
* **目标与边界**：
  * 在前端为「气口切除」「字幕提取」「视频瘦身」三个独立入口接通真实的三步线性工作流：
    * **Step 1 · 拖拽入场**：文件拖放/选择框、调用 `probe_media`、显示兼容提示或 Proxy 预览准备进度、`release_asset` 切换清理。
    * **Step 2 · 单点确认**：轻量本地 `<video>` / `<audio>` 播放器（播放 `preview_path`）；「气口切除」调用 `detect_vad_segments` 展示基础片段与保守度切换；「字幕提取」配置引擎、`.srt`/`.txt`、烧录与 2 选 1 样式；「视频瘦身」展示 `原画直出` / `< 25 MB` / `< 100 MB` 大卡片及实时预估体积/分辨率提示。
    * **Step 3 · 一键交付**：选择导出目录、调用 `start_job`、展示悬浮/居中进度胶囊（阶段 + 百分比 + ETA + 取消调用 `cancel_job`）及交付结果卡片（体积、耗时、`reveal_in_folder` 打开所在文件夹）。
* **改动文件范围**（≤ 5 个前端文件）：
  * `src/components/workflow/DropZoneStep.tsx`
  * `src/components/workflow/SingleModuleStep2.tsx`（或拆分为轻量共享步骤组件）
  * `src/components/workflow/DeliveryStep.tsx`
  * `src/stores/appStore.ts`
  * `src/App.tsx`
* **必须补齐的单元测试项**：无后端单测；前端严格类型检查 + 本地运行 `pnpm tauri dev` 用 `tmp/samples/` 实测三大单点模块各自独立闭环导出成功。
* **DSH 必跑验证命令**：
  * `pnpm typecheck`
  * `pnpm build`
  * `cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings`
* **Git 存档节点**：`feat(ui): wire standalone Cut, Subtitle and Compress 3-step workflows (M2-06)`

---

## 5. M3：口播一条龙串联与完整交互

### `M3-01` 「口播一条龙」后端统一管线串联编排
* **前置依赖**：`M2-06` 通过并提交。
* **目标与边界**：
  * 在 `task_runner` 中实现 `cut + subtitle + compress` 多模块联合调度管线，严格遵守 `spec.md` 2.3 节**无胶水代码 & 单次编码原则**：
    1. 若存在 `cut`：先依据用户确认的 `CutConfig.segments` 提取并拼接“干净的语音 `16kHz` WAV”（`clean_audio_16k.wav`）；
    2. 若存在 `subtitle`：将干净 WAV（若无 `cut` 则用源 `audio_16k.wav`）送入 `AsrEngine` 识别，天然产出时间轴严格对齐成片的 `SubtitleCue`、`.srt`、`.txt` 与 `.ass`；
    3. 计算压缩预算：以切除气口后的预计总时长 `final_duration_ms` 输入 `compress` 计算精确码率与缩放分辨率；
    4. **单次 FFmpeg 合并渲染**：将 `vad_cut` 片段 `trim/atrim/afade/concat`、按需 `VFR -> CFR`、`libass` 硬字幕烧录与 `compress` 目标码率/缩放参数合成**单条滤镜图与单次转码命令**，严禁“切完导出一次 → 烧字幕再编码 → 压缩第三次编码”。
    5. 全流程精确按权重映射 `JobStage`（`PreparingMedia` → `Transcribing` → `Rendering` → `Finalizing`）并通过节流通道推流进度与 ETA。
* **改动文件范围**（≤ 5 个文件）：
  * `src-tauri/src/task_runner.rs`（或拆分 `src-tauri/src/pipeline.rs`）
  * `src-tauri/src/vad_cut.rs`（补全纯音频干净 WAV 拼接辅助函数）
  * `src-tauri/src/compress.rs`（提供声明式编码参数输出接口给联合渲染）
  * `src-tauri/src/lib.rs`
* **必须补齐的单元测试项**：
  * 一条龙联合参数构建测试（验证 `cut + burn_in + compress` 产出单条完整 FFmpeg 参数列表、无二次转码、音频/视频滤镜节点连接名严格闭环）；
  * 预计成片时长 `final_duration_ms` 计算与 `JobStage` 全局百分比单调递增映射测试。
* **DSH 必跑验证命令**：
  * `cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings`
  * `cargo test --manifest-path src-tauri/Cargo.toml`
* **Git 存档节点**：`feat(pipeline): orchestrate one-stop speech workflow with single-pass FFmpeg rendering (M3-01)`

---

### `M3-02` 前端「气口待删确认试听列表」与「口播一条龙」串联交互
* **前置依赖**：`M3-01` 通过并提交。
* **目标与边界**：
  * 实现「气口切除」与「口播一条龙」共用的**极简待删片段确认视图**（`src/components/workflow/SegmentReviewList.tsx`）：
    * 严格遵守 `spec.md` 8.3 节纯实底表面规范（禁止时间线轨道、禁止半透明蒙层）；
    * 展示 `Silence` / `Speech` 片段卡片、起止时间（`mm:ss.S`）与预计节省时长统计；
    * 点击卡片试听按钮调用 `render_audition_clip` 秒播删除点前后各 1 秒（内置轻量音频试听状态指示）；
    * 支持单个反转保留/删除、一键“恢复全部气口”、切换保守度（`保守 / 均衡 / 紧凑`）重新检测。
  * 实现「口播一条龙」完整 Step 2 串联面板（气口卡片确认 + 字幕导出/硬字幕 2 选 1 样式静态示意 + 压缩预设开关）与 Step 3 交付结果页（含 `subtitle_cues` 纯文本摘要预览）。
* **改动文件范围**（≤ 5 个前端文件）：
  * `src/components/workflow/SegmentReviewList.tsx`
  * `src/components/workflow/OneStopStep2.tsx`
  * `src/components/workflow/DeliveryStep.tsx`
  * `src/stores/appStore.ts`
  * `src/App.tsx`
* **必须补齐的单元测试项**：无后端单测；前端严格 TS 检查与构建验证。
* **DSH 必跑验证命令**：
  * `pnpm typecheck`
  * `pnpm build`
* **Git 存档节点**：`feat(ui): add audition segment review cards and one-stop workflow Step 2/3 UI (M3-02)`

---

### `M3-03` 模型按需下载器、`keyring` 凭据与「模型与设置」面板
* **前置依赖**：`M1-03`、`M1-04` 通过并提交（建议在 `M3-02` 后执行以保持主线线性）。
* **目标与边界**（严格聚焦「模型按需下载与设置」单一垂直微闭环，且执行阶段建议拆成先 Rust 后前端两小步提交或严格锁死 ≤ 5 个文件）：
  * 实现 `src-tauri/src/models.rs`：
    * 内置 `ModelManifest`（`silero-vad-v5`、`sherpa-onnx-sense-voice-zh-en-ja-ko-yue-int8`、`sherpa-onnx-whisper-small` 的文件名、字节数与 SHA256 校验值）；
    * 实现主源（GitHub Releases）与自定义加速镜像源选择、`app_data_dir/models/.downloads/<model_id>/<file>.part` `HTTP Range` 断点续传、下载取消保留 `.part`、全文件 SHA256 校验与原子重命名（失败删 `.part` 并报 `MODEL_CHECKSUM_MISMATCH`）；
    * 节流（≥ 150ms）发射 `voxtrim://model-progress` 事件，接通 `list_models`、`download_model`、`cancel_model_download`、`delete_model`。
  * 实现前端「模型与设置」面板（`src/components/settings/SettingsView.tsx`）：
    * 模型列表、下载进度条、镜像源输入框、取消/删除按钮；
    * 外部 Whisper API Base URL 与 API Key 安全表单（调用 `set_remote_api_key`，页面仅显示 `hasRemoteApiKey` 状态，严禁回显或存入 `localStorage`）；
    * 主题切换（跟随系统 / 浅色 / 深色）与**「减弱透明效果（`reduceTransparency`）」**开关及默认导出目录设置。
* **改动文件范围**（严格锁定 ≤ 5 个文件）：
  * `src-tauri/src/models.rs`
  * `src-tauri/src/commands.rs`
  * `src/components/settings/SettingsView.tsx`
  * `src/stores/appStore.ts`
  * `src/App.tsx`
* **必须补齐的单元测试项**：
  * `models`：模型存储路径/状态判定测试（未下载、仅 `.part` 存在、完整匹配、SHA256 不匹配清理 `.part` 返回 `MODEL_CHECKSUM_MISMATCH`）、镜像 URL 拼接与 `HTTP Range` 请求头构造测试。
* **DSH 必跑验证命令**：
  * `cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings`
  * `cargo test --manifest-path src-tauri/Cargo.toml`
  * `pnpm typecheck`
  * `pnpm build`
* **Git 存档节点**：`feat(models): add resumable SHA256 model downloader and settings panel (M3-03)`

---

### `M3-04` 全链路异常码中文映射、强杀验证与本地端到端闭环验收
* **前置依赖**：`M3-01`、`M3-02`、`M3-03` 全部通过并提交。
* **目标与边界**：
  * 实现前端统一异常展示组件 `src/components/common/ErrorAlertCard.tsx`：
    * 将后端全部 16 个 `ErrorCode` 映射为清晰的引导动作（如 `MODEL_MISSING` 一键跳转「模型与设置」、`INFER_REMOTE_AUTH_FAILED` 引导检查 Key、`retryable == true` 提供“重试”按钮）；
    * 提供可折叠的“复制排障详情（`code` + 脱敏 `detail`）”，严禁向用户直接暴露原始 Rust Panic 或系统堆栈。
  * 在开发态使用 `tmp/samples/` 完成**端到端全量闭环实测**：
    1. **口播一条龙**：`cfr_speech_short.mp4` 拖入 → VAD 识别与试听微调 → SenseVoice 识别 → 开启硬字幕烧录 + `< 25 MB` 压缩 → 验证输出成片体积 `< 25 MB`、音画同步、字幕与切气口后画面严丝合缝、中文字幕无方块乱码；
    2. **单点独立闭环**：「气口切除」（纯音频 WAV）、「字幕提取」（仅输出 `.srt`/`.txt`）、「视频瘦身」（`< 100 MB`）各自独立跑通；
    3. **VFR 与 MKV 边界实测**：`vfr_screen_record.mp4` 触发按需 CFR 归一化且音画不漂移；`compat_mkv_hevc.mkv` 自动生成 Proxy 流畅播放；`video_no_audio.mp4` 正确阻断并提示 `MEDIA_NO_AUDIO_STREAM`；
    4. **强杀取消与清道夫实测**：任务执行中途点击取消 & 直接关闭窗口，验证任务管理器无残留 `ffmpeg` / `sherpa-onnx` 僵尸进程且 `app_cache_dir/jobs/` 目录彻底清空。
* **改动文件范围**（≤ 5 个前端/测试文档文件）：
  * `src/components/common/ErrorAlertCard.tsx`
  * `src/lib/errorMapper.ts`
  * `src/stores/appStore.ts`
  * `src/App.tsx`
* **必须补齐的单元测试项**：
  * 全量跑通 `cargo test`；
  * 端到端实测清单逐项打勾记录于回执单（不将临时测试产物留在仓库）。
* **DSH 必跑验证命令**：
  * `pnpm typecheck`
  * `pnpm build`
  * `cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings`
  * `cargo test --manifest-path src-tauri/Cargo.toml`
* **Git 存档节点**：`feat(e2e): add structured error mapping UI and complete local end-to-end verification (M3-04)`

---

## 6. M4：开源合规检查、低配兼容与打包收口

### 6.0 Windows 环境与脚本备注（`M3-05` 联调沉淀，M4 开工前必读）

* **直跑 debug 可执行文件的两条硬前提**（`pnpm tauri dev` 不涉及，以下仅针对手工启动 `src-tauri/target/debug/voxtrim.exe`）：
  1. **必须注入 `CARGO_MANIFEST_DIR=<repo>/src-tauri`**。`env_check::dev_binary_path()` 与 `commands::resolve_fonts_dir()` 依赖该变量定位 `binaries/` 与 `resources/fonts/`；变量缺失时会回落生产路径判定并误报 5 项「环境自检缺失」。
  2. **目录完整性级别必须为 Medium**。若仓库树（或某个祖先目录）带有 `Low Mandatory Level:(OI)(CI)(NW)` 标签，该标签会继承到 exe 与全部 sidecar，Windows 取「令牌默认 IL」与「可执行体标签」中较低者以 Low 启动；Low 进程受 MIC `NO_WRITE_UP` 限制，无法在 `%LOCALAPPDATA%` 下写盘，表现为建作业目录 `os error 5`、ffmpeg 写 WAV `Permission denied`（退出码 `-13`）、WebView2 在 `msedge.dll` 抛 `0x80000003`。
     * 排查与修复：`icacls <dir>` 查看 `Mandatory Label`；`icacls <dir> /setintegritylevel "(OI)(CI)M"` 逐级修正，并对 `src-tauri/binaries/` 下四个 sidecar 二进制单独执行 `/setintegritylevel M`（继承常被 `Everyone:(DENY)(DC)` 之类 ACE 阻断，必要时先 `/grant`）。
* **`scripts/check-e2e-cleanup.ps1` 的判定口径**：`media_io::asset_job_dir` 会在 `jobs/<asset_id>/` 复用**素材级**缓存（16k WAV 等），该目录只在**冷启动**由 `cold_start_scavenger` 清理，会话内存在属预期行为。脚本若把 `jobs/<asset_id>` 形态的目录判为残留会误报退出码 1，判定时须与「任务级残留」区分（或提供开关显式放行）。

### `M4-01` 零 GPL 残留构建检查脚本与许可证审计
* **前置依赖**：`M3-04` 通过并提交（实际由 `M3-05` 收口）。
* **目标与边界**：
  * 新增跨平台合规检查脚本（如 `scripts/check_license_compliance.mjs` 或 PowerShell/Shell 脚本，通过 `pnpm` 脚本触发）：
    1. 校验内置 `ffmpeg` 二进制执行 `-version` / `-codecs` / `-filters` 输出，确保**绝对不含** `--enable-gpl`、`--enable-nonfree`、`libx264`、`libx265`、`libfdk_aac`、`vidstab`，且必须包含 `libass`、`libopenh264`；
    2. 校验内置 OFL 中文字体文件存在于 `src-tauri/resources/fonts/`；
    3. 扫描 Rust（`Cargo.lock` / `cargo-metadata`）与 Node 依赖许可清单，确认无 GPL/AGPL 传染性直接/传递依赖。
  * 在 `package.json` 暴露 `pnpm check:compliance` 快捷命令（及可选 GitHub Actions CI 检查工作流 `.github/workflows/compliance.yml`）。
* **判定口径（`M3-05` 沉淀，逐条写死防误报）**：
  1. **GPL 开关必须匹配完整 token**：只认 `--enable-gpl` / `--enable-nonfree` 这一级开关本身，**严禁**裸子串匹配 `--enable-` 前缀，否则 `--disable-libx264` 之类禁用参数会被误判为违规。GPL 组件同理按 `--enable-<component>` 完整 token 匹配，而非在整段 `configuration` 文本里搜组件名。
  2. **扫描 `-codecs` / `-filters` 输出前先剔除首部 `configuration:` 行**：该行回显的是构建参数（含大量 `--disable-*`），与真实编解码器/滤镜清单无关，混在一起必然误报。
  3. **依赖许可按 SPDX 表达式判定**：遇 `OR` 表达式（如 `MIT OR GPL-3.0`）须**所有分支**均为 GPL/AGPL/SSPL 才判违规；含任一宽松分支即视为可用（该分支可被采用）。`AND` 表达式则任一分支为传染性许可即违规。
  4. 工具链缺失（无 `ffmpeg`、无 `cargo`）默认记 `skip` 并告警，仅在 `--strict` 下视为失败。
  5. 脚本须支持离线回归：从指定目录读取预捕获的 `version.txt` / `codecs.txt` / `filters.txt`，用于构造违规样本验证拦截与非零退出码（不得依赖真实二进制形态）。
* **改动文件范围**（≤ 5 个文件）：
  * `scripts/check_license_compliance.mjs`
  * `package.json`
  * `.github/workflows/compliance.yml`（可选 CI 模板）
* **必须补齐的单元测试项**：
  * 运行 `pnpm check:compliance`（含正向放行与模拟 GPL 输出拦截测试，验证非零退出码）。
* **DSH 必跑验证命令**：
  * `pnpm check:compliance`
  * `pnpm typecheck`
  * `cargo test --manifest-path src-tauri/Cargo.toml`
* **Git 存档节点**：`chore(compliance): add LGPL FFmpeg and dependency license audit script (M4-01)`

---

### `M4-02` 低配集显兼容（`reduceTransparency`）与编码降级实测
* **前置依赖**：`M4-01` 通过并提交。
* **目标与边界**：
  * 验证并完善 `src/index.css` 及根容器主题降级逻辑：
    * 当用户开启设置中的「减弱透明效果」**或**操作系统启用 `@media (prefers-reduced-transparency: reduce)` 时，全局彻底移除 `backdrop-filter`，全部外围液态玻璃元素降级为纯实底表面（无透明合成开销）。
    * 核查核心内容区（视频预览区、气口卡片列表、字幕预览、设置表单）在浅色/深色模式下均保持 100% 不透明实底。
  * 核查并测试 `compress` / `env_check` 编码器降级逻辑：确认当探测失败或硬件编码器运行报错时，自动静默回退 `libopenh264` 完成导出且进度推流正常。
* **改动文件范围**（≤ 5 个文件）：
  * `src/index.css`
  * `src/components/layout/SidebarShell.tsx`
  * `src-tauri/src/compress.rs`（仅在实测发现降级边界遗漏时微调）
* **必须补齐的单元测试项**：
  * `compress`：`HardwareFirst` 探测失败或模拟硬件编码错误时自动回退至 `libopenh264` 的策略单元测试。
* **DSH 必跑验证命令**：
  * `pnpm typecheck`
  * `pnpm build`
  * `cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings`
  * `cargo test --manifest-path src-tauri/Cargo.toml`
* **Git 存档节点**：`fix(compat): finalize reduceTransparency fallback and OpenH264 software encoding resilience (M4-02)`

---

### `M4-03` Release 打包配置与 GitHub 开源首版交付收口
* **前置依赖**：`M4-02` 通过并提交。
* **打包前置阻塞项（必须先决策，否则产物不可用）**：
  1. **内置字体未入库**：`.gitignore` 当前排除 `src-tauri/resources/fonts/*.otf|*.ttf|*.ttc`，仅 `NotoSansSC-Bold.otf` 存在于本地工作区。干净克隆后 `bundle.resources` 声明的 `resources/fonts/*` 会为空，硬字幕烧录将因找不到字体失败（`libass` 无字体回落，中文直接出方块）。
     * 二选一决策：**(a) 构建期拉取 + SHA256 校验**（与 `models` 下载器同思路，新增字体下载步骤，仓库保持轻量）；**(b) 放行 OFL 字体入库**（`.gitignore` 增加 `!src-tauri/resources/fonts/NotoSansSC-Bold.otf` 与 `OFL.txt`，单文件约 8 MB，最省事且离线可构建）。
     * 无论哪种，都必须同时提交字体的 `OFL.txt` 与来源/版本说明，满足 OFL 分发要求。
  2. **`sherpa-onnx-whisper-small` 三个文件缺内置 SHA256**：`small-encoder.int8.onnx` / `small-decoder.int8.onnx` / `small-tokens.txt` 在 `MODEL_MANIFEST` 中 `sha256: None`，当前走「跳过校验 + warn」。开源首版前必须补齐真实校验值（违反 AGENTS.md §5.5「SHA256 完整性校验」红线），或将该模型从默认清单降级为实验性可选。
  3. **`src-tauri/binaries/` 四个 sidecar 同样被 `.gitignore` 拦截**：发布包依赖 `bundle.externalBin` 从本地放置的文件取件，须在 README 明确「首次构建前从何处获取、如何校验」，否则外部贡献者无法构建。
* **目标与边界**：
  * 完善 `src-tauri/tauri.conf.json` 生产捆绑配置：`bundle.externalBin` 声明 `binaries/ffmpeg`、`binaries/ffprobe`、`binaries/sherpa-onnx-vad`、`binaries/sherpa-onnx-offline`；`bundle.resources` 声明 `resources/fonts/*`。
  * 补齐开源首版必备仓库文档：
    * `LICENSE`（MIT License 全文）；
    * `THIRD_PARTY_NOTICES.md`（声明 FFmpeg LGPL、libass ISC、OpenH264 BSD、OFL 字体与 sherpa-onnx Apache-2.0 协议及源码获取指引）；
    * `README.md`（产品简介、开箱安装、开发沙盒与本地构建指南、贡献规范）。
  * 执行 `pnpm tauri build` 完成目标平台 Release 安装包/产物构建，并在**无全局 `ffmpeg` / `python` 环境变量**的隔离环境冷启动安装产物，跑通至少 1 条完整端到端流程。
* **改动文件范围**（≤ 5 个文件）：
  * `src-tauri/tauri.conf.json`
  * `LICENSE`
  * `THIRD_PARTY_NOTICES.md`
  * `README.md`
* **必须补齐的单元测试项**：全量回归通过 `cargo test` + `pnpm check:compliance` + Release 包冷启动实测验收。
* **DSH 必跑验证命令**：
  * `pnpm check:compliance`
  * `pnpm typecheck`
  * `pnpm build`
  * `cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings`
  * `cargo test --manifest-path src-tauri/Cargo.toml`
  * `pnpm tauri build`
* **Git 存档节点**：`chore(release): configure Tauri bundle resources, MIT notices and v1.0 release build (M4-03)`

### 6.1 M4 收口记录（`M4-01` ~ `M4-03` 已完成）

* **状态**：三项全部闭环，v1.0 发布产物已构建并通过真实安装实测。
* **提交索引**：
  * `M4-01`：`a5113cf`（反向用例回归固化）、`a2e624e`（OFL 字体入库）
  * `M4-02`：`6fb6659`（`is_fatal_attempt` 纯函数 + 4 单测）、`c8eeac6`（抑制子进程控制台窗口闪现）
  * `M4-03`：`f477643`（三模型 SHA256 补齐）、`a49b72c`（主源失败降级镜像 + 连接超时）、
    `6f97d06`（`bundle` sidecars/resources 与 sidecar 解析修正）、
    `651aa2d`（README / LICENSE / THIRD_PARTY_NOTICES）、
    `bdc1e51`（`app_log_dir` 滚动日志）、`529e83d`（identifier 改为 `com.voxtrim.desktop`）
* **验收证据**：
  * `pnpm check:compliance` exit 0（Rust 459/459、Node 18/18）；`--self-test` 17/17；
    `check:compliance:regression` 2/2
  * `cargo test` 320 passed / 0 failed；`cargo clippy --all-targets -- -D warnings` exit 0
  * 产物：`bundle\nsis\VoxTrim_0.1.0_x64-setup.exe`（101,496,880 B，`BUNDLEID=com.voxtrim.desktop`）、
    `bundle\msi\VoxTrim_0.1.0_x64_en-US.msi`
  * 安装实测：装至 `%LOCALAPPDATA%\VoxTrim`（per-user，向导不询问安装范围），注册表 `VoxTrim 0.1.0`
    可查，桌面与开始菜单快捷方式均生成；`onnxruntime.dll` 与四个 sidecar 同目录落位；
    `fonts\NotoSansSC-Bold.otf` 与 `OFL.txt`、`SOURCE.md` 落位；数据目录
    `%APPDATA%\com.voxtrim.desktop` 与 `%LOCALAPPDATA%\com.voxtrim.desktop` 正确建立
  * 本机无全局 `ffmpeg` / `ffprobe`（实测 not found）下端到端出片成功
  * **版本号**：发布前将 `tauri.conf.json` / `package.json` / `Cargo.toml` 三处版本由 `0.1.0`
    提升至 `1.0.0` 并重新出包，产物更名为 `VoxTrim_1.0.0_x64-setup.exe` /
    `VoxTrim_1.0.0_x64_en-US.msi`；上述安装实测基于 `0.1.0` 构建，两者代码差异仅为版本号字段。
* **v1.0 发布后待办（已知缺陷，不阻塞首发）**：
  1. **零时长静音卡片**：`vad_cut.rs` 补全连续序列时会为首段语音前约 40 ms 的静音单独出卡，
     前端 `formatTimecode` 按 `Math.floor(ms / 100)` 显示成 `00:00.0–00:00.0`。修法为把短于阈值的
     静音并入相邻语音段，需配 2 个定向单测；涉及片段连续性与既有时间戳断言，故不列入首发改动。
  2. **卸载器「删除应用数据」默认态存疑**：实测卸载后 `%APPDATA%` / `%LOCALAPPDATA%` 下标识目录
     被整体删除（含约 242 MB 模型），与「默认保留」的预期不符；`installer.nsi` 中该状态仅在命令行
     带 `/DELETEAPPDATA` 时置 1，成因未查清。当前仅在 `README.md` 做文档警示，未改 NSIS 配置。
  3. **硬件编码器真实报错回退未实测**：`is_fatal_attempt` 的决策逻辑有单测覆盖，但 `h264_mf`
     在 Windows 恒可用，无法在不改生产代码的前提下注入失败（受 `AGENTS.md` §1.3 约束）。
  4. **macOS 打包路径未验证**：`onnxruntime.dylib` 未随包声明，`pnpm tauri build` 仅在 Windows 验证过。
  5. **CI 合规工作流未落地**：`M4-01` 可选项 `.github/workflows/compliance.yml` 未创建，
     因当前无远端仓库（`git remote -v` 为空）。

---

## 7. v1.0 交付总验收对照表（Definition of Done）

| 验收维度 | 对应基线要求 | 验证落点任务 |
| :--- | :--- | :--- |
| **MIT 零 GPL 合规** | 纯 LGPL FFmpeg + `libass` (ISC) + `libopenh264` (BSD) + OFL 字体 | `M1-03`、`M4-01`、`M4-03` |
| **开箱即用零依赖** | 不依赖系统 `PATH`，图形化引导下载/校验模型（SHA256 + 断点续传） | `M0-01`、`M3-03`、`M4-03` |
| **3 步口播一条龙** | ≤ 10 分钟口播经“切气口 → 试听确认 → 单次渲染烧录/压缩 < 25 MB”出片 | `M3-01`、`M3-02`、`M3-04` |
| **三大单点独立闭环** | 切气口 / 提字幕 / 视频瘦身各自独立拖入交付，无前置耦合 | `M2-03` ~ `M2-06` |
| **音画同步与防卡死** | 按需 VFR→CFR、MKV Proxy、10ms `afade` 防爆音、Job Object 强杀零残留 | `M2-01`、`M2-02`、`M3-04` |
| **凭据安全与低配兜底** | API Key 仅存 `keyring`、日志脱敏、`reduceTransparency` 与 `OpenH264` 兜底 | `M1-02`、`M3-03`、`M4-02` |
