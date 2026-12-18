//! 只解除本机空间绑定，保留容器目录和身份、链接缓存。

use crate::storage::app::AppStore;
use crate::storage::invalid;
use crate::{ServiceError, VeilService};

/// 按容器 ID 解除本地绑定。底层登记清理失败时保留原错误，不尝试删除目录。
pub(crate) fn execute(service: &VeilService, id: &str) -> Result<(), ServiceError> {
    service.run("UnregisterContainer", || {
        Ok(AppStore::global()?.unregister(id)?)
    })
}

impl AppStore {
    /// 功能：取消容器在本机空间中的登记，保留磁盘内容以供后续重新登记。
    /// 入参：self: &AppStore；div: &str 为容器身份，会先取得其共享生命周期锁。
    /// 返回值：删除登记或原本无登记且没有移动意图时 Ok(())。
    /// 异常：记录存在 movement 字段而无法删除时返回 InvalidFormat，锁/SQL 失败传播 VeilError。
    /// 注意事项：DELETE 条件直接排除有移动意图记录，之后另查失败原因；不删除链接缓存、身份缓存、密文或容器目录。
    /// 检查使用 JSON 字段存在性，即显式 null 字段也与完全缺少字段不同。
    pub fn unregister(&self, div: &str) -> crate::error::Result<()> {
        // 共享生命周期锁：取消登记期间容器不能被并发删除。
        let _container_lock = self.acquire_container_shared_lock(div)?;
        // 删除登记，但存在「移动意图」（div_state 里有 movement）时除外。
        let changed = self.conn.execute(
            "DELETE FROM space_div WHERE div_id=?1 AND NOT EXISTS (SELECT 1 FROM local_record WHERE record_type='div_state' AND record_key=?1 AND json_type(value_json,'$.movement') IS NOT NULL)",
            [div],
        )?;
        if changed == 0 {
            // 没删成：可能是没有登记记录，也可能是正在移动。
            let moving: bool = self.conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM local_record WHERE record_type='div_state' AND record_key=?1 AND json_type(value_json,'$.movement') IS NOT NULL)",
                [div],
                |row| row.get(0),
            )?;
            if moving {
                return Err(invalid("容器正在移动，不能取消登记"));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unregister_is_idempotent_and_preserves_identity_and_disk_contents() {
        let root = tempfile::tempdir().unwrap();
        let mut store = AppStore::open(root.path()).unwrap();
        let space = store.default_space().unwrap();
        let id = veil_core::metadata::generate_veil_id();
        let dir = space.local_path.unwrap().join(&id);
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("keep"), b"content").unwrap();
        store.register(&space.id, &id, "album").unwrap();
        store
            .cache_container_identity(&id, "2026-01-01T00:00:00Z")
            .unwrap();
        let identity = || {
            store
                .record::<serde_json::Value>("div_state", &id)
                .unwrap()
                .unwrap()
        };
        let before = identity();
        assert_eq!(store.registrations().unwrap().len(), 1);
        store.unregister(&id).unwrap();
        store.unregister(&id).unwrap();
        assert!(store.registrations().unwrap().is_empty());
        assert_eq!(before, identity());
        assert_eq!(std::fs::read(dir.join("keep")).unwrap(), b"content");
    }
}
