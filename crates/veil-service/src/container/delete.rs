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
        service.lock_if_open(id)?;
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
mod container_delete_tests {
    use super::delete_container_in_store;
    use crate::storage::app::AppStore;

    /// 为容器删除测试准备独立应用库和已登记的假容器目录。
    /// 入参：无。
    /// 返回值：(TempDir, AppStore, String, PathBuf)，依次为自动清理根目录的守卫、应用库、容器 UUID、容器目录；目录内包含故意无效的数据库和假密文。
    /// 异常：临时目录、数据库、文件写入或登记失败通过 unwrap 触发 panic，使测试准备失败。
    /// 注意事项：测试删除不需解密，故意不用真实容器数据库；必须保留 TempDir 至测试结束，避免资源提前清理。
    fn fixture() -> (tempfile::TempDir, AppStore, String, std::path::PathBuf) {
        let root = tempfile::tempdir().unwrap();
        let mut store = AppStore::open(&root.path().join("app")).unwrap();
        let space = store.create_space("delete", None, false).unwrap();
        let id = veil_core::metadata::generate_veil_id();
        let directory = space.local_path.unwrap().join(&id);
        std::fs::create_dir(&directory).unwrap();
        // 删除不依赖容器密码、数据库是否完整或业务结构版本。
        std::fs::write(directory.join("veil.db"), b"broken encrypted database").unwrap();
        std::fs::write(directory.join("cipher.enc"), b"ciphertext").unwrap();
        store.register(&space.id, &id, "delete").unwrap();
        store
            .conn
            .execute(
                "INSERT INTO local_record VALUES('recent_div',?1,'{}',1)",
                [&id],
            )
            .unwrap();
        (root, store, id, directory)
    }

    /// 验证删除使用生命周期锁：共享锁被占用时拒绝删除且不动磁盘/登记；
    /// 释放后删除成功，且不影响其他容器的共享锁。
    #[test]
    /// 验证删除目标容器时持有生命周期锁，并且同空间其他容器仍可正常打开。
    /// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
    /// 返回值：无；正常执行至末尾表示本场景通过。
    /// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
    /// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
    fn delete_uses_lifecycle_lock_and_leaves_other_container_available() {
        let (_root, mut store, id, directory) = fixture();
        let shared = store.acquire_container_shared_lock(&id).unwrap();
        let mut phase = None;
        assert!(delete_container_in_store(&mut store, &id, &mut phase).is_err());
        assert!(phase.is_none());
        assert!(directory.is_dir());
        assert_eq!(store.registrations().unwrap().len(), 1);
        drop(shared);
        let other_id = veil_core::metadata::generate_veil_id();
        let _other_lock = store.acquire_container_shared_lock(&other_id).unwrap();
        delete_container_in_store(&mut store, &id, &mut phase).unwrap();
        assert!(store.conn.is_autocommit());
        assert!(!directory.exists());
        assert!(store.registrations().unwrap().is_empty());
        assert_eq!(
            store
                .conn
                .query_row(
                    "SELECT count(*) FROM local_record WHERE record_key=?1",
                    [&id],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
            0
        );
        assert_eq!(
            std::fs::read_dir(directory.parent().unwrap())
                .unwrap()
                .count(),
            0
        );
    }

    /// 验证登记事务失败时磁盘目录完全不动（先登记、后删盘）。
    #[test]
    /// 验证删除登记事务失败时，磁盘上的容器目录不会被提前移除。
    /// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
    /// 返回值：无；正常执行至末尾表示本场景通过。
    /// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
    /// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
    fn registration_failure_keeps_directory_untouched() {
        let (_root, mut store, id, directory) = fixture();
        // 注入故障：删除 space_div 时触发 SQL 错误，模拟登记事务失败。
        store.conn.execute_batch("CREATE TEMP TRIGGER reject_delete BEFORE DELETE ON main.space_div BEGIN SELECT RAISE(ABORT,'injected delete failure'); END;").unwrap();
        let mut phase = None;
        assert!(delete_container_in_store(&mut store, &id, &mut phase).is_err());
        assert_eq!(phase, Some("commit_registration"));
        assert_eq!(
            std::fs::read(directory.join("veil.db")).unwrap(),
            b"broken encrypted database"
        );
        assert!(store.conn.is_autocommit());
        assert_eq!(
            std::fs::read(directory.join("cipher.enc")).unwrap(),
            b"ciphertext"
        );
        assert_eq!(store.registrations().unwrap().len(), 1);
        assert_eq!(
            std::fs::read_dir(directory.parent().unwrap())
                .unwrap()
                .count(),
            1
        );
        store
            .conn
            .execute_batch("DROP TRIGGER reject_delete;")
            .unwrap();
        delete_container_in_store(&mut store, &id, &mut phase).unwrap();
        assert!(!directory.exists());
    }
    /// 验证登记已提交后目录删除失败不恢复登记，且错误带回原目录路径。
    #[cfg(unix)]
    #[test]
    /// 验证单容器登记已提交但磁盘删除失败时，登记不恢复且错误给出残留路径。
    /// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
    /// 返回值：无；正常执行至末尾表示本场景通过。
    /// 异常：准备或断言失败触发 panic；具有绕过目录权限能力的运行用户可能使故障注入失效。
    /// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
    fn directory_removal_failure_does_not_restore_deleted_registration() {
        use std::os::unix::fs::PermissionsExt;
        let (_root, mut store, id, directory) = fixture();
        // 把目录权限改为只读，让 remove_dir_all 失败模拟"登记已删、目录没删成"。
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o500)).unwrap();
        let mut phase = None;
        let result = delete_container_in_store(&mut store, &id, &mut phase);
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700)).unwrap();
        let error = result.unwrap_err();
        // phase 停在 remove_files：登记事务已提交，删除卡在磁盘阶段。
        assert_eq!(phase, Some("remove_files"));
        // 错误信息包含原目录路径，供用户手动清理。
        assert!(error.to_string().contains(directory.to_str().unwrap()));
        assert!(store.conn.is_autocommit());
        // 登记不回滚：registrations 已空，目录仍存在。
        assert!(store.registrations().unwrap().is_empty());
        assert!(directory.is_dir());
        assert_eq!(
            std::fs::read_dir(directory.parent().unwrap())
                .unwrap()
                .count(),
            1
        );
        // 删除锁已释放：可以再次申请删除锁重试。
        assert!(store.acquire_container_delete_lock(&id).is_ok());
    }
}
