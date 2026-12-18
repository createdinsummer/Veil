//! 删除空间和嵌套空间。先删磁盘，再提交登记清理，文件系统不随 SQL 回滚。

use super::list::{SpaceView, list_spaces};
use crate::{ServiceError, VeilService};
use crate::{
    error::VeilError,
    storage::{
        app::AppStore,
        space_records::{bound_path, clear, space_has_active_movement},
    },
};
use rusqlite::TransactionBehavior;

/// 先释放本实例重叠会话，再取得独占锁。失败不自动重新解锁，成功后重新读取空间。
pub fn execute(service: &VeilService, id: &str) -> Result<Vec<SpaceView>, ServiceError> {
    service.run("DeleteSpace", || {
        crate::session::lock_if_space_open(service, id)?;
        delete_space(id)?;
        Ok(list_spaces()?)
    })
}

/// 删除指定空间的整个磁盘目录及范围内空间的本机登记。
/// 入参：identity（&str）为精确空间 ID，不接受名称解析。
/// 返回值：目录删除且登记事务提交成功返回 Ok(())。
/// 异常：空间不可用、危险路径、关联移动记录、锁/数据库/文件系统失败返回 VeilError。
/// 注意事项：目录必须可访问；先递归删除目录，后提交登记。删除失败可能已移除部分文件，提交失败也不能恢复已删除内容。
pub fn delete_space(identity: &str) -> Result<(), VeilError> {
    let mut phase = None;
    let result = remove(&mut AppStore::global()?, identity, &mut phase);
    crate::diagnostics::mutation::diagnose_partial_mutation(
        "delete_space",
        identity,
        phase,
        &result,
    );
    result
}

fn remove(
    store: &mut AppStore,
    identity: &str,
    phase: &mut Option<&'static str>,
) -> Result<(), VeilError> {
    // 空间独占锁：整个删除过程排斥并发的容器移动/复制与空间删除。
    let space_lock = store.acquire_space_exclusive_lock(identity)?;
    let tx = store
        .conn
        .transaction_with_behavior(TransactionBehavior::Immediate)?;

    let stored_path = bound_path(&tx, identity)?;
    if !stored_path.is_dir() {
        return Err(VeilError::WorkError(
            "空间当前不可用，不能删除磁盘文件；可选择删除空间记录".into(),
        ));
    }
    // 安全护栏：拒绝删除 app.db 所在目录或包含它的目录，防止误删全盘。
    let app_directory = std::fs::canonicalize(&store.directory)?;
    if stored_path == app_directory || app_directory.starts_with(&stored_path) {
        return Err(VeilError::WorkError(
            "拒绝删除文件系统根目录或包含 Veil 数据库的目录".into(),
        ));
    }
    // 同时清理目录下嵌套空间的登记。
    let space_ids = {
        let mut statement =
            tx.prepare("SELECT id,local_path FROM space_info WHERE local_path IS NOT NULL")?;
        statement
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
            .into_iter()
            .filter_map(|(id, path)| {
                std::path::PathBuf::from(path)
                    .starts_with(&stored_path)
                    .then_some(id)
            })
            .collect::<Vec<_>>()
    }; // 目标空间必须落在受影响的集合里（登记路径互相包含时兜底）。
    if !space_ids.iter().any(|id| id == identity) {
        return Err(VeilError::WorkError("空间目录登记无效".into()));
    }

    // 正在执行"移动容器"（独立复制）的空间不能删除，避免复制中途丢失登记。
    if space_has_active_movement(&tx, &space_ids, &stored_path)? {
        return Err(VeilError::WorkError(
            "空间中有容器正在移动，不能删除空间".into(),
        ));
    }

    // 先删磁盘目录；失败时登记事务未提交，但磁盘可能已删除一部分，无法随 SQL 回滚恢复。
    *phase = Some("remove_files");
    std::fs::remove_dir_all(&stored_path)?;
    // 阶段二：磁盘已删，接下来提交登记事务。
    *phase = Some("commit_registration");

    clear(&tx, &space_ids)?;
    tx.commit()?;
    drop(space_lock);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn refuses_database_ancestor_and_reports_irreversible_registration_failure() {
        let root = tempfile::tempdir().unwrap();
        let mut store = AppStore::open(&root.path().join("app")).unwrap();
        let danger = store
            .create_space("danger", Some(root.path()), false)
            .unwrap();
        let mut phase = None;
        assert!(remove(&mut store, &danger.id, &mut phase).is_err());
        assert!(phase.is_none());
        let dir = root.path().join("bound");
        let id = store.create_space("bound", Some(&dir), false).unwrap().id;
        store.conn.execute_batch("CREATE TEMP TRIGGER fail_delete BEFORE DELETE ON space_info BEGIN SELECT RAISE(ABORT,'fail'); END;").unwrap();
        assert!(remove(&mut store, &id, &mut phase).is_err());
        assert_eq!(phase, Some("commit_registration"));
        assert!(!dir.exists());
        assert!(store.spaces().unwrap().iter().any(|s| s.id == id));
    }
}
