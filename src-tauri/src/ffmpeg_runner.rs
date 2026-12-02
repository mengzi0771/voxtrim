//! 受管 FFmpeg 子进程执行唯一出口。
//!
//! 汇聚 `vad_cut` / `subtitle` / `compress` 三处逐字节等价的受管执行逻辑：
//! 进度解析复用 [`media_io::parse_progress_us`] / [`media_io::progress_percent_us`]，
//! 取消时优先强杀整棵进程树（[`TaskProcessGuard::terminate_all`] → `wait`），
//! 杜绝僵尸进程（AGENTS.md 第 3.2 节）。
//!
//! 健壮性约束（AGENTS.md 第 6.1 节）：生产路径严禁 `.unwrap()` / `.expect()` /
//! `panic!()` / `todo!()`。

use std::path::Path;
use std::process::Stdio;

use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

use crate::error::{AppError, ErrorCode};
use crate::media_io;
use crate::process_guard::TaskProcessGuard;

/// 有界 stderr 读取上限，防止子进程写满管道导致死锁。
const STDERR_CAPTURE_LIMIT: usize = 64 * 1024;

/// 诊断尾部保留字符数。
const DIAGNOSTIC_TAIL_CHARS: usize = 400;

/// 有界读取管道尾部内容，防止 stderr 写满导致子进程死锁。
async fn read_tail(mut reader: impl AsyncReadExt + Unpin, limit: usize) -> String {
    let mut buffer = [0u8; 1024];
    let mut collected: Vec<u8> = Vec::new();
    loop {
        match reader.read(&mut buffer).await {
            Ok(0) => break,
            Ok(read) => {
                collected.extend_from_slice(&buffer[..read]);
                if collected.len() > limit {
                    let excess = collected.len() - limit;
                    collected.drain(..excess);
                }
            }
            Err(_) => break,
        }
    }
    String::from_utf8_lossy(&collected).into_owned()
}

/// 截取诊断尾部（脱敏由 [`AppError`] 构造统一完成）。
fn summarize_diagnostic(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return "（进程未输出诊断信息）".to_string();
    }
    let tail: String = trimmed
        .chars()
        .rev()
        .take(DIAGNOSTIC_TAIL_CHARS)
        .collect::<String>();
    tail.chars().rev().collect::<String>().trim().to_string()
}

/// 经 [`TaskProcessGuard`] 执行一次带进度回调的 `ffmpeg` 命令。
///
/// `cancel_message` 为取消时返回的 [`ErrorCode::TaskCancelled`] 用户文案，
/// 取代各调用点硬编码的差异；其余逻辑与各模块原有私有实现逐行一致。
pub(crate) async fn run_managed_ffmpeg(
    guard: &TaskProcessGuard,
    binary: &Path,
    args: &[String],
    expected_duration_ms: u64,
    cancel: &CancellationToken,
    cancel_message: &'static str,
    on_progress: impl FnMut(f32),
) -> Result<(), AppError> {
    let mut command = Command::new(binary);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let spawned = guard.spawn(command)?;
    let handle = spawned.handle;

    let body = async move {
        let mut on_progress = on_progress;
        let progress_task = async move {
            if let Some(stdout) = spawned.stdout {
                let mut lines = BufReader::new(stdout).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    if let Some(elapsed_us) = media_io::parse_progress_us(&line) {
                        on_progress(media_io::progress_percent_us(
                            elapsed_us,
                            expected_duration_ms,
                        ));
                    }
                }
            }
        };
        let stderr_task = async move {
            match spawned.stderr {
                Some(stderr) => read_tail(stderr, STDERR_CAPTURE_LIMIT).await,
                None => String::new(),
            }
        };

        let ((), stderr_text) = tokio::join!(progress_task, stderr_task);
        let status = guard.wait(handle).await?;
        if status.success() {
            Ok(())
        } else {
            Err(AppError::new(
                ErrorCode::EncodeFailed,
                format!(
                    "ffmpeg 退出码 {:?}：{}",
                    status.code(),
                    summarize_diagnostic(&stderr_text)
                ),
            ))
        }
    };

    tokio::select! {
        biased;
        () = cancel.cancelled() => {
            // 取消优先：强杀整棵进程树后回收句柄，绝不留下孤儿进程
            let terminate = guard.terminate_all();
            let _ = guard.wait(handle).await;
            if let Err(error) = terminate {
                tracing::warn!(
                    code = error.code.as_str(),
                    detail = %error.detail,
                    "取消时强杀 ffmpeg 进程树失败"
                );
            }
            Err(AppError::new(ErrorCode::TaskCancelled, cancel_message))
        }
        outcome = body => outcome,
    }
}

#[cfg(test)]
mod tests {
    use super::{read_tail, summarize_diagnostic, DIAGNOSTIC_TAIL_CHARS};

    #[test]
    fn summarize_diagnostic_empty_returns_placeholder() {
        assert_eq!(summarize_diagnostic("   "), "（进程未输出诊断信息）");
    }

    #[test]
    fn summarize_diagnostic_short_text_is_unchanged() {
        assert_eq!(summarize_diagnostic("  boom: invalid data  "), "boom: invalid data");
    }

    #[test]
    fn summarize_diagnostic_truncates_long_text_to_tail() {
        let input = format!("  {}zzz  ", "0".repeat(1000));
        let out = summarize_diagnostic(&input);
        assert_eq!(out.chars().count(), DIAGNOSTIC_TAIL_CHARS);
        assert!(!out.starts_with(char::is_whitespace));
        assert!(!out.ends_with(char::is_whitespace));
        assert!(out.ends_with("zzz"));
    }

    #[tokio::test]
    async fn read_tail_keeps_bounded_tail() {
        use tokio::io::AsyncWriteExt;

        let limit = 16;
        let payload: Vec<u8> = (0..64u8).collect();
        let (mut writer, reader) = tokio::io::duplex(8);
        let to_write = payload.clone();
        let write_task = tokio::spawn(async move {
            let _ = writer.write_all(&to_write).await;
        });

        let tail = read_tail(reader, limit).await;
        let _ = write_task.await;

        let tail_bytes = tail.as_bytes();
        assert!(tail_bytes.len() <= limit);
        assert_eq!(tail_bytes, &payload[payload.len() - limit..]);
    }
}
