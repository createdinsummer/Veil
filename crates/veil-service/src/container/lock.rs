//! 串行清除主会话并释放锁，在途快照可能继续存在。

use crate::{ServiceError, VeilService};

/// 未解锁时也可调用。锁定只释放主会话，传输持有的快照仍然有效。
pub fn execute(service: &VeilService) -> Result<(), ServiceError> {
    service.run("LockContainer", || service.lock())
}

impl VeilService {
    /// 串行清除主会话目录、密码及生命周期锁，并使本地数据库缓存失效。
    /// 入参：self 为服务，不要求已打开。
    /// 返回值：各状态更新完成返回Ok(())；未打开时也成功。
    /// 异常：串行/会话/路径/生命周期状态锁中毒返回StateUnavailable，前面更新可能已发生。
    /// 注意事项：顺序为清路径快照→invalidate→移除Session→清生命周期句柄，不是跨Mutex原子事务；不主动取消后台请求，不清除在途密码副本或中止借出连接。
    fn lock(&self) -> Result<(), ServiceError> {
        let _session_change = self
            .serial
            .lock()
            .map_err(|_| ServiceError::StateUnavailable)?;
        let mut session = self
            .session
            .lock()
            .map_err(|_| ServiceError::StateUnavailable)?;
        *self
            .directory
            .write()
            .map_err(|_| ServiceError::StateUnavailable)? = None;
        if let Some(current) = session.as_ref() {
            veil_core::database::invalidate(&current.path.join(veil_core::database::CONTAINER_DB));
        }
        // 清主会话会释放此密码副本，在途Session克隆仍各自存活。
        *session = None;
        *self
            .lifecycle_locks
            .lock()
            .map_err(|_| ServiceError::StateUnavailable)? = None;
        Ok(())
    }
}
