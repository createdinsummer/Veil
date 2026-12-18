//! 按传输方向轮询本实例的一批冲突，空闲或没有待决项时返回空。

use super::queue::ConflictQueue;
use crate::{ServiceError, VeilService};
use veil_protocol::{Direction, command::ConflictBatch};

/// 限制一次交给界面的条数，后续冲突仍在原队列中等待。
const DISPLAY_LIMIT: usize = 32;

/// 在登记锁内克隆队列，释放登记锁后读取批次。方向之间没有回退或互相查找。
pub fn execute(
    service: &VeilService,
    direction: Direction,
) -> Result<Option<ConflictBatch>, ServiceError> {
    match direction {
        Direction::Import => service.run("PollSessionImportConflicts", || {
            let control = service
                .imports
                .lock()
                .map_err(|_| ServiceError::StateUnavailable)?
                .clone();
            Ok(control.and_then(|control| control.poll(service.progress.snapshot().total_files)))
        }),
        Direction::Export => service.run("PollSessionExportConflicts", || {
            let control = service
                .exports
                .lock()
                .map_err(|_| ServiceError::StateUnavailable)?
                .clone();
            Ok(control.and_then(|c| c.poll(service.progress.snapshot().total_files)))
        }),
    }
}

impl<W> ConflictQueue<W> {
    /// 功能：为交互端提供当前需要决策的一批冲突，没有展示批次时领取待确认队列的有序前缀。
    /// 入参：self: &`ConflictQueue<W>`；total_files: u64 为调用方当前已知文件总数，供展示，不用于队列完整性检查。
    /// 返回值：有任务时 Some(ConflictBatch)，每批最多 32 条；无任务为 None。已有展示批次复用令牌与冲突列表，总数字段使用本次传值。
    /// 异常：队列接收错误按空列表处理；外层状态锁中毒时取回状态，生成随机批次 ID 依赖底层随机源，失败可 panic。
    /// 注意事项：只是移动到展示态，不执行工作或替用户选择；等待互斥锁可能短暂阻塞，重复轮询不创建第二份展示批次。
    pub fn poll(&self, total_files: u64) -> Option<ConflictBatch> {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        // 没有展示中的批次时，从待确认队列取最多 DISPLAY_LIMIT 条形成新批次。
        if state.displayed.is_none() {
            let tasks = state
                .pending
                .try_recv_batch(DISPLAY_LIMIT)
                .unwrap_or_default();
            // 待确认队列为空：没有冲突可展示。
            if tasks.is_empty() {
                return None;
            }
            // 给新批次发放随机令牌，进入「展示中」状态。
            state.displayed = Some((crate::storage::id(), tasks));
        }
        // 返回当前批次（重复轮询返回同一批，直到 resolve 完成）。
        let (id, tasks) = state.displayed.as_ref().unwrap();
        Some(ConflictBatch {
            id: id.clone(),
            total_files,
            conflicts: tasks.iter().map(|task| task.view.clone()).collect(),
        })
    }
}
