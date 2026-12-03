# VoxTrim 待办事项（TODO）

> 记录已知问题与后续待处理项，供统筹端排期。新条目请在末尾追加。

## 接口快照

> 阶段后端/接口模块完成后增量维护，减少后续新开窗口的全仓盘点。
> 覆盖范围：`M3-00`（GPL 自检）、`M3-01a`（FFmpeg 胶水抽公共）、`M3-01b`（一条龙管线）、`M3-03a`（模型管理）、`M3-04`（错误映射 UI 与端到端验收）。最新：`M3-04`。

### Rust 后端模块

| 模块 | 阶段 | 职责 |
| :--- | :--- | :--- |
| `env_check` | `M3-00` | 环境自检；GPL 判定改为 `configuration:` 行内 `--enable-*` token 精准匹配 |
| `ffmpeg_runner` | `M3-01a` | 统一 FFmpeg 子进程托管（三处私有副本收敛为一份） |
| `pipeline` | `M3-01b` | 「口播一条龙」声明式计划 + 单次联合渲染执行器 |
| `models` | `M3-03a` | 模型清单、断点续传下载、SHA256 校验、删除 |

### 关键公开接口（跨模块可调用）

- **`env_check`**
  - `GPL_FLAG_TOKENS: [&str; 2]`（`--enable-gpl` / `--enable-nonfree`）、`GPL_COMPONENT_FLAGS: [&str; 4]`（`libx264` / `libx265` / `libfdk_aac` / `libvidstab`）
  - `pub(crate) fn resolve_sidecar(app, logical_name) -> Result<PathBuf, AppError>`
  - `pub(crate) fn preferred_hw_encoder() -> Option<&'static str>`
- **`ffmpeg_runner`**
  - `pub(crate) async fn run_managed_ffmpeg(guard: &TaskProcessGuard, binary: &Path, args: &[String], expected_duration_ms: u64, cancel: &CancellationToken, cancel_message: &'static str, on_progress: impl FnMut(f32)) -> Result<(), AppError>`
- **`pipeline`**
  - `struct PipelinePlan { render_concat: ConcatPlan, audio_concat: ConcatPlan, final_duration_ms: u64, compress: Option<CompressPlan>, has_video: bool, burn_in: bool, export_srt: bool, export_txt: bool }`
  - `struct PipelineRenderSpec<'a> { input, output, ass_path: Option<&'a Path>, fonts_dir: Option<&'a Path>, encoder: &'a str, cfr_args: &'a [String] }`
  - `struct PipelineJobDeps { ffmpeg: PathBuf, fonts_dir: PathBuf, font_name: String, engine: Option<Arc<dyn AsrEngine>> }`
  - `fn is_pipeline_request(request: &TaskRequest) -> bool` —— 判定为 `cut.is_some() && (subtitle.is_some() || compress.is_some())`
  - `fn build_pipeline_plan(request: &TaskRequest, asset: &MediaAsset) -> Result<PipelinePlan, AppError>`
  - `fn build_clean_audio_args(input: &Path, output: &Path, audio_concat: &ConcatPlan) -> Vec<String>`
  - `fn build_pipeline_render_args(spec: &PipelineRenderSpec<'_>, plan: &PipelinePlan) -> Result<Vec<String>, AppError>`
  - `fn rendering_percent(fraction: f32) -> f32` —— `50.0 + clamp(0,1) * 42.0`
  - `async fn run_pipeline_job(ctx: TaskContext, request: &TaskRequest, asset: &MediaAsset, deps: PipelineJobDeps) -> Result<JobResult, AppError>`
- **`subtitle`**（`M3-01b-1` 新增复用点）
  - `fn ass_filter(ass_path: &Path, fonts_dir: &Path) -> String` —— 唯一的 `ass=filename=…:fontsdir=…` 构造点，`build_burn_in_args` 亦复用
- **`vad_cut`**（`M3-01b-2` 提升可见性，供 `pipeline` 复用）
  - `pub(crate) fn validate_output_base_name(base: &str) -> Result<(), AppError>`
  - `pub(crate) fn resolve_output_path(...)` —— 防覆盖递增命名（`MAX_OUTPUT_NAME_ATTEMPTS = 100`）
- **`models`**
  - `struct ModelFile { name: &'static str, bytes: u64, sha256: Option<&'static str> }`；`sha256: None` 表示未内置校验值（跳过校验并 `warn`）
  - `struct ModelSpec { id, display_name, github_tag, hf_repo, files: &'static [ModelFile] }`
  - `MODEL_MANIFEST: &[ModelSpec]` —— 3 项：`silero-vad-v5` / `sherpa-onnx-sense-voice-zh-en-ja-ko-yue-int8` / `sherpa-onnx-whisper-small`
  - `fn model_dir(root, spec)` / `download_dir(root, spec)`（`<root>/.downloads/<id>/`）/ `part_path(root, spec, file)`
  - `fn detect_state(root, spec) -> (ModelState, Option<u64>)` —— `Ready` → `Downloading` → `NotDownloaded`；`ChecksumFailed` 不落盘
  - `fn primary_url(spec, file)` / `fn mirror_url(mirror, spec, file) -> Option<String>` / `fn range_header(start: u64) -> Option<String>`
  - `async fn download_model(client, root, spec, mirror, cancel, on_progress) -> Result<(), AppError>` —— 逐文件串行、`.part` 续传（仅 `206` 视为续传成功）、`Response::chunk()` 循环、校验通过后原子重命名
  - `async fn delete_model(root, spec) -> Result<(), AppError>`
  - `struct ModelDownloads { new(), try_begin(&self, model_id) -> Option<CancellationToken>, cancel(&self, model_id), remove(&self, model_id) }`

### 前端公开接口（`M3-04`）

- **`src/lib/errorMapper.ts`**（纯函数，无 React / 运行环境依赖）
  - `export const DETAIL_MAX_LENGTH = 400`
  - `export interface ErrorPresentation { readonly title: string; readonly guidance: string; readonly showSettingsEntry: boolean }`
  - `export interface ErrorView { readonly code: ErrorCode; readonly title: string; readonly guidance: string; readonly showSettingsEntry: boolean; readonly canRetry: boolean; readonly sanitizedDetail: string }`
  - `export const PRESENTATIONS: Record<ErrorCode, ErrorPresentation>` —— 16 码全覆盖，由 `tsc` 穷尽性检查保证不漏项
  - `export function sanitizeDetail(detail: string): string` —— 过滤 panic / backtrace / `RUST_BACKTRACE` 噪声行、路径替换为 `«路径»`、超长截断加 `…`、空串返回占位文案
  - `export function presentError(error: AppError): ErrorView` —— `canRetry` 直接取后端 `error.retryable`；映射缺失时回落 `UNKNOWN_CODE_PRESENTATION`（`M3-04b`），保证卡片不会因未知错误码白屏
- **`src/components/common/ErrorAlertCard.tsx`**
  - `interface ErrorAlertCardProps { error: AppError; onRetry?: () => void; onOpenSettings?: () => void; onDismiss?: () => void }`
  - `onRetry` 仅在 `error.retryable` 为真时渲染；`onOpenSettings` 仅在映射表 `showSettingsEntry` 为真时渲染；排障详情默认折叠，复制仅复制脱敏文本
  - 视觉：固定 `bg-card` 实底，禁用毛玻璃（AGENTS.md §4.2）
- **`src/stores/appStore.ts`**
  - `clearJobError: () => void` —— 仅置 `jobError: null`，不动 `jobPhase` / `jobResult`（与 `resetJob` 语义区分）
  - `jobError: AppError | null` 由 `startJob` 捕获异常写入；`isAppError` 校验 `code` / `userMessage` / `detail` / `retryable` 四字段类型

### Tauri 命令与事件

- 注册命令共 **16** 个（`lib.rs` `generate_handler!`）：`check_environment` / `probe_media` / `release_asset` / `detect_vad_segments` / `render_audition_clip` / `start_job` / `cancel_job` / `list_models` / `download_model` / `cancel_model_download` / `delete_model` / `get_settings` / `update_settings` / `set_remote_api_key` / `reveal_in_folder` / `pick_output_dir`
- 模型管理 4 命令**签名已变更**（`M3-03a` 补 `app: AppHandle`，前端 `src/lib/tauri.ts` 无需改动）：
  - `list_models(app) -> Result<Vec<ModelStatus>, AppError>`
  - `download_model(app, model_id: String, mirror_url: Option<String>) -> Result<(), AppError>` —— 立即返回，后台 `async_runtime::spawn` 推进
  - `cancel_model_download(app, model_id: String) -> Result<(), AppError>`
  - `delete_model(app, model_id: String) -> Result<(), AppError>`
- 事件 `voxtrim://model-progress`（`EVENT_MODEL_PROGRESS`）：负载 `ModelDownloadProgress { model_id, state, downloaded_bytes, total_bytes, percent }`，进度节流 **≥ 150ms**
- Tauri State：`TaskRunner`、`MediaRegistry`、`ModelDownloads`（`lib.rs` 内三处 `.manage()`）

### 行为契约变更（`M3-01b-2`）

- `start_job` 分派顺序改为：**`is_pipeline_request` 优先** → `cut` → `subtitle` → `compress` → 空请求拒绝。
  - 一条龙判定必须最先执行，否则「cut + subtitle」会被单点 `cut` 分支吃掉。
- `PipelineStageExecutor` 假骨架与 `MOCK_STAGE_DURATION` **已删除**；四类请求均落到真实执行器。
- 一条龙阶段进度：`Probing(5)` → `PreparingMedia(20~35，切干净 WAV)` → `Transcribing(35~50，仅携带 subtitle)` → `Rendering(50~92)` → `Finalizing(95)`。
- ASR 输入是已切除气口的干净 WAV，故 `SubtitleCue` 时间轴**天然即最终成片时间轴**，不做任何偏移或缩放。

### 行为契约变更（`M3-04`）

- 任务失败展示从「纯文本 `userMessage`」升级为 `ErrorAlertCard` 结构化卡片（标题 / 处置建议 / 错误码徽标 / 可折叠脱敏详情）。
- `DeliveryStep` 的 `failed` 态「重试」按钮改用独立判定 `canRetryNow = !nameInvalid && effectiveDir !== ""`，**不得**复用 `canStart`（后者在 `failed` 态恒为 `false`，且会读到陈旧 `jobPhase` 闭包）。
- `idle` 态 `startJob` 同步抛错（如素材未登记）时，卡片 `onDismiss` 用 `clearJobError`；`failed` 态用 `resetJob`。两者语义不可互换。

### 依赖变更

- `sha2 = "0.11"`（`M3-03a` 新增，纯 Rust 无 C 构建步骤；`Cargo.lock` 中由间接依赖转为直接依赖）。
- 无其他新增依赖；`reqwest 0.13` 未开 `stream` feature，下载统一走 `Response::chunk()`，**禁止**使用 `bytes_stream()`。

### 待补项

- `sherpa-onnx-whisper-small` 三个文件（`small-encoder.int8.onnx` / `small-decoder.int8.onnx` / `small-tokens.txt`）的 SHA256 当前为 `None`（跳过校验），需后续补内置常量。

## 已知问题 / 待修复

- **[优化] 纯音频气口切除导出格式为 WAV 而非 M4A**
  - 现状：`src-tauri/src/vad_cut.rs:1011` 音频分支输出 `wav`，`:671-676` 固定 `-c:a pcm_s16le`。v1.0 按 WAV 验收（无损、无需额外编码器）。
  - 影响：长播客切除后体积偏大，不便直接分享。若后续有体积/分享诉求，作为独立优化项处理——需同步调整 `build_export_args` 音频分支、输出扩展名与对应单测，并更新 `docs/plan.md` 验收描述。

## 跨任务技术债（M2 阶段登记，M3 前统筹处理）

> `M3-01a` / `M3-01b` / `M3-04b` 已结清全部四项。

- ~~**[M3 前处理] `src-tauri/src/media_io.rs` `cfr_args` 的 `#[allow(dead_code)]` 已失效**~~
  - ✅ 已结清：`M3-01a-B` 删除该属性（`cfr_args` 实际被 `vad_cut.rs` / `compress.rs` / `pipeline.rs` 调用）。
- ~~**[M3-01 串联前处理] 三份私有 FFmpeg 胶水函数需抽公共模块**~~
  - ✅ 已结清：`M3-01a-A` 新建 `src-tauri/src/ffmpeg_runner.rs`，`run_managed_ffmpeg` 收敛为一份；`encoder_candidates` 统一走 `compress::HardwareFirstEncoder::candidates()`。`path_arg` 为单行函数，按宪章允许保留各自实现。
- ~~**[M3-01 前处理] `src/App.tsx` 任务事件未做 `jobId` 匹配**~~
  - ✅ 已结清：`M3-01a-B` 为 `onJobFinished` / `onJobFailed` / `onJobCancelled` 补齐 `jobId` 守卫，`resetJob` 置 `jobId: null` 后迟到事件被丢弃。
- ~~**[文档维护] `docs/spec.md` §4.3-B `sherpa-onnx` CLI 示例 flags 与实际不符**~~
  - ✅ 已结清：`M3-04b` 按 `src-tauri/src/subtitle/adapter.rs:243-274` 的真实映射重写 §4.3-B —— SenseVoice 为 `--sense-voice-model` + `--tokens` + `--sense-voice-use-itn=1` + `--sense-voice-language`；Whisper 为 `--whisper-encoder` + `--whisper-decoder` + `--tokens`（无 `--whisper-model` 单文件开关），`auto` 时省略 `--whisper-language`；两家族共用 `--num-threads`。

## 手工复核项（需 `pnpm tauri dev` 下人工确认）

- **[M2-06c] 骨架移除与 VAD 错误反馈**
  - 确认「气口切除 / 字幕提取 / 视频瘦身」三个入口右侧不再显示三张占位骨架卡片。
  - 「口播一条龙」已于 `M3-02b` 接入 `OneStopStep2` 真实面板，需一并确认其不再显示占位骨架。
  - 触发 `detect_vad_segments` 失败（如临时改名 VAD 模型目录或使用无音轨样本）后，气口面板显示红字错误与「重试」按钮，点击重试进入加载态。
  - **验证完毕务必确认 VAD 模型目录已恢复原状。**
- **[M2-06a] asset 协议与目录选择框**
  - DevTools 中 `convertFileSrc(<已放行路径>)` 能加载本地媒体；invoke `pick_output_dir` 弹出原生目录框，取消返回 `null`，期间 UI 不卡顿。
- **[M3-04] 全链路端到端实测（真实素材位于 `tmp/samples/`）**
  - 按 `docs/plan.md` M3-04 四类顺序执行：单点三入口 → 口播一条龙 → VFR/MKV/无音轨边界 → 强杀取消。
  - 前置：在「模型与设置」确认 `Silero VAD v5` 与 `SenseVoice 中文增强版` 均为「就绪」，否则任务会返回 `MODEL_MISSING`。
  - 强杀类（中途取消 / 直接关窗）跑完后立即执行 `pwsh -File scripts/check-e2e-cleanup.ps1 -OutputDir "<输出目录>"`，退出码必须为 `0`。
  - 记录项：成片体积、时长、音画同步、中文字幕无方块、`app_cache_dir/jobs/` 已清空、任务管理器无残留 `ffmpeg` / `sherpa-onnx` 进程。
