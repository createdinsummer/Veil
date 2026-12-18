//! 串行清除主会话并释放锁，在途快照可能继续存在。

use crate::{ServiceError, VeilService};

/// 未解锁时也可调用。锁定只释放主会话，传输持有的快照仍然有效。
pub fn execute(service: &VeilService) -> Result<(), ServiceError> {
    service.run("LockContainer", || service.close(None))
}
