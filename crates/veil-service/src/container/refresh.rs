//! 持当前会话读取展示快照，不申请传输进度槽。

use crate::{ContainerView, session::container_view, veil_ops::VeilManager};
use crate::{ServiceError, VeilService};

/// 未打开时返回 NotOpen。读取期间持有会话锁，返回最新文件和目录列表。
pub fn execute(service: &VeilService) -> Result<ContainerView, ServiceError> {
    service.run("RefreshContainer", || service.refresh())
}

impl VeilService {
    /// 重新读取当前主会话容器的展示快照。
    /// 入参：self 为服务，要求当前会话已打开。
    /// 返回值：当前容器ContainerView。
    /// 异常：未打开为NotOpen，Mutex中毒为StateUnavailable，密码/身份/元数据读取错误传播。
    /// 注意事项：整个读取期间持会话Mutex，锁定或切换会等待；不修改Session身份，但底层open_db可更新展示缓存。
    fn refresh(&self) -> Result<ContainerView, ServiceError> {
        let session = self
            .session
            .lock()
            .map_err(|_| ServiceError::StateUnavailable)?;
        let session = session.as_ref().ok_or(ServiceError::NotOpen)?;
        let manager = VeilManager::for_veil(session.path.clone(), session.veil_id.clone());
        let metadata = manager.read_meta(session.password.as_str())?;
        Ok(container_view(&session.path, &metadata))
    }
}
