# VoxTrim 待办事项（TODO）

> 记录已知问题与后续待处理项，供统筹端排期。新条目请在末尾追加。

## 已知问题 / 待修复

## 跨任务技术债（M2 阶段登记，M3 前统筹处理）

- **[M3 前处理] `src-tauri/src/media_io.rs` `cfr_args` 的 `#[allow(dead_code)]` 已失效**
  - `vad_cut.rs` 与 `compress.rs` 均已在调用该函数，属性不再需要；清理一行即可，随下一个 Rust 任务顺手处理。
- **[M3-01 串联前处理] 三份私有 FFmpeg 胶水函数需抽公共模块**
  - `vad_cut.rs` / `subtitle.rs` / `compress.rs` 各自私有一份 `run_managed_ffmpeg` / `encoder_candidates` / `path_arg`，当前按「同模式各自实现」保留；`M3-01` 一条龙串联前抽为公共模块，避免第四份复制。
- **[M3-01 前处理] `src/App.tsx` 任务事件未做 `jobId` 匹配**
  - `onJobFinished` / `onJobFailed` / `onJobCancelled` 三个订阅回调直接写入 store，仅 `onJobProgress` 做了 `jobId` 匹配。后端单活任务下不会串扰，一条龙串联前补齐以防多阶段事件误写。
- **[文档维护] `docs/spec.md` §4.3-B `sherpa-onnx` CLI 示例 flags 与实际不符**
  - 登记于 `M2-04`：真实 CLI 无 `--output`（结果走 stdout JSON），实际开关为 `--sense-voice-use-itn` / `--sense-voice-language`，Whisper 需 `--whisper-encoder` + `--whisper-decoder` 双文件。代码已按真实 CLI 实现，文档待同步修正。

## 手工复核项（需 `pnpm tauri dev` 下人工确认）

- **[M2-06c] 骨架移除与 VAD 错误反馈**
  - 确认「气口切除 / 字幕提取 / 视频瘦身」三个入口右侧不再显示三张占位骨架卡片；「口播一条龙」仍保留骨架。
  - 触发 `detect_vad_segments` 失败（如临时改名 VAD 模型目录或使用无音轨样本）后，气口面板显示红字错误与「重试」按钮，点击重试进入加载态。
  - **验证完毕务必确认 VAD 模型目录已恢复原状。**
- **[M2-06a] asset 协议与目录选择框**
  - DevTools 中 `convertFileSrc(<已放行路径>)` 能加载本地媒体；invoke `pick_output_dir` 弹出原生目录框，取消返回 `null`，期间 UI 不卡顿。
