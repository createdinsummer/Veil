//! 仅移除已绑定且不可访问的空间登记。只写本机数据库，不递归处理嵌套空间。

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
    service.run("DeleteSpaceRecord", || {
        crate::session::lock_if_space_open(service, id)?;
        delete_space_record(id)?;
        Ok(list_spaces()?)
    })
}

/// 移除已绑定但当前不可访问空间的本机登记，保留磁盘数据。
/// 入参：identity（&str）为精确空间 ID。
/// 返回值：目标空间及相关本机缓存清理事务提交后返回 Ok(())。
/// 异常：空间不存在、未绑定、路径非绝对、目录仍可访问、涉及移动或数据库/锁错误时返回错误。
/// 注意事项：不是任意空间的解绑入口；仍要求有已绑定路径，默认空间引用可能被清除。
pub fn delete_space_record(identity: &str) -> Result<(), VeilError> {
    remove(&mut AppStore::global()?, identity)
}

fn remove(store: &mut AppStore, identity: &str) -> Result<(), VeilError> {
    // 空间独占锁：整个删除过程排斥并发的容器移动/复制与空间删除。
    let space_lock = store.acquire_space_exclusive_lock(identity)?;
    let tx = store
        .conn
        .transaction_with_behavior(TransactionBehavior::Immediate)?;

    let stored_path = bound_path(&tx, identity)?;
    if stored_path.is_dir() {
        return Err(VeilError::WorkError(
            "空间仍可访问，请使用删除空间以同时删除磁盘文件".into(),
        ));
    }
    let space_ids = [identity.to_owned()];
    // 正在执行"移动容器"（独立复制）的空间不能删除，避免复制中途丢失登记。
    if space_has_active_movement(&tx, &space_ids, &stored_path)? {
        return Err(VeilError::WorkError(
            "空间中有容器正在移动，不能删除空间".into(),
        ));
    }

    clear(&tx, &space_ids)?;
    tx.commit()?;
    drop(space_lock);
    Ok(())
}

#[cfg(test)]
#[path = "../../tests/unit/space/delete_record_tests.rs"]
mod tests;
