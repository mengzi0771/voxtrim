//! 统一受管子进程启动器（`M2-02`）。
//!
//! 为 `ffmpeg` / `ffprobe` / `sherpa-onnx-*` 等所有外部子进程提供**统一**的
//! 生命周期控制能力，杜绝各业务模块重复实现进程管理：
//!
//! * **进程树而非单 PID**：Windows 使用 Win32 **Job Object**（
//!   `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`），macOS/Unix 使用独立**进程组**
//!   配合 `killpg`。二者都在取消时终止整棵子进程树，绝不是只杀直接子进程。
//! * **同任务多进程**：一个 [`TaskProcessGuard`] 对应一个任务，可登记多个子进程；
//!   子进程自然退出后可注销，不残留失效句柄。
//! * **取消后拒绝登记**：`spawn` 与取消共享同一把锁，天然消解
//!   「启动登记与取消同时发生」的竞态。
//! * **零 `PATH` 依赖**：本模块只负责**受控执行**调用方给出的绝对路径命令，
//!   不做任何二进制解析（Sidecar 解析归 [`crate::env_check`] 所有）。
//!
//! 对齐 `docs/spec.md` 第 6.2 节「强制取消执行时序」第 2、3 步与
//! `docs/plan.md` 的 `M2-02` 定义。
//!
//! 健壮性约束（AGENTS.md 第 6.1 节）：生产路径严禁 `.unwrap()` / `.expect()` /
//! `panic!()` / `todo!()`。所有 `unsafe` 系统调用集中在 [`platform`] 子模块内，
//! 并逐条写明安全不变量。

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use tokio::process::{Child, ChildStderr, ChildStdout, Command};
use tokio::sync::Mutex as AsyncMutex;

use crate::error::{AppError, ErrorCode};

/// 单个子进程 `wait()` 的超时保护（`docs/spec.md` 第 6.2 节步骤 3：2000ms）。
pub const CHILD_WAIT_TIMEOUT: Duration = Duration::from_millis(2000);

/// 任务内唯一的子进程句柄标识。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ChildHandle(u64);

impl ChildHandle {
    /// 原始标识值，仅用于日志排障。
    #[must_use]
    pub fn value(self) -> u64 {
        self.0
    }
}

/// 一次受管启动的返回值：句柄、PID 与已分离的输出管道。
///
/// `stdout` / `stderr` 只有在调用方于 `Command` 上显式设置
/// `Stdio::piped()` 后才为 `Some`；进程本身的所有权始终留在守卫内，
/// 由 [`TaskProcessGuard::wait`] 统一回收，避免调用方漏 `wait` 造成僵尸进程。
#[derive(Debug)]
pub struct SpawnedChild {
    /// 任务内唯一的子进程句柄。
    pub handle: ChildHandle,
    /// 操作系统进程号（仅用于日志与排障）。
    pub pid: u32,
    /// 标准输出管道（未 piped 时为 `None`）。
    pub stdout: Option<ChildStdout>,
    /// 标准错误管道（未 piped 时为 `None`）。
    pub stderr: Option<ChildStderr>,
}

/// 单个子进程的等待结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WaitOutcome {
    /// 进程已确认退出，句柄回收完成。
    Exited,
    /// 超过超时保护仍未退出（已记录为结构化告警，**不得**宣称已释放文件锁）。
    TimedOut,
    /// `wait()` 本身失败。
    Failed(String),
}

/// 批量等待的逐进程报告，便于调用方输出结构化告警。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaitReport {
    /// 子进程句柄。
    pub handle: ChildHandle,
    /// 子进程 PID。
    pub pid: u32,
    /// 等待结果。
    pub outcome: WaitOutcome,
}

impl WaitReport {
    /// 是否已确认退出（文件锁可视为已释放）。
    #[must_use]
    pub fn is_released(&self) -> bool {
        self.outcome == WaitOutcome::Exited
    }
}

/// 收敛后的退出结论：一旦写入就不再变化，供所有并发等待者共享。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Converged {
    /// 已确认退出（含退出码）。
    Exited(std::process::ExitStatus),
    /// `wait()` 系统调用本身失败。
    Failed,
}

/// 子进程等待槽：`Child` 的所有权与收敛结论同处一把异步锁内。
///
/// **唯一所有权**：`Child::wait()` 只会在持有本槽锁时被调用一次，其余并发
/// 等待者在锁上排队后直接读取 [`ChildSlot::converged`]，因此不存在对
/// `&mut Child` 的并发等待。
struct ChildSlot {
    /// 尚未被消费的 `Child`；一旦 `wait()` 完成即置 `None`。
    child: Option<Child>,
    /// 收敛后的退出结论。
    converged: Option<Converged>,
}

/// 守卫内部登记项。
///
/// **关键不变量**：`pid` / `pgid` 是**不进入异步锁**的只读元数据，因此当业务
/// 侧正阻塞在 `wait()`（持有 [`ChildSlot`] 锁）时，取消路径仍能读到全部标识
/// 并对每个进程组发信号 —— 这是「不得因 `try_lock()` 失败而跳过存活进程组」
/// 的结构性保证。
struct ManagedChild {
    /// 操作系统进程号。
    pid: u32,
    /// 进程组号（Unix：`process_group(0)` 后恒等于 PID）。
    #[cfg(unix)]
    pgid: i32,
    /// 等待槽（`Arc` 包装以便取得 owned guard，避免跨 `await` 的生命周期问题）。
    slot: Arc<AsyncMutex<ChildSlot>>,
}

/// 守卫共享状态。
struct GuardInner {
    /// 已取消：后续 `spawn` 一律拒绝。
    cancelled: bool,
    /// 在册子进程。
    children: HashMap<ChildHandle, Arc<ManagedChild>>,
    /// 当前任务的 Windows Job Object（首次启动时惰性创建，全任务共享）。
    #[cfg(windows)]
    job: Option<platform::JobObject>,
}

/// 一个任务的受管子进程集合。
///
/// 由 [`crate::task_runner::TaskContext`] 持有并复用；业务模块（`vad_cut` /
/// `subtitle` / `compress`）通过它启动 `ffmpeg`，不需要复制任何进程控制代码。
pub struct TaskProcessGuard {
    job_id: String,
    next_handle: AtomicU64,
    inner: Mutex<GuardInner>,
}

/// 抑制 Windows 子进程的控制台窗口。
///
/// `ffmpeg` / `ffprobe` / `sherpa-onnx-*` 均为 console 子系统程序，从 GUI 进程
/// 直接 spawn 时 Windows 会为其分配控制台；Windows 11 以 Windows Terminal 为默认
/// 终端时，表现为「弹出一个终端窗口再秒关」。必须显式带 `CREATE_NO_WINDOW`。
///
/// 非 Windows 平台为空实现，保持各调用点无需 `#[cfg]` 分支。
#[cfg(windows)]
pub(crate) fn hide_console(command: &mut tokio::process::Command) {
    /// `CREATE_NO_WINDOW`（`winbase.h`）。
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    command.creation_flags(CREATE_NO_WINDOW);
}

/// 非 Windows 平台无控制台窗口概念，空实现。
#[cfg(not(windows))]
pub(crate) fn hide_console(_command: &mut tokio::process::Command) {}

impl TaskProcessGuard {
    /// 创建归属于 `job_id` 的守卫。
    #[must_use]
    pub fn new(job_id: impl Into<String>) -> Self {
        Self {
            job_id: job_id.into(),
            next_handle: AtomicU64::new(1),
            inner: Mutex::new(GuardInner {
                cancelled: false,
                children: HashMap::new(),
                #[cfg(windows)]
                job: None,
            }),
        }
    }

    /// 所属任务标识。
    #[must_use]
    pub fn job_id(&self) -> &str {
        &self.job_id
    }

    /// 获取内部锁；被 poison 时取回内部数据继续使用。
    ///
    /// 守卫内只保存可安全恢复的登记表与句柄，poison 不会破坏不变量，
    /// 因此不向上抛出错误（也避免 `panic!`）。
    fn lock_inner(&self) -> MutexGuard<'_, GuardInner> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// 是否已触发取消。
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.lock_inner().cancelled
    }

    /// 当前在册子进程数量。
    #[must_use]
    pub fn tracked_count(&self) -> usize {
        self.lock_inner().children.len()
    }

    /// 受管启动一个子进程。
    ///
    /// 调用方负责构造 `Command`（含 `.stdout(Stdio::piped())` 等）；
    /// 本方法负责：`kill_on_drop`、Unix 独立进程组、Windows Job Object 绑定、
    /// 登记与 PID 记录。
    ///
    /// # Errors
    ///
    /// * 任务已取消 → [`ErrorCode::TaskCancelled`]；
    /// * 进程启动失败 / Job Object 创建或绑定失败 → [`ErrorCode::InternalIoError`]。
    pub fn spawn(&self, mut command: Command) -> Result<SpawnedChild, AppError> {
        // 整个「检查取消 → 启动 → 绑定 → 登记」在同一把锁内完成，
        // 从而杜绝取消与启动并发时的登记漏洞。
        let mut inner = self.lock_inner();

        if inner.cancelled {
            return Err(AppError::new(
                ErrorCode::TaskCancelled,
                format!("任务 {} 已取消，拒绝登记新的子进程", self.job_id),
            ));
        }

        hide_console(&mut command);
        command.kill_on_drop(true);
        #[cfg(unix)]
        command.process_group(0);

        #[cfg(windows)]
        if inner.job.is_none() {
            let job = platform::JobObject::create().map_err(|error| {
                AppError::new(
                    ErrorCode::InternalIoError,
                    format!("无法创建 Job Object（进程树强杀不可用）：{error}"),
                )
            })?;
            inner.job = Some(job);
        }

        let mut child = command.spawn().map_err(|error| {
            AppError::new(
                ErrorCode::InternalIoError,
                format!("无法启动子进程：{error}"),
            )
        })?;

        // SAFETY 说明：`raw_handle` 只借用 `child` 内部仍在运行的进程句柄；
        // 我们在同一函数内立即用于 `AssignProcessToJobObject`，不跨越 await，
        // 因而句柄在调用期间保持有效。
        #[cfg(windows)]
        {
            let job = inner.job.as_ref().ok_or_else(|| {
                AppError::new(
                    ErrorCode::InternalIoError,
                    "Job Object 未初始化，无法绑定子进程",
                )
            })?;
            let assigned = match child.raw_handle() {
                Some(raw) => job.assign(raw),
                None => Err(std::io::Error::other(
                    "子进程启动后立即退出，无法取得进程句柄",
                )),
            };
            if let Err(error) = assigned {
                // 绑定失败即无法保证进程树可被强杀：立即终止该进程并如实报错，
                // 绝不退化为「只杀直接 PID」的伪实现。
                // `kill_on_drop(true)` 已在启动前设置，显式 drop 即触发终止与回收。
                let _ = child.start_kill();
                drop(child);
                return Err(AppError::new(
                    ErrorCode::InternalIoError,
                    format!("无法将子进程绑定到 Job Object（进程树强杀不可用）：{error}"),
                ));
            }
        }

        let Some(pid) = child.id() else {
            let _ = child.start_kill();
            drop(child);
            return Err(AppError::new(
                ErrorCode::InternalIoError,
                "子进程启动后立即退出，未能取得 PID",
            ));
        };

        let stdout = child.stdout.take();
        let stderr = child.stderr.take();

        let handle = ChildHandle(self.next_handle.fetch_add(1, Ordering::Relaxed));
        let managed = ManagedChild {
            pid,
            #[cfg(unix)]
            pgid: i32::try_from(pid).unwrap_or(i32::MAX),
            slot: Arc::new(AsyncMutex::new(ChildSlot {
                child: Some(child),
                converged: None,
            })),
        };
        inner.children.insert(handle, Arc::new(managed));

        Ok(SpawnedChild {
            handle,
            pid,
            stdout,
            stderr,
        })
    }

    /// 注销一个句柄（进程自然退出后调用）。
    pub fn unregister(&self, handle: ChildHandle) {
        self.lock_inner().children.remove(&handle);
    }

    /// 取一个在册条目（克隆 `Arc`，不持锁跨越 `await`）。
    fn entry_of(&self, handle: ChildHandle) -> Option<Arc<ManagedChild>> {
        self.lock_inner().children.get(&handle).cloned()
    }

    /// 在槽锁内取得该子进程的收敛结论，必要时**唯一一次**驱动 `wait()`。
    ///
    /// 并发调用者按到达顺序排队：第一个真正调用 `Child::wait()`，其余直接读取
    /// 已收敛的结论，绝不会对 `&mut Child` 并发等待。
    async fn converge(entry: &Arc<ManagedChild>) -> Converged {
        let mut slot = entry.slot.lock().await;

        if let Some(converged) = slot.converged {
            return converged;
        }

        let Some(child) = slot.child.as_mut() else {
            // `child` 已被消费但结论未写入：属不可达分支，按失败处理而非 panic。
            let converged = Converged::Failed;
            slot.converged = Some(converged);
            return converged;
        };

        let converged = match child.wait().await {
            Ok(status) => Converged::Exited(status),
            Err(_) => Converged::Failed,
        };

        // 释放 `Child` 所有权：此后句柄回收完成，不再被任何路径等待。
        slot.child = None;
        slot.converged = Some(converged);
        converged
    }

    /// 等待指定子进程退出并回收句柄。
    ///
    /// # Errors
    ///
    /// 句柄不存在，或 `wait()` 系统调用失败时返回 [`ErrorCode::InternalIoError`]。
    pub async fn wait(&self, handle: ChildHandle) -> Result<std::process::ExitStatus, AppError> {
        let Some(entry) = self.entry_of(handle) else {
            return Err(AppError::new(
                ErrorCode::InternalIoError,
                format!("子进程句柄 {} 不存在或已被回收", handle.value()),
            ));
        };

        let converged = Self::converge(&entry).await;

        match converged {
            Converged::Exited(status) => {
                self.unregister(handle);
                Ok(status)
            }
            Converged::Failed => {
                self.unregister(handle);
                Err(AppError::new(
                    ErrorCode::InternalIoError,
                    format!(
                        "等待子进程 {}（句柄 {}）退出失败",
                        entry.pid,
                        handle.value()
                    ),
                ))
            }
        }
    }

    /// 内部测试辅助：直接取得某条目的槽锁，用于**确定性地**模拟
    /// 「业务侧正阻塞在 `wait()` 上（槽锁被占用）」这一状态，
    /// 不依赖调度时序或任意 `sleep`。
    #[cfg(test)]
    async fn lock_slot_for_test(
        &self,
        handle: ChildHandle,
    ) -> Option<tokio::sync::OwnedMutexGuard<ChildSlot>> {
        let entry = self.entry_of(handle)?;
        Some(Arc::clone(&entry.slot).lock_owned().await)
    }

    /// 取一个子进程 PID 快照（日志与测试用）。
    ///
    /// 直接读取**不进入异步锁**的 `pid` 字段，因此即使某进程正被 `wait()`
    /// 阻塞在槽锁上，它依然会出现在快照中。
    #[must_use]
    pub fn tracked_pids(&self) -> Vec<u32> {
        self.lock_inner()
            .children
            .values()
            .map(|entry| entry.pid)
            .collect()
    }

    /// 强制终止**当前任务的整棵子进程树**，并标记任务已取消。
    ///
    /// Windows 走 `TerminateJobObject`（一次性覆盖 Job 内全部进程，与业务侧
    /// 是否阻塞在 `wait()` 完全无关）；Unix 逐个对进程组发送 `SIGKILL`，
    /// 进程组号取自**不进入异步锁**的元数据，因此正在 `wait()` 的进程同样会被
    /// 终止，绝不因 `try_lock()` 失败而跳过。
    ///
    /// 本方法只做「发信号」不做「等待」，等待由 [`Self::wait_all`] 负责
    /// （对齐 `docs/spec.md` 第 6.2 节步骤 2 → 3）。
    ///
    /// # Errors
    ///
    /// Windows Job Object 终止失败时返回 [`ErrorCode::InternalIoError`]；
    /// Unix 下单个 `killpg` 失败（进程已自然退出）不视为错误。
    pub fn terminate_all(&self) -> Result<usize, AppError> {
        let mut inner = self.lock_inner();
        inner.cancelled = true;

        let entries: Vec<(u32, i32)> = inner
            .children
            .values()
            .map(|entry| {
                #[cfg(unix)]
                {
                    (entry.pid, entry.pgid)
                }
                #[cfg(not(unix))]
                {
                    (entry.pid, 0)
                }
            })
            .collect();
        let count = entries.len();

        #[cfg(windows)]
        {
            if let Some(job) = inner.job.as_ref() {
                job.terminate()?;
            }
        }

        #[cfg(unix)]
        {
            let mut failures = 0usize;
            for (pid, pgid) in entries {
                // 只读取元数据后立即发信号，绝不获取异步锁，
                // 因此正被 `wait()` 持有的条目也会被强杀。
                if platform::kill_process_group(pgid).is_err() {
                    failures += 1;
                    tracing::warn!(
                        job_id = %self.job_id,
                        pid,
                        pgid,
                        "进程组 SIGKILL 返回失败（进程可能已自然退出）"
                    );
                }
            }
            if failures > 0 {
                tracing::warn!(
                    job_id = %self.job_id,
                    failures,
                    "部分子进程组强杀返回失败（可能已自然退出）"
                );
            }
        }

        #[cfg(not(unix))]
        let _ = &entries;

        Ok(count)
    }

    /// 等待全部在册子进程退出，逐进程施加超时保护并回收句柄。
    ///
    /// **不排除任何条目**：正被业务侧 `wait()` 持有的进程同样纳入本轮等待，
    /// 它会与业务侧共享同一收敛结论，不会出现「快照里看不到、因而漏回收」。
    ///
    /// 返回的 [`WaitReport`] 列表供调用方判断是否**真正**释放了文件锁；
    /// 超时项必须如实记录，不得静默宣称清理成功。
    pub async fn wait_all(&self, timeout: Duration) -> Vec<WaitReport> {
        let entries: Vec<(ChildHandle, Arc<ManagedChild>)> = {
            let inner = self.lock_inner();
            inner
                .children
                .iter()
                .map(|(handle, entry)| (*handle, Arc::clone(entry)))
                .collect()
        };

        let mut reports = Vec::with_capacity(entries.len());
        for (handle, entry) in entries {
            let pid = entry.pid;
            let outcome = match tokio::time::timeout(timeout, Self::converge(&entry)).await {
                Ok(Converged::Exited(_)) => WaitOutcome::Exited,
                Ok(Converged::Failed) => WaitOutcome::Failed("wait 系统调用失败".to_string()),
                Err(_) => WaitOutcome::TimedOut,
            };

            if outcome == WaitOutcome::Exited {
                self.unregister(handle);
            }

            if outcome != WaitOutcome::Exited {
                tracing::warn!(
                    job_id = %self.job_id,
                    pid,
                    handle = handle.value(),
                    outcome = ?outcome,
                    "子进程未在超时内确认退出，文件锁可能仍未释放"
                );
            }

            reports.push(WaitReport {
                handle,
                pid,
                outcome,
            });
        }

        reports
    }
}

// ---------------------------------------------------------------------------
// 平台相关系统调用（最小封装，全部 unsafe 集中在此）
// ---------------------------------------------------------------------------

#[cfg(windows)]
mod platform {
    use std::io;
    use std::os::windows::io::RawHandle;

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, TerminateJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };

    /// Win32 Job Object 的 RAII 包装：析构即 `CloseHandle`。
    ///
    /// `KILL_ON_JOB_CLOSE` 保证即使宿主异常退出，系统也会连带终止整棵进程树，
    /// 不留孤儿进程（对齐 `docs/spec.md` 第 6.2 节）。
    pub struct JobObject {
        handle: HANDLE,
    }

    // SAFETY: `JobObject` 只持有一个独占的内核句柄，所有方法要么只做系统调用、
    // 要么在 `&self` 上读取句柄值；它既不可 `Clone` 也不可变共享内部状态，
    // 因此跨线程转移与跨线程只读调用都是安全的。
    unsafe impl Send for JobObject {}
    // SAFETY: 同上，`terminate` / `assign` 对同一句柄的并发调用由 Win32 自身同步。
    unsafe impl Sync for JobObject {}

    impl JobObject {
        /// 创建并配置一个匿名 Job Object。
        ///
        /// # Errors
        ///
        /// 创建句柄或设置 `KILL_ON_JOB_CLOSE` 失败时返回底层 IO 错误。
        pub fn create() -> io::Result<Self> {
            // SAFETY: 传入空属性与空名称指针是 CreateJobObjectW 的合法用法，
            // 返回值为句柄或 NULL；NULL 由下面如实判空。
            let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
            if handle.is_null() {
                return Err(io::Error::last_os_error());
            }

            let job = Self { handle };

            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;

            // SAFETY: `info` 是栈上有效结构，长度取自身大小，类别常量与结构类型匹配。
            let ok = unsafe {
                SetInformationJobObject(
                    job.handle,
                    JobObjectExtendedLimitInformation,
                    std::ptr::from_ref(&info).cast(),
                    u32::try_from(std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>())
                        .unwrap_or(u32::MAX),
                )
            };
            if ok == 0 {
                // `job` 在此处析构，句柄被关闭
                return Err(io::Error::last_os_error());
            }

            Ok(job)
        }

        /// 把子进程绑定进本 Job Object。
        ///
        /// # Errors
        ///
        /// `AssignProcessToJobObject` 失败时返回底层 IO 错误（调用方必须据此
        /// 放弃该进程，不得退化为只杀直接 PID）。
        pub fn assign(&self, process: RawHandle) -> io::Result<()> {
            // SAFETY: `process` 来自 tokio `Child::raw_handle()`，在调用期间有效；
            // 句柄所有权仍归子进程，本函数不关闭它。
            let ok = unsafe { AssignProcessToJobObject(self.handle, process.cast()) };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }

        /// 终止 Job 内所有进程。
        ///
        /// # Errors
        ///
        /// `TerminateJobObject` 失败时返回底层 IO 错误。
        pub fn terminate(&self) -> super::PlatformResult<()> {
            // SAFETY: 句柄由 `create` 保证有效，退出码 1 表示异常终止。
            let ok = unsafe { TerminateJobObject(self.handle, 1) };
            if ok == 0 {
                let error = io::Error::last_os_error();
                return Err(crate::error::AppError::new(
                    crate::error::ErrorCode::InternalIoError,
                    format!("无法终止子进程树（TerminateJobObject）：{error}"),
                ));
            }
            Ok(())
        }
    }

    impl Drop for JobObject {
        fn drop(&mut self) {
            // SAFETY: 句柄归本包装独占所有，析构路径上只关闭一次。
            unsafe {
                CloseHandle(self.handle);
            }
        }
    }
}

#[cfg(unix)]
mod platform {
    use std::io;

    /// 向整个进程组发送 `SIGKILL`。
    ///
    /// 子进程通过 `process_group(0)` 建立独立进程组，其 PGID 恒等于自身 PID，
    /// 因此这里用启动时记录的 PGID 精确定位，不会误伤无关进程
    /// （不使用任何「按进程名批量 kill」的不可控手段）。
    ///
    /// # Errors
    ///
    /// 进程组已不存在等情况下返回底层 IO 错误，由调用方决定是否降级为告警。
    pub fn kill_process_group(pgid: i32) -> io::Result<()> {
        if pgid <= 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "进程组号非法，拒绝发送信号",
            ));
        }
        // SAFETY: `pgid` 已校验为正数（不会把信号发往 -1 这类「全体进程」目标），
        // `SIGKILL` 为有效信号常量；该调用不涉及内存安全。
        let result = unsafe { libc::killpg(pgid, libc::SIGKILL) };
        if result == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
}

/// 平台子模块使用的错误类型别名（避免与 `std::result::Result` 混淆）。
#[cfg(windows)]
type PlatformResult<T> = std::result::Result<T, AppError>;

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Stdio;

    /// 构造一个「父进程再拉起子进程」的真实进程树，用于验证强杀覆盖孙进程。
    ///
    /// 仅使用操作系统自带组件（Windows `cmd.exe` + `ping`，Unix `/bin/sh` + `sleep`），
    /// 不依赖下载、全局 FFmpeg 或任何新增系统工具。
    ///
    /// 三个 stdio 一律置空：避免测试期把子进程输出灌注到测试控制台。
    fn tree_command() -> Command {
        #[cfg(windows)]
        let mut command = {
            let mut command = Command::new(system_shell());
            // ping 由 cmd 拉起，构成真实的两级进程树（cmd → ping.exe）
            command.args(["/C", "ping -n 60 127.0.0.1"]);
            command
        };
        #[cfg(unix)]
        let mut command = {
            let mut command = Command::new("/bin/sh");
            // sh 拉起 sleep，构成真实的两级进程树（sh → sleep）
            command.args(["-c", "sleep 60"]);
            command
        };

        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        command
    }

    /// 枚举某个进程的全部**直接子进程** PID（用于证明「孙进程」也被终止）。
    #[cfg(windows)]
    fn direct_children_of(parent_pid: u32) -> Vec<u32> {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
            TH32CS_SNAPPROCESS,
        };

        let mut found = Vec::new();

        // SAFETY: 快照句柄由系统返回，INVALID_HANDLE_VALUE 在此如实判空；
        // `entry` 是栈上有效结构，大小取自自身。
        unsafe {
            let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snapshot == INVALID_HANDLE_VALUE || snapshot.is_null() {
                return found;
            }

            let mut entry: PROCESSENTRY32W = std::mem::zeroed();
            entry.dwSize =
                u32::try_from(std::mem::size_of::<PROCESSENTRY32W>()).unwrap_or(u32::MAX);

            let mut ok = Process32FirstW(snapshot, &mut entry) != 0;
            while ok {
                if entry.th32ParentProcessID == parent_pid && entry.th32ProcessID != parent_pid {
                    found.push(entry.th32ProcessID);
                }
                ok = Process32NextW(snapshot, &mut entry) != 0;
            }

            CloseHandle(snapshot);
        }

        found
    }

    /// Unix 下用 `ps -o pid= --ppid <pid>` 枚举直接子进程。
    #[cfg(unix)]
    fn direct_children_of(parent_pid: u32) -> Vec<u32> {
        let output = std::process::Command::new("ps")
            .args(["-o", "pid=", "--ppid", &parent_pid.to_string()])
            .output();
        match output {
            Ok(output) if output.status.success() => String::from_utf8_lossy(&output.stdout)
                .lines()
                .filter_map(|line| line.trim().parse::<u32>().ok())
                .collect(),
            _ => Vec::new(),
        }
    }

    /// 进程是否仍然存活（可被 `kill`/`OpenProcess` 观察）。
    #[cfg(windows)]
    fn is_alive(pid: u32) -> bool {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::{
            OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };

        // SAFETY: 只查询存在性；句柄非空时立即关闭，不泄漏。
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle.is_null() {
                return false;
            }
            CloseHandle(handle);
            true
        }
    }

    /// Unix 下用信号 0 探测进程存活。
    #[cfg(unix)]
    fn is_alive(pid: u32) -> bool {
        let Ok(pid) = i32::try_from(pid) else {
            return false;
        };
        // SAFETY: 信号 0 仅做存在性探测，不投递任何信号。
        unsafe { libc::kill(pid, 0) == 0 }
    }

    #[cfg(windows)]
    fn system_shell() -> String {
        std::env::var("SystemRoot").map_or_else(
            |_| "C:\\Windows\\System32\\cmd.exe".to_string(),
            |root| format!("{root}\\System32\\cmd.exe"),
        )
    }

    #[tokio::test]
    async fn spawn_registers_and_unregisters_after_natural_exit() {
        let guard = TaskProcessGuard::new("job-natural-exit");
        let spawned = guard.spawn(tree_command()).expect("真实进程树应可受管启动");
        assert!(spawned.pid > 0);
        assert_eq!(guard.tracked_count(), 1, "启动后必须登记在册");

        // 主动强杀以便测试快速结束，随后 wait 回收
        guard.terminate_all().expect("强杀应成功");
        let status = guard.wait(spawned.handle).await.expect("wait 应成功");
        assert!(
            !status.success(),
            "被 SIGKILL / TerminateJobObject 终止时不应返回成功退出码"
        );

        assert_eq!(guard.tracked_count(), 0, "自然退出后必须注销句柄");
        assert!(guard.is_cancelled(), "terminate_all 必须标记已取消");
    }

    #[tokio::test]
    async fn spawn_is_rejected_after_cancel() {
        let guard = TaskProcessGuard::new("job-reject-after-cancel");
        guard.terminate_all().expect("无进程时强杀应为幂等成功");

        let error = guard
            .spawn(tree_command())
            .expect_err("取消后必须拒绝新进程登记");
        assert_eq!(error.code, ErrorCode::TaskCancelled);
    }

    #[tokio::test]
    async fn terminate_all_kills_grandchildren_not_just_direct_child() {
        let guard = TaskProcessGuard::new("job-grandchild-kill");
        let spawned = guard.spawn(tree_command()).expect("应可启动进程树");
        let parent_pid = spawned.pid;
        assert!(parent_pid > 0);

        // 等待父进程真正拉起子进程（有上限轮询，避免无界等待）
        let mut grandchildren = Vec::new();
        for _ in 0..200 {
            grandchildren = direct_children_of(parent_pid);
            if !grandchildren.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        // 某些精简环境可能不允许枚举子进程；此时跳过孙进程断言，
        // 但仍执行强杀与回收断言，绝不放宽既有断言。
        let has_grandchild = !grandchildren.is_empty();
        if !has_grandchild {
            eprintln!(
                "[tree-kill] 未能枚举到 parent={parent_pid} 的子进程，跳过孙进程断言（环境限制）"
            );
        }
        if has_grandchild {
            assert!(
                grandchildren.iter().all(|pid| is_alive(*pid)),
                "强杀前孙进程必须存活，否则该用例证明不了进程树终止"
            );
        }

        guard.terminate_all().expect("强杀应成功");
        let reports = guard.wait_all(CHILD_WAIT_TIMEOUT).await;
        assert_eq!(reports.len(), 1);
        assert!(reports[0].is_released(), "父进程必须确认退出");

        if has_grandchild {
            // 给系统留出回收窗口后逐一确认孙进程已死
            let mut alive = grandchildren.clone();
            for _ in 0..100 {
                alive.retain(|pid| is_alive(*pid));
                if alive.is_empty() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert!(
                alive.is_empty(),
                "孙进程必须随进程树一并终止，仍有存活：{alive:?}"
            );
        }
    }

    #[tokio::test]
    async fn terminate_all_kills_whole_tree_and_wait_reports_released() {
        let guard = TaskProcessGuard::new("job-tree-kill");
        let spawned = guard.spawn(tree_command()).expect("应可启动进程树");
        assert!(spawned.pid > 0, "受管启动必须返回真实 PID");
        assert_eq!(guard.tracked_count(), 1);

        let killed = guard.terminate_all().expect("强杀应成功");
        assert_eq!(killed, 1, "应报告 1 个在册进程");

        let reports = guard.wait_all(CHILD_WAIT_TIMEOUT).await;
        assert_eq!(reports.len(), 1);
        assert_eq!(
            reports[0].outcome,
            WaitOutcome::Exited,
            "整棵进程树必须在超时内被终止并回收"
        );
        assert!(reports[0].is_released(), "确认退出后才可视为已释放文件锁");
        assert_eq!(guard.tracked_count(), 0, "回收后不得残留句柄");
    }

    #[tokio::test]
    async fn multiple_children_are_all_tracked_and_killed() {
        let guard = TaskProcessGuard::new("job-multi-child");
        let first = guard.spawn(tree_command()).expect("第一个进程应可启动");
        let second = guard.spawn(tree_command()).expect("第二个进程应可启动");
        assert_ne!(first.pid, second.pid);
        assert_eq!(guard.tracked_count(), 2, "同一任务必须支持多个子进程");

        guard.terminate_all().expect("强杀应成功");
        let reports = guard.wait_all(CHILD_WAIT_TIMEOUT).await;
        assert_eq!(reports.len(), 2);
        assert!(
            reports.iter().all(WaitReport::is_released),
            "两个子进程都必须确认退出"
        );
        assert_eq!(guard.tracked_count(), 0);
    }

    #[tokio::test]
    async fn waiting_unknown_handle_is_structured_error() {
        let guard = TaskProcessGuard::new("job-unknown-handle");
        let error = guard
            .wait(ChildHandle(9999))
            .await
            .expect_err("未知句柄必须返回结构化错误");
        assert_eq!(error.code, ErrorCode::InternalIoError);
    }

    /// 整改项 1 + 5：业务侧正阻塞在 `wait()` 时，取消必须：
    /// 1. 仍能读到 PID / 元数据并终止该进程（不得因锁被占用而跳过）；
    /// 2. **`wait_all` 不得把该条目排除在回收报告之外**；
    /// 3. 并发 `wait` 收敛为同一结论，不出现对 `&mut Child` 的并发等待。
    #[tokio::test]
    async fn process_being_waited_is_still_killed_and_reported() {
        let guard = Arc::new(TaskProcessGuard::new("job-waiting-kill"));
        let spawned = guard.spawn(tree_command()).expect("应可启动进程");
        let handle = spawned.handle;
        let pid = spawned.pid;

        // 【确定性构造】直接持有槽锁，精确复现「业务侧正阻塞在 wait() 上」
        // 的状态，不依赖任务调度时序。
        let held = guard
            .lock_slot_for_test(handle)
            .await
            .expect("槽锁必须可获取");

        assert!(
            guard.tracked_pids().contains(&pid),
            "锁被占用期间 PID 元数据必须仍可读取（整改项 1 核心）"
        );

        // 【关键断言】槽锁被占用时，wait_all 仍必须把该条目纳入报告。
        // 旧实现用 `try_lock().ok()?` 过滤，会把这类条目整个丢掉，
        // 造成「报告为空 = 全都干净」的假象。
        let reports_while_locked = guard.wait_all(Duration::from_millis(50)).await;
        assert_eq!(
            reports_while_locked.len(),
            1,
            "锁被占用时 wait_all 不得漏掉该条目：{reports_while_locked:?}"
        );
        assert_eq!(reports_while_locked[0].pid, pid, "报告中的 PID 必须正确");
        assert_eq!(
            reports_while_locked[0].outcome,
            WaitOutcome::TimedOut,
            "进程仍存活（未强杀），必须如实报告超时而非静默略过"
        );
        assert!(
            !reports_while_locked[0].is_released(),
            "超时必须如实标记为未释放"
        );

        // 释放槽锁，模拟业务侧 wait 结束
        drop(held);

        // 取消：锁释放后仍必须覆盖该进程（不因任何中间状态跳过）
        let killed = guard.terminate_all().expect("强杀应成功");
        assert_eq!(killed, 1, "在册进程必须被计入强杀范围，不得跳过");

        let reports = guard.wait_all(CHILD_WAIT_TIMEOUT).await;
        assert_eq!(reports.len(), 1, "回收报告必须覆盖该条目");
        assert!(
            reports[0].is_released(),
            "强杀后必须确认退出：{:?}",
            reports[0]
        );
        assert_eq!(guard.tracked_count(), 0, "不得残留句柄");
    }

    /// 整改项 1：同一子进程被并发 `wait()` 时，所有权收敛为唯一一次等待。
    #[tokio::test]
    async fn concurrent_waits_converge_on_single_owner() {
        let guard = Arc::new(TaskProcessGuard::new("job-concurrent-wait"));
        let spawned = guard.spawn(tree_command()).expect("应可启动进程");
        let handle = spawned.handle;

        let mut tasks = Vec::new();
        for _ in 0..4 {
            let guard = Arc::clone(&guard);
            tasks.push(tokio::spawn(async move { guard.wait(handle).await }));
        }

        // 让并发等待先全部就位，再统一强杀
        tokio::time::sleep(Duration::from_millis(50)).await;
        guard.terminate_all().expect("强杀应成功");

        for task in tasks {
            let result = tokio::time::timeout(CHILD_WAIT_TIMEOUT, task)
                .await
                .expect("并发等待必须在超时内全部结束")
                .expect("等待任务不应 panic");
            // 首个持有者拿到退出状态；后到者读到同一收敛结论。
            // 句柄被首个完成者注销后，其余调用者得到结构化「句柄不存在」错误，
            // 二者都属于明确结论，绝不允许出现未定义行为或 panic。
            match result {
                Ok(_) | Err(_) => {}
            }
        }

        let reports = guard.wait_all(CHILD_WAIT_TIMEOUT).await;
        assert!(
            reports.iter().all(WaitReport::is_released),
            "并发等待后不得残留未释放条目：{reports:?}"
        );
    }

    #[tokio::test]
    async fn pipes_are_detached_to_caller() {
        let guard = TaskProcessGuard::new("job-pipes");
        let mut command = tree_command();
        command
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .stdin(Stdio::null());
        let spawned = guard.spawn(command).expect("应可启动进程");

        assert!(spawned.stdout.is_some(), "piped 的 stdout 必须交给调用方");
        assert!(spawned.stderr.is_some(), "piped 的 stderr 必须交给调用方");

        guard.terminate_all().expect("强杀应成功");
        let _ = guard.wait(spawned.handle).await;
    }
}
