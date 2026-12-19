//! 在阻塞任务内建立诊断、执行身份与传输进度作用域，业务规则和任务登记由功能入口决定。
use super::{ServiceError, VeilService};
use veil_core::protocol::Operation;
impl VeilService {
    /// 读取当前请求目标的传输进度。
    pub fn transfer_progress(&self) -> veil_core::progress::Snapshot {
        crate::transfer::progress::execute(&self.tasks.progress)
    }

    pub fn cancel_transfer(&self) -> bool {
        crate::transfer::cancel::execute(&self.tasks.progress)
    }

    /// 功能入口共用的脱敏日志和执行身份。标签仅用于诊断，不参与路由选择。
    /// 保持作用域到阻塞工作实际退出，失败沿用原错误分类及去重机制。
    pub(crate) fn run<T>(
        &self,
        label: &'static str,
        work: impl FnOnce() -> Result<T, ServiceError>,
    ) -> Result<T, ServiceError> {
        self.trace(label, false, || Self::in_task(work))
    }
    pub(crate) fn trace<T>(
        &self,
        label: &'static str,
        transfer: bool,
        work: impl FnOnce() -> Result<T, ServiceError>,
    ) -> Result<T, ServiceError> {
        let _request = veil_core::logging::request_scope();
        let _secrets = veil_core::logging::sensitive_scope(&[]);
        let started = std::time::Instant::now();
        let result = work();
        if let Err(error) = &result {
            self.record_failure(label, transfer, started, error);
        }
        result
    }
    fn in_task<T>(work: impl FnOnce() -> Result<T, ServiceError>) -> Result<T, ServiceError> {
        let execution = crate::ExecutionService::global().map_err(|source| ServiceError::Io {
            operation: "无法初始化执行上下文",
            source,
        })?;
        let _scope = execution.enter_task("VeilService::execute");
        work()
    }

    /// 失败且达到日志级别阈值时记录结构化失败日志，传输类附进度快照。
    /// 入参：operation为请求操作名；is_transfer为传输类标记；started为执行起点；error为失败错误。
    /// 返回值：无。
    /// 异常：日志写入失败不反馈。
    /// 注意事项：进度快照只代表共享槽状态，不含本请求全部细节。
    fn record_failure(
        &self,
        operation: &'static str,
        is_transfer: bool,
        started: std::time::Instant,
        error: &ServiceError,
    ) {
        let Some(level) = error.log_level(operation) else {
            return;
        };
        use veil_core::logging::{self, Field};
        // 基础上下文：耗时与结果标记。
        let mut context = vec![
            ("elapsed_ms", Field::Duration(started.elapsed())),
            ("outcome", Field::Label("failed")),
        ];
        // 传输类请求附加进度上下文，便于定位失败阶段。
        if is_transfer {
            let progress = self.transfer_progress();
            context.extend([
                ("phase", Field::Label(progress.phase.into())),
                ("completed_files", Field::Count(progress.completed_files)),
                ("total_files", Field::Count(progress.total_files)),
                ("parallel_workers", Field::Count(progress.parallel_workers)),
            ]);
        }
        logging::failure(
            level,
            "service",
            operation,
            error.log_code(),
            error,
            &context,
        );
    }

    /// 未绑定的请求不能占用端点的进度槽。交互任务登记队列后再借用会话，
    /// 确保在登记期间撤销的令牌不会留下无人能够处理的冲突。
    pub(crate) fn session_transfer<T>(
        &self,
        label: &'static str,
        operation: Operation,
        work: impl FnOnce() -> Result<T, ServiceError>,
    ) -> Result<T, ServiceError> {
        self.trace(label, true, || {
            self.session_key.ok_or(ServiceError::NotOpen)?;
            self.transfer(operation, work)
        })
    }

    /// 只负责进度生命周期，避免跨传输持有会话互斥量。失败和协作取消使用不同终态。
    pub(crate) fn transfer<T>(
        &self,
        operation: Operation,
        work: impl FnOnce() -> Result<T, ServiceError>,
    ) -> Result<T, ServiceError> {
        let progress = self.begin_transfer_progress(operation)?;
        let result = Self::in_task(work);
        if progress.is_some() {
            if matches!(&result, Err(ServiceError::ImportCancelled { .. }))
                || (operation.is_cancellable()
                    && matches!(
                        &result,
                        Err(ServiceError::Core(veil_core::error::VeilError::Cancelled))
                    ))
            {
                self.tasks.progress.finish_cancelled();
            } else {
                self.tasks.progress.finish(result.is_ok());
            }
        }
        result
    }

    /// 短时串行检查并尝试占用客户端共享进度槽。
    /// 入参：operation（Operation）为协议词汇中的传输操作类型。
    /// 返回值：已有传输处于活动阶段时返回None；否则Some(Scope)开始新进度并绑定当前线程。
    /// 异常：串行Mutex中毒返回StateUnavailable。
    /// 注意事项：串行锁仅保护检查/占用，不持到传输结束；None不拒绝业务、不提供独立取消令牌，也不能保证各流程不再显式attach同一个Progress。
    fn begin_transfer_progress(
        &self,
        operation: Operation,
    ) -> Result<Option<veil_core::progress::Scope>, ServiceError> {
        // 串行检查 + 登记：两个传输同时开始时只有第一个能拿到进度槽。
        let _serial = self
            .tasks
            .progress_start
            .lock()
            .map_err(|_| ServiceError::StateUnavailable)?;
        let snapshot = self.tasks.progress.snapshot();
        // 「正在运行」判定集中在 protocol 词汇：传输类操作且处于活动阶段。
        let active = snapshot.operation.is_transfer() && snapshot.phase.is_active();
        if active {
            return Ok(None);
        }
        Ok(Some(self.tasks.progress.begin(operation)))
    }
}
