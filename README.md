# VoxTrim

**本地优先的口播视频气口切除 / 字幕提取 / 视频瘦身桌面工具。**

MIT License · Windows & macOS · Local-First · Tauri v2 + React + Rust

---

## 核心特性

三个单点模块，每个都能独立完成一项任务；也可以串联成「口播一条龙」。

- **气口切除**：Silero VAD 检测语音与静音区间，自动识别口播中的换气停顿与冗余空白并切除；切点前后提供片段卡片，可逐条点击试听、单独保留或恢复，杜绝误剪正常语气停顿。
- **字幕提取**：本地 SenseVoice / Whisper ONNX 离线识别，输出 `.srt` 与纯文本 `.txt`；也可通过内置 ASS 模板 + `libass` 直接烧录硬字幕。
- **视频瘦身**：按目标体积（如 < 25 MB、< 100 MB）与素材时长自适应计算码率与分辨率，编码优先走硬件（Windows MediaFoundation / macOS VideoToolbox），不可用时回退 OpenH264 纯 CPU 编码。

**全程本地推理，不上传素材。** 默认离线运行，无需注册登录，素材与推理结果只落在本机。

---

## 技术栈

| 层级 | 选型 |
| :--- | :--- |
| 桌面壳与前端 | Tauri v2 + React 19 + TypeScript（strict）+ Tailwind CSS 4 + Zustand |
| 后端主控 | Rust 原生后端（任务调度、并发控制、子进程生命周期） |
| 本地 AI 底座 | sherpa-onnx（Silero VAD + SenseVoice / Whisper ONNX），统一走 ONNX Runtime |
| 音视频处理 | 内置 LGPL FFmpeg + libass + OpenH264 |

---

## 开发环境准备

```bash
pnpm install
pnpm typecheck        # tsc --noEmit
pnpm build            # tsc --noEmit && vite build
pnpm check:compliance # 零 GPL 合规审计
pnpm tauri dev        # 开发模式
```

后端门禁（若 `cargo` 不在 PATH 中，需按本机实际把 `~/.cargo/bin` 补进 PATH，或直接使用完整路径）：

```bash
cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings
cargo test --manifest-path src-tauri/Cargo.toml
```

可选门禁：

```bash
pnpm check:compliance:selftest    # 合规审计器自身 17 项规则自检
pnpm check:compliance:regression  # 反向用例回归，违规必须被拦截
```

---

## `src-tauri/binaries/` 资产就位说明（干净克隆必读）

克隆仓库后，**必须先在 [`src-tauri/binaries/README.md`](src-tauri/binaries/README.md) 的指引下放入**以下文件，再执行任何构建：

- `ffmpeg-x86_64-pc-windows-msvc.exe` / `ffprobe-x86_64-pc-windows-msvc.exe`
- `sherpa-onnx-vad-x86_64-pc-windows-msvc.exe` / `sherpa-onnx-offline-x86_64-pc-windows-msvc.exe`
- `onnxruntime.dll` / `onnxruntime_providers_shared.dll`

原因：这些可执行体与动态库体积巨大，已被 [`.gitignore`](.gitignore) 拦截、不入库；而 [`src-tauri/tauri.conf.json`](src-tauri/tauri.conf.json) 的 `bundle.externalBin` 与 `bundle.resources` 已声明它们。glob 匹配不到文件时，`cargo build`、`cargo test`、`pnpm tauri build` 会**直接失败**。

**这是刻意设计，请勿通过修改打包配置来规避。**

---

## 打包

```bash
pnpm tauri build
```

产物位于 `src-tauri/target/release/bundle/`（按 `bundle.targets: "all"` 与当前平台生成对应安装包）。

### 卸载前请注意（Windows）

卸载向导提供「删除应用数据」勾选项，**勾选后会递归删除**下列目录，其中包含已下载的本地模型
（SenseVoice 约 230 MB、Whisper small 约 450 MB，删后需重新下载）：

- `%APPDATA%\com.voxtrim.desktop\`（配置 `config.json` 与 `models\`）
- `%LOCALAPPDATA%\com.voxtrim.desktop\`（`jobs\` 作业缓存与 `logs\` 日志）

**保留模型的正确做法**：卸载时**取消勾选**「删除应用数据」；或在卸载前先把
`%APPDATA%\com.voxtrim.desktop\models\` 整个目录复制到别处，装回后再拷回原位。

---

## 目录结构

```text
src/                 前端源码（React + TypeScript，components / lib / stores / types）
src-tauri/           Rust 后端与 Tauri 配置（命令层、媒体 IO、VAD、字幕、压缩、任务状态机）
src-tauri/binaries/  外部二进制存放目录（FFmpeg / sherpa-onnx / onnxruntime.dll，不入库）
scripts/             构建期门禁脚本（零 GPL 合规审计及其自检、反向回归）
docs/                产品意图、设计契约与阶段任务文档
AGENTS.md            项目工程宪章与开发铁律
.gitignore           忽略大体积二进制、模型权重、临时样本与本地缓存
```

---

## 许可

本项目以 **MIT License** 发布，正文见 [`LICENSE`](LICENSE)。

随包分发的第三方组件（FFmpeg / sherpa-onnx / ONNX Runtime / Noto Sans SC 等）及其许可见 [`THIRD_PARTY_NOTICES.md`](THIRD_PARTY_NOTICES.md)。
