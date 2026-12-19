use crate::file::preview::*;
use crate::session::Session;
use crate::veil_ops::VeilManager;
use crate::{ServiceError, VeilService};
use zeroize::Zeroizing;

#[test]
fn preview_enforces_type_size_and_exclusive_publication() {
    let (root, manager, service, source) = crate::session_support::stream_import_fixture();
    let output = root.path().join("preview");
    let destination = output.to_str().unwrap();
    // 无扩展名的真实文件不能走受限预览，外部打开仍可导出。
    assert!(matches!(
        execute(&service, "file", destination),
        Err(ServiceError::InvalidInput(_))
    ));
    assert!(!output.exists());
    export(&service, "file", destination).unwrap();
    assert_eq!(std::fs::read(&output).unwrap(), b"original");
    let limit = 16 * 1024 * 1024;
    for size in [limit, limit + 1] {
        std::fs::File::create(&source)
            .unwrap()
            .set_len(size)
            .unwrap();
        manager
            .add_files(
                &[crate::veil_ops::AddFileSpec::new(&source, "a.txt")],
                "password",
            )
            .unwrap();
        if size == limit {
            assert!(execute(&service, "a.txt", destination).is_err());
            assert_eq!(std::fs::read(&output).unwrap(), b"original");
            std::fs::remove_file(&output).unwrap();
            assert!(execute(&service, "a.txt", destination).unwrap());
            assert_eq!(output.metadata().unwrap().len(), limit);
            std::fs::remove_file(&output).unwrap();
        } else {
            assert!(execute(&service, "a.txt", destination).is_err());
            assert!(!output.exists());
        }
    }
}

#[test]
/// 验证普通预览读取可与共享写操作共存，导出则按写入保护范围申请权限。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn preview_can_read_during_shared_write_and_export_uses_shared_write() {
    #[cfg(debug_assertions)]
    veil_core::kdf::enable_fast_test_kdf();
    let root = crate::tempdir();
    let manager = VeilManager::new(root.path().join("container"));
    manager.init_veil("test", "password").unwrap();
    let source = root.path().join("source");
    std::fs::write(&source, b"content").unwrap();
    manager
        .add_files(
            &[crate::veil_ops::AddFileSpec::new(&source, "file.txt")],
            "password",
        )
        .unwrap();
    let db =
        crate::storage::container::ContainerDb::open(&manager.veil_dir, "password", None).unwrap();
    let file = db.resolve("file.txt").unwrap().unwrap().id;
    drop(db);
    let app = VeilService::fixture(Session::unlocked(
        manager.veil_dir.clone(),
        manager.read_meta("password").unwrap(),
        Zeroizing::new("password".into()),
        None,
    ));
    let guard = crate::storage::locks::LockManager::new(&manager.veil_dir, "password")
        .acquire(&[file], crate::storage::locks::LockMode::SharedWrite)
        .unwrap();
    assert!(
        matches!(crate::file::preview::memory(&app,"file.txt").unwrap(), (bytes, true) if bytes == b"content")
    );
    let db =
        crate::storage::container::ContainerDb::open(&manager.veil_dir, "password", None).unwrap();
    let count: i64 = db
        .conn
        .query_row("SELECT count(*) FROM operation_locks", [], |row| row.get(0))
        .unwrap();
    assert_eq!(count, 1);
    drop(db);
    drop(guard);
    let output = root.path().join("out");
    assert!(!crate::file::export::execute(&app, "file.txt", &output.to_string_lossy()).unwrap());
}
