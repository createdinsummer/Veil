//! 请求协作取消，首次受理返回 true。调用方仍须等待实际工作退出，已提交的批次保留。
pub(crate) fn execute(progress: &veil_core::progress::Progress) -> bool {
    progress.request_cancel()
}
