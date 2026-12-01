//! `vad_cut::adapter`：`sherpa-onnx` Silero VAD CLI 的唯一适配层。
//!
//! 对齐 `docs/spec.md` 第 4.3 节 A 项的**强制隔离约束**：
//!
//! * CLI 参数拼装（`--silero-vad-model`、阈值、最小静音/语音时长、`16 kHz` WAV）
//!   与 CLI 原始输出解析**只允许**出现在本文件；
//! * 上层 [`crate::vad_cut`] 只消费规范化后的 [`SpeechSpanMs`]（整数毫秒），
//!   绝不下渗任何浮点秒或子进程细节。
//!
//! # CLI 行为（实测于 `sherpa-onnx v2.0.3`）
//!
//! ```text
//! $ sherpa-onnx-vad --silero-vad-model=silero_vad.onnx in16k.wav out.wav
//! ... VadModelConfig(...) ...            <- stderr
//! 0.126 -- 5.388                          <- stderr：语音区间（浮点秒）
//! 7.102 -- 15.692                         <- stderr
//! Saved to out.wav                        <- stderr
//! ```
//!
//! 关键事实：**区间与诊断信息全部输出到 stderr，stdout 为空**；无语音时仅有
//! `Saved to ...` 一行。因此解析必须读取 stderr，并只在**整行严格匹配**
//! `<num> -- <num>` 时采纳，绝不把诊断行中的数字误当区间。
//!
//! 该 CLI 强制要求第二个位置参数（输出 WAV），因此适配器总会写入一个
//! 作业目录内的临时文件并在结束后尽力清理。

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;

use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

use crate::error::{AppError, ErrorCode};
use crate::media_io;
use crate::process_guard::TaskProcessGuard;
use crate::vad_cut::{SpeechSpanMs, VadDetectFuture, VadDetectParams, VadEngine};

/// Silero VAD 语音概率阈值（`0.5` 为官方推荐默认值）。
const SILERO_THRESHOLD: f32 = 0.5;

/// VAD 推理线程数（本地口播单任务足够，避免抢占用户前台应用 CPU）。
const VAD_NUM_THREADS: u32 = 1;

/// stderr 逐行读取的总量上限（字节），防止异常输出无限增长。
const STDERR_LINE_BUDGET: usize = 8 * 1024 * 1024;

/// 错误详情中保留的诊断尾部字符数。
const DIAGNOSTIC_TAIL_CHARS: usize = 400;

/// 基于 `sherpa-onnx-vad` CLI 的 Silero VAD 引擎。
///
/// 每实例绑定一份 [`TaskProcessGuard`]（由 `task_runner` 提供），因此取消时
/// 强杀的是**本次任务**的整棵进程树，不会波及用户其他进程。
pub struct SherpaOnnxVadAdapter {
    binary: PathBuf,
    model: PathBuf,
    guard: Arc<TaskProcessGuard>,
    /// 存放一次性输出 WAV 的作业目录（`app_cache_dir/jobs/<asset_id>`）。
    work_dir: PathBuf,
}

impl SherpaOnnxVadAdapter {
    /// 构造适配器。
    ///
    /// `binary` 与 `model` 必须是由 [`crate::env_check::resolve_sidecar`] /
    /// 模型目录解析得到的**绝对路径**，本适配器不会回退系统 `PATH`。
    #[must_use]
    pub fn new(
        binary: PathBuf,
        model: PathBuf,
        guard: Arc<TaskProcessGuard>,
        work_dir: PathBuf,
    ) -> Self {
        Self {
            binary,
            model,
            guard,
            work_dir,
        }
    }

    /// 构造 CLI 参数（**唯一**拼接 `sherpa-onnx-vad` 参数的位置）。
    ///
    /// 参数映射：
    /// * `--silero-vad-model` ← 模型绝对路径；
    /// * `--silero-vad-threshold` ← [`SILERO_THRESHOLD`]；
    /// * `--silero-vad-min-silence-duration` ← `conservatism.min_silence_ms()`
    ///   （秒，固定 3 位小数，避免浮点噪声）；
    /// * `--silero-vad-min-speech-duration` ← `min_speech_ms`（秒）；
    /// * `--vad-num-threads` ← [`VAD_NUM_THREADS`]；
    /// * 位置参数 `input_wav` / `output_wav`（CLI 强制要求两个位置参数）。
    ///
    /// 注意：`--print-args` 默认 `true`，会把完整命令行回显到 stderr；
    /// 解析器按行严格匹配区间格式，因此不会受影响。
    #[must_use]
    pub fn build_args(
        &self,
        wav_path: &Path,
        params: &VadDetectParams,
        output: &Path,
    ) -> Vec<String> {
        vec![
            format!("--silero-vad-model={}", self.model.display()),
            format!("--silero-vad-threshold={SILERO_THRESHOLD}"),
            format!(
                "--silero-vad-min-silence-duration={}",
                seconds_param(params.conservatism.min_silence_ms())
            ),
            format!(
                "--silero-vad-min-speech-duration={}",
                seconds_param(params.min_speech_ms)
            ),
            format!("--vad-num-threads={VAD_NUM_THREADS}"),
            wav_path.display().to_string(),
            output.display().to_string(),
        ]
    }

    /// 本次检测使用的一次性输出 WAV 路径。
    fn scratch_output(&self) -> PathBuf {
        let nonce = uuid::Uuid::new_v4().to_string();
        self.work_dir.join(format!("vad_scratch_{nonce}.wav"))
    }
}

/// 把毫秒参数换算为 CLI 需要的秒数字符串（固定 3 位小数）。
fn seconds_param(millis: u64) -> String {
    format!("{}.{:03}", millis / 1000, millis % 1000)
}

/// 解析一行 CLI 输出中的语音区间。
///
/// 仅接受**整行**严格为 `<start> -- <end>`（前后可有空白）的形式：
/// 两侧均为有限非负浮点秒数，且 `end > start`。其余任何行（包括
/// `VadModelConfig(...)`、`Saved to ...`、空白行）一律返回 `None`。
#[must_use]
pub fn parse_span_line(line: &str) -> Option<SpeechSpanMs> {
    let (start_raw, end_raw) = line.trim().split_once("--")?;
    let start_str = start_raw.trim();
    let end_str = end_raw.trim();
    if start_str.is_empty() || end_str.is_empty() {
        return None;
    }
    // 拒绝任何额外 token：区间行只有两个数字
    if start_str.split_whitespace().count() != 1 || end_str.split_whitespace().count() != 1 {
        return None;
    }

    let start = start_str.parse::<f64>().ok()?;
    let end = end_str.parse::<f64>().ok()?;
    if !start.is_finite() || !end.is_finite() || start < 0.0 || end <= start {
        return None;
    }

    let start_ms = media_io::seconds_to_millis(start)?;
    let end_ms = media_io::seconds_to_millis(end)?;
    if end_ms <= start_ms {
        return None;
    }
    Some(SpeechSpanMs { start_ms, end_ms })
}

/// 批量解析 CLI stderr 文本中的全部语音区间（保持出现顺序）。
#[must_use]
pub fn parse_spans(text: &str) -> Vec<SpeechSpanMs> {
    text.lines().filter_map(parse_span_line).collect()
}

/// 截取诊断尾部用于错误详情（脱敏由 [`AppError`] 构造统一完成）。
fn diagnostic_tail(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return "（VAD 进程未输出诊断信息）".to_string();
    }
    let tail: String = trimmed
        .chars()
        .rev()
        .take(DIAGNOSTIC_TAIL_CHARS)
        .collect::<String>();
    tail.chars().rev().collect::<String>().trim().to_string()
}

impl VadEngine for SherpaOnnxVadAdapter {
    fn detect_speech<'a>(
        &'a self,
        wav_path: &'a Path,
        params: &'a VadDetectParams,
        cancel: &'a CancellationToken,
        on_progress: &'a (dyn Fn(f32) + Send + Sync),
    ) -> VadDetectFuture<'a> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(AppError::new(
                    ErrorCode::TaskCancelled,
                    "气口检测开始前任务已被取消",
                ));
            }
            if !self.model.is_file() {
                return Err(AppError::new(
                    ErrorCode::ModelMissing,
                    format!("Silero VAD 模型不存在：{}", self.model.display()),
                ));
            }

            let output = self.scratch_output();
            if let Some(parent) = output.parent() {
                tokio::fs::create_dir_all(parent).await.map_err(|error| {
                    AppError::new(
                        ErrorCode::InternalIoError,
                        format!("无法创建 VAD 作业目录 {}：{error}", parent.display()),
                    )
                })?;
            }

            let args = self.build_args(wav_path, params, &output);
            let mut command = Command::new(&self.binary);
            command
                .args(&args)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped());

            // 经受管启动器登记：取消时可强杀整棵进程树
            let spawned = self.guard.spawn(command)?;
            let handle = spawned.handle;

            let body_output = output.clone();
            let body = async move {
                let mut spans: Vec<SpeechSpanMs> = Vec::new();
                let mut collected: Vec<u8> = Vec::new();
                let mut budget = STDERR_LINE_BUDGET;

                if let Some(stderr) = spawned.stderr {
                    let mut lines = BufReader::new(stderr).lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        budget = budget.saturating_sub(line.len() + 1);
                        if budget == 0 {
                            break;
                        }
                        // 收藏尾部用于失败诊断
                        collected.extend_from_slice(line.as_bytes());
                        collected.push(b'\n');
                        if collected.len() > STDERR_LINE_BUDGET {
                            let excess = collected.len() - STDERR_LINE_BUDGET;
                            collected.drain(..excess);
                        }

                        if let Some(span) = parse_span_line(&line) {
                            spans.push(span);
                            // CLI 不提供进度百分比：按已识别终点占素材时长的比例估算
                            if params.total_duration_ms > 0 {
                                let ratio =
                                    (span.end_ms as f64) / (params.total_duration_ms as f64);
                                let percent = (ratio * 100.0).clamp(0.0, 100.0) as f32;
                                on_progress(percent);
                            }
                        }
                    }
                }

                let status = self.guard.wait(handle).await;
                // 一次性输出 WAV 不再需要：尽力清理，失败仅告警（不阻断结论）
                if let Err(error) = tokio::fs::remove_file(&body_output).await {
                    if error.kind() != std::io::ErrorKind::NotFound {
                        tracing::warn!(
                            %error,
                            path = %body_output.display(),
                            "清理 VAD 临时输出失败"
                        );
                    }
                }

                let status = status?;
                if status.success() {
                    Ok(spans)
                } else {
                    let text = String::from_utf8_lossy(&collected).into_owned();
                    Err(AppError::new(
                        ErrorCode::EncodeFailed,
                        format!(
                            "VAD 进程退出码 {:?}：{}",
                            status.code(),
                            diagnostic_tail(&text)
                        ),
                    ))
                }
            };

            tokio::select! {
                biased;
                () = cancel.cancelled() => {
                    let terminate = self.guard.terminate_all();
                    let _ = self.guard.wait(handle).await;
                    let _ = tokio::fs::remove_file(&output).await;
                    if let Err(error) = terminate {
                        tracing::warn!(
                            code = error.code.as_str(),
                            detail = %error.detail,
                            "取消时强杀 VAD 进程树失败"
                        );
                    }
                    Err(AppError::new(
                        ErrorCode::TaskCancelled,
                        "气口检测任务已被取消",
                    ))
                }
                outcome = body => outcome,
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 实测于 `sherpa-onnx v2.0.3` 的真实 stderr（含诊断行与 `Saved to` 尾巴）。
    const REAL_STDERR: &str = r#"D:\a\sherpa-onnx\sherpa-onnx\sherpa-onnx\csrc\parse-options.cc:Read:379 'sherpa-onnx-vad.exe' '--silero-vad-model=D:\models\silero_vad.onnx' 'in16k.wav' 'out.wav' 

VadModelConfig(silero_vad=SileroVadModelConfig(model="D:\models\silero_vad.onnx", threshold=0.5, min_silence_duration=0.5, min_speech_duration=0.25, max_speech_duration=20, window_size=512, neg_threshold=-1), ten_vad=TenVadModelConfig(model="", threshold=0.5, min_silence_duration=0.5, min_speech_duration=0.25, max_speech_duration=20, window_size=256), sample_rate=16000, num_threads=1, provider="cpu", debug=False)
0.126 -- 5.388
7.102 -- 15.692
16.510 -- 19.084
21.310 -- 32.268
34.686 -- 49.868
52.190 -- 65.868
66.750 -- 73.388
74.206 -- 76.428
Saved to D:\out\out.wav
"#;

    #[test]
    fn parses_real_cli_output_fixture() {
        let spans = parse_spans(REAL_STDERR);

        assert_eq!(spans.len(), 8, "必须恰好识别 8 个语音区间");
        assert_eq!(
            spans[0],
            SpeechSpanMs {
                start_ms: 126,
                end_ms: 5_388
            }
        );
        assert_eq!(
            spans[7],
            SpeechSpanMs {
                start_ms: 74_206,
                end_ms: 76_428
            }
        );
    }

    #[test]
    fn diagnostic_lines_are_never_parsed_as_spans() {
        // `VadModelConfig(...)` 内含大量 `=` 与数字，绝不能产出区间
        let spans = parse_spans(REAL_STDERR);
        assert!(
            spans.iter().all(|span| span.end_ms > span.start_ms),
            "所有区间必须正向"
        );
        assert!(
            spans
                .iter()
                .all(|span| span.start_ms != 0 || span.end_ms != 0),
            "不得出现由诊断行产生的零值区间"
        );
    }

    #[test]
    fn silence_only_output_yields_no_spans() {
        let stderr = "some diagnostics\n\nSaved to out.wav\n";
        assert!(parse_spans(stderr).is_empty(), "无语音时必须返回空列表");
    }

    #[test]
    fn parse_span_line_accepts_trailing_whitespace() {
        assert_eq!(
            parse_span_line("  0.126 -- 5.388  "),
            Some(SpeechSpanMs {
                start_ms: 126,
                end_ms: 5_388
            })
        );
    }

    #[test]
    fn parse_span_line_rejects_malformed_input() {
        assert!(parse_span_line("").is_none());
        assert!(parse_span_line("Saved to out.wav").is_none());
        assert!(parse_span_line("1.0 -- ").is_none(), "缺少终点");
        assert!(parse_span_line("-- 1.0").is_none(), "缺少起点");
        assert!(parse_span_line("abc -- def").is_none(), "非数字");
        assert!(parse_span_line("5.0 -- 5.0").is_none(), "零长区间");
        assert!(parse_span_line("5.0 -- 3.0").is_none(), "反向区间");
        assert!(parse_span_line("-1.0 -- 3.0").is_none(), "负起点");
        assert!(parse_span_line("1.0 -- 3.0 extra").is_none(), "多余 token");
        assert!(parse_span_line("NaN -- 3.0").is_none(), "非有限值");
    }

    #[test]
    fn parse_span_line_rounds_to_integer_millis() {
        assert_eq!(
            parse_span_line("0.12345 -- 1.9876"),
            Some(SpeechSpanMs {
                start_ms: 123,
                end_ms: 1_988
            })
        );
    }

    #[test]
    fn seconds_param_formats_exact_millis() {
        assert_eq!(seconds_param(900), "0.900");
        assert_eq!(seconds_param(600), "0.600");
        assert_eq!(seconds_param(250), "0.250");
        assert_eq!(seconds_param(1_500), "1.500");
        assert_eq!(seconds_param(0), "0.000");
    }

    fn adapter() -> SherpaOnnxVadAdapter {
        SherpaOnnxVadAdapter::new(
            PathBuf::from("D:/bin/sherpa-onnx-vad.exe"),
            PathBuf::from("D:/models/silero_vad.onnx"),
            Arc::new(TaskProcessGuard::new("test-job")),
            PathBuf::from("D:/cache/jobs/asset"),
        )
    }

    #[test]
    fn build_args_maps_conservatism_to_cli_flags() {
        let params = VadDetectParams {
            conservatism: crate::domain::CutConservatism::Conservative,
            min_speech_ms: 250,
            merge_gap_ms: 300,
            total_duration_ms: 60_000,
        };
        let args = adapter().build_args(Path::new("D:/in.wav"), &params, Path::new("D:/out.wav"));
        let joined = args.join(" ");

        assert!(joined.contains("--silero-vad-model=D:/models/silero_vad.onnx"));
        assert!(joined.contains("--silero-vad-threshold=0.5"));
        assert!(
            joined.contains("--silero-vad-min-silence-duration=0.900"),
            "Conservative 应映射 900ms：{joined}"
        );
        assert!(joined.contains("--silero-vad-min-speech-duration=0.250"));
        assert!(joined.contains("--vad-num-threads=1"));
        // 两个位置参数必须位于末尾
        assert!(args.iter().rev().nth(1) == Some(&"D:/in.wav".to_string()));
        assert!(args.last() == Some(&"D:/out.wav".to_string()));
    }

    #[test]
    fn tight_preset_uses_400ms_threshold_flag() {
        let params = VadDetectParams {
            conservatism: crate::domain::CutConservatism::Tight,
            min_speech_ms: 250,
            merge_gap_ms: 300,
            total_duration_ms: 60_000,
        };
        let args = adapter().build_args(Path::new("in.wav"), &params, Path::new("out.wav"));
        assert!(args
            .join(" ")
            .contains("--silero-vad-min-silence-duration=0.400"));
    }

    #[test]
    fn scratch_output_is_unique_and_inside_work_dir() {
        let adapter = adapter();
        let first = adapter.scratch_output();
        let second = adapter.scratch_output();

        assert_ne!(first, second, "每次检测必须使用独立临时文件");
        assert_eq!(first.parent(), Some(Path::new("D:/cache/jobs/asset")));
        assert_eq!(first.extension().and_then(|ext| ext.to_str()), Some("wav"));
    }
}
