use crate::ServiceError;
use crate::veil_ops::VeilManager;
use std::path::{Path, PathBuf};

#[test]
/// 验证 在测试容器上创建并取得生命周期锁，再打开会话供后续锁语义断言。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn create_lock_and_open_container() {
    #[cfg(debug_assertions)]
    veil_core::kdf::enable_fast_test_kdf();
    let root = crate::tempdir();
    let pool = crate::SessionPool::default();
    let (token, created) = pool
        .create_in_parent(
            root.path().display().to_string(),
            "我的容器".into(),
            "password".into(),
        )
        .unwrap();
    let app = pool.get(&token).unwrap();
    assert_eq!(created.name, "我的容器");
    assert!(Path::new(&created.path).join("veil.db").exists());
    assert_eq!(
        crate::container::refresh::execute(&app).unwrap().id,
        created.id
    );
    let source = root.path().join("example.txt");
    std::fs::write(&source, b"example").unwrap();
    VeilManager::new(PathBuf::from(&created.path))
        .add_file(&source, "password")
        .unwrap();
    let refreshed = crate::container::refresh::execute(&app).unwrap();
    assert_eq!(refreshed.files.len(), 1);
    assert_eq!(refreshed.files[0].name, "example.txt");
    assert_eq!(refreshed.files[0].version, 1);
    assert!(matches!(crate::container::lock::execute(&app), Ok(())));
    assert!(matches!(
        crate::container::refresh::execute(&app),
        Err(ServiceError::NotOpen)
    ));
    assert!(pool.open(created.path.clone(), "wrong".into()).is_err());
    let (new_token, opened) = pool.open(created.path, "password".into()).unwrap();
    assert_ne!(token, new_token);
    assert!(matches!(pool.get(&token), Err(ServiceError::NotOpen)));
    assert_eq!(opened.id, created.id);
}
