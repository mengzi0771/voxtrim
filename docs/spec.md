# VoxTrim 系统级技术规格与工程契约文档 (`docs/spec.md`)

> **文档状态**：阶段三（系统级技术规格与契约对齐）已定稿  
> **上游基线**：[AGENTS.md](../AGENTS.md)（工程宪章与红线）· [docs/intent.md](intent.md)（产品需求与范围）  
> **适用对象**：统筹端（Gemini）与执行端（DSH）开发的唯一技术契约依据  
> **开源协议**：MIT License（严禁引入 GPL 组件）  
> **目标平台**：Windows (x64) & macOS (Apple Silicon / x64) 桌面端

---

## 1. 总体架构与模块拓扑

### 1.1 技术栈锁定
* **桌面壳**：Tauri v2
* **前端**：React + TypeScript（`strict: true`，严禁 `any` / `@ts-ignore`）+ Tailwind CSS + shadcn/ui + Zustand + Lucide Icons
* **后端**：Rust 原生后端（Tokio 异步运行时）
* **外部原生 CLI Sidecar**：
  * **音视频引擎**：内置纯 **LGPL** 编译版 `ffmpeg` 与 `ffprobe`（含 ISC 协议 `libass` 与 1 套内置 OFL 开源中文字体）
  * **本地 AI 引擎**：预编译 **`sherpa-onnx` 原生 CLI**（ONNX Runtime 统一底座，驱动 `Silero VAD` 与 `SenseVoice` / `Whisper ONNX`）
* **系统凭据**：`keyring`（Windows Credential Manager / macOS Keychain）

### 1.2 后端模块化边界（严禁循环依赖）

```mermaid
flowchart TD
    UI["Tauri IPC / Events (React + Zustand)"] --> TR["task_runner (状态机 / 调度 / 取消 / 清理)"]
    TR --> MIO["media_io (探测 / VFR归一化 / Proxy / 抽音频)"]
    TR --> VC["vad_cut (VadEngine + CLI Adapter / 缓冲合并 / 无爆音拼接)"]
    TR --> SUB["subtitle (AsrEngine + CLI/API Adapter / SRT·TXT·ASS / 烧录)"]
    TR --> CMP["compress (目标体积码率计算 / VideoEncoder策略)"]
    VC --> MIO
    SUB --> MIO
    CMP --> MIO
    TR --> CFG["config_store / models / secrets / error"]
```

各模块职责硬边界：
1. **`media_io`**：唯一负责调用 `ffprobe` 解析媒体元信息、执行按需 VFR→CFR 归一化、生成 MKV/非常规编码预览代理（Proxy）与提取 `16kHz / 16-bit / 单声道` PCM WAV。**其他模块禁止自行探测文件或直接决定代理路径。**
2. **`vad_cut`**：定义 `VadEngine` Trait 与薄封装 **`SherpaOnnxVadAdapter`**（CLI 适配层）；负责静音/语音区间合并、前后缓冲扩展、局部试听切片生成以及音频/视频无缝拼接滤镜图构建。
3. **`subtitle`**：定义 `AsrEngine` Trait、薄封装 **`SherpaOnnxAsrAdapter`**（CLI 适配层）与 `RemoteWhisperApiAdapter`；负责生成 `.srt`、`.txt` 与极简 `.ass` 样式文件，并提供硬字幕烧录滤镜参数。
4. **`compress`**：纯计算器（基于目标体积 + 时长 + 源分辨率推导视频/音频码率与降采样分辨率）及 `VideoEncoder` 策略抽象（`HardwareFirst` → `OpenH264`）。
5. **`task_runner`**：维护**单活跃任务状态机**、作业目录生命周期（`app_cache_dir/jobs/<job_id>/`）、`CancellationToken`、子进程树强杀句柄表及统一进度节流推流。
6. **支撑模块**：`error`（统一 `AppError` 与 `ErrorCode`）、`config_store`（带 `schema_version` 的配置持久化）、`models`（模型清单、断点续传、SHA256 校验）、`secrets`（`keyring` 读写与日志脱敏）。

---

## 2. 核心领域数据契约（Rust ↔ TypeScript 1:1 对齐）

> **序列化铁律**：所有跨 Tauri IPC 边界的 Rust 结构体与枚举必须标注 `#[serde(rename_all = "camelCase")]`；枚举若带载荷必须使用外部/内部明确标签（推荐 `#[serde(tag = "type", rename_all = "camelCase")]`），确保与 TypeScript 联合类型严格对齐。  
> **时间基准铁律**：全系统所有时间戳与时长统一采用 **整数毫秒 `u64`（TS 侧 `number`）**，禁止在领域对象中使用浮点秒数，防止累积漂移。

### 2.1 媒体资产与片段结构

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MediaKind {
    Video,
    Audio,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaAsset {
    pub id: String,                    // UUID v4，对应本次导入/探测工作区标识
    pub source_path: String,           // 原始文件绝对路径
    pub file_name: String,             // 文件名（含扩展名）
    pub file_size_bytes: u64,
    pub kind: MediaKind,
    pub duration_ms: u64,
    pub container: String,             // ffprobe format_name，如 "mov,mp4,m4a..." / "matroska,webm"
    pub video_codec: Option<String>,   // 如 "h264" / "hevc" / "av1"
    pub audio_codec: Option<String>,   // 如 "aac" / "mp3" / "opus"
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub sample_rate: Option<u32>,
    pub channels: Option<u8>,
    pub is_vfr: bool,                  // 是否判定为可变帧率
    pub nominal_fps: Option<f64>,      // 归一化目标参考帧率（如 30.0 / 60.0）
    pub needs_proxy: bool,             // 是否因容器/编码不兼容生成了预览代理
    pub preview_path: String,          // 前端 <video>/<audio> 实际播放路径（兼容素材即 source_path）
}
```

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SegmentKind {
    Speech,
    Silence,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CutSegment {
    pub id: String,
    pub start_ms: u64,
    pub end_ms: u64,
    pub kind: SegmentKind,
    pub keep: bool,        // true = 保留至成片；false = 将被切除（默认 Speech=true, Silence=false）
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubtitleCue {
    pub index: u32,        // 从 1 开始递增（匹配 SRT 规范）
    pub start_ms: u64,
    pub end_ms: u64,
    pub text: String,
}
```

### 2.2 任务入参（单点 & 一条龙统一契约）

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CutConservatism {
    Conservative, // 保守：仅切超长明显停顿（min_silence=900ms, padding=180ms）
    Balanced,     // 均衡默认（min_silence=600ms, padding=120ms）
    Tight,        // 紧凑：高密度口播（min_silence=400ms, padding=80ms）
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CutDetectConfig {
    pub conservatism: CutConservatism,
    pub min_speech_ms: u64,   // 默认 250ms，过短杂音不视为有效人声
    pub merge_gap_ms: u64,    // 默认 300ms，间隔小于此值的相邻语音自动合并，避免细碎卡顿
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CutConfig {
    pub segments: Vec<CutSegment>, // 用户在卡片界面确认/恢复后的最终片段列表
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AsrEngineKind {
    LocalSherpa,     // 默认：本地 sherpa-onnx（SenseVoice / Whisper ONNX）
    RemoteWhisper,   // 可选兜底：外部 Whisper 兼容 API
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SubtitleStyleId {
    ClassicWhiteOutline, // 默认：白字黑边微阴影（1080p 下字号自适应）
    SoftBoxDark,         // 备选：半透明深底白字（适合浅色杂乱背景）
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubtitleConfig {
    pub engine: AsrEngineKind,
    pub model_id: Option<String>,  // 本地模式指定模型 ID，默认使用已配置的 SenseVoice
    pub language: String,          // 默认 "auto" / "zh"
    pub export_srt: bool,
    pub export_txt: bool,
    pub burn_in: bool,             // 仅 Video 有效；Audio 输入自动忽略
    pub style_id: SubtitleStyleId,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CompressPreset {
    Original,     // 原画/高画质直出（仅在需要切气口/烧录字幕时按高码率标准重编码）
    Wechat25MB,   // 目标体积 < 25 MB（实际按 22.5 MiB 安全预算计算）
    Social100MB,  // 目标体积 < 100 MB（实际按 90 MiB 安全预算计算）
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompressConfig {
    pub preset: CompressPreset,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskRequest {
    pub job_id: String,
    pub asset_id: String,
    pub output_dir: String,
    pub output_base_name: String,             // 不含扩展名的导出文件前缀
    pub cut: Option<CutConfig>,               // Some => 执行气口切除
    pub subtitle: Option<SubtitleConfig>,     // Some => 执行字幕提取（及可选烧录）
    pub compress: Option<CompressConfig>,     // Some => 执行压缩策略（一条龙必传；单点压缩必传）
}
```

### 2.3 管线执行流与进度/结果契约

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum JobStage {
    Probing,
    PreparingMedia, // 提取 16kHz WAV / 生成 Proxy / 按需 VFR 归一化
    DetectingVad,
    Transcribing,
    Rendering,      // 单次合并转码：切片拼接 + 可选 ASS 硬字幕 + 可选目标体积压缩
    Finalizing,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobProgress {
    pub job_id: String,
    pub stage: JobStage,
    pub percent: f32,               // 0.0..=100.0
    pub eta_seconds: Option<u64>,
    pub message: String,            // 面向用户的中文简短状态，如 "正在压制成片并烧录字幕..."
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobResult {
    pub job_id: String,
    pub output_media_path: Option<String>,
    pub output_srt_path: Option<String>,
    pub output_txt_path: Option<String>,
    pub output_size_bytes: Option<u64>,
    pub final_duration_ms: u64,
    pub elapsed_ms: u64,
    pub subtitle_cues: Vec<SubtitleCue>, // 供前端展示结果摘要
}
```

**管线串联规则（无胶水代码 & 单次编码原则）**：
* **切气口 + 字幕（一条龙）**：先基于用户确认的 `CutConfig.segments` 提取并拼接“干净的语音 16kHz WAV” → 再把该干净 WAV 送入 `AsrEngine` 识别。由此产出的 `SubtitleCue` 时间轴天然与切除气口后的成片严格对齐，无需二次时间轴映射或对齐误差补偿。
* **切气口 + 硬字幕 + 压缩（一条龙）**：`vad_cut`、`subtitle`（`.ass` 文件）与 `compress`（目标码率与缩放分辨率）向 `media_io`/`render` 提供声明式参数，**合并为单次 FFmpeg 转码流程完成**，严禁“切完导出一次 MP4 → 烧字幕再重编码一次 → 压缩再重编码第三次”导致画质崩塌与 3 倍耗时。
* **纯单点「仅提取字幕」**：跳过视频渲染，仅提取 16kHz WAV → `AsrEngine` → 输出 `.srt` / `.txt`。
* **纯单点「仅视频瘦身」**：若源视频为标准 CFR 且无其他滤镜，直接按目标预算执行单次转码；若源视频为 VFR，先在单次转码命令中附带 `-fps_mode cfr` 同步完成，无需额外中间文件。

---

## 3. Tauri IPC 命令与事件契约

### 3.1 Tauri Commands（全部返回 `Result<T, AppError>`）

| Command 名称 | 入参 | 返回类型 | 说明 |
| :--- | :--- | :--- | :--- |
| `check_environment` | 无 | `EnvironmentReport` | 校验内置 Sidecar、LGPL 合规、硬件编码可用性与默认模型状态 |
| `probe_media` | `path: String` | `MediaAsset` | 探测媒体信息，创建 `asset_id` 对应工作区，必要时生成 `preview.mp4` |
| `release_asset` | `assetId: String` | `()` | 用户移除素材或切换文件时立即清理其预览代理等临时目录 |
| `detect_vad_segments` | `assetId: String, config: CutDetectConfig` | `Vec<CutSegment>` | 提取 16kHz WAV（复用缓存）并运行本地 VAD，返回分段列表 |
| `render_audition_clip` | `assetId: String, startMs: u64, endMs: u64` | `String` | 截取目标删减点前后各 1 秒（前后合并片段）的试听 WAV/MP4 本地路径 |
| `start_job` | `request: TaskRequest` | `String` (`job_id`) | 校验参数并启动后台单活任务；若已有任务运行中返回 `TASK_BUSY` |
| `cancel_job` | `jobId: String` | `()` | 触发 `CancellationToken` 并执行进程树强杀与临时目录回收 |
| `list_models` | 无 | `Vec<ModelStatus>` | 返回清单中所有模型状态（未下载/下载中/已就绪/校验失败）与磁盘占用 |
| `download_model` | `modelId: String, mirrorUrl?: String` | `()` | 异步启动断点续传下载 + SHA256 校验，通过事件推流进度 |
| `cancel_model_download` | `modelId: String` | `()` | 中止下载并保留 `.part` 文件以便下次续传 |
| `delete_model` | `modelId: String` | `()` | 删除本地模型目录释放空间 |
| `get_settings` | 无 | `AppSettings` | 返回脱敏配置（含 `hasRemoteApiKey: bool`，**严禁包含明文 Key**） |
| `update_settings` | `patch: AppSettingsPatch` | `AppSettings` | 更新并落盘配置（主题、减弱透明、默认导出目录、API Base URL 等） |
| `set_remote_api_key` | `apiKey: String` | `()` | 通过 `keyring` 安全写入系统凭据库（空字符串则视为清除） |
| `reveal_in_folder` | `path: String` | `()` | 在 Explorer / Finder 中选中目标产物 |

### 3.2 Tauri Events（Backend → Frontend）

| 事件名 | Payload 类型 | 触发频率/时机 |
| :--- | :--- | :--- |
| `voxtrim://job-progress` | `JobProgress` | 阶段切换立即发射；同阶段内节流 **≥ 150ms** 发射一次 |
| `voxtrim://job-finished` | `JobResult` | 任务成功落盘并清理完临时目录后发射 |
| `voxtrim://job-failed` | `JobFailedEvent` (`{ jobId, error: AppError }`) | 任务因错误终止且清理完临时目录后发射 |
| `voxtrim://job-cancelled` | `{ jobId: String }` | 取消流程全部完成（进程退出 + 锁释放 + 目录清理完毕）后发射 |
| `voxtrim://model-progress` | `ModelDownloadProgress` | 模型下载进度节流（≥ 150ms）与校验结果状态变更 |

---

## 4. 原生引擎、CLI Engine Adapter 与模型管理规范

### 4.1 外部二进制查找与防污染规则
* **Sidecar 命名规范**（遵循 Tauri v2 `externalBin` 目标三元组约定）：
  * `ffmpeg` / `ffprobe`（LGPL 构建）
  * `sherpa-onnx-vad`（或统一封装的 `sherpa-onnx` VAD CLI 可执行文件）
  * `sherpa-onnx-offline`（`sherpa-onnx` 离线 ASR CLI 可执行文件）
* **解析顺序**：
  1. 生产包：Tauri `app.path().resolve(..., BaseDirectory::Resource)` / Sidecar 同级二进制目录；
  2. 开发期：`CARGO_MANIFEST_DIR/binaries/` 匹配当前 `TARGET_TRIPLE`；
  3. **严禁**回退调用系统全局 `PATH` 中的 `ffmpeg` 或推理工具，确保行为完全可控与开箱一致。

### 4.2 启动与运行时合规自检（`check_environment`）
1. 执行 `ffmpeg -version` 与 `ffmpeg -codecs` / `ffmpeg -filters`：
   * 解析编译配置：若包含 `--enable-gpl`、`--enable-nonfree` 或检测到 `libx264`、`libx265`、`libfdk_aac`、`vidstab`，**立即返回 `ENV_GPL_VIOLATION` 并阻断任何音视频导出**。
   * 校验必备能力：必须存在 `ass` 滤镜（`libass`）、`libopenh264` 软编兜底以及内置 OFL 中文字体文件（如 `NotoSansSC-Bold.otf` / `HarmonyOS_Sans_SC_Bold.ttf`，存放于资源目录 `fonts/`）。
2. 硬件编码探测：
   * macOS 检测 `h264_videotoolbox`；Windows 检测 `h264_mf`。首次任务前或自检时用极短 1 帧空流探测（`ffmpeg -f lavfi -i color=c=black:s=128x128:d=0.1 -c:v <hw_enc> -f null -`），避免运行时才发现驱动不支持硬件编码；失败则静默降级为 `libopenh264`。

### 4.3 CLI Engine Adapter 薄封装规范（核心约束）

> **强制隔离约束**：`vad_cut` 与 `subtitle` 的核心业务管线**严禁**拼接任何外部命令行参数或解析特定 CLI 的原始 stdout 文本。所有 CLI 差异必须收口在各自内部的 `adapter` 子模块中。

#### A. `vad_cut::adapter`
```rust
#[async_trait]
pub trait VadEngine: Send + Sync {
    async fn detect_speech(
        &self,
        wav_path: &Path,
        params: &VadDetectParams,
        cancel: &CancellationToken,
        on_progress: &(dyn Fn(f32) + Send + Sync),
    ) -> Result<Vec<SpeechSpanMs>, AppError>;
}
```
* **`SherpaOnnxVadAdapter`**：仅在其内部构造 `sherpa-onnx` Silero VAD CLI 参数（指定 `--silero-vad-model`、阈值 `threshold`、最小静音/语音时长、输入 `16kHz` WAV），通过受管子进程执行并解析其输出的时间区间为 `Vec<SpeechSpanMs>`；同时根据 WAV 总时长与当前已输出时间戳推算百分比回传 `on_progress`。

#### B. `subtitle::adapter`
```rust
#[async_trait]
pub trait AsrEngine: Send + Sync {
    async fn transcribe(
        &self,
        wav_path: &Path,
        params: &AsrTranscribeParams,
        cancel: &CancellationToken,
        on_progress: &(dyn Fn(f32) + Send + Sync),
    ) -> Result<Vec<SubtitleCue>, AppError>;
}
```
* **`SherpaOnnxAsrAdapter`**：仅在其内部适配 `sherpa-onnx-offline` CLI 参数。根据模型家族自动映射对应 CLI Flags：
  * **`SenseVoice`**：`--sense-voice-model` + `--tokens` + `--sense-voice-use-itn=1` + `--sense-voice-language=<lang>`；
  * **`Whisper ONNX`**：`--whisper-encoder` + `--whisper-decoder` + `--tokens`。Whisper 家族**没有** `--whisper-model` 单文件开关，必须分别给出 encoder 与 decoder（按模型目录内实际文件解析）；语种非 `auto` 时追加 `--whisper-language=<lang>`，`auto` 由模型自行推断故**省略**该开关；
  * **两家族共用**：`--num-threads=<N>`（`ASR_NUM_THREADS`，当前为 `2`），末尾追加输入 WAV 路径。

  CLI 输出的文本与 token/segment 时间戳整理为规范化 `Vec<SubtitleCue>`（中文自动按标点及最大单行字数（建议 ≤ 18 字）智能断句）。
* **`RemoteWhisperApiAdapter`**：实现相同 `AsrEngine` Trait。从 `secrets` 读取 `keyring` 中的 API Key；若待识别 WAV 超过远程接口单文件限制（如 25 MB），在适配器内部自动转码为单声道 64kbps M4A/MP3 或按静音分段上传并合并结果。

#### C. FFmpeg 进度解析规范
* 所有耗时 FFmpeg 命令（归一化、Proxy 转码、成片渲染/压缩）统一注入 `-progress pipe:1 -nostats -loglevel error`。
* `media_io` 内部异步按行读取 stdout 键值对中的 `out_time_us`（或 `out_time_ms`），除以任务预期总微秒数计算 `0.0..=100.0` 进度并结合已耗时估算 `eta_seconds`。

### 4.4 模型清单与下载校验规范
* 存储根路径：`app_data_dir/models/<model_id>/`
* **默认模型矩阵**：
  1. `silero-vad-v5`（必需，约 2 MB）：VAD 专用基础模型。
  2. `sherpa-onnx-sense-voice-zh-en-ja-ko-yue-int8`（**默认开箱推荐 ASR**，约 230 MB）：兼顾纯 CPU 速度、中文/中英混读准确率与自动标点。
  3. `sherpa-onnx-whisper-small`（可选安装，约 450 MB）：复杂多语种兜底。
* **下载与校验流程**：
  1. 按模型声明真实主源（详见下表），并支持配置国内加速镜像源（如 `hf-mirror` / 自定义镜像前缀）；
  2. 下载写入 `app_data_dir/models/.downloads/<model_id>/<file>.part`，支持 `HTTP Range` 断点续传；
  3. 全部文件下载完成后逐一计算 **SHA256**，与内置 `ModelManifest` 绝对匹配后原子重命名至正式目录；任何校验不匹配删除 `.part` 并返回 `MODEL_CHECKSUM_MISMATCH`。
* **主源与镜像源矩阵**：

  | 模型 `id` | 主源 | 远端文件名 | 落地文件名 |
  | :--- | :--- | :--- | :--- |
  | `silero-vad-v5` | GitHub Releases 单文件资产 | `silero_vad_v5.onnx` | `silero_vad.onnx` |
  | `sherpa-onnx-sense-voice-zh-en-ja-ko-yue-int8` | HuggingFace 单文件（`csukuangfj/*` 命名空间） | `model.int8.onnx` / `tokens.txt` | 同远端名 |
  | `sherpa-onnx-whisper-small` | HuggingFace 单文件（`csukuangfj/*` 命名空间） | `small-encoder.int8.onnx` / `small-decoder.int8.onnx` / `small-tokens.txt` | 同远端名 |

  * `silero-vad-v5` 主源为 GitHub Releases 单文件资产 `silero_vad_v5.onnx`（落地名保持 `silero_vad.onnx` 不变）。
  * `sherpa-onnx-sense-voice-...-int8` 与 `sherpa-onnx-whisper-small` 主源为 HuggingFace 单文件（`csukuangfj/*` 命名空间）；GitHub Releases 仅提供 `.tar.bz2` 打包件，**不作为下载器的单文件主源**。
  * 镜像源语义统一为「替换 host 前缀，保留 `<hf_repo>/resolve/main/<远端文件名>` 路径」，故 `hf-mirror.com` 前缀对上述三种模型**全部适用**。
  * 三个模型的全部文件**均内置 SHA256**，不再有"暂未内置校验值仅告警跳过"的例外。
  * 下载器按候选顺序取件：已配置镜像时 `[自定义镜像 → 主源]`；未配置镜像时 `[主源 → 内置兜底镜像 https://hf-mirror.com]`。仅当网络异常或返回非 2xx 时切换到下一个源；**尺寸或 SHA256 校验失败一律终止并报错，不换源重试**。HTTP 客户端连接超时为 15 秒，不设整请求超时（避免打断大模型下载）。

---

## 5. 媒体处理、计算策略与防踩坑算法规范

### 5.1 按需 VFR 检测与 CFR 归一化
1. 探测命令：`ffprobe -v error -select_streams v:0 -show_entries stream=r_frame_rate,avg_frame_rate,codec_name,pix_fmt,width,height -show_entries format=format_name,duration -of json <input>`
2. **VFR 判定逻辑（纯函数，必配单测）**：
   * 解析分数形式 `"num/den"` 为 `f64`；若分母为 0 或缺失则置为空。
   * 当 `r_frame_rate` 与 `avg_frame_rate` 均有效时，计算相对偏差：
     $$\text{diff\_ratio} = \frac{|r\_fps - avg\_fps|}{r\_fps}$$
   * 若 `diff_ratio > 0.015`（> 1.5%），或 `avg_frame_rate` 显著偏离标准帧率集合（如常见手机录屏 18.7 / 43.2 fps 等非标准速率），判定 `is_vfr = true`；
   * `nominal_fps` 就近对齐标准帧率 `[24.0, 25.0, 30.0, 50.0, 60.0]`（默认取不低于 `avg_frame_rate` 的最近标准档，上限 60fps）。
3. **按需执行**：仅当 `is_vfr == true` 且涉及**视频导出/拼接**时，在导出管线中启用 `-fps_mode cfr -r <nominal_fps>`（或先归一化至作业目录 `normalized.mp4`）；纯音频任务或标准 CFR 素材严禁触发归一化重编码。

### 5.2 MKV / 非常规编码预览代理（Proxy）策略
* **直通白名单（`needs_proxy = false`）**：
  * 视频：容器为 `mp4 / mov / m4v`，视频编码为 `h264`（且非 10-bit `yuv420p10le`），音频缺失或为 `aac / mp3`。
  * 音频：容器为 `mp3 / m4a / wav`，编码为 `mp3 / aac / pcm_*`。
* **Proxy 生成降级策略（`needs_proxy = true`，输出至 `app_cache_dir/jobs/<asset_id>/preview.mp4`）**：
  1. **一档（极速转封装，< 2 秒）**：若视频本身已是 8-bit `h264` 但容器为 `.mkv` 或音频为 `opus/flac/pcm`，执行 `ffmpeg -i <src> -map 0:v:0? -map 0:a:0? -c:v copy -c:a aac -b:a 128k -movflags +faststart preview.mp4`。
  2. **二档（轻量转码兜底）**：若视频为 `hevc` / `av1` / `vp9` 等不兼容编码，生成最高 **720p** 轻量预览代理（`-vf scale=-2:'min(720,ih)' -c:v <hw_or_openh264> -b:v 1500k -c:a aac -b:a 128k -movflags +faststart`），保证拖动进度条秒开且不卡死核显/集显。

### 5.3 无爆音无缝拼接算法（`vad_cut` 纯逻辑 + 滤镜规范）
1. **区间合并与前后缓冲**：
   * 对 VAD 输出的 `SpeechSpanMs` 列表按 `padding_ms` 向外扩展（不越界 `[0, duration_ms]`），重叠或间距 `< merge_gap_ms` 的区间合并为连续 `Speech` 段；补全中间空隙为 `Silence` 段。
2. **局部试听切片（`render_audition_clip`）**：
   * 针对用户点击的某段待删 `Silence [s, e]`，取 `[max(0, s - 1000), min(dur, e + 1000)]` 提取极速音频试听切片（含保留边界提示感），使音频播放器无需加载整部大视频即可秒播确认。
3. **无爆音拼接规则**：
   * **禁止 `-c copy` 关键帧切割**。统一基于用户确认的 `keep == true` 区间序列构建精确时间轴重编码滤镜图：
     * 视频流：`trim=start=<s_sec>:end=<e_sec>,setpts=PTS-STARTPTS`
     * 音频流：`atrim=start=<s_sec>:end=<e_sec>,asetpts=PTS-STARTPTS` + 首尾 **`10ms` 微淡入淡出**（若该段时长 `len_ms >= 30`：`afade=t=in:st=0:d=0.010,afade=t=out:st=<(len_ms-10)/1000>:d=0.010`），彻底消除跨零点截断爆音。
     * 通过 `concat=n=<K>:v=1:a=1[v_out][a_out]`（纯音频则 `v=0:a=1`）合流输出。

### 5.4 目标体积压缩计算器（`compress` 纯逻辑规范）
* **预设总字节预算（预留 10% 容器封装与码率波动安全余量）**：
  * `Wechat25MB`：`budget_bytes = 25 * 1024 * 1024 * 0.90`（`23,592,960` bytes）
  * `Social100MB`：`budget_bytes = 100 * 1024 * 1024 * 0.90`（`94,371,840` bytes）
* **码率与自适应分辨率推导（输入：预计输出时长 `out_duration_ms`、源宽高）**：
  1. `total_bps = (budget_bytes * 8 * 1000) / out_duration_ms.max(1000)`
  2. 音频码率：若 `total_bps >= 450_000` 取 `128_000 bps`；若 `250_000..450_000` 取 `96_000 bps`；否则取 `64_000 bps`。
  3. 视频目标码率：`video_bps = total_bps.saturating_sub(audio_bps).max(150_000)`，上限封顶 `8_000_000 bps`（避免短素材产生无意义超大码率）。
  4. **分辨率自适应阶梯（防低码率马赛克，只降不升）**：
     * `video_bps >= 1_800_000` → 保持原分辨率（最高上限 1080p，除非为 `Original`）
     * `900_000 <= video_bps < 1_800_000` → 限制短边 `<= 720p`
     * `450_000 <= video_bps < 900_000` → 限制短边 `<= 540p`
     * `video_bps < 450_000` → 限制短边 `<= 480p`
     * 缩放统一保证偶数像素：`scale='if(gt(iw,ih),-2,min(TARGET_SHORT,iw))':'if(gt(iw,ih),min(TARGET_SHORT,ih),-2)'`。
  5. 若使用 `HardwareFirst`（`h264_mf` / `h264_videotoolbox`）或 `libopenh264`，统一配置 `-b:v <video_bps> -maxrate <video_bps * 1.25> -bufsize <video_bps * 2> -pix_fmt yuv420p -movflags +faststart`。

### 5.5 极简硬字幕烧录规范（`libass` + 内置 OFL 字体）
* `.ass` 头部锁定 `[Script Info]` 分辨率基线 `PlayResX: 1920` / `PlayResY: 1080`（或匹配成片比例），字体名称精确指向随包内置 OFL 中文字体的 Font Family Name，并在 FFmpeg `ass` 滤镜显式传入 `fontsdir=<bundled_fonts_dir>`（注意 Windows 路径盘符冒号与反斜杠按 FFmpeg filtergraph 规范转义）。
* 首版严格限定 2 套样式（`ClassicWhiteOutline`：白字黑描边微阴影；`SoftBoxDark`：深色圆角感半透明底框白字），禁止暴露字号/字体/颜色编辑器。

---

## 6. 错误码体系与 `CancellationToken` 安全取消契约

### 6.1 结构化 `AppError` 契约
```rust
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppError {
    pub code: ErrorCode,
    pub user_message: String, // 面向非专业用户的中文清晰说明与操作建议
    pub detail: String,       // 脱敏后的底层上下文（仅用于日志/排障复制）
    pub retryable: bool,
}
```

| `ErrorCode` | 触发场景 | `retryable` | `user_message` 模板示例 |
| :--- | :--- | :--- | :--- |
| `ENV_BINARY_MISSING` | 内置 Sidecar 或内置字体缺失/无执行权限 | `false` | 软件核心组件缺失或受损，请重新安装 VoxTrim。 |
| `ENV_GPL_VIOLATION` | 自检发现 FFmpeg 含 GPL 组件 | `false` | 检测到不合规的音视频组件构建，已停止运行以保障协议合规。 |
| `MEDIA_NOT_FOUND` | 输入文件不存在或已被移动 | `false` | 找不到原文件，可能已被移动或删除，请重新拖入。 |
| `MEDIA_UNSUPPORTED` | 不支持的后缀或容器格式 | `false` | 暂不支持该文件格式，请使用 MP4、MOV、MKV 或 MP3/M4A/WAV。 |
| `MEDIA_CORRUPTED` | `ffprobe` 解析失败或媒体头损坏 | `false` | 文件已损坏或无法读取媒体信息，请尝试先用播放器修复后重试。 |
| `MEDIA_NO_AUDIO_STREAM` | 尝试切气口/提取字幕但视频无音轨 | `false` | 该视频不包含音频轨道，无法进行气口识别或字幕提取。 |
| `MODEL_MISSING` | 未下载所需的 VAD 或 ASR 模型 | `true` | 尚未准备本地语音识别模型，请先前往“模型与设置”完成下载。 |
| `MODEL_DOWNLOAD_FAILED` | 网络断开或镜像源超时 | `true` | 模型下载中断，已保留已下载进度，请检查网络或切换镜像源重试。 |
| `MODEL_CHECKSUM_MISMATCH` | 下载完成后 SHA256 校验失败 | `true` | 模型文件校验失败，可能下载不完整或源异常，请重新下载。 |
| `INFER_TIMEOUT` | 单次本地或远程推理超过保护阈值 | `true` | 语音识别处理超时，建议关闭其他高负载应用或分段处理后重试。 |
| `INFER_REMOTE_AUTH_FAILED` | 外部 Whisper API 返回 401/403 | `false` | 外部 API 密钥无效或已过期，请在“模型与设置”中重新检查。 |
| `INFER_REMOTE_RATE_LIMIT` | 外部 Whisper API 返回 429 或配额不足 | `true` | 外部 API 请求受限或额度不足，请稍后重试或切换回本地模型。 |
| `ENCODE_FAILED` | 硬件编码及兜底软编均失败 | `true` | 视频压制失败，请尝试切换导出路径或检查磁盘剩余空间。 |
| `TASK_BUSY` | 已有任务运行中时发起新任务 | `true` | 当前已有任务正在处理中，请等待完成或先取消当前任务。 |
| `TASK_CANCELLED` | 用户主动触发取消 | `false` | 任务已取消，临时文件已清理。 |
| `INTERNAL_IO_ERROR` | 磁盘已满、输出目录无写权限等 IO 错误 | `true` | 无法写入输出文件，请检查目标文件夹权限与磁盘剩余空间。 |

### 6.2 `task_runner` 状态机与安全取消时序

```
[Idle] --(start_job)--> [Running] --(正常完成/报错)--> (清理job_dir) --> [Idle]
                            |
                       (cancel_job / CloseRequested)
                            v
                       [Cancelling]
```

**强制取消执行时序（必须按顺序同步/异步收口，严禁跳过第 3 步）**：
1. **锁死前端二次操作**：`task_runner` 原子将状态置为 `Cancelling`，调用 `CancellationToken::cancel()`。
2. **强杀子进程树**：
   * **Windows**：所有通过 `tokio::process::Command` 启动的 `ffmpeg` / `ffprobe` / `sherpa-onnx-*` 进程必须在创建时绑定至 Win32 **Job Object**（配置 `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`）；取消时立即调用 `TerminateJobObject` 并关闭 Job Handle，确保整个子进程树瞬时终止。
   * **macOS**：子进程使用 `pre_exec` 调用 `setpgid(0, 0)` 建立独立进程组；取消时向进程组发送 `killpg(pgid, SIGKILL)`。
3. **等待进程句柄回收（释放 Windows 文件锁）**：对所有在途子进程句柄执行 `wait()`（带 **2000ms** 超时保护），确认操作系统已彻底释放对 `app_cache_dir/jobs/<job_id>/` 下 WAV、Proxy 与未完成 MP4 的文件占锁。
4. **清理作业目录**：执行 `tokio::fs::remove_dir_all(&job_dir)`（若偶发残余锁定，短暂退避重试 2 次后记录告警日志并继续），**严禁留下孤立临时目录**。
5. **复位与通知**：释放单活锁回 `Idle`，发射 `voxtrim://job-cancelled` 事件；若触发源为窗口关闭（`CloseRequested`），在完成步骤 1～4 后再放行应用退出。

---

## 7. 存储隔离、凭据安全与清道夫规范

### 7.1 OS 标准目录布局
* **配置目录 (`app_config_dir`)**：`config.json`（含 `schemaVersion: 1`、`theme`、`reduceTransparency`、`defaultOutputDir`、`preferredMirror`、`defaultAsrEngine`、`defaultModelId`、`remoteApiBaseUrl`、`remoteApiModel`）。
* **数据目录 (`app_data_dir`)**：`models/<model_id>/` 与 `models/.downloads/`。
* **缓存目录 (`app_cache_dir`)**：
  * `jobs/<asset_or_job_id>/`：存放 `preview.mp4`、`audio_16k.wav`、`normalized.mp4`、`subtitles.ass`、`audition_*.wav` 等全部中间产物。
  * **冷启动清道夫**：应用启动初始化阶段扫描 `app_cache_dir/jobs/`，无条件清空历史残留的所有子目录（桌面端单机重启后旧预览与残余中间产物均视为过期垃圾）。
* **日志目录 (`app_log_dir`)**：滚动文本日志（仅记录脱敏后的 `AppError.detail` 与关键里程碑，单文件上限 5 MB 保留最近 3 份）。

### 7.2 密钥与日志脱敏红线
* 外部 Whisper API Key 唯一存储于 `keyring::Entry::new("com.voxtrim.desktop", "remote_whisper_api_key")`。
* 日志器与 `AppError.detail` 构造器必须经过**脱敏过滤器**，自动屏蔽 `Bearer ...` / `sk-...` 等 Authorization Header 与密钥特征字符串。

---

## 8. UI / UX 与视觉实现契约

### 8.1 信息架构（固定 4+1 导航）
* 左侧边栏固定 4 个直达工作流 + 底部设置入口：
  1. **「口播一条龙」**（串联流：切气口 → 出字幕 → 烧录/压缩交付）
  2. **「气口切除」**（独立单点模块）
  3. **「字幕提取」**（独立单点模块）
  4. **「视频瘦身」**（独立单点模块）
  5. 底部：**「模型与设置」**（含模型下载/镜像/校验状态、API Key 安全输入、主题、**「减弱透明效果」**开关）

### 8.2 三步线性流约束
每个工作流内部严格限定为 3 个线性状态视图：
1. **Step 1 · 拖拽入场**：文件拖放/选择区 + 格式校验 + 自动探测/Proxy 准备进度；
2. **Step 2 · 卡片确认 / 参数确认**：
   * 含气口切除时：左侧/上方轻量视频/音频播放器 + 右侧/下方**极简待删片段卡片列表**（支持点击试听前后 1 秒、单个切换保留/恢复、一键全恢复）；
   * 含字幕提取时：极简配置开关（引擎、`.srt`/`.txt` 导出、硬字幕烧录及 2 选 1 默认样式预览图）；
   * 含视频瘦身时：大卡片选择预设（`原画直出` / `< 25 MB 微信直发` / `< 100 MB 社交高清`），实时显示预估体积与分辨率提示；
3. **Step 3 · 一键交付**：选择导出目录 → 悬浮/居中进度状态胶囊（阶段 + 百分比 + ETA + 取消按钮）→ 交付结果页（产出文件体积、耗时、字幕预览与「打开所在文件夹」按钮）。

### 8.3 视觉规范（冷白实底 + 局部 Liquid Glass）
* **冷白实底核心工作区**：主视频预览区、气口卡片列表、字幕预览列表、设置表单主面板必须为**纯实底**（浅色 `#FFFFFF` / `#F8FAFC`，深色 `#181A20` / `#0F1115`），**严禁半透明或毛玻璃遮罩**，保证视频色彩零偏色。
* **Liquid Glass 白名单（仅限外围点缀）**：仅允许在**左侧导航栏容器、拖拽高亮框、底部/悬浮操作及进度胶囊**使用 `backdrop-blur-md` + 1px 微高光描边 + 低透底色。
* **集显降级与可访问性**：设置提供 `reduceTransparency` 开关并同时监听 CSS `@media (prefers-reduced-transparency: reduce)`；任一为真时，全局移除 `backdrop-filter` 并降级为实底表面。

---

## 9. 单元测试与提交门禁要求（DSH 必过清单）

### 9.1 必配 Rust 单元测试清单（无 GUI 依赖纯逻辑）
1. **`media_io`**：`ffprobe` JSON 解析、`r_frame_rate` vs `avg_frame_rate` 分数计算与 >1.5% VFR 判定边界测试、容器/编码兼容性（Proxy 触发条件）矩阵测试。
2. **`vad_cut`**：VAD 区间缓冲扩展（边界夹紧 `[0, duration]`）、短间隔合并（`merge_gap_ms`）、`keep` 状态翻转及 `afade` 滤镜参数（含短片段 `< 30ms` 保护）生成测试。
3. **`subtitle`**：`.srt` 毫秒格式化（`HH:MM:SS,mmm`）、`.txt` 纯文本导出、`.ass` 样式头部及特殊字符/换行转义测试、中文智能断句逻辑测试。
4. **`compress`**：`Wechat25MB` / `Social100MB` 码率预算计算、极端长/短时长防溢出边界、分辨率自适应降档测试。
5. **`config_store` / `secrets` / `error`**：配置反序列化兼容性测试、日志 Bearer/Key 脱敏正则测试、`ffmpeg -version/-codecs` GPL 检测拦截测试。

### 9.2 每次里程碑验收门禁（Gate）
* **Rust 后端**：`cargo clippy --all-targets -- -D warnings` 与 `cargo test` 全量通过（禁止 `.unwrap()` / `.expect()` / `panic!()` / `todo!()`）。
* **TypeScript 前端**：`npx tsc --noEmit` 零报错且 `npm run build`（或对应包管理器生产构建）成功。
* **合规检查**：确认仓库无 GPL 依赖引入，FFmpeg 检查脚本拦截测试通过。
