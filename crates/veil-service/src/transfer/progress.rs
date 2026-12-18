//! 读取本实例当前或最后一次任务的快照，不等待前台操作许可。
use crate::VeilService;
impl VeilService {
    /// 读取客户端用于展示的共享传输状态。
    /// 入参：self 为服务。
    /// 返回值：Snapshot副本，包含操作、阶段、计数和取消状态。
    /// 异常：无Result返回。
    /// 注意事项：读取进度内部Mutex，可能等待；只代表共享槽任务，不是本服务全部并发请求的汇总。
    pub fn transfer_progress(&self) -> veil_core::progress::Snapshot {
        self.progress.snapshot()
    }
}
