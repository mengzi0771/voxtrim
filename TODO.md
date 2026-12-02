# VoxTrim 待办事项（TODO）

> 记录已知问题与后续待处理项，供统筹端排期。新条目请在末尾追加。

## 已知问题 / 待修复

- **[待修复 / M3 前处理] `src-tauri/src/env_check.rs` GPL 自检误报**
  - **现象与根因**：`env_check.rs`（约 47 行 `GPL_MARKERS` 与 64-69 行 `has_gpl_violation()`）对 `ffmpeg -version` 的 `configuration` 输出做裸子串匹配，导致本机合规参数 `--disable-libx264 --disable-libx265 --disable-libvidstab` 误命中 `libx264` / `libx265` / `vidstab`，错误置 `gpl_violation = true` 并阻断 M3 音视频导出（不影响本地预览播放）。
  - **修复方案**：单开原子任务，仅修改 `src-tauri/src/env_check.rs` 及其单元测试，改为精准匹配 `--enable-gpl` / `--enable-nonfree`（或解析 `configuration:` 后的 `--enable-*` token），避免匹配 `--disable-*` 参数。
