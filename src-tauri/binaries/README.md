# `src-tauri/binaries/` —— 外部二进制 Sidecar 存放目录（内容不入库）

本目录用于在**开发期**存放 Tauri v2 `externalBin` 规范命名的外部可执行文件。
按 [AGENTS.md](../../AGENTS.md) 第 5 节与 [docs/plan.md](../../docs/plan.md) `M0-01` 约定，
本目录下除本说明文件外的一切可执行体与动态库均被 [.gitignore](../../.gitignore) 拦截，
**严禁提交至 Git**。

## 命名规范（Tauri v2 三元组后缀）

| 工具 | Windows (x64) | macOS (Apple Silicon) | macOS (Intel) |
| :--- | :--- | :--- | :--- |
| FFmpeg | `ffmpeg-x86_64-pc-windows-msvc.exe` | `ffmpeg-aarch64-apple-darwin` | `ffmpeg-x86_64-apple-darwin` |
| FFprobe | `ffprobe-x86_64-pc-windows-msvc.exe` | `ffprobe-aarch64-apple-darwin` | `ffprobe-x86_64-apple-darwin` |
| Silero VAD | `sherpa-onnx-vad-x86_64-pc-windows-msvc.exe` | `sherpa-onnx-vad-aarch64-apple-darwin` | — |
| ASR 推理 | `sherpa-onnx-offline-x86_64-pc-windows-msvc.exe` | `sherpa-onnx-offline-aarch64-apple-darwin` | — |

## 合规红线

- FFmpeg / FFprobe **必须**为纯 LGPL 构建：严禁 `--enable-gpl`、`--enable-nonfree`、
  `libx264`、`libx265`、`libfdk_aac`、`vidstab`；必须包含 `libass`（ISC）与
  `libopenh264`（BSD）。
- 上述二进制由 `M1-03` 的 `check_environment` 在运行期自检，由 `M4-01` 的
  `pnpm check:compliance` 在构建期扫描。

> 注意：`bundle.externalBin` 声明将在 `M4-03` Release 收口时写入
> [`src-tauri/tauri.conf.json`](../tauri.conf.json)。在 `M0-01` 资产就位前
> 提前声明会导致 `tauri build` 因找不到文件而失败，故当前刻意留空。
