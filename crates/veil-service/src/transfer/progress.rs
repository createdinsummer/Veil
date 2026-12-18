//! 读取本实例当前或最后一次任务的快照，不等待前台操作许可。
pub(crate) fn execute(progress: &veil_core::progress::Progress) -> veil_core::progress::Snapshot {
    progress.snapshot()
}
