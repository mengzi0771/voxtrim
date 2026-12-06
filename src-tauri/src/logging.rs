//! 应用日志：`app_log_dir` 滚动文件 + 实时脱敏。
//!
//! 对齐 `docs/spec.md` 第 7.1 / 7.2 节：
//! * 写入 `app_log_dir`，单文件上限 5 MB，保留最近 3 份归档；
//! * 每一行落盘前必须经 [`crate::error::sanitize_detail`] 脱敏（`Bearer` / `sk-` / `api_key=`）；
//! * 无法解析日志目录时**静默降级**为仅写 stderr，绝不阻断启动。

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use tauri::{AppHandle, Manager};
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::EnvFilter;

/// 单文件体积上限（5 MB）。
const MAX_LOG_BYTES: u64 = 5 * 1024 * 1024;
/// 保留的历史归档数量（不含当前文件）。
const KEEP_ARCHIVES: usize = 3;
/// 当前日志文件名。
const LOG_FILE_NAME: &str = "voxtrim.log";
/// 无换行时的缓冲上限，超限强制切行，避免无限增长。
const MAX_PENDING_BYTES: usize = 64 * 1024;

/// 落盘 + 轮转的核心状态。
struct Sink {
    dir: PathBuf,
    file: File,
    written: u64,
    limit: u64,
    keep: usize,
    echo_stderr: bool,
    pending: Vec<u8>,
}

impl Sink {
    /// 以生产常量打开日志：单文件 5 MB、保留 3 份归档、同时回显 stderr。
    fn open(dir: &Path) -> io::Result<Self> {
        Self::open_with(dir, MAX_LOG_BYTES, KEEP_ARCHIVES, true)
    }

    /// 可注入上限的实现，供单测用小阈值触发轮转。
    fn open_with(dir: &Path, limit: u64, keep: usize, echo_stderr: bool) -> io::Result<Self> {
        fs::create_dir_all(dir)?;
        let path = dir.join(LOG_FILE_NAME);
        let file = OpenOptions::new().create(true).append(true).open(&path)?;
        // 续写已有文件时以真实体积为起点，避免重启后无限追加突破上限。
        let written = fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0);
        Ok(Self {
            dir: dir.to_path_buf(),
            file,
            written,
            limit,
            keep,
            echo_stderr,
            pending: Vec::new(),
        })
    }

    /// 第 `index` 份归档的路径（`dir/voxtrim.{index}.log`）。
    fn archive_path(&self, index: usize) -> PathBuf {
        self.dir.join(format!("voxtrim.{index}.log"))
    }

    /// 归档位移：`voxtrim.log` → `.1`，旧的 `.n` → `.n + 1`，超出 `keep` 的丢弃。
    fn rotate(&mut self) -> io::Result<()> {
        // 先删掉将被挤出保留窗口的最旧归档。
        let _ = fs::remove_file(self.archive_path(self.keep));
        // `keep` 为 0 时 `1..0` 为空区间，天然不越界、不 panic。
        for index in (1..self.keep).rev() {
            let from = self.archive_path(index);
            if from.exists() {
                let _ = fs::rename(&from, self.archive_path(index + 1));
            }
        }
        let current = self.dir.join(LOG_FILE_NAME);
        let _ = fs::rename(&current, self.archive_path(1));
        self.file = OpenOptions::new().create(true).append(true).open(&current)?;
        self.written = 0;
        Ok(())
    }

    /// 脱敏后落盘一行；轮转失败时仅回显 stderr，绝不 panic、不中断进程。
    fn emit(&mut self, raw: &str) {
        let line = crate::error::sanitize_detail(raw);
        if self.written + line.len() as u64 > self.limit && self.rotate().is_err() {
            let _ = io::stderr().write_all(line.as_bytes());
            return;
        }
        if self.file.write_all(line.as_bytes()).is_ok() {
            self.written += line.len() as u64;
        }
        if self.echo_stderr {
            let _ = io::stderr().write_all(line.as_bytes());
        }
    }
}

impl Write for Sink {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.pending.extend_from_slice(buf);
        // 逐行切分：每遇到 `\n` 就产出一行，保证多线程交错写入时行不被撕裂。
        while let Some(pos) = self.pending.iter().position(|byte| *byte == b'\n') {
            let line: Vec<u8> = self.pending.drain(..=pos).collect();
            let text = String::from_utf8_lossy(&line);
            self.emit(&text);
        }
        // 长时间无换行时兜底，避免缓冲无限增长。
        if self.pending.len() > MAX_PENDING_BYTES {
            let rest = std::mem::take(&mut self.pending);
            let text = String::from_utf8_lossy(&rest);
            self.emit(&text);
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if !self.pending.is_empty() {
            let rest = std::mem::take(&mut self.pending);
            let text = String::from_utf8_lossy(&rest);
            self.emit(&text);
        }
        self.file.flush()
    }
}

/// 供 `tracing` 使用的工厂：每次事件借出锁保护后的 [`Sink`]。
#[derive(Clone)]
pub struct LogWriter {
    inner: Arc<Mutex<Sink>>,
}

/// `Write` 守卫：在单次事件期间持有锁，避免多线程交错截断日志行。
pub struct LogWriterGuard<'a> {
    slot: std::sync::MutexGuard<'a, Sink>,
}

impl Write for LogWriterGuard<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.slot.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.slot.flush()
    }
}

impl<'a> MakeWriter<'a> for LogWriter {
    type Writer = LogWriterGuard<'a>;

    fn make_writer(&'a self) -> Self::Writer {
        // 毒化后仍继续使用内部值，绝不 panic（AGENTS.md 6.1 条）
        let slot = match self.inner.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        LogWriterGuard { slot }
    }
}

/// 初始化日志：优先写 `app_log_dir/voxtrim.log`（滚动 + 脱敏），失败时降级为仅 stderr。
///
/// 返回实际生效的日志文件路径；降级为 stderr 时返回 `None`。
#[must_use]
pub fn init(app: &AppHandle) -> Option<PathBuf> {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));

    if let Ok(dir) = app.path().app_log_dir() {
        if let Ok(sink) = Sink::open(&dir) {
            let writer = LogWriter {
                inner: Arc::new(Mutex::new(sink)),
            };
            // 已存在全局订阅者（如测试环境）时 `try_init` 返回 Err，此处静默忽略
            let initialized = tracing_subscriber::fmt()
                .with_env_filter(filter.clone())
                .with_writer(writer)
                .with_ansi(false)
                .try_init();
            if initialized.is_ok() {
                return Some(dir.join(LOG_FILE_NAME));
            }
        }
    }

    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .try_init();
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 每个用例独占的临时目录，绝不触碰真实 `app_log_dir`。
    fn temp_dir() -> PathBuf {
        std::env::temp_dir().join(format!("voxtrim-log-test-{}", uuid::Uuid::new_v4()))
    }

    #[test]
    fn writes_lines_to_current_log() {
        let dir = temp_dir();
        let mut sink = Sink::open_with(&dir, MAX_LOG_BYTES, KEEP_ARCHIVES, false)
            .expect("测试日志目录应可创建");
        sink.write_all(b"hello\n").expect("写入应成功");
        sink.flush().expect("刷新应成功");

        let content = std::fs::read_to_string(dir.join(LOG_FILE_NAME)).expect("当前日志应可读");
        assert!(content.contains("hello"), "日志应含写入行：{content}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rotates_and_keeps_only_configured_archives() {
        let dir = temp_dir();
        let mut sink = Sink::open_with(&dir, 64, 2, false).expect("测试日志目录应可创建");
        for index in 0..20 {
            let line = format!("line-{index:02}-padding-to-32-bytes\n");
            sink.write_all(line.as_bytes()).expect("写入应成功");
        }
        sink.flush().expect("刷新应成功");

        assert!(dir.join(LOG_FILE_NAME).exists(), "当前日志必须存在");
        assert!(dir.join("voxtrim.1.log").exists(), "第 1 份归档必须存在");
        assert!(dir.join("voxtrim.2.log").exists(), "第 2 份归档必须存在");
        assert!(
            !dir.join("voxtrim.3.log").exists(),
            "超出 keep=2 的归档必须被丢弃"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sanitizes_bearer_token_before_persisting() {
        let dir = temp_dir();
        let mut sink = Sink::open_with(&dir, MAX_LOG_BYTES, KEEP_ARCHIVES, false)
            .expect("测试日志目录应可创建");
        sink.write_all(b"token=Bearer abc123secret\n")
            .expect("写入应成功");
        sink.flush().expect("刷新应成功");

        let content = std::fs::read_to_string(dir.join(LOG_FILE_NAME)).expect("当前日志应可读");
        assert!(!content.contains("abc123secret"), "原始 token 不得落盘：{content}");
        assert!(content.contains("Bearer ***"), "应保留前缀并掩码：{content}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn splits_partial_line_on_flush() {
        let dir = temp_dir();
        let mut sink = Sink::open_with(&dir, MAX_LOG_BYTES, KEEP_ARCHIVES, false)
            .expect("测试日志目录应可创建");
        sink.write_all(b"no-newline-yet").expect("写入应成功");
        sink.flush().expect("刷新应成功");

        let content = std::fs::read_to_string(dir.join(LOG_FILE_NAME)).expect("当前日志应可读");
        assert!(content.contains("no-newline-yet"), "尾行不得丢失：{content}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
