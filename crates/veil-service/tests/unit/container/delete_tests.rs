//! 容器删除流程的测试模块（生命周期锁、失败回滚行为）。

use crate::container::delete::delete_container_in_store;
use crate::storage::app::AppStore;

/// 为容器删除测试准备独立应用库和已登记的假容器目录。
/// 入参：无。
/// 返回值：(TempDir, AppStore, String, PathBuf)，依次为自动清理根目录的守卫、应用库、容器 UUID、容器目录；目录内包含故意无效的数据库和假密文。
/// 异常：临时目录、数据库、文件写入或登记失败通过 unwrap 触发 panic，使测试准备失败。
/// 注意事项：测试删除不需解密，故意不用真实容器数据库；必须保留 TempDir 至测试结束，避免资源提前清理。
fn fixture() -> (tempfile::TempDir, AppStore, String, std::path::PathBuf) {
    let root = crate::tempdir();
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
