//! 合并同一实例的回收信号，执行时借用当前容器快照，信号本身不持有口令。
use super::pool::Store;

use std::sync::Weak;
use std::time::Duration;

/// 垃圾清理信号队列容量：最多积压 64 个清理请求（超出丢弃，清理是低优先级任务）。
const GARBAGE_QUEUE_CAPACITY: usize = 64;
/// 每批最多合并处理的清理信号数。
const GARBAGE_BATCH_COUNT: usize = 16;
/// 批次间隔：信号不足时最多等 30 秒凑一批。
const GARBAGE_BATCH_INTERVAL: Duration = Duration::from_secs(30);

/// 只保存清理信号；密钥仅由消费者从当前已解锁会话中短暂读取。
///
/// 队列作用：削峰/异步——删除文件后触发一次清理信号；后台线程按批次（数量或
/// 时间阈值）合并执行 veil.db 中失效密文的清理扫描，避免每次删除都同步扫描。
/// 信号本身不带密码，消费者执行前才从会话里短暂取用。
pub(crate) struct GarbageCollectionQueue {
    /// 信号发送端（try_send 非阻塞，满了就丢弃本轮清理机会）。
    sender: veil_core::queue::Sender<()>,
    /// 后台消费线程句柄（Drop 时关闭队列并 join）。
    worker: Option<std::thread::JoinHandle<()>>,
}

impl GarbageCollectionQueue {
    /// 一个服务共用一个消费者。弱引用确保等待中的任务不会延长密钥寿命。
    pub(super) fn new(sessions: Weak<dyn Store>) -> Self {
        let (sender, receiver) =
            veil_core::queue::BoundedQueue::<()>::new(GARBAGE_QUEUE_CAPACITY).split();
        // recurring 用于清理完成后自投喂下一轮信号，实现周期扫描。
        let recurring = sender.clone();
        let worker = std::thread::spawn(move || {
            let _ = receiver.listen_batches(
                // 批量策略：攒够 16 条或等满 30 秒就出一批。
                veil_core::queue::BatchPolicy {
                    count: GARBAGE_BATCH_COUNT,
                    interval: GARBAGE_BATCH_INTERVAL,
                },
                |_| 1,
                |state| {
                    Ok::<_, ()>(veil_core::queue::ListenControl::new(
                        GARBAGE_BATCH_COUNT,
                        state.closed,
                    ))
                },
                |_| {
                    let Some(store) = sessions.upgrade() else {
                        return Ok(());
                    };
                    let active = store.active();
                    if !active.is_empty() {
                        let _ = recurring.try_send(());
                    }
                    for weak in active {
                        let Some(session) = weak.upgrade() else {
                            continue;
                        };
                        let _ = session.manager().cleanup(session.keys.database.as_str());
                    }
                    Ok(())
                },
            );
        });
        Self {
            sender,
            worker: Some(worker),
        }
    }

    pub(crate) fn schedule(&self) {
        let _ = self.sender.try_send(());
    }
}

impl Drop for GarbageCollectionQueue {
    fn drop(&mut self) {
        self.sender.close();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
