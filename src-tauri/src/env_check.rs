//! 启动/运行期环境合规自检（`check_environment` 的实现）。
//!
//! 严格对齐 `docs/spec.md` 第 4.1 节（Sidecar 查找与防污染）与第 4.2 节
//! （LGPL 合规自检、`libass`/`libopenh264` 能力校验与硬件编码探测）。
//!
//! # 设计要点
//!
//! * **严禁回退系统 `PATH`**：所有二进制均通过绝对路径解析（开发期
//!   `CARGO_MANIFEST_DIR/binaries/`，生产期 Tauri Resource 目录），
//!   绝不出现无绝对路径的 `Command::new("ffmpeg")`。
//! * **自检永不用 `Err` 表达「环境不完整」**：缺件、超时、命令失败一律
//!   收敛为 [`EnvironmentReport`] 中的布尔标志与 `issues` 文案，
//!   仅在 Tauri 路径 API 本身故障时才返回 `Err`，保证前端能展示引导而非崩溃。
//! * **纯文本解析与子进程执行分离**：GPL/`libass`/`libopenh264` 判定均抽为
//!   私有纯函数，便于单元测试覆盖而不依赖真实 `ffmpeg`。

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tauri::path::BaseDirectory;
use tauri::{AppHandle, Manager};
use tokio::process::Command;

use crate::domain::EnvironmentReport;
use crate::error::{AppError, ErrorCode};

/// 整个自检的总超时。
const TOTAL_TIMEOUT: Duration = Duration::from_secs(30);

/// 硬件编码器探测子步骤超时（1 帧空流，正常应在数十毫秒内返回）。
const HW_PROBE_TIMEOUT: Duration = Duration::from_millis(500);

/// 单个二进制查询命令（`-version` / `-filters` / `-codecs`）的超时。
const QUERY_TIMEOUT: Duration = Duration::from_secs(10);

/// 内置 `ffmpeg` 逻辑名。
pub(crate) const BIN_FFMPEG: &str = "ffmpeg";
/// 内置 `ffprobe` 逻辑名。
pub(crate) const BIN_FFPROBE: &str = "ffprobe";
/// `sherpa-onnx` VAD CLI 逻辑名。
const BIN_VAD: &str = "sherpa-onnx-vad";
/// `sherpa-onnx` 离线 ASR CLI 逻辑名。
const BIN_ASR: &str = "sherpa-onnx-offline";

/// GPL 传染性全局开关（精确 token，大小写不敏感）。
const GPL_FLAG_TOKENS: [&str; 2] = ["--enable-gpl", "--enable-nonfree"];

/// GPL 传染性组件开关（须带 `--enable-` 前缀精确匹配，`--disable-*` 不命中）。
const GPL_COMPONENT_FLAGS: [&str; 4] = [
    "--enable-libx264",
    "--enable-libx265",
    "--enable-libfdk_aac",
    "--enable-libvidstab",
];

// ---------------------------------------------------------------------------
// 纯文本解析函数（单元测试直接覆盖，不启动任何子进程）
// ---------------------------------------------------------------------------

/// 判定 `ffmpeg -version` 输出是否含 GPL 传染组件。
///
/// 按 `configuration:` 行的空白分词做**精确** token 匹配（大小写不敏感，
/// 先去除 token 首尾的单/双引号）：仅当 token 精确等于 `--enable-gpl`、
/// `--enable-nonfree` 或 `--enable-lib{x264,x265,fdk_aac,vidstab}` 之一时判违规。
/// 因此 `--disable-libx264`、`--enable-libx264dec`、`--prefix=/opt/vidstab`
/// 等含子串的 token 一律不命中。
///
/// 防守兜底：若输出中**不存在** `configuration:` 行，则对全文所有 token 应用
/// 同一精确规则（宁可多报不可漏报，防止 ffmpeg 输出格式变化后 GPL 构建静默放行）。
#[must_use]
fn has_gpl_violation(ffmpeg_version_output: &str) -> bool {
    /// 在给定文本的空白分词上应用精确匹配规则。
    fn text_has_gpl_token(text: &str) -> bool {
        text.split_whitespace().any(|token| {
            let token = token
                .trim_matches(|c| c == '"' || c == '\'')
                .to_ascii_lowercase();
            GPL_FLAG_TOKENS.contains(&token.as_str())
                || GPL_COMPONENT_FLAGS.contains(&token.as_str())
        })
    }

    let configuration_line = ffmpeg_version_output.lines().find_map(|line| {
        let trimmed = line.trim_start();
        if trimmed.to_ascii_lowercase().starts_with("configuration:") {
            // "configuration:" 为纯 ASCII，按字节长度截取不受大小写影响。
            Some(&trimmed["configuration:".len()..])
        } else {
            None
        }
    });

    match configuration_line {
        Some(rest) => text_has_gpl_token(rest),
        None => text_has_gpl_token(ffmpeg_version_output),
    }
}

/// 判定 `ffmpeg -filters` 输出是否包含 `ass` 滤镜（即内置 `libass`）。
///
/// 使用按行分词比对而非裸子串匹配：避免 `pass`、`assessment` 等
/// 含 `ass` 子串的滤镜名造成误判。
#[must_use]
fn has_libass(ffmpeg_filters_output: &str) -> bool {
    output_has_token(ffmpeg_filters_output, "ass")
}

/// 判定 `ffmpeg -codecs` 输出是否包含 `libopenh264` 编码器。
#[must_use]
fn has_openh264(ffmpeg_codecs_output: &str) -> bool {
    let lower = ffmpeg_codecs_output.to_ascii_lowercase();
    lower.contains("libopenh264")
}

/// 在命令输出中按「空白分词」查找完整令牌。
///
/// 逐行、按空白切分后做**精确相等**比较，避免子串误命中。
fn output_has_token(output: &str, token: &str) -> bool {
    output
        .lines()
        .flat_map(|line| line.split_whitespace())
        .any(|word| word == token)
}

// ---------------------------------------------------------------------------
// 目标三元组与路径解析
// ---------------------------------------------------------------------------

/// 拼出当前编译目标的三元组（与 Tauri `externalBin` 命名规范一致）。
///
/// 支持项目锁定的三个平台：`x86_64-pc-windows-msvc` /
/// `aarch64-apple-darwin` / `x86_64-apple-darwin`。
/// 其余平台返回 `None`，由调用方记录为「未支持的平台」问题。
#[must_use]
fn target_triple() -> Option<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => Some("x86_64-pc-windows-msvc"),
        ("macos", "aarch64") => Some("aarch64-apple-darwin"),
        ("macos", "x86_64") => Some("x86_64-apple-darwin"),
        _ => None,
    }
}

/// 为逻辑名附加平台可执行后缀与三元组，得到 `externalBin` 风格文件名。
fn binary_file_name(logical_name: &str, triple: &str) -> String {
    if cfg!(windows) {
        format!("{logical_name}-{triple}.exe")
    } else {
        format!("{logical_name}-{triple}")
    }
}

/// 解析开发期二进制绝对路径：`CARGO_MANIFEST_DIR/binaries/<name>-<triple>[.exe]`。
#[must_use]
fn dev_binary_path(logical_name: &str, triple: &str) -> Option<PathBuf> {
    let manifest_dir = std::env::var_os("CARGO_MANIFEST_DIR")?;
    Some(
        PathBuf::from(manifest_dir)
            .join("binaries")
            .join(binary_file_name(logical_name, triple)),
    )
}

/// 解析生产期二进制绝对路径：Tauri Resource 目录下的 `binaries/`。
///
/// Tauri v2 的 `externalBin` 在安装包中与主可执行文件同级，
/// 因此从 Resource 目录向上一级拼出 `binaries/<name>-<triple>[.exe]`。
fn prod_binary_path(app: &AppHandle, logical_name: &str, triple: &str) -> Option<PathBuf> {
    let relative = PathBuf::from("..")
        .join("binaries")
        .join(binary_file_name(logical_name, triple));
    app.path().resolve(relative, BaseDirectory::Resource).ok()
}

/// 按「开发期优先、生产期兜底」的顺序解析 Sidecar 绝对路径。
///
/// 返回实际存在的第一个候选；均不存在时返回 `None`（**绝不**回退系统 `PATH`）。
#[must_use]
fn resolve_binary(app: &AppHandle, logical_name: &str, triple: &str) -> Option<PathBuf> {
    let dev = dev_binary_path(logical_name, triple).filter(|path| path.is_file());
    if dev.is_some() {
        return dev;
    }
    prod_binary_path(app, logical_name, triple).filter(|path| path.is_file())
}

/// 解析内置 Sidecar 的绝对路径，供 `media_io` 等模块复用同一套查找口径。
///
/// 与 [`resolve_binary`] 完全同源：**严禁**任何调用方另造路径规则或回退到
/// 系统 `PATH`（`docs/spec.md` 第 4.1 节）。
///
/// # Errors
///
/// * 当前平台不在支持的三元组列表内 → [`ErrorCode::EnvBinaryMissing`]；
/// * 开发期与生产期候选均不存在 → [`ErrorCode::EnvBinaryMissing`]。
pub(crate) fn resolve_sidecar(app: &AppHandle, logical_name: &str) -> Result<PathBuf, AppError> {
    let triple = target_triple().ok_or_else(|| {
        AppError::new(
            ErrorCode::EnvBinaryMissing,
            format!(
                "当前平台（{}/{}）不受支持，无法定位内置组件 {logical_name}",
                std::env::consts::OS,
                std::env::consts::ARCH
            ),
        )
    })?;

    resolve_binary(app, logical_name, triple).ok_or_else(|| {
        AppError::new(
            ErrorCode::EnvBinaryMissing,
            format!("缺少内置组件 {logical_name}（目标三元组 {triple}），请重新安装 VoxTrim"),
        )
    })
}

/// 解析内置字体目录：开发期 `CARGO_MANIFEST_DIR/resources/fonts`，
/// 生产期 Tauri Resource 下的 `fonts/`。
fn resolve_fonts_dir(app: &AppHandle) -> Option<PathBuf> {
    if let Some(manifest_dir) = std::env::var_os("CARGO_MANIFEST_DIR") {
        let dev = PathBuf::from(manifest_dir).join("resources").join("fonts");
        if dev.is_dir() {
            return Some(dev);
        }
    }
    app.path()
        .resolve("fonts", BaseDirectory::Resource)
        .ok()
        .filter(|path| path.is_dir())
}

/// 检查字体目录下是否至少存在一个 `.otf` / `.ttf` 文件。
#[must_use]
fn has_bundled_font(fonts_dir: Option<&Path>) -> bool {
    let Some(dir) = fonts_dir else {
        return false;
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    entries.filter_map(Result::ok).any(|entry| {
        let path = entry.path();
        matches!(
            path.extension()
                .and_then(|ext| ext.to_str())
                .map(str::to_ascii_lowercase)
                .as_deref(),
            Some("otf" | "ttf")
        )
    })
}

/// 检查路径是否具备可执行权限。
///
/// Windows 无 POSIX 权限位概念，只要文件存在即视为可执行；
/// macOS/Linux 通过 `PermissionsExt` 检查任一执行位。
#[must_use]
fn is_executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if !path.is_file() {
            return false;
        }
        match std::fs::metadata(path) {
            Ok(metadata) => metadata.permissions().mode() & 0o111 != 0,
            Err(_) => false,
        }
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

// ---------------------------------------------------------------------------
// 子进程执行
// ---------------------------------------------------------------------------

/// 执行一次带超时的查询命令，返回合并后的 stdout 文本。
///
/// 统一注入 `.stdout(piped())` 与 `.stderr(null())`：
/// `ffmpeg` 的 `-version` / `-filters` / `-codecs` 均输出到 stdout，
/// 屏蔽 stderr 可避免噪音污染与潜在的凭据泄露。
async fn run_capture(program: &Path, args: &[&str], timeout: Duration) -> Option<String> {
    let mut command = Command::new(program);
    command
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .stdin(Stdio::null());

    let output = match tokio::time::timeout(timeout, command.output()).await {
        Ok(Ok(output)) => output,
        // 超时、启动失败或非零退出均视为「查询失败」
        _ => return None,
    };

    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// 探测指定硬件编码器是否可用（1 帧空流编码到 null 输出）。
async fn probe_hw_encoder(ffmpeg: &Path, encoder: &str) -> bool {
    let mut command = Command::new(ffmpeg);
    command
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=black:s=128x128:d=0.1",
            "-c:v",
            encoder,
            "-f",
            "null",
            "-",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .stdin(Stdio::null());

    matches!(
        tokio::time::timeout(HW_PROBE_TIMEOUT, command.status()).await,
        Ok(Ok(status)) if status.success()
    )
}

/// 当前平台应优先尝试的硬件编码器名称。
#[must_use]
pub(crate) fn preferred_hw_encoder() -> Option<&'static str> {
    if cfg!(windows) {
        Some("h264_mf")
    } else if cfg!(target_os = "macos") {
        Some("h264_videotoolbox")
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// 主入口
// ---------------------------------------------------------------------------

/// 执行完整环境自检。
///
/// 除 Tauri 路径 API 本身不可用外，**始终返回 `Ok`**：缺件与探测失败
/// 通过 [`EnvironmentReport`] 的布尔字段与 `issues` 表达。
///
/// # Errors
///
/// 当前实现不在常规探测路径上返回错误；保留 `Result` 以便后续接入
/// 需要硬失败的自检项（如 Tauri 路径解析失败）。
pub async fn check_environment(app: &AppHandle) -> Result<EnvironmentReport, AppError> {
    let mut report = EnvironmentReport {
        ffmpeg_ready: false,
        ffprobe_ready: false,
        gpl_violation: false,
        libass_ready: false,
        openh264_ready: false,
        bundled_font_ready: false,
        hw_encoder: None,
        vad_binary_ready: false,
        asr_binary_ready: false,
        issues: Vec::new(),
    };

    let Some(triple) = target_triple() else {
        report.issues.push(format!(
            "当前平台（{}/{}）不受支持，无法定位内置组件。",
            std::env::consts::OS,
            std::env::consts::ARCH
        ));
        return Ok(report);
    };

    // ---- Sidecar 存在性与可执行性 ----
    let ffmpeg_path = resolve_binary(app, BIN_FFMPEG, triple);
    let ffprobe_path = resolve_binary(app, BIN_FFPROBE, triple);
    let vad_path = resolve_binary(app, BIN_VAD, triple);
    let asr_path = resolve_binary(app, BIN_ASR, triple);

    match &ffmpeg_path {
        Some(path) if is_executable(path) => report.ffmpeg_ready = true,
        Some(_) => report
            .issues
            .push("内置 ffmpeg 缺少执行权限，请重新安装 VoxTrim。".to_string()),
        None => report
            .issues
            .push("缺少内置 ffmpeg 组件，请重新安装 VoxTrim。".to_string()),
    }

    match &ffprobe_path {
        Some(path) if is_executable(path) => report.ffprobe_ready = true,
        Some(_) => report
            .issues
            .push("内置 ffprobe 缺少执行权限，请重新安装 VoxTrim。".to_string()),
        None => report
            .issues
            .push("缺少内置 ffprobe 组件，请重新安装 VoxTrim。".to_string()),
    }

    report.vad_binary_ready = vad_path.as_deref().is_some_and(is_executable);
    if !report.vad_binary_ready {
        report
            .issues
            .push("缺少内置语音活动检测组件，气口切除功能不可用。".to_string());
    }

    report.asr_binary_ready = asr_path.as_deref().is_some_and(is_executable);
    if !report.asr_binary_ready {
        report
            .issues
            .push("缺少内置语音识别组件，字幕提取功能不可用。".to_string());
    }

    // ---- 内置字体 ----
    let fonts_dir = resolve_fonts_dir(app);
    report.bundled_font_ready = has_bundled_font(fonts_dir.as_deref());
    if !report.bundled_font_ready {
        report
            .issues
            .push("缺少内置中文字体，硬字幕烧录可能出现乱码。".to_string());
    }

    // ---- ffmpeg 能力与许可探测（仅在 ffmpeg 可用时进行）----
    if report.ffmpeg_ready {
        if let Some(ffmpeg) = ffmpeg_path.as_deref() {
            let probe = async {
                let version =
                    run_capture(ffmpeg, &["-hide_banner", "-version"], QUERY_TIMEOUT).await;
                let filters =
                    run_capture(ffmpeg, &["-hide_banner", "-filters"], QUERY_TIMEOUT).await;
                let codecs = run_capture(ffmpeg, &["-hide_banner", "-codecs"], QUERY_TIMEOUT).await;
                (version, filters, codecs)
            };

            match tokio::time::timeout(TOTAL_TIMEOUT, probe).await {
                Ok((version, filters, codecs)) => {
                    match version {
                        Some(text) => {
                            if has_gpl_violation(&text) {
                                report.gpl_violation = true;
                                report.issues.push(
                                    "检测到不合规的音视频组件构建（GPL 组件），已停止音视频导出。"
                                        .to_string(),
                                );
                            }
                        }
                        None => report
                            .issues
                            .push("无法读取内置 ffmpeg 版本信息，组件可能已损坏。".to_string()),
                    }

                    match filters {
                        Some(text) => {
                            report.libass_ready = has_libass(&text);
                            if !report.libass_ready {
                                report.issues.push(
                                    "内置 ffmpeg 缺少 libass，硬字幕烧录不可用。".to_string(),
                                );
                            }
                        }
                        None => report
                            .issues
                            .push("无法读取内置 ffmpeg 滤镜列表。".to_string()),
                    }

                    match codecs {
                        Some(text) => {
                            report.openh264_ready = has_openh264(&text);
                            if !report.openh264_ready {
                                report.issues.push(
                                    "内置 ffmpeg 缺少 libopenh264 软编兜底，部分设备可能无法导出。"
                                        .to_string(),
                                );
                            }
                        }
                        None => report
                            .issues
                            .push("无法读取内置 ffmpeg 编解码器列表。".to_string()),
                    }

                    // ---- 硬件编码器探测（静默降级，不写入 issues）----
                    if let Some(encoder) = preferred_hw_encoder() {
                        if probe_hw_encoder(ffmpeg, encoder).await {
                            report.hw_encoder = Some(encoder.to_string());
                        }
                    }
                }
                Err(_) => report
                    .issues
                    .push("ffmpeg 自检超时，已跳过能力探测。".to_string()),
            }
        }
    }

    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 一份典型的合规 LGPL 构建输出（不含任何 GPL 标记）。
    const LGPL_VERSION_OUTPUT: &str = "\
ffmpeg version 7.0.2 Copyright (c) 2000-2024 the FFmpeg developers
built with gcc 13.2.0 (GCC)
configuration: --prefix=/usr/local --enable-shared --enable-libass --enable-libopenh264 \
--enable-libfreetype --disable-doc
libavutil      59.  8.100 / 59.  8.100
libavcodec     61.  3.100 / 61.  3.100
libavformat    61.  1.100 / 61.  1.100
libswscale      8.  1.100 /  8.  1.100
";

    #[test]
    fn lgpl_build_is_not_flagged_as_violation() {
        assert!(
            !has_gpl_violation(LGPL_VERSION_OUTPUT),
            "纯 LGPL 构建不得判定为违规"
        );
    }

    #[test]
    fn enable_gpl_is_detected() {
        let output = "configuration: --prefix=/usr --enable-gpl --enable-libass";
        assert!(has_gpl_violation(output), "含 --enable-gpl 必须判定违规");
    }

    #[test]
    fn enable_nonfree_is_detected() {
        let output = "configuration: --prefix=/usr --enable-nonfree --enable-libass";
        assert!(
            has_gpl_violation(output),
            "含 --enable-nonfree 必须判定违规"
        );
    }

    #[test]
    fn each_gpl_component_is_detected() {
        for component in ["libx264", "libx265", "libfdk_aac", "libvidstab"] {
            let output = format!("configuration: --enable-libass --enable-{component}");
            assert!(
                has_gpl_violation(&output),
                "含 {component} 必须判定为 GPL 违规"
            );
        }
    }

    #[test]
    fn gpl_detection_is_case_insensitive() {
        assert!(has_gpl_violation("configuration: --ENABLE-GPL"));
        assert!(has_gpl_violation("configuration: --enable-LIBX264"));
        assert!(has_gpl_violation("configuration: --ENABLE-LIBVIDSTAB"));
    }

    #[test]
    fn disable_flags_do_not_trigger_violation() {
        let output = "configuration: --enable-libass --disable-libx264 --disable-libx265 \
--disable-libvidstab --disable-libfdk_aac --disable-nonfree";
        assert!(
            !has_gpl_violation(output),
            "所有 --disable-* 参数均不得判定为 GPL 违规"
        );
    }

    #[test]
    fn substring_inside_other_tokens_is_ignored() {
        let output = "configuration: --enable-libx264dec --prefix=/opt/vidstab";
        assert!(
            !has_gpl_violation(output),
            "非精确 token 的 libx264/vidstab 子串不得命中"
        );
    }

    #[test]
    fn missing_configuration_line_falls_back_to_full_text_scan() {
        assert!(
            has_gpl_violation("--enable-gpl"),
            "无 configuration 行时全文扫描应命中 --enable-gpl"
        );
        assert!(
            !has_gpl_violation("libx264 --disable-libx265"),
            "无 configuration 行且无 enable token 时不得命中"
        );
    }

    #[test]
    fn real_lgpl_sidecar_configuration_is_not_flagged() {
        let Some(triple) = target_triple() else {
            return;
        };
        let Some(path) = dev_binary_path(BIN_FFMPEG, triple) else {
            return;
        };
        if !path.is_file() {
            // 无内置 sidecar 时跳过，避免在其他平台/精简环境误报失败。
            return;
        }
        let Ok(output) = std::process::Command::new(&path)
            .args(["-hide_banner", "-version"])
            .output()
        else {
            return;
        };
        let stdout = String::from_utf8_lossy(&output.stdout);
        let Some(configuration_line) = stdout
            .lines()
            .find(|line| line.trim_start().to_ascii_lowercase().starts_with("configuration:"))
        else {
            return;
        };
        assert!(
            !has_gpl_violation(configuration_line),
            "本机合规 LGPL sidecar 的 configuration 不得判定为 GPL 违规"
        );
    }

    #[test]
    fn filters_output_with_ass_is_detected() {
        let output = "\
Filters:
  T.. = Timeline support
  ... ass              VV->V      Render ASS subtitles libass
  ... atempo           A->A       Adjust audio tempo.
";
        assert!(has_libass(output), "包含 ass 滤镜应判定 libass 可用");
    }

    #[test]
    fn filters_output_without_ass_is_not_detected() {
        let output = "\
Filters:
  ... atempo           A->A       Adjust audio tempo.
  ... volume            A->A       Change input volume.
";
        assert!(!has_libass(output), "不含 ass 滤镜应判定 libass 不可用");
    }

    #[test]
    fn filters_parser_ignores_substring_false_positives() {
        // 这些词都含 "ass" 子串，但都不是 ass 滤镜本身
        let output = "\
Filters:
  ... pass              V->V       Pass through.
  ... assessment        A->A       Not a real filter.
  ... bypass            V->V       Bypass.
";
        assert!(
            !has_libass(output),
            "不得因 pass/bypass 等子串误判 libass 可用"
        );
    }

    #[test]
    fn codecs_output_with_libopenh264_is_detected() {
        let output = "\
Codecs:
 V....D libopenh264          OpenH264 H.264 / AVC / MPEG-4 AVC / MPEG-4 part 10 (codec h264)
 V..... h264_mf              MediaFoundation H264 encoder (codec h264)
";
        assert!(has_openh264(output), "包含 libopenh264 应判定可用");
    }

    #[test]
    fn codecs_output_without_libopenh264_is_not_detected() {
        let output = "\
Codecs:
 V..... h264_mf              MediaFoundation H264 encoder (codec h264)
";
        assert!(!has_openh264(output), "不含 libopenh264 应判定不可用");
    }

    #[test]
    fn codecs_detection_is_case_insensitive() {
        assert!(has_openh264("V....D LIBOPENH264 OpenH264"));
    }

    #[test]
    fn target_triple_matches_known_platforms() {
        // 当前测试运行于 Windows x86_64，应解析出 msvc 三元组
        #[cfg(all(windows, target_arch = "x86_64"))]
        assert_eq!(target_triple(), Some("x86_64-pc-windows-msvc"));

        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        assert_eq!(target_triple(), Some("aarch64-apple-darwin"));

        #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
        assert_eq!(target_triple(), Some("x86_64-apple-darwin"));
    }

    #[test]
    fn binary_file_name_appends_platform_suffix() {
        let name = binary_file_name("ffmpeg", "x86_64-pc-windows-msvc");
        if cfg!(windows) {
            assert_eq!(name, "ffmpeg-x86_64-pc-windows-msvc.exe");
        } else {
            assert_eq!(name, "ffmpeg-x86_64-pc-windows-msvc");
        }
    }

    #[test]
    fn has_bundled_font_returns_false_for_missing_dir() {
        assert!(!has_bundled_font(None));
        assert!(!has_bundled_font(Some(Path::new(
            "this/dir/does/not/exist"
        ))));
    }

    #[test]
    fn has_bundled_font_ignores_non_font_files() {
        let dir = std::env::temp_dir().join(format!(
            "voxtrim-font-probe-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|elapsed| elapsed.as_nanos())
                .unwrap_or_default()
        ));
        // 受限沙箱下 TEMP 可能不可写，写入失败则跳过该断言而非误报失败
        if std::fs::create_dir_all(&dir).is_err() {
            return;
        }

        let result = (|| {
            std::fs::write(dir.join("README.md"), b"not a font").ok()?;
            assert!(
                !has_bundled_font(Some(&dir)),
                "仅含非字体文件时应判定缺少字体"
            );

            std::fs::write(dir.join("NotoSansSC-Bold.otf"), b"font").ok()?;
            assert!(has_bundled_font(Some(&dir)), "含 .otf 时应判定字体就绪");
            Some(())
        })();

        let _ = std::fs::remove_dir_all(&dir);
        assert!(result.is_some(), "临时目录操作应全部成功");
    }
}
