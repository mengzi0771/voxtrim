# 第三方组件与许可声明（`THIRD_PARTY_NOTICES.md`）

## 1. 声明

VoxTrim 自身以 **MIT License** 发布，完整正文见仓库根目录的 [`LICENSE`](LICENSE)。

本文件汇总**随分发包一同提供**的第三方组件及其许可，以及若干**按需下载、不随包分发**的模型权重来源，仅用于履行合规披露义务。本文件**不改变**任何第三方组件原有的许可条款，也不构成法律意见；各组件的最终许可以其上游发布物携带的许可正文为准。

---

## 2. 随包二进制组件

以下组件随安装包一同分发，统一放置在 [`src-tauri/binaries/`](src-tauri/binaries/)（打包后与主程序可执行文件同级）：

| 组件 | 随包文件 | 大小（字节） | 许可 | 用途 |
| :--- | :--- | ---: | :--- | :--- |
| FFmpeg / FFprobe | `ffmpeg-x86_64-pc-windows-msvc.exe`<br>`ffprobe-x86_64-pc-windows-msvc.exe` | 138,398,208<br>138,182,656 | **LGPL v3** | 媒体探测、裁剪与无损拼接、字幕硬烧录、目标体积压制 |
| libass（内建于 FFmpeg） | — | — | **ISC** | ASS/SSA 字幕渲染，支撑硬字幕烧录 |
| OpenH264（内建于 FFmpeg） | — | — | **BSD-2-Clause** | 纯 CPU 软编码兜底（硬件编码不可用时） |
| sherpa-onnx VAD CLI | `sherpa-onnx-vad-x86_64-pc-windows-msvc.exe` | 1,314,304 | **Apache-2.0** | Silero VAD 语音/静音检测，驱动气口切除 |
| sherpa-onnx 离线 ASR CLI | `sherpa-onnx-offline-x86_64-pc-windows-msvc.exe` | 3,572,736 | **Apache-2.0** | SenseVoice / Whisper ONNX 本地语音识别 |
| ONNX Runtime | `onnxruntime.dll`<br>`onnxruntime_providers_shared.dll` | 17,799,168<br>104,960 | **MIT** | 上述两个 sherpa-onnx CLI 的推理运行时 |

### FFmpeg 特别说明

- 本项目分发的 FFmpeg / FFprobe 为 **LGPL v3 构建**（`--enable-version3`），构建标签为 `ffmpeg-n9.1-latest-win64-lgpl-9.1`。
- 该构建**不含任何 GPL 组件**：已显式关闭 `--disable-libx264`、`--disable-libx265`、`--disable-libfdk-aac`、`--disable-libvidstab`，因此不触发 GPL 传染，与本项目的 MIT 许可兼容。
- 依据 **LGPL v3** 关于「允许用户替换（重新链接）被链接库」的要求，FFmpeg / FFprobe 以**独立可执行文件**形态随包提供、由主程序通过子进程调用，用户可自行以兼容构建替换这两个可执行文件；再分发时须同样保留 LGPL v3 义务与本声明。

---

## 3. 随包字体

| 字体 | 随包文件 | 大小（字节） | 许可 |
| :--- | :--- | ---: | :--- |
| Noto Sans SC Bold | `src-tauri/resources/fonts/NotoSansSC-Bold.otf` | 8,543,168 | **SIL Open Font License 1.1** |

- 完整许可正文随包提供，位于 `src-tauri/resources/fonts/OFL.txt`（打包后落入资源目录 `fonts/`）。
- SIL OFL 1.1 允许该字体随软件一同分发、嵌入与再分发，也允许对其做修改后分发；但**不得单独销售字体文件本身**，且修改后的衍生字体不得沿用原保留字体名（Reserved Font Name）。
- 该字体用于 `libass` 硬字幕烧录，以保证 Windows / macOS 上的中文渲染零乱码、零系统字体回退故障。

---

## 4. 按需下载的本地模型（**不随安装包分发**）

以下模型权重**不包含在安装包内**，由用户在首次运行或设置页按需下载，落盘于 Tauri 的应用数据目录；下载过程具备 SHA256 完整性校验与镜像源切换能力。

| 模型 | 许可 | 下载来源 |
| :--- | :--- | :--- |
| `silero-vad-v5` | **MIT** | GitHub Releases 标签 `asr-models`（k2-fsa/sherpa-onnx）与 HuggingFace 仓库 `csukuangfj/vad` |
| `sherpa-onnx-sense-voice-zh-en-ja-ko-yue-int8` | **Apache-2.0** | HuggingFace 仓库 `csukuangfj/sherpa-onnx-sense-voice-zh-en-ja-ko-yue-2024-07-17` |
| `sherpa-onnx-whisper-small` | **MIT**（OpenAI Whisper 权重） | HuggingFace 仓库 `csukuangfj/sherpa-onnx-whisper-small` |

> 说明：`sherpa-onnx-sense-voice-zh-en-ja-ko-yue-int8` 由 FunASR / ModelScope 发布，其上游 `LICENSE` 文件仅含一行指向 FunASR 许可说明的引用（`modelscope/FunASR`），故此处按 Apache-2.0 记录。模型权重由用户自行下载，其使用须遵守上游许可。

---

## 5. Rust 与前端依赖

### 关键 Rust crate（节选）

| crate | 版本 | 许可 |
| :--- | :--- | :--- |
| `tauri` | 2.13.0 | Apache-2.0 OR MIT |
| `reqwest` | 0.13.5 | MIT OR Apache-2.0 |
| `tokio` | 1.54.1 | MIT |
| `keyring` | 3.6.3 | MIT OR Apache-2.0 |
| `serde` | 1.0.229 | MIT OR Apache-2.0 |
| `sha2` | 0.11.3 | MIT OR Apache-2.0 |

以上版本与许可字段均取自 `cargo metadata` 的实际输出。

### 汇总口径

- 后端共 **459 个** Rust 依赖包，其中**无 GPL / AGPL / SSPL** 组件；由 `pnpm check:compliance` 在构建期强制校验，该脚本对 SPDX `OR` 表达式采用「**全部分支都具传染性**才算违规」的判定口径，避免把 `MIT OR Apache-2.0` 这类双许可误判为传染性许可，同时对 `AND` 表达式按「任一分支具传染性即违规」从严判定。
- 前端共 **18 个直接依赖**（8 个 `dependencies` + 10 个 `devDependencies`），由同一脚本逐包读取 `node_modules/<dep>/package.json` 的 `license` 字段完成判定，实测 **18/18 已判定、0 个 GPL / AGPL / SSPL**。
- 本项目**不使用** `sherpa-rs` / `sherpa-onnx-sys` / `onnxruntime` 等 Rust crate：VAD 与 ASR 一律通过 CLI 子进程调用，故不存在 Rust 层面的链接许可见证问题；ONNX Runtime 的 MIT 许可按上表随包 DLL 单独覆盖。
- 本文件仅列出关键项；全量依赖许可清单以 `pnpm check:compliance` 的构建期程序化校验结果为准。

---

## 6. 合规验证入口

| 命令 | 含义 |
| :--- | :--- |
| `pnpm check:compliance` | 构建期合规审计：校验 FFmpeg / FFprobe 组件清单（拦截 GPL 组件）、内置字体及其 OFL 正文是否就位，以及 Rust 与 Node 依赖的许可字段 |
| `pnpm check:compliance:selftest` | 审计器自身的解析规则自检（共 17 项规则），验证许可表达式解析与判定逻辑正确 |
| `pnpm check:compliance:regression` | 反向用例回归：注入违规样本，确认审计器必须将其拦截（违规不得漏放行） |

---

## 7. 联系方式与勘误

若发现本文件遗漏了随包分发的第三方组件、或所列许可与实际分发包不符，请通过项目仓库 Issue 反馈；由于当前仓库尚未配置远端地址，此处不提供具体链接。核实后会在后续版本中修正本文件与相关门禁脚本。
