//! 数据库文件复制与容器删除流程的测试模块。

use super::{copy_container_database, copy_database_file};
use crate::storage::{
    container::ContainerDb,
    locks::{LockManager, LockMode, LockOptions},
};
use std::time::Duration;

/// 验证数据库文件复制是逐字节一致的，且不占用源数据库事务。
#[test]
/// 验证复制后的 SQLite 数据库文件逐字节一致，复制过程不要求在源数据库上开启长事务。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn database_file_copy_is_byte_for_byte_without_source_transaction() {
    let root = tempfile::tempdir().unwrap();
    let id = veil_core::metadata::generate_veil_id();
    let directory = root.path().join(&id);
    let source = ContainerDb::create(&directory, &id, "source", "pw").unwrap();
    // original：复制前的源库字节快照，用于事后比对未被破坏。
    let original = std::fs::read(directory.join(veil_core::database::CONTAINER_DB)).unwrap();
    let destination = root.path().join("copied.db");
    copy_database_file(&source, &destination).unwrap();
    assert_eq!(std::fs::read(&destination).unwrap(), original);
    assert!(source.conn.is_autocommit());
    assert!(copy_database_file(&source, root.path()).is_err());
    assert!(source.conn.is_autocommit());
    assert_eq!(
        std::fs::read(directory.join(veil_core::database::CONTAINER_DB)).unwrap(),
        original
    );
}

/// 验证"先复制并改身份、清源锁，再加目标锁"的顺序：目标库加锁后
/// 不能被再次复制覆盖，已有目标锁也不被搬运。
#[test]
/// 验证复制数据库先改为新身份并清除源操作租约，再取得目标容器写租约。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn database_is_copied_and_reidentified_before_target_lock() {
    let root = tempfile::tempdir().unwrap();
    let source_id = veil_core::metadata::generate_veil_id();
    let target_id = veil_core::metadata::generate_veil_id();
    let source_path = root.path().join(&source_id);
    let target_path = root.path().join(&target_id);
    let source = ContainerDb::create(&source_path, &source_id, "source", "pw").unwrap();
    assert!(!target_path.exists());
    std::fs::create_dir(&target_path).unwrap();
    let source_guard = LockManager::new(&source_path, "pw")
        .acquire_container(LockMode::Read)
        .unwrap();
    let manager = LockManager::new(&target_path, "pw").with_options(LockOptions {
        timeout: Some(Duration::from_millis(50)),
        cancellation: None,
    });
    copy_container_database(&source, &target_path, &target_id, "target", "pw").unwrap();
    let copied = ContainerDb::open(&target_path, "pw", Some(&target_id)).unwrap();
    assert_eq!(
        copied
            .conn
            .query_row("SELECT count(*) FROM operation_locks", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
    drop(copied);
    let target_guard = manager.acquire_container(LockMode::Write).unwrap();
    let original_lock = target_guard.credentials().unwrap()[0].lock_id.clone();
    assert!(source.conn.is_autocommit());
    let target = ContainerDb::open(&target_path, "pw", Some(&target_id)).unwrap();
    assert_eq!(target.info().unwrap().0, target_id);
    assert_eq!(target.info().unwrap().1, "target");
    assert_eq!(target.root().unwrap(), source.root().unwrap());
    assert_eq!(
        target.keys().unwrap()[0].key_material,
        source.keys().unwrap()[0].key_material
    );
    let locks: Vec<String> = target
        .conn
        .prepare("SELECT lock_id FROM operation_locks")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(locks, vec![original_lock]);
    let before = std::fs::read(target_path.join(veil_core::database::CONTAINER_DB)).unwrap();
    assert!(copy_container_database(&source, &target_path, &target_id, "target", "pw").is_err());
    assert_eq!(
        std::fs::read(target_path.join(veil_core::database::CONTAINER_DB)).unwrap(),
        before
    );
    assert!(manager.acquire_container(LockMode::Read).is_err());
    assert!(manager.acquire_container(LockMode::Write).is_err());
    target_guard.release().unwrap();
    manager
        .acquire_container(LockMode::Write)
        .unwrap()
        .release()
        .unwrap();
    source_guard.release().unwrap();
    assert_eq!(std::fs::read_dir(&target_path).unwrap().count(), 1);
}
