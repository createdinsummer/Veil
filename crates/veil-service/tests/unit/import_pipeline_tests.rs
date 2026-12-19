use crate::storage::container;
use crate::veil_ops::{AddFileSpec, VeilManager};

#[test]
/// 验证批量路径查找能分别标识精确命中、缺失路径和被文件节点阻断的子路径。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn batch_lookup_covers_exact_missing_and_blocked_paths() {
    #[cfg(debug_assertions)]
    veil_core::kdf::enable_fast_test_kdf();
    let root = crate::tempdir();
    let manager = VeilManager::new(root.path().join("container"));
    manager.init_veil("test", "password").unwrap();
    let source = root.path().join("source");
    std::fs::write(&source, b"content").unwrap();
    manager
        .add_files(&[AddFileSpec::new(&source, "folder/file")], "password")
        .unwrap();
    let db = manager.open_db("password").unwrap();
    let paths: Vec<_> = [
        "folder/file",
        "folder/missing",
        "folder",
        "folder/file/child",
        "absent",
        "quote'file",
    ]
    .iter()
    .map(|path| path.to_string())
    .collect();
    let rows = container::resolve_batch(&db.conn, &paths).unwrap();
    assert_eq!(rows.len(), paths.len());
    assert!(rows["folder/file"].2);
    assert_eq!(
        rows["folder/file"].1.as_deref(),
        Some(blake3::hash(b"content").to_hex().as_str())
    );
    assert!(!rows["folder/missing"].2);
    assert_eq!(rows["folder/missing"].0.kind, "directory");
    assert!(rows["folder"].2);
    assert!(!rows["folder/file/child"].2);
    assert_eq!(rows["folder/file/child"].0.kind, "file");
    assert!(!rows["quote'file"].2);
}
