//! 请求协作取消，首次受理返回 true。调用方仍须等待实际工作退出，已提交的批次保留。
use crate::VeilService;
impl VeilService {
    /// 向共享进度槽请求协作取消当前可取消传输。
    /// 入参：self 为服务。
    /// 返回值：首次接受取消为true；无可取消任务或已请求取消为false。
    /// 异常：无Result返回。
    /// 注意事项：不强制停止线程或系统I/O，需各流程检查标志；已发布/提交成果不回滚，也不代表所有无进度请求均被取消。
    pub fn cancel_transfer(&self) -> bool {
        self.progress.request_cancel()
    }
}
