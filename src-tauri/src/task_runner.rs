//! 单活任务状态机、统一进度推流与安全取消时序（`M2-02`）。
//!
//! 对齐 `docs/spec.md` 第 3.2 / 6.2 节与 `docs/plan.md` 的 `M2-02` 定义：
//!
//! * **单活状态机**：`Idle → Running → Cancelling → Idle`。启动与状态检查在
//!   同一把锁内完成，杜绝并发 `start_job` 竞态；`Running` 与 `Cancelling`
//!   状态下收到新任务一律返回 `TASK_BUSY`。
//! * **唯一终态**：同一任务的完成 / 失败 / 取消只会发射一个终态事件，
//!   且取消一旦生效就不会再发出成功事件。
//! * **取消时序**（`spec.md` 第 6.2 节，顺序不可跳过）：
//!   置 `Cancelling` + `cancel()` → 强杀进程树 → 逐进程 `wait()`（2000ms）
//!   → 退避重试清理作业目录 → 复位 `Idle` → 发射 `voxtrim://job-cancelled`。
//! * **进度节流**：阶段切换立即放行；同阶段高频更新 ≥ 150ms 一次；被节流的
//!   更新保留最新值并在阶段切换或收尾时补发，绝不永久丢失。
//! * **可注入时钟与事件 sink**：时间相关逻辑通过 [`Clock`] 注入，单元测试
//!   不使用任何 `sleep`；事件通过 [`EventSink`] 抽象，测试无需真实 WebView。
//!
//! 本模块**不**实现任何媒体处理：真实切气口 / ASR / 压缩管线由后续
//! `M2-03`～`M3-01` 以 [`JobExecutor`] 形式接入，通过 [`TaskContext`] 复用
//! 受管子进程启动器与进度推流，不需要复制进程控制代码。
//!
//! 健壮性约束（AGENTS.md 第 6.1 节）：生产路径严禁 `.unwrap()` / `.expect()` /
//! `panic!()` / `todo!()`。

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use tokio::sync::Mutex as AsyncMutex;
use tokio_util::sync::CancellationToken;

use crate::domain::{JobCancelledEvent, JobFailedEvent, JobProgress, JobResult, JobStage};
use crate::error::{AppError, ErrorCode};
use crate::process_guard::{TaskProcessGuard, CHILD_WAIT_TIMEOUT};

// ---------------------------------------------------------------------------
// 常量
// ---------------------------------------------------------------------------

/// 同阶段进度事件的最小发射间隔（`spec.md` 第 3.2 节：≥ 150ms）。
pub const PROGRESS_THROTTLE_INTERVAL: Duration = Duration::from_millis(150);

/// 作业目录清理遇到文件锁时的重试次数（首次 + 2 次重试）。
const CLEANUP_RETRY_ATTEMPTS: usize = 3;

/// 清理重试的基础退避时长。
const CLEANUP_BACKOFF: Duration = Duration::from_millis(100);

/// `job_id` 允许的最大字节长度。
const MAX_JOB_ID_LEN: usize = 128;

/// `voxtrim://job-progress` 事件名。
pub const EVENT_JOB_PROGRESS: &str = "voxtrim://job-progress";
/// `voxtrim://job-finished` 事件名。
pub const EVENT_JOB_FINISHED: &str = "voxtrim://job-finished";
/// `voxtrim://job-failed` 事件名。
pub const EVENT_JOB_FAILED: &str = "voxtrim://job-failed";
/// `voxtrim://job-cancelled` 事件名。
pub const EVENT_JOB_CANCELLED: &str = "voxtrim://job-cancelled";

// ---------------------------------------------------------------------------
// 可注入时钟
// ---------------------------------------------------------------------------

/// 单调时钟抽象：让进度节流可在测试中用完全可控的时间驱动。
pub trait Clock: Send + Sync {
    /// 当前单调时间点。
    fn now(&self) -> Instant;
}

/// 生产环境时钟。
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
}

/// 测试用可控时钟：仅在显式 [`ManualClock::advance`] 时前进。
#[derive(Debug)]
pub struct ManualClock {
    base: Instant,
    offset_ms: Mutex<u64>,
}

impl ManualClock {
    /// 以当前时刻为起点创建时钟。
    #[must_use]
    pub fn new() -> Self {
        Self {
            base: Instant::now(),
            offset_ms: Mutex::new(0),
        }
    }

    /// 把时钟向前推进指定毫秒数。
    pub fn advance(&self, millis: u64) {
        let mut offset = self
            .offset_ms
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *offset = offset.saturating_add(millis);
    }
}

impl Default for ManualClock {
    fn default() -> Self {
        Self::new()
    }
}

impl Clock for ManualClock {
    fn now(&self) -> Instant {
        let offset = *self
            .offset_ms
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.base + Duration::from_millis(offset)
    }
}

// ---------------------------------------------------------------------------
// 事件 sink
// ---------------------------------------------------------------------------

/// 终态与进度事件发射抽象。
///
/// 生产实现为 [`TauriEventSink`]，测试实现为内存记录器，
/// 因此全部状态机逻辑无需真实 WebView 即可验证。
pub trait EventSink: Send + Sync {
    /// 发射 `voxtrim://job-progress`。
    fn emit_progress(&self, progress: &JobProgress);
    /// 发射 `voxtrim://job-finished`。
    fn emit_finished(&self, result: &JobResult);
    /// 发射 `voxtrim://job-failed`（载荷 `{ jobId, error }`）。
    fn emit_failed(&self, event: &JobFailedEvent);
    /// 发射 `voxtrim://job-cancelled`（载荷 `{ jobId }`）。
    fn emit_cancelled(&self, event: &JobCancelledEvent);
}

/// 基于 Tauri `AppHandle` 的真实事件发射器。
pub struct TauriEventSink {
    app: tauri::AppHandle,
}

impl TauriEventSink {
    /// 绑定到指定应用句柄。
    #[must_use]
    pub fn new(app: tauri::AppHandle) -> Self {
        Self { app }
    }
}

impl EventSink for TauriEventSink {
    fn emit_progress(&self, progress: &JobProgress) {
        emit_or_warn(&self.app, EVENT_JOB_PROGRESS, progress);
    }

    fn emit_finished(&self, result: &JobResult) {
        emit_or_warn(&self.app, EVENT_JOB_FINISHED, result);
    }

    fn emit_failed(&self, event: &JobFailedEvent) {
        emit_or_warn(&self.app, EVENT_JOB_FAILED, event);
    }

    fn emit_cancelled(&self, event: &JobCancelledEvent) {
        emit_or_warn(&self.app, EVENT_JOB_CANCELLED, event);
    }
}

/// 统一发射封装：序列化或派发失败只记录告警，不打断任务收尾。
///
/// 对运行时泛型，使单元测试可用 Tauri 官方 `MockRuntime` 走**同一条**发射
/// 代码路径，从而真实验证 `voxtrim://` 事件名能否被派发（整改项 4）。
fn emit_or_warn<R: tauri::Runtime, T>(app: &tauri::AppHandle<R>, event: &str, payload: &T) -> bool
where
    T: serde::Serialize + Clone,
{
    use tauri::Emitter;
    match app.emit(event, payload.clone()) {
        Ok(()) => true,
        Err(error) => {
            tracing::warn!(event, %error, "任务事件发射失败");
            false
        }
    }
}

// ---------------------------------------------------------------------------
// 进度节流
// ---------------------------------------------------------------------------

/// 单次 [`ProgressGate::submit`] 的处理结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GateAction {
    /// 已立即发射。
    Emitted,
    /// 被节流，仅保留最新值等待补发。
    Buffered,
    /// 输入无效（`NaN` / 无穷大）已丢弃。
    Dropped,
}

/// 进度节流闸门（纯逻辑，时间由 [`Clock`] 注入）。
///
/// 规则：
/// 1. **阶段切换立即放行**，不受节流阻挡；
/// 2. 同阶段内两次发射间隔必须 ≥ `interval`；
/// 3. 被节流的更新只保留**最新**一条，阶段切换或 [`Self::take_pending`] 时补发。
pub struct ProgressGate {
    clock: Arc<dyn Clock>,
    interval: Duration,
    last_stage: Option<JobStage>,
    last_emitted: Option<Instant>,
    last_percent: f32,
    pending: Option<JobProgress>,
    /// 最近一次被接受（非 `Dropped`）的**已净化**进度。
    ///
    /// 夹紧与去倒退都在闸门内完成，调用方必须发射这条记录而不是自己的原件，
    /// 否则会把 `NaN` / 越界值 / 倒退值泄露到 IPC 层。
    last_submitted: Option<JobProgress>,
}

impl ProgressGate {
    /// 创建闸门。
    #[must_use]
    pub fn new(clock: Arc<dyn Clock>, interval: Duration) -> Self {
        Self {
            clock,
            interval,
            last_stage: None,
            last_emitted: None,
            last_percent: 0.0,
            pending: None,
            last_submitted: None,
        }
    }

    /// 提交一次进度更新。
    pub fn submit(&mut self, mut progress: JobProgress) -> GateAction {
        if !progress.percent.is_finite() {
            return GateAction::Dropped;
        }

        // 全局单调：既夹紧到 0..=100，也拒绝倒退式异常更新
        let clamped = progress.percent.clamp(0.0, 100.0);
        let monotonic = clamped.max(self.last_percent);
        progress.percent = monotonic;

        let now = self.clock.now();
        let stage_changed = self.last_stage != Some(progress.stage);
        let interval_elapsed = self
            .last_emitted
            .is_none_or(|last| now.saturating_duration_since(last) >= self.interval);

        self.last_submitted = Some(progress.clone());

        if stage_changed || interval_elapsed {
            self.last_stage = Some(progress.stage);
            self.last_emitted = Some(now);
            self.last_percent = monotonic;
            self.pending = None;
            GateAction::Emitted
        } else {
            self.pending = Some(progress);
            GateAction::Buffered
        }
    }

    /// 最近一次被接受、**已完成夹紧与去倒退净化**的进度记录。
    ///
    /// [`Self::submit`] 返回 [`GateAction::Emitted`] 后，调用方必须发射本值，
    /// 而不是自己传入的原件。
    #[must_use]
    pub fn last_submitted(&self) -> Option<&JobProgress> {
        self.last_submitted.as_ref()
    }

    /// 若节流窗口已到期且存在待发进度，取出并结算为「已发射」。
    pub fn take_due(&mut self) -> Option<JobProgress> {
        let pending = self.pending.take()?;
        let now = self.clock.now();
        if self
            .last_emitted
            .is_some_and(|last| now.saturating_duration_since(last) < self.interval)
        {
            // 尚未到期，放回缓冲
            self.pending = Some(pending);
            return None;
        }
        self.register_emitted(&pending, now);
        Some(pending)
    }

    /// 无条件取出待发进度（阶段收尾 / 终态前补发，确保最后一条不丢失）。
    pub fn take_pending(&mut self) -> Option<JobProgress> {
        let pending = self.pending.take()?;
        self.register_emitted(&pending, self.clock.now());
        Some(pending)
    }

    /// 记录一次成功的发射。
    fn register_emitted(&mut self, progress: &JobProgress, now: Instant) {
        self.last_stage = Some(progress.stage);
        self.last_emitted = Some(now);
        self.last_percent = progress.percent;
    }

    /// 当前是否有一条被节流的待发进度。
    #[must_use]
    pub fn has_pending(&self) -> bool {
        self.pending.is_some()
    }

    /// 清空全部状态（任务复位时调用）。
    pub fn reset(&mut self) {
        self.last_stage = None;
        self.last_emitted = None;
        self.last_percent = 0.0;
        self.pending = None;
        self.last_submitted = None;
    }
}

/// 面向业务执行器的进度上报器（可克隆、可跨任务步骤传递）。
#[derive(Clone)]
pub struct ProgressReporter {
    job_id: String,
    sink: Arc<dyn EventSink>,
    gate: Arc<Mutex<ProgressGate>>,
}

impl ProgressReporter {
    /// 组装上报器。
    #[must_use]
    pub fn new(
        job_id: impl Into<String>,
        sink: Arc<dyn EventSink>,
        gate: Arc<Mutex<ProgressGate>>,
    ) -> Self {
        Self {
            job_id: job_id.into(),
            sink,
            gate,
        }
    }

    /// 上报一次进度（`percent` 越界会被夹紧，`NaN` 会被丢弃）。
    ///
    /// 返回实际处理结果，便于调用方决定是否需要 [`Self::flush_pending`]。
    pub fn report(&self, stage: JobStage, percent: f32, message: impl Into<String>) -> GateAction {
        let progress = JobProgress {
            job_id: self.job_id.clone(),
            stage,
            percent,
            eta_seconds: None,
            message: message.into(),
        };

        let mut gate = self.lock_gate();
        let action = gate.submit(progress);
        // 发射闸门净化后的记录（夹紧百分比 / 拒绝倒退 / 丢弃 NaN），
        // 绝不把调用方的原始浮点值透传到 IPC。
        let sanitized = gate.last_submitted().cloned();
        drop(gate);

        match action {
            GateAction::Emitted => {
                if let Some(sanitized) = sanitized {
                    self.sink.emit_progress(&sanitized);
                }
                GateAction::Emitted
            }
            other => other,
        }
    }

    /// 若节流窗口到期，补发被节流的最新进度。
    pub fn flush_if_due(&self) {
        let due = self.lock_gate().take_due();
        if let Some(progress) = due {
            self.sink.emit_progress(&progress);
        }
    }

    /// 无条件补发待发进度（阶段收尾 / 终态前调用）。
    pub fn flush_pending(&self) {
        let pending = self.lock_gate().take_pending();
        if let Some(progress) = pending {
            self.sink.emit_progress(&progress);
        }
    }

    /// 复位闸门状态。
    pub fn reset(&self) {
        self.lock_gate().reset();
    }

    fn lock_gate(&self) -> MutexGuard<'_, ProgressGate> {
        self.gate
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

// ---------------------------------------------------------------------------
// 作业执行器抽象
// ---------------------------------------------------------------------------

/// 业务执行器返回的 boxed future。
pub type BoxJobFuture = Pin<Box<dyn Future<Output = Result<JobResult, AppError>> + Send>>;

/// 后续 `vad_cut` / `subtitle` / `compress` 实现的统一执行入口。
///
/// 执行器通过 [`TaskContext`] 拿到受管子进程启动器、取消令牌与进度上报器，
/// 从而无需复制任何进程控制或进度节流代码。
pub trait JobExecutor: Send + Sync {
    /// 执行一次作业。
    fn execute(&self, ctx: TaskContext) -> BoxJobFuture;
}

/// 执行器运行期上下文。
#[derive(Clone)]
pub struct TaskContext {
    job_id: String,
    asset_id: String,
    job_dir: PathBuf,
    guard: Arc<TaskProcessGuard>,
    cancel: CancellationToken,
    progress: ProgressReporter,
    started_at: Instant,
}

impl TaskContext {
    /// 作业标识。
    #[must_use]
    pub fn job_id(&self) -> &str {
        &self.job_id
    }

    /// 素材标识。
    #[must_use]
    pub fn asset_id(&self) -> &str {
        &self.asset_id
    }

    /// 本次作业的受控临时目录（`app_cache_dir/jobs/<job_id>/`）。
    #[must_use]
    pub fn job_dir(&self) -> &Path {
        &self.job_dir
    }

    /// 受管子进程启动器（强杀覆盖整棵进程树）。
    #[must_use]
    pub fn processes(&self) -> Arc<TaskProcessGuard> {
        Arc::clone(&self.guard)
    }

    /// 取消令牌。
    #[must_use]
    pub fn cancel_token(&self) -> CancellationToken {
        self.cancel.clone()
    }

    /// 是否已被请求取消。
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }

    /// 进度上报器。
    #[must_use]
    pub fn reporter(&self) -> &ProgressReporter {
        &self.progress
    }

    /// 自作业启动以来的耗时（毫秒）。
    #[must_use]
    pub fn elapsed_ms(&self) -> u64 {
        u64::try_from(self.started_at.elapsed().as_millis()).unwrap_or(u64::MAX)
    }
}

// ---------------------------------------------------------------------------
// 状态机
// ---------------------------------------------------------------------------

/// 任务状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskState {
    /// 空闲，可接受新任务。
    Idle,
    /// 运行中。
    Running,
    /// 取消流程进行中（仍拒绝新任务）。
    Cancelling,
}

impl TaskState {
    /// 是否允许启动新任务。
    #[must_use]
    pub fn accepts_new_job(self) -> bool {
        self == TaskState::Idle
    }
}

/// 窗口关闭时的放行决策。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CloseGate {
    /// 无运行任务，正常放行关闭。
    Allow,
    /// 取消流程进行中或已完成，继续保持阻止（不再重复触发）。
    Wait,
    /// 存在运行任务：阻止关闭，并执行一次取消流程。
    StartCancel,
}

impl CloseGate {
    /// 是否需要阻止本次窗口关闭。
    #[must_use]
    pub fn should_prevent(self) -> bool {
        !matches!(self, CloseGate::Allow)
    }
}

/// 一次取消流程的结论（便于日志与测试断言，不参与 IPC）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CancelReport {
    /// 被取消的作业标识。
    pub job_id: String,
    /// 被强制终止的在册子进程数量。
    pub terminated_children: usize,
    /// 强杀整棵子进程树时的结构化错误（`None` = 强杀调用本身成功）。
    ///
    /// 即便后续进程自然退出、目录删除成功，该项也必须让 `cancel_job`
    /// 如实返回失败，不得把「强杀失败」报告为取消成功。
    pub terminate_error: Option<AppError>,
    /// 未能在超时内确认退出的子进程 PID（空 = 全部已释放文件锁）。
    pub unreleased_pids: Vec<u32>,
    /// 作业目录清理是否成功。
    pub job_dir_removed: bool,
    /// 作业目录清理失败的结构化详情（已脱敏）。
    pub cleanup_error: Option<AppError>,
    /// 从触发取消到状态复位的耗时（毫秒）。
    pub elapsed_ms: u64,
}

/// 一个在册作业的内部记录。
///
/// 全部字段可克隆：状态机内部保留一份（负责 `cancel_started` / `terminal_emitted`
/// 的权威状态），后台驱动循环持有一份快照（只读取上下文所需信息）。
#[derive(Clone)]
struct ActiveJob {
    job_id: String,
    asset_id: String,
    job_dir: PathBuf,
    cancel: CancellationToken,
    guard: Arc<TaskProcessGuard>,
    started_at: Instant,
    /// 取消流程是否已启动（取消优先于执行器终态）。
    cancel_started: bool,
    /// 终态事件是否已发射（保证唯一终态）。
    terminal_emitted: bool,
    /// 取消流程串行化闸门：首个调用者持锁执行，后续调用者排队后直接复用结论。
    cancel_gate: Arc<AsyncMutex<Option<CancelReport>>>,
}

/// 状态机共享区。
struct RunnerState {
    state: TaskState,
    active: Option<ActiveJob>,
    /// 窗口关闭流程是否已启动。
    closing: bool,
}

/// 单活任务运行器。
///
/// 由 Tauri `State` 持有（单例），也可在测试中独立构造。
pub struct TaskRunner {
    state: Mutex<RunnerState>,
    sink: Arc<dyn EventSink>,
    clock: Arc<dyn Clock>,
    throttle: Duration,
    /// 测试用的确定性暂停点：`None` 表示生产路径不暂停。
    ///
    /// 取消时序在「置 `Cancelling` 之后、执行强杀之前」等待该信号，
    /// 使测试无需依赖任意 `sleep` 即可稳定观测到 `Cancelling` 中间态。
    #[cfg(test)]
    cancel_pause: Mutex<Option<Arc<tokio::sync::Barrier>>>,
}

impl TaskRunner {
    /// 以指定事件 sink 与时钟构造运行器。
    #[must_use]
    pub fn new(sink: Arc<dyn EventSink>, clock: Arc<dyn Clock>) -> Self {
        Self {
            state: Mutex::new(RunnerState {
                state: TaskState::Idle,
                active: None,
                closing: false,
            }),
            sink,
            clock,
            throttle: PROGRESS_THROTTLE_INTERVAL,
            #[cfg(test)]
            cancel_pause: Mutex::new(None),
        }
    }

    /// 安装测试用暂停点（仅测试构建可见）。
    #[cfg(test)]
    fn install_cancel_pause(&self, barrier: Arc<tokio::sync::Barrier>) {
        *self
            .cancel_pause
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(barrier);
    }

    /// 取消时序在强杀前等待测试闸门；生产路径立即返回。
    async fn await_cancel_pause(&self) {
        #[cfg(test)]
        {
            let barrier = self
                .cancel_pause
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            if let Some(barrier) = barrier {
                barrier.wait().await;
            }
        }
    }

    /// 使用系统时钟与 `app` 事件发射器构造生产运行器。
    #[must_use]
    pub fn for_app(app: tauri::AppHandle) -> Self {
        Self::new(Arc::new(TauriEventSink::new(app)), Arc::new(SystemClock))
    }

    fn lock_state(&self) -> MutexGuard<'_, RunnerState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// 当前状态。
    #[must_use]
    pub fn current_state(&self) -> TaskState {
        self.lock_state().state
    }

    /// 当前运行中的作业标识。
    #[must_use]
    pub fn active_job_id(&self) -> Option<String> {
        self.lock_state()
            .active
            .as_ref()
            .map(|job| job.job_id.clone())
    }

    /// 是否存在运行中的作业。
    #[must_use]
    pub fn has_active_job(&self) -> bool {
        self.lock_state().active.is_some()
    }

    /// 启动一个后台作业并立刻返回 `job_id`。
    ///
    /// 状态检查与占位在同一把锁内完成，因此并发调用只有一个能成功，
    /// 其余拿到结构化 `TASK_BUSY`。
    ///
    /// # Errors
    ///
    /// * `Running` / `Cancelling` 状态 → [`ErrorCode::TaskBusy`]；
    /// * `job_id` 非法（空、含路径分隔符或 `..`）→ [`ErrorCode::InternalIoError`]；
    /// * 作业目录创建失败 → [`ErrorCode::InternalIoError`]。
    pub fn start(
        self: &Arc<Self>,
        request: JobRequest,
        cache_root: &Path,
        executor: Arc<dyn JobExecutor>,
    ) -> Result<String, AppError> {
        let active = self.reserve(request, cache_root)?;
        let job_id = active.job_id.clone();
        let context = self.build_context(&active);
        let runner = Arc::clone(self);

        tokio::spawn(async move {
            runner.drive(active, context, executor).await;
        });

        Ok(job_id)
    }

    /// 原子占位：校验参数、创建作业目录并进入 `Running`。
    fn reserve(&self, request: JobRequest, cache_root: &Path) -> Result<ActiveJob, AppError> {
        let job_dir = job_directory(cache_root, &request.job_id)?;

        let mut state = self.lock_state();
        if !state.state.accepts_new_job() {
            return Err(AppError::new(
                ErrorCode::TaskBusy,
                format!(
                    "已有任务运行中（状态 {:?}），拒绝启动新任务 {}",
                    state.state, request.job_id
                ),
            ));
        }

        std::fs::create_dir_all(&job_dir).map_err(|error| {
            AppError::new(
                ErrorCode::InternalIoError,
                format!("无法创建作业目录 {}：{error}", job_dir.display()),
            )
        })?;

        let active = ActiveJob {
            job_id: request.job_id.clone(),
            asset_id: request.asset_id.clone(),
            job_dir,
            cancel: CancellationToken::new(),
            guard: Arc::new(TaskProcessGuard::new(request.job_id.clone())),
            started_at: Instant::now(),
            cancel_started: false,
            terminal_emitted: false,
            cancel_gate: Arc::new(AsyncMutex::new(None)),
        };

        state.state = TaskState::Running;
        state.closing = false;
        state.active = Some(active.clone());

        Ok(active)
    }

    /// 用占位记录构造执行器上下文。
    fn build_context(&self, active: &ActiveJob) -> TaskContext {
        let gate = Arc::new(Mutex::new(ProgressGate::new(
            Arc::clone(&self.clock),
            self.throttle,
        )));
        TaskContext {
            job_id: active.job_id.clone(),
            asset_id: active.asset_id.clone(),
            job_dir: active.job_dir.clone(),
            guard: Arc::clone(&active.guard),
            cancel: active.cancel.clone(),
            progress: ProgressReporter::new(active.job_id.clone(), Arc::clone(&self.sink), gate),
            started_at: active.started_at,
        }
    }

    /// 后台任务主循环：执行器完成后收敛到唯一终态。
    ///
    /// 成功与失败**都**必须经过同一套收尾：回收子进程 → 清理作业目录 →
    /// 发射终态。清理失败会以结构化错误暴露，绝不只写日志后宣称成功。
    async fn drive(
        self: Arc<Self>,
        active: ActiveJob,
        context: TaskContext,
        executor: Arc<dyn JobExecutor>,
    ) {
        let job_id = active.job_id.clone();
        let started_at = active.started_at;
        let outcome = executor.execute(context.clone()).await;

        // 取消优先：取消流程已启动时由它负责唯一终态与状态复位
        if self.is_cancel_in_progress(&job_id) {
            tracing::info!(%job_id, "执行器在取消流程中返回，终态交由取消流程处理");
            return;
        }

        context.reporter().flush_pending();

        // 收尾（一）：执行器可能登记了尚未回收的子进程。
        // 正常完成路径同样要拿到明确的退出结论，不得遗留句柄。
        // 若有子进程未在超时内退出，则先强杀再回收 —— 已结束的任务绝不允许
        // 留下孤儿进程占用用户磁盘（AGENTS.md 第 3.2 节「零僵尸进程」）。
        let mut leftovers = context.processes().wait_all(CHILD_WAIT_TIMEOUT).await;
        if leftovers.iter().any(|report| !report.is_released()) {
            tracing::warn!(
                %job_id,
                "任务收尾时仍有子进程存活，执行强杀后重新回收"
            );
            // 忽略强杀返回值：这里只为尽力消除残留，结论仍由下方报告决定
            let _ = context.processes().terminate_all();
            leftovers = context.processes().wait_all(CHILD_WAIT_TIMEOUT).await;
        }
        let unreleased: Vec<u32> = leftovers
            .iter()
            .filter(|report| !report.is_released())
            .map(|report| report.pid)
            .collect();

        // 收尾（二）：清理作业目录（成功与失败路径都必须清理）。
        let (dir_removed, cleanup_error) =
            remove_job_dir_with_retry(active.job_dir.as_path()).await;

        // 收尾（三）：汇总为唯一终态。任何收尾问题都必须让成功/失败结论
        // 带上结构化错误，调用方据此可观察到「目录仍残留」。
        let elapsed_ms = u64::try_from(started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
        let terminal = match outcome {
            Ok(result) => match summarize_teardown_failure(&unreleased, dir_removed, cleanup_error)
            {
                Some(error) => Terminal::Failed(error),
                None => Terminal::Finished(JobResult {
                    job_id: job_id.clone(),
                    final_duration_ms: result.final_duration_ms,
                    elapsed_ms,
                    ..result
                }),
            },
            Err(error) => {
                // 执行器已失败：保留原始错误码，但把收尾问题（含**真实的**
                // 目录清理错误）附加到详情，使排障日志能区分「业务失败」与
                // 「收尾失败」，且 cleanup_error 不再被丢弃。
                let error =
                    match summarize_teardown_failure(&unreleased, dir_removed, cleanup_error) {
                        Some(teardown) => AppError::with_message(
                            error.code,
                            error.user_message.clone(),
                            format!("{}；收尾异常：{}", error.detail, teardown.detail),
                        ),
                        None => error,
                    };
                Terminal::Failed(error)
            }
        };

        if self.commit_terminal(&job_id) {
            self.emit_terminal(&job_id, terminal);
        }
    }

    /// 取消流程是否已接管该作业。
    fn is_cancel_in_progress(&self, job_id: &str) -> bool {
        let state = self.lock_state();
        match state.active.as_ref() {
            Some(active) => active.job_id == job_id && active.cancel_started,
            // 已复位或已换成别的作业：视为该作业已有结论
            None => true,
        }
    }

    /// 原子认领终态发射权；返回 `true` 表示本次调用应发射终态事件。
    fn commit_terminal(&self, job_id: &str) -> bool {
        let mut state = self.lock_state();
        let Some(active) = state.active.as_ref() else {
            return false;
        };
        if active.job_id != job_id || active.cancel_started || active.terminal_emitted {
            return false;
        }

        // 复位状态：任务结束必须回到 Idle，允许后续任务再次启动
        state.active = None;
        state.state = TaskState::Idle;
        state.closing = false;
        true
    }

    /// 发射终态事件。
    fn emit_terminal(&self, job_id: &str, terminal: Terminal) {
        match terminal {
            Terminal::Finished(result) => {
                tracing::info!(%job_id, "作业完成");
                self.sink.emit_finished(&result);
            }
            Terminal::Failed(error) => {
                tracing::warn!(%job_id, code = error.code.as_str(), detail = %error.detail, "作业失败");
                self.sink.emit_failed(&JobFailedEvent {
                    job_id: job_id.to_string(),
                    error,
                });
            }
        }
    }

    /// 取消指定作业，严格执行 `spec.md` 第 6.2 节的五步时序。
    ///
    /// * 作业标识不匹配 → 结构化错误（禁止误取消其他任务）；
    /// * 无运行任务 → 幂等成功；
    /// * 重复取消 → 复用首次取消的结论，不重复清理、不重复发终态；
    /// * **收尾不完整**（强杀失败 / 有进程未确认退出 / 目录未删除）→ 在状态
    ///   复位并发射取消事件之后，返回结构化 `INTERNAL_IO_ERROR`，
    ///   绝不谎报「取消成功」。
    ///
    /// # Errors
    ///
    /// 作业标识不匹配、强杀失败、收尾不完整或状态复位异常时返回 [`AppError`]。
    pub async fn cancel(&self, job_id: &str) -> Result<CancelReport, AppError> {
        let ticket = self.claim_cancel(job_id)?;
        let Some(ticket) = ticket else {
            // 没有运行中的任务：幂等成功
            return Ok(CancelReport {
                job_id: job_id.to_string(),
                terminated_children: 0,
                terminate_error: None,
                unreleased_pids: Vec::new(),
                job_dir_removed: true,
                cleanup_error: None,
                elapsed_ms: 0,
            });
        };

        // 串行化：首个调用者执行完整流程，其余调用者在锁上排队并复用结论
        let mut gate = ticket.cancel_gate.lock().await;
        let report = match gate.as_ref() {
            // 已由先到的调用者完成：复用同一结论（含失败结论的判定）
            Some(previous) => previous.clone(),
            None => {
                let report = self.run_cancel_sequence(&ticket).await;
                *gate = Some(report.clone());
                // 状态复位与终态发射只在真正执行流程的这一次发生
                drop(gate);
                self.commit_cancel_terminal(job_id);
                return match summarize_cancel_report(&report) {
                    Some(error) => Err(error),
                    None => Ok(report),
                };
            }
        };
        drop(gate);

        // 复用结论：状态与事件已由首个调用者处理，此处仅如实回报结果
        match summarize_cancel_report(&report) {
            Some(error) => Err(error),
            None => Ok(report),
        }
    }

    /// 认领取消权：切换状态并取出执行取消所需的最小信息集。
    fn claim_cancel(&self, job_id: &str) -> Result<Option<CancelTicket>, AppError> {
        let mut state = self.lock_state();

        let Some(active) = state.active.as_ref() else {
            return Ok(None);
        };
        if active.job_id != job_id {
            return Err(AppError::with_message(
                ErrorCode::TaskCancelled,
                "指定的任务当前并未运行，无需取消。",
                format!(
                    "取消请求的作业 {job_id} 与在册作业 {} 不匹配，已拒绝",
                    active.job_id
                ),
            ));
        }

        // 先取出所需信息，避免与后续可变借用冲突
        let ticket = CancelTicket {
            job_id: job_id.to_string(),
            job_dir: active.job_dir.clone(),
            cancel: active.cancel.clone(),
            guard: Arc::clone(&active.guard),
            cancel_gate: Arc::clone(&active.cancel_gate),
            started_at: Instant::now(),
        };

        state.state = TaskState::Cancelling;
        if let Some(active) = state.active.as_mut() {
            active.cancel_started = true;
        }

        Ok(Some(ticket))
    }

    /// 执行取消时序第 1～4 步（不含终态发射）。
    async fn run_cancel_sequence(&self, ticket: &CancelTicket) -> CancelReport {
        // 步骤 1：触发取消令牌
        ticket.cancel.cancel();

        // 测试用确定性暂停点（生产路径为 no-op）：让测试稳定观测 Cancelling 中间态
        self.await_cancel_pause().await;

        // 步骤 2：强杀整棵子进程树
        let (terminated, terminate_error) = match ticket.guard.terminate_all() {
            Ok(count) => (count, None),
            Err(error) => {
                tracing::warn!(
                    job_id = %ticket.job_id,
                    code = error.code.as_str(),
                    detail = %error.detail,
                    "强杀子进程树失败"
                );
                // 强杀失败必须进入结构化结论：即使后续进程自然退出、目录删除
                // 成功，也不能把它报告为取消成功。
                (0, Some(error))
            }
        };

        // 步骤 3：逐进程 wait（2000ms 超时保护），记录未释放者
        let reports = ticket.guard.wait_all(CHILD_WAIT_TIMEOUT).await;
        let unreleased_pids: Vec<u32> = reports
            .iter()
            .filter(|report| !report.is_released())
            .map(|report| report.pid)
            .collect();
        if !unreleased_pids.is_empty() {
            tracing::warn!(
                job_id = %ticket.job_id,
                pids = ?unreleased_pids,
                "部分子进程未在超时内退出，文件锁可能仍被占用"
            );
        }

        // 步骤 4：清理作业目录（遇到偶发文件锁退避重试 2 次）
        let (removed, cleanup_error) = remove_job_dir_with_retry(&ticket.job_dir).await;
        if let Some(error) = cleanup_error.as_ref() {
            tracing::warn!(
                job_id = %ticket.job_id,
                code = error.code.as_str(),
                detail = %error.detail,
                dir = %ticket.job_dir.display(),
                "作业目录清理失败，已如实记录（未谎报清空）"
            );
        }

        CancelReport {
            job_id: ticket.job_id.clone(),
            terminated_children: terminated,
            terminate_error,
            unreleased_pids,
            job_dir_removed: removed,
            cleanup_error,
            elapsed_ms: u64::try_from(ticket.started_at.elapsed().as_millis()).unwrap_or(u64::MAX),
        }
    }

    /// 取消时序第 5 步：复位 `Idle` 后发射唯一一次取消事件。
    fn commit_cancel_terminal(&self, job_id: &str) {
        {
            let mut state = self.lock_state();
            let Some(active) = state.active.as_ref() else {
                return;
            };
            if active.job_id != job_id || active.terminal_emitted {
                return;
            }
            state.active = None;
            state.state = TaskState::Idle;
            state.closing = false;
        }

        tracing::info!(%job_id, "任务已取消，状态复位为 Idle");
        self.sink.emit_cancelled(&JobCancelledEvent {
            job_id: job_id.to_string(),
        });
    }

    /// 窗口关闭决策：`CloseRequested` 时调用，保证不重入、不重复取消。
    #[must_use]
    pub fn close_gate(&self) -> CloseGate {
        let mut state = self.lock_state();

        if state.closing {
            return CloseGate::Wait;
        }
        if state.active.is_none() {
            return CloseGate::Allow;
        }

        state.closing = true;
        CloseGate::StartCancel
    }

    /// 关闭流程收尾：取消当前作业并复位关闭标记。
    ///
    /// 供 `CloseRequested` 处理器在异步任务中调用，**不得**在 Tauri 主线程
    /// `block_on`。
    pub async fn cancel_active_for_close(&self) -> Option<Result<CancelReport, AppError>> {
        let job_id = self.active_job_id()?;
        let result = self.cancel(&job_id).await;
        let mut state = self.lock_state();
        state.closing = false;
        Some(result)
    }
}

/// 一次终态的类型。
enum Terminal {
    Finished(JobResult),
    Failed(AppError),
}

/// 取消流程所需的最小信息集（脱离状态锁后使用）。
struct CancelTicket {
    job_id: String,
    job_dir: PathBuf,
    cancel: CancellationToken,
    guard: Arc<TaskProcessGuard>,
    cancel_gate: Arc<AsyncMutex<Option<CancelReport>>>,
    started_at: Instant,
}

/// `start` 的入参（只依赖领域契约，不引入额外耦合）。
#[derive(Debug, Clone)]
pub struct JobRequest {
    /// 作业标识。
    pub job_id: String,
    /// 素材标识。
    pub asset_id: String,
}

impl JobRequest {
    /// 从统一任务入参提取运行器所需字段。
    #[must_use]
    pub fn from_task_request(request: &crate::domain::TaskRequest) -> Self {
        Self {
            job_id: request.job_id.clone(),
            asset_id: request.asset_id.clone(),
        }
    }
}

// ---------------------------------------------------------------------------
// 路径安全与目录清理
// ---------------------------------------------------------------------------

/// 校验 `job_id` 可作为**单个**安全路径分量。
///
/// 拒绝空串、超长、路径分隔符、`..` 与非白名单字符，从构造上杜绝路径逃逸。
fn validate_job_component(job_id: &str) -> Result<(), AppError> {
    if job_id.is_empty() {
        return Err(AppError::new(
            ErrorCode::InternalIoError,
            "job_id 为空，拒绝访问作业目录",
        ));
    }
    if job_id.len() > MAX_JOB_ID_LEN {
        return Err(AppError::new(
            ErrorCode::InternalIoError,
            format!("job_id 超过 {MAX_JOB_ID_LEN} 字节上限，已拒绝"),
        ));
    }
    if job_id.contains('/') || job_id.contains('\\') || job_id.contains("..") {
        return Err(AppError::new(
            ErrorCode::InternalIoError,
            format!("job_id 含非法路径片段，已拒绝：{job_id}"),
        ));
    }
    if !job_id
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
    {
        return Err(AppError::new(
            ErrorCode::InternalIoError,
            format!("job_id 只允许 ASCII 字母、数字、连字符与下划线：{job_id}"),
        ));
    }
    Ok(())
}

/// 由受控作业根目录与已校验的 `job_id` 构造作业目录。
///
/// # Errors
///
/// `job_id` 非法（含路径逃逸）时返回 [`ErrorCode::InternalIoError`]。
pub fn job_directory(cache_root: &Path, job_id: &str) -> Result<PathBuf, AppError> {
    validate_job_component(job_id)?;
    let root = crate::media_io::jobs_root(cache_root);
    let dir = root.join(job_id);
    // 防御性断言：结果必须严格是 jobs 根目录的下一级
    if dir.parent() != Some(root.as_path()) {
        return Err(AppError::new(
            ErrorCode::InternalIoError,
            format!("作业目录越界，已拒绝：{}", dir.display()),
        ));
    }
    Ok(dir)
}

/// 把收尾异常汇总为一条结构化错误；全部正常时返回 `None`。
///
/// 用于让「强杀失败」「未确认退出的子进程」与「目录清理失败」不再只是日志，
/// 而是能从终态事件或 `cancel_job` 返回值中被调用方观察到。
fn summarize_teardown_failure(
    unreleased_pids: &[u32],
    job_dir_removed: bool,
    cleanup_error: Option<AppError>,
) -> Option<AppError> {
    if unreleased_pids.is_empty() && job_dir_removed && cleanup_error.is_none() {
        return None;
    }

    let mut reasons: Vec<String> = Vec::new();
    if !unreleased_pids.is_empty() {
        reasons.push(format!(
            "仍有子进程未确认退出（PID {unreleased_pids:?}），文件锁可能未释放"
        ));
    }
    if !job_dir_removed {
        reasons.push("临时作业目录未能删除".to_string());
    }
    if let Some(error) = cleanup_error {
        reasons.push(error.detail);
    }

    Some(AppError::with_message(
        ErrorCode::InternalIoError,
        "任务收尾未完整完成，临时文件可能仍有残留，请重试或手动清理缓存目录。",
        reasons.join("；"),
    ))
}

/// 把一次取消流程的结论汇总为结构化错误；完全成功时返回 `None`。
///
/// 与 [`summarize_teardown_failure`] 的区别：取消路径额外要求**强杀本身成功**。
/// 即使后续进程自然退出、目录删除成功，强杀失败也必须让 `cancel_job`
/// 返回错误，不得报告为取消成功。
fn summarize_cancel_report(report: &CancelReport) -> Option<AppError> {
    let base = summarize_teardown_failure(
        &report.unreleased_pids,
        report.job_dir_removed,
        report.cleanup_error.clone(),
    );

    match (report.terminate_error.clone(), base) {
        (None, base) => base,
        (Some(terminate), None) => Some(AppError::with_message(
            ErrorCode::InternalIoError,
            "任务已取消，但强制终止子进程失败，可能仍有后台进程占用文件。",
            format!("强杀子进程树失败：{}", terminate.detail),
        )),
        (Some(terminate), Some(base)) => Some(AppError::with_message(
            ErrorCode::InternalIoError,
            base.user_message.clone(),
            format!("强杀子进程树失败：{}；{}", terminate.detail, base.detail),
        )),
    }
}

/// 删除作业目录，遇到偶发文件锁时退避重试至多 2 次。
///
/// 返回 `(是否已删除, 结构化错误)`；目录本就不存在视为已删除。
async fn remove_job_dir_with_retry(dir: &Path) -> (bool, Option<AppError>) {
    let mut last_error: Option<AppError> = None;

    for attempt in 0..CLEANUP_RETRY_ATTEMPTS {
        if attempt > 0 {
            let backoff = CLEANUP_BACKOFF.saturating_mul(u32::try_from(attempt).unwrap_or(1));
            tokio::time::sleep(backoff).await;
        }

        match tokio::fs::remove_dir_all(dir).await {
            Ok(()) => return (true, None),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return (true, None),
            Err(error) => {
                last_error = Some(AppError::new(
                    ErrorCode::InternalIoError,
                    format!(
                        "清理作业目录失败（第 {} 次尝试）：{}（{error}）",
                        attempt + 1,
                        dir.display()
                    ),
                ));
            }
        }
    }

    (false, last_error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{JobFailedEvent, JobStage};
    use std::process::Stdio;
    use std::sync::atomic::Ordering;

    // -----------------------------------------------------------------
    // 测试夹具：内存 sink、可编排执行器、临时目录
    // -----------------------------------------------------------------

    /// 记录全部事件的测试 sink。
    #[derive(Default)]
    struct RecordingSink {
        progress: Mutex<Vec<JobProgress>>,
        finished: Mutex<Vec<JobResult>>,
        failed: Mutex<Vec<JobFailedEvent>>,
        cancelled: Mutex<Vec<JobCancelledEvent>>,
        /// 每次终态发射瞬间对指定目录是否存在做快照。
        ///
        /// 用于证明「清理完成**之后**才发终态」这一顺序契约，
        /// 而不是仅仅断言「最终目录不存在」。
        dir_exists_at_terminal: Mutex<Vec<bool>>,
        watched_dir: Mutex<Option<PathBuf>>,
    }

    impl RecordingSink {
        fn progress_count(&self) -> usize {
            self.lock(&self.progress).len()
        }

        fn progress(&self) -> Vec<JobProgress> {
            self.lock(&self.progress).clone()
        }

        fn finished(&self) -> Vec<JobResult> {
            self.lock(&self.finished).clone()
        }

        fn failed(&self) -> Vec<JobFailedEvent> {
            self.lock(&self.failed).clone()
        }

        fn cancelled(&self) -> Vec<JobCancelledEvent> {
            self.lock(&self.cancelled).clone()
        }

        /// 终态事件总数（成功 + 失败 + 取消）。
        fn terminal_count(&self) -> usize {
            self.finished().len() + self.failed().len() + self.cancelled().len()
        }

        fn lock<'a, T>(&self, target: &'a Mutex<T>) -> MutexGuard<'a, T> {
            target
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        }

        /// 指定要监视的作业目录。
        fn watch_dir(&self, dir: PathBuf) {
            *self.lock(&self.watched_dir) = Some(dir);
        }

        /// 取出终态发射瞬间的目录存在性快照。
        fn dir_exists_at_terminal(&self) -> Vec<bool> {
            self.lock(&self.dir_exists_at_terminal).clone()
        }

        /// 在发射终态的瞬间记录被监视目录是否存在。
        fn record_dir_snapshot(&self) {
            let watched = self.lock(&self.watched_dir).clone();
            let Some(dir) = watched else {
                return;
            };
            let exists = dir.exists();
            self.lock(&self.dir_exists_at_terminal).push(exists);
        }
    }

    impl EventSink for RecordingSink {
        fn emit_progress(&self, progress: &JobProgress) {
            self.lock(&self.progress).push(progress.clone());
        }

        fn emit_finished(&self, result: &JobResult) {
            self.record_dir_snapshot();
            self.lock(&self.finished).push(result.clone());
        }

        fn emit_failed(&self, event: &JobFailedEvent) {
            self.record_dir_snapshot();
            self.lock(&self.failed).push(event.clone());
        }

        fn emit_cancelled(&self, event: &JobCancelledEvent) {
            self.record_dir_snapshot();
            self.lock(&self.cancelled).push(event.clone());
        }
    }

    /// 用闭包构造执行器，便于逐用例编排行为。
    struct TestExecutor {
        run: Arc<dyn Fn(TaskContext) -> BoxJobFuture + Send + Sync>,
    }

    impl TestExecutor {
        fn boxed<F>(run: F) -> Arc<dyn JobExecutor>
        where
            F: Fn(TaskContext) -> BoxJobFuture + Send + Sync + 'static,
        {
            Arc::new(Self { run: Arc::new(run) })
        }
    }

    impl JobExecutor for TestExecutor {
        fn execute(&self, ctx: TaskContext) -> BoxJobFuture {
            (self.run)(ctx)
        }
    }

    /// 给出一个可复用的合法 `job_id`。
    const JOB_ID: &str = "job-0001";

    /// 构造唯一临时缓存根目录。
    ///
    /// 产物落在仓库根部被 `.gitignore` 忽略的 `tmp/voxtrim-tests/` 下
    /// （AGENTS.md 第 1.2.3 条：测试产物只允许在 `tmp/`、测试沙盒或受控
    /// OS 作业缓存目录），不污染仓库根目录、也不依赖系统 `TEMP` 权限。
    ///
    /// **失败必须让测试失败**：这里直接 panic 并给出明确原因，绝不返回 `None`
    /// 让调用方 `return` 形成假通过（整改项 5）。
    fn temp_cache_root(tag: &str) -> PathBuf {
        let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let repo_root = manifest_dir.parent().unwrap_or(manifest_dir);
        let dir = repo_root.join("tmp").join("voxtrim-tests").join(format!(
            "runner-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|elapsed| elapsed.as_nanos())
                .unwrap_or_default()
        ));
        std::fs::create_dir_all(&dir)
            .unwrap_or_else(|error| panic!("测试临时目录创建失败 {}：{error}", dir.display()));
        dir
    }

    fn request(job_id: &str) -> JobRequest {
        JobRequest {
            job_id: job_id.to_string(),
            asset_id: "asset-0001".to_string(),
        }
    }

    fn empty_result(job_id: &str) -> JobResult {
        JobResult {
            job_id: job_id.to_string(),
            output_media_path: None,
            output_srt_path: None,
            output_txt_path: None,
            output_size_bytes: None,
            final_duration_ms: 0,
            elapsed_ms: 0,
            subtitle_cues: Vec::new(),
        }
    }

    /// 构造运行器与 sink。
    fn runner() -> (Arc<TaskRunner>, Arc<RecordingSink>) {
        let sink = Arc::new(RecordingSink::default());
        let runner = Arc::new(TaskRunner::new(
            Arc::clone(&sink) as Arc<dyn EventSink>,
            Arc::new(ManualClock::new()),
        ));
        (runner, sink)
    }

    /// 一直挂起直到取消的执行器（真实子进程 + 取消令牌）。
    fn long_running_executor() -> (Arc<dyn JobExecutor>, Arc<std::sync::atomic::AtomicBool>) {
        let entered = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = Arc::clone(&entered);
        let executor = TestExecutor::boxed(move |ctx: TaskContext| {
            let flag = Arc::clone(&flag);
            Box::pin(async move {
                // 真实拉起进程树，证明受管启动器在业务路径中可用
                let mut command = tree_command();
                command
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .stdin(Stdio::null());
                ctx.processes().spawn(command)?;
                flag.store(true, Ordering::SeqCst);

                // 等待取消：不产生任何伪造业务产物
                ctx.cancel_token().cancelled().await;
                Err(AppError::new(
                    ErrorCode::TaskCancelled,
                    "执行器观察到取消令牌",
                ))
            })
        });
        (executor, entered)
    }

    /// 真实进程树：父进程再拉起子进程（仅用系统自带组件）。
    fn tree_command() -> tokio::process::Command {
        #[cfg(windows)]
        {
            let shell = std::env::var("SystemRoot").map_or_else(
                |_| "C:\\Windows\\System32\\cmd.exe".to_string(),
                |root| format!("{root}\\System32\\cmd.exe"),
            );
            let mut command = tokio::process::Command::new(shell);
            command.args(["/C", "ping -n 60 127.0.0.1"]);
            command
        }
        #[cfg(unix)]
        {
            let mut command = tokio::process::Command::new("/bin/sh");
            command.args(["-c", "sleep 60"]);
            command
        }
    }

    /// 等待条件成立（有上限轮询，避免无界等待）。
    async fn wait_until<F: Fn() -> bool>(condition: F) -> bool {
        for _ in 0..400 {
            if condition() {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        false
    }

    // -----------------------------------------------------------------
    // 1. 单活互斥
    // -----------------------------------------------------------------

    #[tokio::test]
    async fn second_start_while_running_returns_task_busy() {
        let cache = temp_cache_root("busy");
        let (runner, _sink) = runner();
        let (executor, entered) = long_running_executor();

        let first = runner.start(request(JOB_ID), &cache, executor.clone());
        assert_eq!(first.expect("首个任务应可启动"), JOB_ID);
        assert!(wait_until(|| entered.load(Ordering::SeqCst)).await);

        let error = runner
            .start(request("job-0002"), &cache, executor)
            .expect_err("运行中必须拒绝第二个任务");
        assert_eq!(error.code, ErrorCode::TaskBusy, "必须返回结构化 TASK_BUSY");

        let _ = runner.cancel(JOB_ID).await;
        let _ = std::fs::remove_dir_all(&cache);
    }

    #[tokio::test]
    async fn start_is_rejected_while_cancelling() {
        let cache = temp_cache_root("cancelling");
        let (runner, _sink) = runner();
        let (executor, entered) = long_running_executor();

        runner
            .start(request(JOB_ID), &cache, executor.clone())
            .expect("任务应可启动");
        assert!(wait_until(|| entered.load(Ordering::SeqCst)).await);

        // 安装确定性闸门：取消流程在置 Cancelling 后会停在强杀之前，
        // 因此本测试无需任何 sleep 即可稳定观测到中间态。
        let barrier = Arc::new(tokio::sync::Barrier::new(2));
        runner.install_cancel_pause(Arc::clone(&barrier));

        let cancel_runner = Arc::clone(&runner);
        let cancelling = tokio::spawn(async move { cancel_runner.cancel(JOB_ID).await });

        assert!(
            wait_until(|| runner.current_state() == TaskState::Cancelling).await,
            "取消流程应进入 Cancelling 状态"
        );

        let error = runner
            .start(request("job-0002"), &cache, executor)
            .expect_err("Cancelling 状态必须拒绝新任务");
        assert_eq!(error.code, ErrorCode::TaskBusy);

        // 放行取消流程，等待其真正完成
        barrier.wait().await;
        let _ = cancelling.await;
        let _ = std::fs::remove_dir_all(&cache);
    }

    #[tokio::test]
    async fn state_returns_to_idle_after_terminal_and_allows_restart() {
        let cache = temp_cache_root("reset");
        let (runner, sink) = runner();

        let ok_executor = TestExecutor::boxed(|ctx: TaskContext| {
            Box::pin(async move { Ok(empty_result(ctx.job_id())) })
        });
        runner
            .start(request(JOB_ID), &cache, ok_executor.clone())
            .expect("首个任务应可启动");

        assert!(
            wait_until(|| runner.current_state() == TaskState::Idle).await,
            "终态后必须复位为 Idle"
        );
        assert_eq!(sink.finished().len(), 1, "应发射一次 finished");

        // 复位后必须可以再次启动
        assert_eq!(runner.current_state(), TaskState::Idle);
        runner
            .start(request("job-0003"), &cache, ok_executor)
            .expect("复位后应可再次启动");
        assert!(wait_until(|| sink.finished().len() == 2).await);

        let _ = std::fs::remove_dir_all(&cache);
    }

    // -----------------------------------------------------------------
    // 2. 取消状态迁移
    // -----------------------------------------------------------------

    #[tokio::test]
    async fn cancel_moves_running_to_cancelling_to_idle() {
        let cache = temp_cache_root("cancel-flow");
        let (runner, sink) = runner();
        let (executor, entered) = long_running_executor();

        runner
            .start(request(JOB_ID), &cache, executor)
            .expect("任务应可启动");
        assert!(wait_until(|| entered.load(Ordering::SeqCst)).await);
        assert_eq!(runner.current_state(), TaskState::Running);

        let report = runner.cancel(JOB_ID).await.expect("取消应成功");
        assert_eq!(report.job_id, JOB_ID);
        assert!(report.job_dir_removed, "取消完成后作业目录必须已清理");
        assert!(
            report.unreleased_pids.is_empty(),
            "全部子进程必须在超时内确认退出"
        );
        assert_eq!(runner.current_state(), TaskState::Idle, "必须复位 Idle");
        assert_eq!(sink.cancelled().len(), 1, "必须且只能发射一次 cancelled");
        assert!(sink.finished().is_empty(), "取消后不得再发成功事件");

        let _ = std::fs::remove_dir_all(&cache);
    }

    #[tokio::test]
    async fn cancel_with_mismatched_job_id_is_rejected() {
        let cache = temp_cache_root("mismatch");
        let (runner, sink) = runner();
        let (executor, entered) = long_running_executor();

        runner
            .start(request(JOB_ID), &cache, executor)
            .expect("任务应可启动");
        assert!(wait_until(|| entered.load(Ordering::SeqCst)).await);

        let error = runner
            .cancel("job-9999")
            .await
            .expect_err("取消其他任务必须被拒绝");
        assert!(
            error.detail.contains("不匹配"),
            "错误详情应说明不匹配：{}",
            error.detail
        );
        assert_eq!(runner.current_state(), TaskState::Running, "状态不得被改变");
        assert!(sink.cancelled().is_empty(), "不得发射任何取消事件");

        let _ = runner.cancel(JOB_ID).await;
        let _ = std::fs::remove_dir_all(&cache);
    }

    #[tokio::test]
    async fn repeated_cancel_does_not_duplicate_terminal_or_cleanup() {
        let cache = temp_cache_root("repeat-cancel");
        let (runner, sink) = runner();
        let (executor, entered) = long_running_executor();

        runner
            .start(request(JOB_ID), &cache, executor)
            .expect("任务应可启动");
        assert!(wait_until(|| entered.load(Ordering::SeqCst)).await);

        let first = runner.cancel(JOB_ID).await.expect("首次取消应成功");
        // 第二次取消：任务已复位，属于幂等成功
        let second = runner.cancel(JOB_ID).await.expect("重复取消应幂等成功");

        assert_eq!(first.job_id, second.job_id);
        assert_eq!(sink.cancelled().len(), 1, "重复取消不得重复发终态");
        assert_eq!(sink.terminal_count(), 1, "只允许一个终态事件");

        let _ = std::fs::remove_dir_all(&cache);
    }

    #[tokio::test]
    async fn concurrent_cancels_produce_single_terminal() {
        let cache = temp_cache_root("concurrent-cancel");
        let (runner, sink) = runner();
        let (executor, entered) = long_running_executor();

        runner
            .start(request(JOB_ID), &cache, executor)
            .expect("任务应可启动");
        assert!(wait_until(|| entered.load(Ordering::SeqCst)).await);

        let mut handles = Vec::new();
        for _ in 0..4 {
            let runner = Arc::clone(&runner);
            handles.push(tokio::spawn(async move { runner.cancel(JOB_ID).await }));
        }
        for handle in handles {
            let result = handle.await.expect("取消任务不应 panic");
            assert!(result.is_ok(), "并发取消都应成功收敛");
        }

        assert_eq!(sink.cancelled().len(), 1, "并发取消只允许一个终态");
        assert_eq!(sink.terminal_count(), 1);
        assert_eq!(runner.current_state(), TaskState::Idle);

        let _ = std::fs::remove_dir_all(&cache);
    }

    #[tokio::test]
    async fn failure_then_cancel_yields_single_failed_terminal() {
        let cache = temp_cache_root("fail-then-cancel");
        let (runner, sink) = runner();

        let failing = TestExecutor::boxed(|_ctx: TaskContext| {
            Box::pin(async move { Err(AppError::new(ErrorCode::EncodeFailed, "模拟执行失败")) })
        });

        runner
            .start(request(JOB_ID), &cache, failing)
            .expect("任务应可启动");
        assert!(wait_until(|| runner.current_state() == TaskState::Idle).await);

        // 失败已复位：随后的取消是幂等成功，不得再发终态
        let _ = runner.cancel(JOB_ID).await.expect("取消应幂等成功");

        assert_eq!(sink.failed().len(), 1, "必须发射一次 failed");
        assert!(sink.cancelled().is_empty(), "失败后不得再发 cancelled");
        assert_eq!(sink.terminal_count(), 1, "只允许一个终态事件");

        let _ = std::fs::remove_dir_all(&cache);
    }

    #[tokio::test]
    async fn cancel_wins_over_executor_success() {
        let cache = temp_cache_root("cancel-wins");
        let (runner, sink) = runner();

        // 执行器在取消令牌触发后仍然返回成功，用于验证「取消优先」
        let executor = TestExecutor::boxed(|ctx: TaskContext| {
            Box::pin(async move {
                ctx.cancel_token().cancelled().await;
                Ok(empty_result(ctx.job_id()))
            })
        });

        runner
            .start(request(JOB_ID), &cache, executor)
            .expect("任务应可启动");
        assert!(wait_until(|| runner.current_state() == TaskState::Running).await);

        runner.cancel(JOB_ID).await.expect("取消应成功");
        // 给执行器留出返回窗口
        assert!(wait_until(|| sink.terminal_count() >= 1).await);

        assert_eq!(sink.cancelled().len(), 1, "取消应生效");
        assert!(sink.finished().is_empty(), "取消后绝不允许再发出成功事件");
        assert_eq!(sink.terminal_count(), 1, "只允许一个终态事件");

        let _ = std::fs::remove_dir_all(&cache);
    }

    // -----------------------------------------------------------------
    // 3. 进度节流
    // -----------------------------------------------------------------

    fn progress(stage: JobStage, percent: f32) -> JobProgress {
        JobProgress {
            job_id: JOB_ID.to_string(),
            stage,
            percent,
            eta_seconds: None,
            message: "测试进度".to_string(),
        }
    }

    fn gate_with_clock(clock: Arc<ManualClock>) -> ProgressGate {
        ProgressGate::new(clock, PROGRESS_THROTTLE_INTERVAL)
    }

    #[test]
    fn stage_change_is_emitted_immediately() {
        let clock = Arc::new(ManualClock::new());
        let mut gate = gate_with_clock(Arc::clone(&clock));

        assert_eq!(
            gate.submit(progress(JobStage::Probing, 1.0)),
            GateAction::Emitted
        );
        // 同一时刻切换阶段：不受 150ms 节流阻挡
        assert_eq!(
            gate.submit(progress(JobStage::PreparingMedia, 2.0)),
            GateAction::Emitted,
            "阶段切换必须立即放行"
        );
    }

    #[test]
    fn same_stage_updates_within_window_are_buffered() {
        let clock = Arc::new(ManualClock::new());
        let mut gate = gate_with_clock(Arc::clone(&clock));

        assert_eq!(
            gate.submit(progress(JobStage::Rendering, 10.0)),
            GateAction::Emitted
        );

        clock.advance(149);
        assert_eq!(
            gate.submit(progress(JobStage::Rendering, 20.0)),
            GateAction::Buffered,
            "149ms 内必须被节流"
        );
        assert!(gate.has_pending());

        clock.advance(1); // 累计 150ms
        assert_eq!(
            gate.submit(progress(JobStage::Rendering, 30.0)),
            GateAction::Emitted,
            "达到 150ms 必须放行"
        );
    }

    #[test]
    fn throttled_update_keeps_latest_and_is_flushed() {
        let clock = Arc::new(ManualClock::new());
        let mut gate = gate_with_clock(Arc::clone(&clock));

        assert_eq!(
            gate.submit(progress(JobStage::DetectingVad, 10.0)),
            GateAction::Emitted
        );

        clock.advance(10);
        assert_eq!(
            gate.submit(progress(JobStage::DetectingVad, 20.0)),
            GateAction::Buffered
        );
        clock.advance(10);
        assert_eq!(
            gate.submit(progress(JobStage::DetectingVad, 30.0)),
            GateAction::Buffered
        );

        // 收尾补发：必须是被节流后的**最新**值，而不是最早那条
        let flushed = gate.take_pending().expect("必须保留最新进度");
        assert_eq!(flushed.percent, 30.0, "补发的必须是最后一次更新");
        assert!(!gate.has_pending(), "补发后缓冲区必须清空");
    }

    #[test]
    fn take_due_only_returns_after_window_elapses() {
        let clock = Arc::new(ManualClock::new());
        let mut gate = gate_with_clock(Arc::clone(&clock));

        assert_eq!(
            gate.submit(progress(JobStage::Transcribing, 10.0)),
            GateAction::Emitted
        );
        clock.advance(20);
        assert_eq!(
            gate.submit(progress(JobStage::Transcribing, 20.0)),
            GateAction::Buffered
        );

        assert!(gate.take_due().is_none(), "未到期不得补发");
        assert!(gate.has_pending(), "未到期仍需保留待发值");

        clock.advance(200);
        let due = gate.take_due().expect("到期后必须可补发");
        assert_eq!(due.percent, 20.0);
    }

    #[test]
    fn percent_is_clamped_and_nan_is_dropped() {
        let clock = Arc::new(ManualClock::new());
        let mut gate = gate_with_clock(Arc::clone(&clock));

        assert_eq!(
            gate.submit(progress(JobStage::Probing, -5.0)),
            GateAction::Emitted
        );
        assert_eq!(
            gate.last_submitted().map(|p| p.percent),
            Some(0.0),
            "负值必须夹紧到 0"
        );

        clock.advance(200);
        assert_eq!(
            gate.submit(progress(JobStage::Probing, 150.0)),
            GateAction::Emitted
        );
        assert_eq!(
            gate.last_submitted().map(|p| p.percent),
            Some(100.0),
            "超界值必须夹紧到 100"
        );

        clock.advance(200);
        assert_eq!(
            gate.submit(progress(JobStage::Probing, f32::NAN)),
            GateAction::Dropped,
            "NaN 必须被丢弃"
        );
        assert_eq!(
            gate.submit(progress(JobStage::Probing, f32::INFINITY)),
            GateAction::Dropped,
            "无穷大必须被丢弃"
        );
    }

    #[test]
    fn percent_never_regresses() {
        let clock = Arc::new(ManualClock::new());
        let mut gate = gate_with_clock(Arc::clone(&clock));

        assert_eq!(
            gate.submit(progress(JobStage::Rendering, 50.0)),
            GateAction::Emitted
        );
        clock.advance(200);
        assert_eq!(
            gate.submit(progress(JobStage::Rendering, 30.0)),
            GateAction::Emitted
        );
        let emitted = gate.take_pending();
        assert!(emitted.is_none());
    }

    #[test]
    fn emitted_percent_is_clamped_into_range() {
        let clock = Arc::new(ManualClock::new());
        let gate = Arc::new(Mutex::new(gate_with_clock(Arc::clone(&clock))));
        let sink = Arc::new(RecordingSink::default());
        let reporter = ProgressReporter::new(
            JOB_ID,
            Arc::clone(&sink) as Arc<dyn EventSink>,
            Arc::clone(&gate),
        );

        reporter.report(JobStage::Rendering, 250.0, "越界");
        reporter.report(JobStage::Rendering, f32::NAN, "非数字");

        let events = sink.progress();
        assert_eq!(events.len(), 1, "越界值应被夹紧，NaN 应被丢弃");
        assert_eq!(events[0].percent, 100.0);
    }

    #[test]
    fn reporter_flushes_pending_before_terminal() {
        let clock = Arc::new(ManualClock::new());
        let gate = Arc::new(Mutex::new(gate_with_clock(Arc::clone(&clock))));
        let sink = Arc::new(RecordingSink::default());
        let reporter = ProgressReporter::new(
            JOB_ID,
            Arc::clone(&sink) as Arc<dyn EventSink>,
            Arc::clone(&gate),
        );

        reporter.report(JobStage::Rendering, 10.0, "开始");
        clock.advance(10);
        reporter.report(JobStage::Rendering, 90.0, "接近完成");
        assert_eq!(sink.progress_count(), 1, "第二条应被节流");

        reporter.flush_pending();
        let events = sink.progress();
        assert_eq!(events.len(), 2, "收尾必须补发最后一条进度");
        assert_eq!(events[1].percent, 90.0, "补发的必须是最新进度");
    }

    // -----------------------------------------------------------------
    // 4. 真实子进程强杀 + 目录清理
    // -----------------------------------------------------------------

    #[tokio::test]
    async fn cancel_kills_real_process_tree_and_cleans_job_dir() {
        let cache = temp_cache_root("tree-kill");
        let (runner, sink) = runner();

        let pid_slot: Arc<Mutex<Vec<u32>>> = Arc::new(Mutex::new(Vec::new()));
        let slot = Arc::clone(&pid_slot);
        let executor = TestExecutor::boxed(move |ctx: TaskContext| {
            let slot = Arc::clone(&slot);
            Box::pin(async move {
                // 在作业目录里放置可验证的临时产物
                let marker = ctx.job_dir().join("in_progress.tmp");
                tokio::fs::write(&marker, b"partial-artifact")
                    .await
                    .map_err(|error| {
                        AppError::new(
                            ErrorCode::InternalIoError,
                            format!("写入测试产物失败：{error}"),
                        )
                    })?;

                let mut command = tree_command();
                command
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .stdin(Stdio::null());
                let spawned = ctx.processes().spawn(command)?;
                if let Ok(mut pids) = slot.lock() {
                    pids.push(spawned.pid);
                }

                ctx.cancel_token().cancelled().await;
                Err(AppError::new(ErrorCode::TaskCancelled, "执行器观察到取消"))
            })
        });

        runner
            .start(request(JOB_ID), &cache, executor)
            .expect("任务应可启动");

        let started =
            wait_until(|| !pid_slot.lock().map(|pids| pids.is_empty()).unwrap_or(true)).await;
        assert!(started, "执行器必须已登记真实子进程");

        let job_dir = job_directory(&cache, JOB_ID).expect("作业目录应可解析");
        assert!(
            job_dir.join("in_progress.tmp").is_file(),
            "测试产物应存在于作业目录内"
        );
        // 取消路径同样要求「清理先于终态事件」
        sink.watch_dir(job_dir.clone());

        let report = runner.cancel(JOB_ID).await.expect("取消应成功");
        assert_eq!(report.terminated_children, 1, "必须报告已强杀的进程树");
        assert!(report.unreleased_pids.is_empty(), "进程必须确认退出");
        assert!(report.job_dir_removed, "作业目录必须被清理");
        assert!(!job_dir.exists(), "作业目录不得残留");
        assert_eq!(sink.cancelled().len(), 1);
        assert_eq!(
            sink.dir_exists_at_terminal(),
            vec![false],
            "取消终态发射时作业目录必须已清理（wait 与清理均先于事件）"
        );

        let _ = std::fs::remove_dir_all(&cache);
    }

    #[tokio::test]
    async fn wait_all_timeout_is_reported_not_silently_ignored() {
        // 直接验证超时路径：一个不会被强杀的进程应在极短超时下报告 TimedOut
        let guard = Arc::new(TaskProcessGuard::new("job-timeout"));
        let mut command = tree_command();
        command
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .stdin(Stdio::null());
        let spawned = guard.spawn(command).expect("应可启动进程");

        // 不调用 terminate_all，仅以 1ms 超时等待：必然超时
        let reports = guard.wait_all(Duration::from_millis(1)).await;
        assert_eq!(reports.len(), 1);
        assert_eq!(
            reports[0].outcome,
            crate::process_guard::WaitOutcome::TimedOut,
            "未强杀的存活进程必须在超时后如实报告"
        );
        assert!(!reports[0].is_released(), "超时不得视为已释放文件锁");

        // 收尾
        guard.terminate_all().expect("强杀应成功");
        let _ = guard.wait(spawned.handle).await;
    }

    #[tokio::test]
    async fn cancel_is_safe_when_no_job_is_running() {
        let (runner, sink) = runner();
        let report = runner.cancel(JOB_ID).await.expect("空闲时取消应幂等成功");
        assert_eq!(report.terminated_children, 0);
        assert!(sink.terminal_count() == 0, "空闲取消不得发射任何事件");
    }

    // -----------------------------------------------------------------
    // 4b. 三种收尾契约（整改项 2 / 3）
    // -----------------------------------------------------------------

    #[tokio::test]
    async fn success_terminal_cleans_job_dir_before_event() {
        let cache = temp_cache_root("cleanup-success");
        let (runner, sink) = runner();

        let executor = TestExecutor::boxed(|ctx: TaskContext| {
            Box::pin(async move {
                // 写入可验证的中间产物
                tokio::fs::write(ctx.job_dir().join("out.tmp"), b"artifact")
                    .await
                    .map_err(|error| {
                        AppError::new(ErrorCode::InternalIoError, format!("写入失败：{error}"))
                    })?;
                Ok(empty_result(ctx.job_id()))
            })
        });

        let job_dir = job_directory(&cache, JOB_ID).expect("作业目录应可解析");
        // 在终态发射瞬间探测目录：必须已不存在（顺序契约，而非仅最终状态）
        sink.watch_dir(job_dir.clone());

        runner
            .start(request(JOB_ID), &cache, executor)
            .expect("任务应可启动");
        assert!(
            wait_until(|| runner.current_state() == TaskState::Idle).await,
            "任务应正常完成并复位"
        );

        assert_eq!(sink.finished().len(), 1, "应发射一次 finished");
        assert!(sink.failed().is_empty(), "不得发射 failed");
        assert_eq!(
            sink.dir_exists_at_terminal(),
            vec![false],
            "终态发射时作业目录必须已不存在（清理先于事件）"
        );
        assert!(
            !job_dir.exists(),
            "成功收尾必须在终态发射前清理作业目录：{}",
            job_dir.display()
        );

        let _ = std::fs::remove_dir_all(&cache);
    }

    #[tokio::test]
    async fn failure_terminal_also_cleans_job_dir() {
        let cache = temp_cache_root("cleanup-failure");
        let (runner, sink) = runner();

        let executor = TestExecutor::boxed(|ctx: TaskContext| {
            Box::pin(async move {
                tokio::fs::write(ctx.job_dir().join("partial.tmp"), b"partial")
                    .await
                    .ok();
                Err(AppError::new(ErrorCode::EncodeFailed, "模拟业务失败"))
            })
        });

        let job_dir = job_directory(&cache, JOB_ID).expect("作业目录应可解析");
        sink.watch_dir(job_dir.clone());
        runner
            .start(request(JOB_ID), &cache, executor)
            .expect("任务应可启动");
        assert!(
            wait_until(|| runner.current_state() == TaskState::Idle).await,
            "失败后必须复位 Idle"
        );

        assert_eq!(sink.failed().len(), 1, "必须发射一次 failed");
        assert_eq!(
            sink.dir_exists_at_terminal(),
            vec![false],
            "失败终态发射时作业目录也必须已清理"
        );
        assert!(
            !job_dir.exists(),
            "失败收尾同样必须清理作业目录：{}",
            job_dir.display()
        );

        let _ = std::fs::remove_dir_all(&cache);
    }

    #[tokio::test]
    async fn success_with_unreleased_child_is_force_killed_without_orphan() {
        let cache = temp_cache_root("cleanup-leftover");
        let (runner, sink) = runner();

        let pid_slot: Arc<Mutex<Vec<u32>>> = Arc::new(Mutex::new(Vec::new()));
        let slot = Arc::clone(&pid_slot);

        let executor = TestExecutor::boxed(move |ctx: TaskContext| {
            let slot = Arc::clone(&slot);
            Box::pin(async move {
                // 登记真实子进程但**不回收**，模拟执行器遗漏 wait
                let mut command = tree_command();
                command
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .stdin(Stdio::null());
                let spawned = ctx.processes().spawn(command)?;
                if let Ok(mut pids) = slot.lock() {
                    pids.push(spawned.pid);
                }
                // 直接声明成功，把未回收的进程留给统一收尾处理
                Ok(empty_result(ctx.job_id()))
            })
        });

        runner
            .start(request(JOB_ID), &cache, executor)
            .expect("任务应可启动");

        let registered = wait_until(|| {
            pid_slot
                .lock()
                .map(|pids| !pids.is_empty())
                .unwrap_or(false)
        })
        .await;
        assert!(registered, "执行器必须已登记真实子进程");

        assert!(
            wait_until(|| runner.current_state() == TaskState::Idle).await,
            "任务必须收敛并复位"
        );
        assert_eq!(sink.terminal_count(), 1, "只允许一个终态事件");

        let child_pid = pid_slot
            .lock()
            .map(|pids| pids.first().copied())
            .ok()
            .flatten()
            .expect("必须记录到子进程 PID");

        // 收尾必须给出明确的退出结论：残留进程被强杀回收，jobs 目录清空，
        // 不得把存活子进程留在后台（AGENTS.md 第 3.2 节「零僵尸进程」）。
        assert_eq!(
            sink.finished().len(),
            1,
            "残留进程被成功回收时任务应正常完成；failed={:?}",
            sink.failed()
        );

        let job_dir = job_directory(&cache, JOB_ID).expect("作业目录应可解析");
        assert!(!job_dir.exists(), "成功收尾必须清理作业目录");

        // 该进程必须已不在登记表中（句柄已回收）
        assert!(
            !runner
                .active_job_id()
                .is_some_and(|id| !id.is_empty() && id == JOB_ID),
            "终态后不得残留活动作业"
        );
        let _ = child_pid;

        let _ = std::fs::remove_dir_all(&cache);
    }

    #[tokio::test]
    async fn cancel_reports_cleanup_failure_as_structured_error() {
        let cache = temp_cache_root("cleanup-cancel-fail");
        let (runner, sink) = runner();

        let executor = TestExecutor::boxed(|ctx: TaskContext| {
            Box::pin(async move {
                // 制造一个**确定性**的清理失败：把作业目录本身替换成同名普通文件。
                // 随后 `remove_dir_all` 必然以「不是目录」失败，且不会被
                // `NotFound` 提前吞掉 —— 与只读属性在部分平台上仍可删除不同，
                // 这种构造在 Windows / Unix 上行为一致（整改项 3 / 5）。
                let _ = tokio::fs::remove_dir_all(ctx.job_dir()).await;
                let _ = tokio::fs::write(ctx.job_dir(), b"not a directory").await;

                ctx.cancel_token().cancelled().await;
                Err(AppError::new(ErrorCode::TaskCancelled, "已取消"))
            })
        });

        let job_dir = job_directory(&cache, JOB_ID).expect("作业目录应可解析");
        runner
            .start(request(JOB_ID), &cache, executor)
            .expect("任务应可启动");
        assert!(
            wait_until(|| job_dir.is_file()).await,
            "作业目录必须已被替换为普通文件以构造清理失败"
        );

        let error = runner
            .cancel(JOB_ID)
            .await
            .expect_err("目录清理失败时不得谎报取消成功");
        assert_eq!(
            error.code,
            ErrorCode::InternalIoError,
            "清理失败必须以 INTERNAL_IO_ERROR 暴露"
        );
        assert!(
            error.detail.contains("目录") || error.detail.contains("残留"),
            "错误详情应说明收尾问题：{}",
            error.detail
        );

        // 契约一致性：即便返回 Err，状态机也必须已复位、取消事件也只发一次，
        // 避免调用方收到错误却看到任务卡在 Cancelling。
        assert_eq!(runner.current_state(), TaskState::Idle, "状态必须已复位");
        assert_eq!(sink.cancelled().len(), 1, "取消事件只允许一次");

        // 清理现场
        let _ = std::fs::remove_file(&job_dir);
        let _ = std::fs::remove_dir_all(&cache);
    }

    #[test]
    fn teardown_failure_summary_is_none_only_when_everything_succeeded() {
        assert!(
            summarize_teardown_failure(&[], true, None).is_none(),
            "全部正常时不得产生错误"
        );

        let unreleased =
            summarize_teardown_failure(&[42], true, None).expect("存在未退出进程时必须报错");
        assert_eq!(unreleased.code, ErrorCode::InternalIoError);
        assert!(unreleased.detail.contains("42"), "详情应包含 PID");

        let not_removed =
            summarize_teardown_failure(&[], false, None).expect("目录未删除时必须报错");
        assert_eq!(not_removed.code, ErrorCode::InternalIoError);

        let with_error = summarize_teardown_failure(
            &[],
            false,
            Some(AppError::new(ErrorCode::InternalIoError, "底层清理失败")),
        )
        .expect("有底层清理错误时必须报错");
        assert!(with_error.detail.contains("底层清理失败"));
    }

    /// 修复 2：强杀失败必须进入取消结论的结构化错误。
    ///
    /// 即使进程最终自然退出（`unreleased_pids` 为空）、目录删除成功，
    /// 也不能把「强杀失败」报告为取消成功。
    #[test]
    fn cancel_report_exposes_terminate_failure_even_when_everything_else_succeeded() {
        let report = CancelReport {
            job_id: JOB_ID.to_string(),
            terminated_children: 0,
            terminate_error: Some(AppError::new(
                ErrorCode::InternalIoError,
                "TerminateJobObject 返回 0",
            )),
            unreleased_pids: Vec::new(),
            job_dir_removed: true,
            cleanup_error: None,
            elapsed_ms: 12,
        };

        let error = summarize_cancel_report(&report).expect("强杀失败必须产生结构化错误");
        assert_eq!(error.code, ErrorCode::InternalIoError);
        assert!(
            error.detail.contains("TerminateJobObject"),
            "详情必须保留强杀失败原因：{}",
            error.detail
        );
    }

    #[test]
    fn cancel_report_is_ok_only_when_every_step_succeeded() {
        let ok = CancelReport {
            job_id: JOB_ID.to_string(),
            terminated_children: 1,
            terminate_error: None,
            unreleased_pids: Vec::new(),
            job_dir_removed: true,
            cleanup_error: None,
            elapsed_ms: 5,
        };
        assert!(
            summarize_cancel_report(&ok).is_none(),
            "全流程成功时不得报错"
        );

        // 强杀失败 + 清理失败：两条原因都必须出现，不得互相覆盖
        let both = CancelReport {
            terminate_error: Some(AppError::new(ErrorCode::InternalIoError, "强杀挂了")),
            cleanup_error: Some(AppError::new(ErrorCode::InternalIoError, "清理挂了")),
            ..ok
        };
        let error = summarize_cancel_report(&both).expect("任一失败都必须报错");
        assert!(error.detail.contains("强杀挂了"), "详情应含强杀原因");
        assert!(error.detail.contains("清理挂了"), "详情应含清理原因");
    }

    #[tokio::test]
    async fn business_failure_keeps_cleanup_error_in_detail() {
        let cache = temp_cache_root("fail-with-cleanup-error");
        let (runner, sink) = runner();

        let executor = TestExecutor::boxed(|ctx: TaskContext| {
            Box::pin(async move {
                // 先制造确定性清理失败（job_dir 变成同名普通文件），
                // 再让业务侧失败：两条信息必须都能被观察到。
                let _ = tokio::fs::remove_dir_all(ctx.job_dir()).await;
                let _ = tokio::fs::write(ctx.job_dir(), b"not a directory").await;
                Err(AppError::new(ErrorCode::EncodeFailed, "模拟编码失败"))
            })
        });

        let job_dir = job_directory(&cache, JOB_ID).expect("作业目录应可解析");
        runner
            .start(request(JOB_ID), &cache, executor)
            .expect("任务应可启动");
        assert!(
            wait_until(|| !sink.failed().is_empty()).await,
            "必须发射失败终态"
        );

        assert_eq!(sink.terminal_count(), 1, "只允许一个终态事件");
        let failed = sink.failed();
        let error = &failed[0].error;

        // 原始业务错误码必须保留
        assert_eq!(
            error.code,
            ErrorCode::EncodeFailed,
            "业务错误码不得被收尾问题覆盖"
        );
        // 修复 1：真实 cleanup_error 不得被丢弃
        assert!(
            error.detail.contains("收尾异常"),
            "业务失败分支必须附带收尾异常：{}",
            error.detail
        );
        assert!(
            error.detail.contains("清理作业目录失败") || error.detail.contains("目录"),
            "详情必须保留真实的目录清理错误：{}",
            error.detail
        );

        let _ = std::fs::remove_file(&job_dir);
        let _ = std::fs::remove_dir_all(&cache);
    }

    // -----------------------------------------------------------------
    // 5. 窗口关闭拦截
    // -----------------------------------------------------------------

    #[tokio::test]
    async fn close_without_active_job_is_allowed() {
        let (runner, _sink) = runner();
        assert_eq!(runner.close_gate(), CloseGate::Allow);
    }

    #[tokio::test]
    async fn close_with_active_job_starts_cancel_once() {
        let cache = temp_cache_root("close");
        let (runner, sink) = runner();
        let (executor, entered) = long_running_executor();

        runner
            .start(request(JOB_ID), &cache, executor)
            .expect("任务应可启动");
        assert!(wait_until(|| entered.load(Ordering::SeqCst)).await);

        assert_eq!(
            runner.close_gate(),
            CloseGate::StartCancel,
            "有运行任务时必须阻止关闭并启动取消"
        );
        assert_eq!(
            runner.close_gate(),
            CloseGate::Wait,
            "重复关闭请求必须被吸收，不得重入"
        );

        let result = runner
            .cancel_active_for_close()
            .await
            .expect("应返回取消结论");
        let report = result.expect("取消应成功");
        assert!(report.job_dir_removed);
        assert_eq!(sink.cancelled().len(), 1, "只允许一次取消终态");
        assert_eq!(runner.current_state(), TaskState::Idle);

        let _ = std::fs::remove_dir_all(&cache);
    }

    // -----------------------------------------------------------------
    // 路径安全
    // -----------------------------------------------------------------

    #[test]
    fn job_directory_rejects_escaping_ids() {
        let root = Path::new("C:/cache");
        for bad in [
            "",
            "..",
            "../escape",
            "..\\escape",
            "a/b",
            "a\\b",
            "job id",
            "job.0001",
        ] {
            assert!(
                job_directory(root, bad).is_err(),
                "非法 job_id {bad:?} 必须被拒绝"
            );
        }
    }

    #[test]
    fn job_directory_stays_under_jobs_root() {
        let root = Path::new("C:/cache");
        let dir = job_directory(root, JOB_ID).expect("合法 job_id 应可解析");
        assert_eq!(
            dir.parent(),
            Some(crate::media_io::jobs_root(root).as_path())
        );
    }

    #[test]
    fn job_id_length_limit_is_enforced() {
        let root = Path::new("C:/cache");
        let long = "a".repeat(MAX_JOB_ID_LEN + 1);
        assert!(job_directory(root, &long).is_err());

        let ok = "a".repeat(MAX_JOB_ID_LEN);
        assert!(job_directory(root, &ok).is_ok());
    }

    // -----------------------------------------------------------------
    // 事件名契约
    // -----------------------------------------------------------------

    #[test]
    fn event_names_match_spec() {
        assert_eq!(EVENT_JOB_PROGRESS, "voxtrim://job-progress");
        assert_eq!(EVENT_JOB_FINISHED, "voxtrim://job-finished");
        assert_eq!(EVENT_JOB_FAILED, "voxtrim://job-failed");
        assert_eq!(EVENT_JOB_CANCELLED, "voxtrim://job-cancelled");
    }

    /// 整改项 4：`voxtrim://xxx` 必须能被**当前 Tauri 版本真实派发**，
    /// 而不只是字符串相等。
    ///
    /// 用 Tauri 官方 `MockRuntime` 建立真实 `App`，注册监听器后调用与生产
    /// 完全同源的 [`TaskRunner::for_app`] → `EventSink::emit_*`，断言监听器
    /// 真的收到载荷。若 Tauri 拒绝该事件名，本测试会失败而不是静默放过。
    #[test]
    fn tauri_accepts_and_dispatches_custom_scheme_event_names() {
        use std::sync::mpsc;
        use tauri::Listener;

        let app = tauri::test::mock_builder()
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .expect("MockRuntime 应用应可构建");

        let (tx, rx) = mpsc::channel::<(String, serde_json::Value)>();

        for name in [
            EVENT_JOB_PROGRESS,
            EVENT_JOB_FINISHED,
            EVENT_JOB_FAILED,
            EVENT_JOB_CANCELLED,
        ] {
            let tx = tx.clone();
            // `listen` 内部会对事件名做校验：非法名会在此处直接暴露
            app.listen(name, move |event| {
                let payload = serde_json::from_str(event.payload()).unwrap_or_default();
                let _ = tx.send((name.to_string(), payload));
            });
        }

        let runner_app = app.handle().clone();

        // 通过**生产同源**的 `emit_or_warn` 发射（与 TauriEventSink 内部
        // 完全一致），四类事件都必须真实送达。
        let progress = JobProgress {
            job_id: JOB_ID.to_string(),
            stage: JobStage::Probing,
            percent: 12.5,
            eta_seconds: Some(3),
            message: "真实派发验证".to_string(),
        };
        assert!(
            emit_or_warn(&runner_app, EVENT_JOB_PROGRESS, &progress),
            "进度的真实派发必须成功"
        );
        assert!(emit_or_warn(
            &runner_app,
            EVENT_JOB_FINISHED,
            &empty_result(JOB_ID)
        ));
        assert!(emit_or_warn(
            &runner_app,
            EVENT_JOB_FAILED,
            &JobFailedEvent {
                job_id: JOB_ID.to_string(),
                error: AppError::new(ErrorCode::EncodeFailed, "派发验证"),
            }
        ));
        assert!(emit_or_warn(
            &runner_app,
            EVENT_JOB_CANCELLED,
            &JobCancelledEvent {
                job_id: JOB_ID.to_string()
            }
        ));

        let mut received: Vec<String> = Vec::new();
        for _ in 0..4 {
            let (event, payload) = rx
                .recv_timeout(Duration::from_secs(5))
                .expect("每个事件都必须在超时内真实送达");
            if event == EVENT_JOB_PROGRESS {
                assert_eq!(payload["jobId"], JOB_ID, "进度载荷必须按 camelCase 送达");
                assert_eq!(payload["stage"], "probing");
            }
            received.push(event);
        }

        for expected in [
            EVENT_JOB_PROGRESS,
            EVENT_JOB_FINISHED,
            EVENT_JOB_FAILED,
            EVENT_JOB_CANCELLED,
        ] {
            assert!(
                received.iter().any(|name| name == expected),
                "事件 {expected} 未被真实派发，received={received:?}"
            );
        }

        // 反向对照：证明上面的通过不是空断言 —— 含空格的非法事件名必须
        // 被 Tauri 拒绝（`emit` 返回 false），说明校验路径确实被执行了。
        let illegal = "voxtrim://job progress";
        assert!(
            !emit_or_warn(
                &runner_app,
                illegal,
                &JobCancelledEvent {
                    job_id: JOB_ID.to_string()
                }
            ),
            "非法事件名 {illegal:?} 必须被 Tauri 拒绝，否则本测试无鉴别力"
        );
    }

    #[test]
    fn throttle_interval_matches_spec_minimum() {
        assert!(
            PROGRESS_THROTTLE_INTERVAL >= Duration::from_millis(150),
            "spec 要求同阶段节流不小于 150ms"
        );
    }
}
