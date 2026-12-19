//! 校验登记和生命周期锁，先提交本机登记变更，再删除容器。目录删除失败时不恢复登记。

use crate::{ServiceError, VeilService};
use crate::{
    diagnostics::mutation::diagnose_partial_mutation,
    space::list::{SpaceView, list_spaces},
};
use crate::{error::VeilError, storage::app::AppStore};
use rusqlite::{OptionalExtension, TransactionBehavior};

/// 释放同一容器的当前会话，删除后返回本机快照。其他实例仍占用时拒绝操作。
pub fn execute(service: &VeilService, id: &str) -> Result<Vec<SpaceView>, ServiceError> {
    service.run("DeleteContainer", || {
        service.close(Some(id))?;
        delete_container(id)?;
        Ok(list_spaces()?)
    })
}

/// 删除已登记容器的整个加密目录及本机登记，不要求密码。
/// 入参：identity（&str）为合法容器 UUID，按精确 ID 定位。
/// 返回值：登记事务、目录删除及父目录同步请求均成功返回 Ok(())。
/// 异常：容器被使用、登记/路径变化、移动字段存在、锁/数据库/文件系统失败返回错误。
/// 注意事项：先提交登记删除，再删目录；后半段失败不恢复登记。阶段日志只说明失败位置，不能替代人工检查残留。
pub fn delete_container(identity: &str) -> Result<(), VeilError> {
    // phase：阶段标记，出错时用于诊断部分完成的删除。
    let mut phase = None;
    let result = delete_container_staged(identity, &mut phase);
    diagnose_partial_mutation("delete_container", identity, phase, &result);
    result
}

/// 取得应用库后执行单个容器的分阶段删除。
/// 入参：identity 为容器 ID；phase 为可变阶段标签输出，供外层诊断。
/// 返回值：原样返回删除实现结果。
/// 异常：应用库初始化或删除流程中的 VeilError 传播。
/// 注意事项：本包装不另建恢复登记，也不重命名容器目录。
fn delete_container_staged(
    identity: &str,
    phase: &mut Option<&'static str>,
) -> Result<(), VeilError> {
    let mut store = AppStore::global()?;
    delete_container_in_store(&mut store, identity, phase)
}

/// 在生命周期锁保护下先清理登记，再移除容器目录。
/// 入参：store（&mut AppStore）为应用库；identity（&str）为容器 ID；phase（&mut `Option<&'static str>`）为正在尝试的变更阶段。
/// 返回值：登记提交、删除目录和父目录同步均成功为 Ok(())。
/// 异常：租约使用冲突、路径/归属无效、移动标记、SQL、目录删除或同步失败返回 VeilError。
/// 注意事项：持有容器删除排他锁及空间共享锁；路径检查不阻止不遵循协议的外部文件替换。连接缓存失效只阻止后续复用，不中止已借出的连接。
fn delete_container_in_store(
    store: &mut AppStore,
    identity: &str,
    phase: &mut Option<&'static str>,
) -> Result<(), VeilError> {
    crate::work::validate_veil_id(identity)?;
    // 容器删除排他锁：正在使用（解锁、导入导出等持有共享生命周期锁）时直接拒绝。
    let _container_lock = store.acquire_container_delete_lock(identity)?;
    // 找登记：容器必须已登记到某个空间。
    let registration = store
        .registrations()?
        .into_iter()
        .find(|registration| registration.div_id == identity)
        .ok_or_else(|| VeilError::WorkError("容器未登记到空间".into()))?;
    // 与空间删除的独占锁互斥，避免空间目录正在移除时继续删除容器。
    let _space_lock = store.acquire_space_shared_lock(&registration.space_id)?;
    let space = store
        .spaces()?
        .into_iter()
        .find(|space| space.id == registration.space_id)
        .ok_or_else(|| VeilError::WorkError("容器所属空间不存在".into()))?;
    let root = space
        .local_path
        .ok_or_else(|| VeilError::WorkError("空间目录不可用".into()))?;
    let root = std::fs::canonicalize(root)?;
    // container_path：按空间目录 + 容器 ID 解析出的容器目录。
    let container_path = root.join(identity);
    // 必须是真实目录、不能是符号链接（防删除目标被偷换）。
    let metadata = std::fs::symlink_metadata(&container_path)?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err(VeilError::WorkError("容器目录无效".into()));
    }
    // 归一化后再次确认目录仍直接位于空间目录下且名字就是容器 ID。
    let container_path = std::fs::canonicalize(container_path)?;
    if container_path.parent() != Some(root.as_path())
        || container_path.file_name().and_then(|name| name.to_str()) != Some(identity)
    {
        return Err(VeilError::WorkError("容器目录超出空间范围".into()));
    }

    // 排他锁保护整个删除过程；事务只清除 app.db 记录。
    // 阶段一：提交登记删除事务（失败则磁盘完全不动）。
    *phase = Some("commit_registration");
    let tx = store
        .conn
        .transaction_with_behavior(TransactionBehavior::Immediate)?;
    // 事务内复核：容器不在移动中、归属未变化。
    check_container_delete_registration(&tx, identity, &registration.space_id)?;
    // 清容器登记。
    tx.execute("DELETE FROM space_div WHERE div_id=?1", [identity])?;
    // 清最近访问与容器状态缓存。
    tx.execute("DELETE FROM local_record WHERE record_key=?1 AND record_type IN ('recent_div','div_state')", [identity])?;
    // 清链接缓存（按链接正文里的容器 ID 匹配）。
    tx.execute("DELETE FROM local_record WHERE record_type='link_cache' AND json_extract(value_json,'$.link.veil.veil_id')=?1", [identity])?;
    tx.commit()?;

    // 直接删除整个目录，容器 DB 和密文文件一起移除，不改名、不恢复目录。
    // 阶段二：登记已提交；此后目录删除失败也不恢复登记。
    debug_assert!(store.conn.is_autocommit());
    // 使后续连接不再复用旧缓存；已借出的连接不会因此中止，依赖生命周期协议防止并发使用。
    veil_core::database::invalidate(&container_path.join(veil_core::database::CONTAINER_DB));
    *phase = Some("remove_files");
    std::fs::remove_dir_all(&container_path).map_err(|error| {
        // 登记已删但目录没删成：错误里带回原目录路径，供用户手动清理。
        VeilError::WorkError(format!(
            "容器登记已删除，但容器目录删除失败（{}）：{error}",
            container_path.display()
        ))
    })?;
    // 阶段三：请求同步父目录元数据；实际持久性取决于平台和设备，部分平台此操作为空。
    *phase = Some("sync_removed_directory");
    veil_core::fsutil::sync_directory(&root)?;
    Ok(())
}

/// 在删除登记的同一写事务内复核空间归属与移动状态。
/// 入参：conn（&Connection）为调用方写事务连接；identity 为容器 ID；expected_space 为此前读到的空间 ID。
/// 返回值：未带 movement 字段且登记空间仍相同返回 Ok(())。
/// 异常：movement 字段存在（含 JSON null）、登记缺失/变化或 SQL 失败返回错误。
/// 注意事项：仅校验本机登记，不核对目录中的加密身份；调用方负责锁、事务提交及路径校验。
fn check_container_delete_registration(
    conn: &rusqlite::Connection,
    identity: &str,
    expected_space: &str,
) -> Result<(), VeilError> {
    use crate::storage::invalid;
    // moving：该容器是否带移动意图（正在"移动容器"的独立复制流程中）。
    let moving: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM local_record WHERE record_type='div_state' AND record_key=?1 AND json_type(value_json,'$.movement') IS NOT NULL)",
        [identity], |row| row.get(0),
    )?;
    if moving {
        return Err(invalid("容器正在移动，不能删除"));
    }
    // current_space：事务内重读登记归属，防止等待锁期间归属被改动。
    let current_space: Option<String> = conn
        .query_row(
            "SELECT space_id FROM space_div WHERE div_id=?1",
            [identity],
            |row| row.get(0),
        )
        .optional()?;
    if current_space.as_deref() != Some(expected_space) {
        return Err(invalid("容器归属已变化，请刷新后重试"));
    }
    Ok(())
}

/// 容器删除流程的测试模块（生命周期锁、失败回滚行为）。
#[cfg(test)]
#[path = "../tests/container/delete/container_delete_tests.rs"]
mod container_delete_tests;
