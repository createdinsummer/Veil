//! 持当前会话读取展示快照，不申请传输进度槽。

use crate::{ContainerView, session::container_view};
use crate::{ServiceError, VeilService};

/// 未打开时返回 NotOpen。读取期间持有会话引用，返回最新文件和目录列表。
pub fn execute(service: &VeilService) -> Result<ContainerView, ServiceError> {
    service.run_session("RefreshContainer", refresh)
}

/// 重新读取当前主会话容器的展示快照。
/// 入参：session 为本次请求借用的解锁会话。
/// 返回值：当前容器ContainerView。
/// 异常：未打开为NotOpen，Mutex中毒为StateUnavailable，密码/身份/元数据读取错误传播。
/// 注意事项：读取期间使用同一份会话快照；不修改Session身份，但底层open_db可更新展示缓存。
fn refresh(session: &crate::session::Session) -> Result<ContainerView, ServiceError> {
    let manager = session.manager();
    let metadata = manager.read_meta(session.keys.database.as_str())?;
    Ok(container_view(session.path(), &metadata))
}
