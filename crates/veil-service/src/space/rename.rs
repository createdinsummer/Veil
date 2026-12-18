//! 只修改空间名称，保留稳定 ID。未登记或名称无效时拒绝更新。

use crate::storage::app::AppStore;
use crate::storage::{invalid, now};
use crate::{ServiceError, VeilService};
use rusqlite::params;

/// 按空间 ID 更新展示名，保留原始空白，允许与其他空间同名。
pub(crate) fn execute(service: &VeilService, id: &str, name: &str) -> Result<(), ServiceError> {
    service.run("RenameSpace", || {
        Ok(AppStore::global()?.rename_space(id, name)?)
    })
}

impl AppStore {
    /// 功能：修改空间展示名称并记录更新时间，保持身份及容器归属不变。
    /// 入参：self: &AppStore；identity: &str 为空间 ID；name: &str 为 trim 后非空新名称，原文本保存。
    /// 返回值：恰好更新一条时 Ok(())。
    /// 异常：空名称或影响行数不为 1 返回 InvalidFormat，SQL 失败传播数据库错误。
    /// 注意事项：不要求名称全库唯一，不移动磁盘目录或刷新其他调用方已加载的 WorkConfig。
    pub fn rename_space(&self, identity: &str, name: &str) -> crate::error::Result<()> {
        if name.trim().is_empty() {
            return Err(invalid("空间名称不能为空"));
        }
        // 按稳定 ID 只改展示名称和更新时间，路径与容器归属保持原样；更新零行说明目标已不存在。
        if self.conn.execute(
            "UPDATE space_info SET name=?1,updated_at=?2 WHERE id=?3",
            params![name, now(), identity],
        )? != 1
        {
            return Err(invalid("空间不存在"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rename_keeps_binding_and_original_whitespace() {
        let root = tempfile::tempdir().unwrap();
        let mut store = AppStore::open(root.path()).unwrap();
        let original = store.default_space().unwrap();
        assert!(store.rename_space(&original.id, " ").is_err());
        assert_eq!(store.default_space().unwrap().name, original.name);
        store.rename_space(&original.id, " 相册 ").unwrap();
        let current = store.default_space().unwrap();
        assert_eq!(current.name, " 相册 ");
        assert_eq!(current.id, original.id);
        assert_eq!(current.local_path, original.local_path);
    }
}
