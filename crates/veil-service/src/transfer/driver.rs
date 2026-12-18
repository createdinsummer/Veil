//! 对接本地决议回调或实例冲突队列。同步等待工作退出，共享进度与取消信号。
use crate::{
    commands::{ImportConflict, ImportDecision},
    error::VeilError,
    session::{ServiceError, SessionImportAction, SessionImportResolution},
    transfer::queue::ConflictQueue,
};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use veil_core::progress::{Progress, Snapshot};
use veil_core::protocol::Operation;

/// 调用线程的异常展开守卫，元组借用当前传输 Progress。
/// 回调等路径 panic 时尽力请求取消，帮助工作线程到检查点停止；不保证取消一定仍可被受理。
struct CancelOnUnwind<'a>(&'a Progress);
impl Drop for CancelOnUnwind<'_> {
    /// 功能：传输控制线程异常退出时请求取消，通知后台工作停止。
    /// 入参：self 保存当前传输 Progress 的借用。
    /// 返回值：无；只有当前线程正在 panic 展开时才请求取消。
    /// 异常：不返回取消是否被接受的结果。
    /// 注意事项：正常离开不取消；请求取消不能强行终止正在进行的阻塞 I/O。
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.0.request_cancel();
        }
    }
}

/// 功能：在同步命令调用中协调后台传输、用户冲突选择和进度报告，等真实工作退出后返回结果。
/// 入参：operation: Operation 为协议词汇中的 import/export 操作类型；progress: &Progress 为共享进度；control: &`Arc<ConflictQueue<W>>` 为冲突调度状态；
/// work: FnOnce()->`Result<R,ServiceError>` + Send 为后台一次性工作；decide: FnMut(&ImportConflict)->`Result<ImportDecision,VeilError>` 在调用线程逐项作 Skip/Overwrite/Error 决策；report: FnMut(Snapshot) 在调用线程接收状态副本。
/// 返回值：Ok(R) 为后台业务结果；用户决定失败时等待正常 join 后优先返回该原因。
/// 异常：工作线程 panic 映射为 WorkError 并优先于决策失败；work 的业务错误原样返回；decide/report 的 panic 不在此捕获，线程创建失败也可能 panic。
/// 注意事项：scoped thread 不超出函数作用域，决策或报告异常展开时守卫请求取消但仍须等工作结束；取消不能强停阻塞 I/O。
/// 轮询轮间睡 50 毫秒，回调和调度还可能耗时，非严格响应上限；进度标记 cancelled 只依据是否已受理取消，不证明所有历史输出已撤回。
fn drive<W: Send, R: Send>(
    operation: Operation,
    progress: &Progress,
    control: &Arc<ConflictQueue<W>>,
    work: impl FnOnce() -> Result<R, ServiceError> + Send,
    mut decide: impl FnMut(&ImportConflict) -> Result<ImportDecision, VeilError>,
    mut report: impl FnMut(Snapshot),
) -> Result<R, ServiceError> {
    // 在共享进度对象上登记本次传输的阶段名（import/export），并立即上报初始快照。
    let _scope = progress.begin(operation);
    report(progress.snapshot());
    // 捕获当前线程的日志上下文，由工作线程 attach 恢复，保证日志字段不丢失。
    let logging_context = veil_core::logging::capture_context();
    let result = std::thread::scope(|scope| {
        // 守卫位于调用线程，负责 decide/report 等本线程异常展开时请求取消；后台 panic 由 join 另行转换。
        let _cancel_on_unwind = CancelOnUnwind(progress);
        // 真正的导入/导出工作交给工作线程。
        let worker = scope.spawn(|| {
            let _logging = logging_context.attach();
            let _attachment = progress.attach();
            work()
        });
        // 决策错误暂存处：用户决策失败后不再处理新冲突，但先等工作线程收尾退出。
        let mut decision_error = None;
        // 主循环：工作线程结束前，反复上报进度并取走冲突批次交给用户决策。
        while !worker.is_finished() {
            report(progress.snapshot());
            // poll 取得或复用展示批次；不等新冲突到来，但仍须短暂取得冲突状态互斥锁。
            if let Some(batch) = control.poll(progress.snapshot().total_files) {
                let choices = (|| {
                    // 存放本批次中每一条冲突的最终决策，容量与冲突数一致。
                    let mut resolutions = Vec::with_capacity(batch.conflicts.len());
                    // 逐条询问用户：每条冲突对应一个目标路径的占用情况。
                    for conflict in batch.conflicts {
                        let decision = decide(&ImportConflict {
                            target: conflict.target.clone(),
                            same_content: conflict.same_content,
                            is_directory: conflict.is_directory,
                            error: conflict.error,
                        })?;
                        // 把命令层的决策映射成会话层可识别的动作；
                        // Error 决策即用户选择中止，直接以「文件已存在」错误终止本批次。
                        let action = match decision {
                            ImportDecision::Skip => SessionImportAction::Skip,
                            ImportDecision::Overwrite => SessionImportAction::Overwrite,
                            ImportDecision::Error => {
                                return Err(VeilError::FileAlreadyExists(conflict.target));
                            }
                        };
                        resolutions.push(SessionImportResolution {
                            target: conflict.target,
                            action,
                        });
                    }
                    // 把整批决策回写队列，工作线程据此继续或中止对应文件。
                    control.resolve(&batch.id, resolutions)
                })();
                // 决策过程出错（回调返回 Err 或用户选择中止）：记录错误、请求取消，
                // 跳出轮询但继续等 worker.join 收尾，避免留下游离线程。
                if let Err(error) = choices {
                    decision_error = Some(error);
                    progress.request_cancel();
                    break;
                }
            }
            // 轮询间隔 50ms：既及时响应新冲突，又避免空转占用 CPU。
            std::thread::sleep(Duration::from_millis(50));
        }
        // 等待工作线程结束并取回结果；panic 被统一映射为传输线程异常退出。
        let result = worker
            .join()
            .map_err(|_| ServiceError::Core(VeilError::WorkError("文件传输线程异常退出".into())))?;
        // join 正常取得结果后，决策错误优先于后台业务返回值；若 join 已因 panic 失败，上面的 ? 会先返回线程异常。
        if let Some(error) = decision_error {
            return Err(ServiceError::Core(error));
        }
        result
    });
    // 收尾：按是否请求取消把进度标记为 cancelled 或 success/failure，并上报最终快照。
    if progress.snapshot().cancel_requested {
        progress.finish_cancelled();
    } else {
        progress.finish(result.is_ok());
    }
    report(progress.snapshot());
    result
}

/// 同一导入/导出管线的决议来源。同步调用由本线程逐项询问；网络调用把队列
/// 登记到会话，等待另一个已认证请求提交整批决议。
pub(crate) enum Driver<'a, W> {
    Local {
        decide: &'a mut dyn FnMut(&ImportConflict) -> Result<ImportDecision, VeilError>,
        report: &'a mut dyn FnMut(Snapshot),
    },
    Network {
        progress: &'a Progress,
        slot: &'a ConflictSlot<W>,
    },
}

/// 队列只在请求运行期间可见，登记锁不跨越管线执行。
pub(crate) struct ConflictSlot<W>(Mutex<Option<Arc<ConflictQueue<W>>>>);

impl<W> Default for ConflictSlot<W> {
    fn default() -> Self {
        Self(Mutex::new(None))
    }
}

impl<W> ConflictSlot<W> {
    pub(crate) fn current(&self) -> Result<Option<Arc<ConflictQueue<W>>>, ServiceError> {
        Ok(self
            .0
            .lock()
            .map_err(|_| ServiceError::StateUnavailable)?
            .clone())
    }

    pub(crate) fn run<R>(
        &self,
        work: impl FnOnce(&Arc<ConflictQueue<W>>) -> Result<R, ServiceError>,
    ) -> Result<R, ServiceError> {
        let queue = Arc::new(ConflictQueue::default());
        let _registered = self.register(&queue)?;
        work(&queue)
    }

    fn register(&self, queue: &Arc<ConflictQueue<W>>) -> Result<Registration<'_, W>, ServiceError> {
        let mut slot = self.0.lock().map_err(|_| ServiceError::StateUnavailable)?;
        if slot.is_some() {
            return Err(ServiceError::InvalidInput("已有传输正在等待冲突决议"));
        }
        *slot = Some(queue.clone());
        Ok(Registration(self))
    }
}

struct Registration<'a, W>(&'a ConflictSlot<W>);
impl<W> Drop for Registration<'_, W> {
    fn drop(&mut self) {
        if let Ok(mut slot) = self.0.0.lock() {
            *slot = None
        }
    }
}

impl<W: Send> Driver<'_, W> {
    /// 为同步调用独立创建进度，为网络请求复用所属实例的进度及取消标志。
    pub(crate) fn progress(&self) -> Progress {
        match self {
            Self::Local { .. } => Progress::default(),
            Self::Network { progress, .. } => (*progress).clone(),
        }
    }

    /// 执行一次流式工作并确保冲突队列与进度使用同一个生命周期。
    /// 入参：operation 区分导入和导出；control 是管线的实际冲突队列；work 只执行一次。
    /// 返回值：原始工作结果；异常：登记锁不可用时不启动工作。
    /// 注意事项：HTTP 已在阻塞线程执行，等待决议时不持登记锁，也不另起轮询线程。
    pub(crate) fn run<R: Send>(
        self,
        operation: Operation,
        progress: &Progress,
        control: &Arc<ConflictQueue<W>>,
        work: impl FnOnce() -> Result<R, ServiceError> + Send,
    ) -> Result<R, ServiceError> {
        match self {
            Self::Local { decide, report } => {
                drive(operation, progress, control, work, decide, report)
            }
            Self::Network { slot, .. } => {
                let _registration = slot.register(control)?;
                let _scope = progress.begin(operation);
                let result = work();
                if progress.snapshot().cancel_requested {
                    progress.finish_cancelled();
                } else {
                    progress.finish(result.is_ok());
                }
                result
            }
        }
    }
}
