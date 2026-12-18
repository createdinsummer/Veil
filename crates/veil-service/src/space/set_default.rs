//! 按已登记 ID 写入默认空间设置。失败不切换会话。

use crate::storage::app::AppStore;
use crate::storage::{invalid, json, now};
use crate::{ServiceError, VeilService};
use rusqlite::{TransactionBehavior, params};

/// 将指定 ID 保存为默认空间。登记不存在时返回错误，不自动选择其他空间。
pub fn execute(service: &VeilService, id: &str) -> Result<(), ServiceError> {
    service.run("SetDefaultSpace", || {
        Ok(AppStore::global()?.set_default_space(id)?)
    })
}

impl AppStore {
    /// 功能：将默认创建/展示入口切换到一个已登记空间。
    /// 入参：self: &mut AppStore；identity: &str 为目标空间 ID。
    /// 返回值：即时事务内确认存在并保存系统设置成功后 Ok(())。
    /// 异常：目标不存在返回 InvalidFormat，查询、序列化、写入或提交失败传播 VeilError。
    /// 注意事项：存在校验与引用写入同一事务，不自动检查该空间目录可访问，也不移动现有容器或改变其存储模式。
    pub fn set_default_space(&mut self, identity: &str) -> crate::error::Result<()> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        // 引用有效性校验与写入在同一事务，防止引用被并发删除的空间。
        if !tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM space_info WHERE id=?1)",
            [identity],
            |r| r.get::<_, bool>(0),
        )? {
            return Err(invalid("默认空间不存在"));
        }
        tx.execute("INSERT INTO system_setting VALUES ('default_space_id',?1,?2) ON CONFLICT(key) DO UPDATE SET value_json=excluded.value_json,updated_at=excluded.updated_at",params![json(identity)?,now()])?;
        tx.commit()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_switch_preserves_the_previous_default_after_reopen() {
        let root = tempfile::tempdir().unwrap();
        let mut store = AppStore::open(root.path()).unwrap();
        store.default_space().unwrap();
        let second = store.create_space("second", None, false).unwrap();
        store.set_default_space(&second.id).unwrap();
        assert!(store.set_default_space("missing").is_err());
        drop(store);
        let mut store = AppStore::open(root.path()).unwrap();
        assert_eq!(store.default_space().unwrap().id, second.id);
    }
}
