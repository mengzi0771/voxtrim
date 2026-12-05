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

## 打包声明（已生效）

[`src-tauri/tauri.conf.json`](../tauri.conf.json) 的 `bundle` 段现已声明上述资产：

1. `bundle.externalBin` 已声明四个 Sidecar（路径相对 `src-tauri/`，**不带**三元组、**不带**
   `.exe`）。构建时由 `tauri-build` 按当前目标平台剥掉 `-<triple>` 后缀，复制到
   `target/<profile>/`（与主可执行文件同级）；安装包内同样与主 exe 同级。运行期由
   `app.path().resolve_external_bin()` 解析，**不再**从 Resource 目录向上一级拼接。
2. `bundle.resources` 已声明 `resources/fonts/*` → `fonts/` 与 `binaries/*.dll` → 资源根
   （Windows 上即与主 exe 同目录）。由于 `sherpa-onnx-vad` / `sherpa-onnx-offline`
   硬依赖 `onnxruntime.dll`，该 DLL **必须**与它们处于同一目录。
3. **干净克隆注意事项**：本目录下的可执行体与 DLL 均被 [.gitignore](../../.gitignore)
   拦截，克隆后必须先按上表放入对应文件。否则 `bundle.externalBin` 与
   `bundle.resources` 的 glob 都会匹配不到任何文件，`cargo build` / `cargo test` /
   `pnpm tauri build` 将直接失败——这是预期行为，请勿通过修改配置规避。
