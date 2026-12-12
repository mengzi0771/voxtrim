# VoxTrim

剪掉口播里的气口，提取字幕，再把视频压到指定大小。

VoxTrim 是一个本地优先的桌面工具，面向口播视频、播客和会议录音。它只处理单文件，不做多轨时间线，也不要求注册账号。默认情况下，媒体分析和语音识别都在本机完成；只有下载模型或主动使用远程 Whisper API 时才需要联网。

当前版本为 **v1.0.0**。Windows 安装包已经过实际安装和端到端处理验证；macOS 代码保留了对应实现，但打包与运行尚未验证。

## 可以做什么

### 气口切除

Silero VAD 找出语音与静音区间，把换气、长停顿和空白片段列成卡片。你可以试听删除点前后各 1 秒，单独恢复某一段，也可以一键恢复全部气口。

提供保守、均衡、紧凑三档检测方式。确认后直接导出处理后的视频或音频。

### 字幕提取

本地识别默认使用 SenseVoice，也可切换到 Whisper small。识别结果可以导出为 `.srt` 字幕和 `.txt` 纯文本。

视频导出时可以选择烧录硬字幕，内置「经典白描边」和「柔光暗底框」两种样式。字幕由 libass 渲染，随包的 Noto Sans SC 字体用于避免中文缺字或系统字体差异。

如果本机不适合跑模型，也可以配置 Whisper 兼容 API。API Key 保存在系统凭据库中，不写入配置文件或前端存储。

### 视频瘦身

选择目标体积，应用会根据成片时长计算音视频码率，并按需降低分辨率：

- 原画直出，不重编码；
- `< 25 MB`，用于微信等场景；
- `< 100 MB`，用于社交平台分享。

Windows 优先使用 MediaFoundation `h264_mf`，macOS 优先使用 VideoToolbox。硬件编码不可用时，后端会尝试回退到 OpenH264 纯 CPU 编码。

### 口播一条龙

把切气口、字幕和压缩放进同一个任务。确认片段与导出选项后，后端用一次 FFmpeg 渲染完成裁剪、按需帧率归一化、字幕烧录和压缩，避免每个步骤都重新编码一次。

## 输入格式

| 类型 | 后缀 |
| :--- | :--- |
| 视频 | MP4、MOV、M4V、MKV、WebM |
| 音频 | MP3、M4A、WAV |

导入时会用 FFprobe 检查媒体信息。WebView 不能直接播放的格式会生成预览代理；可变帧率视频只在需要视频导出时进行 CFR 归一化。没有音轨的文件不能用于气口检测或字幕识别。

## 下载与安装

从 [GitHub Releases](https://github.com/mengzi0771/voxtrim/releases) 下载 Windows 安装包：

- NSIS：`VoxTrim_1.0.0_x64-setup.exe`
- MSI：`VoxTrim_1.0.0_x64_en-US.msi`

安装后打开「模型与设置」，按需下载模型。模型不随安装包分发。

| 模型 | 用途 | 清单文件总大小 |
| :--- | :--- | ---: |
| Silero VAD v5 | 语音与静音检测 | 约 2.3 MB |
| SenseVoice 中文增强版 | 默认本地语音识别 | 约 240 MB |
| Whisper Small 多语种兜底 | 可选本地语音识别 | 约 376 MB |

下载支持断点续传、文件大小与 SHA256 校验。主源失败后会尝试自定义镜像或内置的 `hf-mirror.com` 兜底源。

## 从源码运行

需要准备 Node.js、pnpm 10.34.5、Rust 1.92 或更高版本，以及 Tauri v2 所需的平台依赖。

```bash
git clone https://github.com/mengzi0771/voxtrim.git
cd voxtrim
pnpm install
pnpm tauri dev
```

### 先放置外部二进制

干净克隆不能直接构建。FFmpeg、FFprobe、sherpa-onnx 和 ONNX Runtime 文件没有提交到仓库，但 Tauri 配置已经声明了这些资源；缺少文件时，`cargo build`、`cargo test` 和 `pnpm tauri build` 都会失败。

Windows x64 需要把下列文件放进 `src-tauri/binaries/`：

```text
ffmpeg-x86_64-pc-windows-msvc.exe
ffprobe-x86_64-pc-windows-msvc.exe
sherpa-onnx-vad-x86_64-pc-windows-msvc.exe
sherpa-onnx-offline-x86_64-pc-windows-msvc.exe
onnxruntime.dll
onnxruntime_providers_shared.dll
```

macOS 命名规则和合规要求见 [`src-tauri/binaries/README.md`](src-tauri/binaries/README.md)。不要为了让构建通过而删除 `externalBin` 或资源配置。

应用不要求系统全局安装 FFmpeg 或 Python。运行时解析的是随包 Sidecar，不依赖系统 `PATH` 中的同名程序。

### 构建安装包

```bash
pnpm tauri build
```

产物位于 `src-tauri/target/release/bundle/`。

## 常用命令

```bash
pnpm typecheck        # TypeScript 严格类型检查
pnpm build            # 类型检查并构建前端
pnpm check:compliance # 检查 FFmpeg、字体和依赖许可
```

```bash
cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings
cargo test --manifest-path src-tauri/Cargo.toml
```

合规审计还包含两组自测：

```bash
pnpm check:compliance:selftest
pnpm check:compliance:regression
```

前者检查审计规则本身，后者确认违规样本会被拦截。如果终端找不到 `cargo`，请把 `~/.cargo/bin` 加入 `PATH`，或使用其完整路径。

## 代码结构

```text
src/                 React、TypeScript、Zustand 与工作流界面
src-tauri/src/       Rust 后端、任务状态机和媒体处理模块
src-tauri/binaries/  本地构建用 Sidecar，不入库
src-tauri/resources/ 随包字体及其许可文件
scripts/             许可合规审计与端到端清理检查
docs/                产品意图、技术契约和实施记录
```

前端使用 Tauri v2、React 19、TypeScript strict、Tailwind CSS 4 和 Zustand。Rust 后端负责媒体探测、VAD、ASR、压缩、模型下载和任务调度。

VAD 与 ASR 通过 sherpa-onnx CLI 子进程运行，统一使用 ONNX Runtime。任务取消时，Windows 使用 Job Object、Unix 使用进程组终止子进程树；关闭窗口前也会先处理运行中的任务。

## 数据与隐私

Windows 使用以下目录：

| 内容 | 路径 |
| :--- | :--- |
| 配置与模型 | `%APPDATA%\com.voxtrim.desktop\` |
| 作业缓存与日志 | `%LOCALAPPDATA%\com.voxtrim.desktop\` |

配置文件为 `config.json`，模型位于 `models\`，作业缓存位于 `jobs\`。启动时会清理历史作业缓存。

日志写入 `logs\voxtrim.log`，单文件上限 5 MB，保留 3 份归档，写盘前会对常见凭据形式脱敏。远程 Whisper API Key 由 Windows Credential Manager 或 macOS Keychain 保存。

## 卸载前注意

Windows 卸载向导提供「删除应用数据」选项。删除应用数据会同时移除配置、缓存、日志和已经下载的模型。

如果要保留模型，取消该选项，或者先备份：

```text
%APPDATA%\com.voxtrim.desktop\models\
```

## 当前边界

- macOS 的打包路径和安装运行尚未实测。
- OpenH264 回退逻辑有单元测试，但 Windows 硬件编码器真实失败后的回退尚未实测。
- 极短的片头静音可能显示为起止时间相同的零时长卡片，不影响其他片段的保留与删除操作。
- v1.0 聚焦单文件处理，不包含批量队列、多轨时间线、逐字字幕编辑器或云端项目同步。

更完整的设计约束和验收记录见 [`docs/spec.md`](docs/spec.md) 与 [`docs/plan.md`](docs/plan.md)。

## 参与开发

先读 [`AGENTS.md`](AGENTS.md)。它规定了模块边界、技术选型、数据与密钥处理、许可红线，以及提交前必须通过的检查。

文档改动不需要重新构建应用；涉及前端或 Rust 代码时，请运行对应门禁，不要把未实际执行的检查写成已通过。

## 许可

VoxTrim 使用 [MIT License](LICENSE)。

随包的 FFmpeg 为 LGPL 构建，字幕渲染使用 libass，软件编码兜底使用 OpenH264。模型、字体及其他第三方组件的来源和许可见 [`THIRD_PARTY_NOTICES.md`](THIRD_PARTY_NOTICES.md)。
