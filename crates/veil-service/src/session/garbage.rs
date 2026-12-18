//! 合并同一实例的回收信号，执行时借用当前容器快照，信号本身不持有口令。
use super::{Session, VeilService};
use crate::veil_ops::VeilManager;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// 垃圾清理信号队列容量：最多积压 64 个清理请求（超出丢弃，清理是低优先级任务）。
const GARBAGE_QUEUE_CAPACITY: usize = 64;
/// 每批最多合并处理的清理信号数。
const GARBAGE_BATCH_COUNT: usize = 16;
/// 批次间隔：信号不足时最多等 30 秒凑一批。
const GARBAGE_BATCH_INTERVAL: Duration = Duration::from_secs(30);

/// 只保存清理信号；密码仅由消费者从当前已解锁会话中短暂读取。
///
/// 队列作用：削峰/异步——删除文件后触发一次清理信号；后台线程按批次（数量或
/// 时间阈值）合并执行 veil.db 中失效密文的清理扫描，避免每次删除都同步扫描。
/// 信号本身不带密码，消费者执行前才从会话里短暂取用。
pub(crate) struct GarbageCollectionQueue {
    /// 信号发送端（try_send 非阻塞，满了就丢弃本轮清理机会）。
    sender: veil_core::queue::Sender<()>,
    /// 后台消费线程句柄（Drop 时关闭队列并 join）。
    worker: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl GarbageCollectionQueue {
    /// 建立清理信号队列和消费者，合并信号后对当时会话扫描垃圾密文。
    /// 入参：session（`Arc<Mutex<Option<Session>>>`）为当前解锁状态；消费者保留此Arc，读取时复制Session和密码。
    /// 返回值：GarbageCollectionQueue，容量64信号、每批最多16、首信号等待阈值30秒。
    /// 异常：线程创建失败可能panic；消费错误不经此构造接口返回。
    /// 注意事项：队列消息只是()信号，不绑定发送时的容器；每批读取当时会话。获得生命周期锁失败会结束本批且不自投下一轮；成功进入清理后尝试再投一条，不保证固定周期或永不漏轮。
    pub(crate) fn new(session: Arc<Mutex<Option<Session>>>) -> Self {
        let (sender, receiver) =
            veil_core::queue::BoundedQueue::new(GARBAGE_QUEUE_CAPACITY).split();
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
                // 批次回调：每条信号只表示「该扫描一次」。
                |_| {
                    // 消费时短暂读取会话快照（密码只在本次 cleanup 使用）。
                    let session = session.lock().ok().and_then(|session| session.clone());
                    if let Some(session) = session {
                        // 清理前先拿容器生命周期锁：正在被删除的容器不应再清理。
                        let Ok(_container_locks) =
                            VeilService::space_lock_for_container(&session.veil_id)
                        else {
                            return Ok(());
                        };
                        let manager = VeilManager::for_veil(session.path, session.veil_id);
                        // 执行失效密文清理（结果不影响会话，失败静默跳过）。
                        let _ = manager.cleanup(session.password.as_str());
                        // 会话保持解锁时，周期性发送下一轮低优先级扫描。
                        let _ = recurring.try_send(());
                    }
                    Ok(())
                },
            );
        });
        Self {
            sender,
            worker: Mutex::new(Some(worker)),
        }
    }

    /// 尽力触发一次后台清理，不让业务请求等扫描完成。
    /// 入参：self（&GarbageCollectionQueue）为清理发送端。
    /// 返回值：无，try_send结果被忽略。
    /// 异常：满队列、关闭和投递失败不返回调用者。
    /// 注意事项：不等待容量但仍可能竞争队列Mutex；若没有解锁会话，本次消费不会扫描，也不自投下一轮信号。
    pub(crate) fn schedule(&self) {
        let _ = self.sender.try_send(());
    }
}

impl Drop for GarbageCollectionQueue {
    /// 关闭清理队列，并在可取到线程句柄时等待消费者退出。
    /// 入参：self（&mut GarbageCollectionQueue）为最后释放的队列对象。
    /// 返回值：无。
    /// 异常：workerMutex中毒时跳过join；消费者panic的join结果忽略。
    /// 注意事项：可能等待正在进行的清理及已排信号处理；关闭后自投信号失败，不是无限续订。
    fn drop(&mut self) {
        self.sender.close();
        if let Ok(worker) = self.worker.get_mut() {
            if let Some(worker) = worker.take() {
                let _ = worker.join();
            }
        }
    }
}
