use crate::directory_cache::*;
use std::sync::Mutex;

#[test]
/// 验证多个工作线程并发确保同一目录时只共享一次成功创建结果。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn concurrent_threads_share_created_directories() {
    let root = crate::tempdir();
    let cache = DirectoryCache::default();
    std::thread::scope(|scope| {
        for i in 0..32 {
            let cache = &cache;
            let path = root.path().join(format!("shared/nested/{}", i % 4));
            scope.spawn(move || cache.ensure_filesystem(&path).unwrap());
        }
    });
    let known = cache.filesystem.lock().unwrap();
    for i in 0..4 {
        let path = root.path().join(format!("shared/nested/{i}"));
        assert!(path.is_dir());
        assert!(known.contains_key(&path));
    }
    assert!(known.contains_key(&root.path().join("shared")));
}
#[test]
/// 验证目录创建失败不会写入缓存，后续调用仍可重试。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn failed_creation_is_not_cached_and_can_be_retried() {
    let root = crate::tempdir();
    let path = root.path().join("blocked");
    let cache = DirectoryCache::default();
    std::fs::write(&path, b"keep").unwrap();
    assert!(cache.ensure_filesystem(&path).is_err());
    assert!(!cache.filesystem.lock().unwrap().contains_key(&path));
    assert_eq!(std::fs::read(&path).unwrap(), b"keep");
    std::fs::remove_file(&path).unwrap();
    cache.ensure_filesystem(&path).unwrap();
    assert!(path.is_dir());
}
#[test]
/// 验证回滚产生的未提交目录不会进入共享缓存，工作线程和批次间只共享已提交目录。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn container_cache_ignores_rollback_and_is_shared_between_workers_and_batches() {
    use crate::veil_ops::{AddFileSpec, ImportBatchContext, VeilManager};
    use std::sync::{Arc, atomic::AtomicBool};
    veil_core::kdf::enable_fast_test_kdf();
    let root = crate::tempdir();
    let manager = VeilManager::new(root.path().join("container"));
    manager.init_veil("test", "password").unwrap();
    let (guard, scopes) = manager
        .lock_import_directories(
            &["album".into()],
            "password",
            Arc::new(AtomicBool::new(false)),
        )
        .unwrap();
    let guard = Arc::new(guard);
    let directories = Arc::new(DirectoryCache::default());
    let (sender, receiver) = veil_core::queue::BoundedQueue::new(16).split();
    let owner = crate::ExecutionService::global()
        .unwrap()
        .runtime()
        .current_context()
        .owner()
        .clone();
    let context = ImportBatchContext {
        sender: sender.clone(),
        directory_guard: Some(guard.clone()),
        directories: directories.clone(),
        owner: owner.clone(),
    };
    let gate = Mutex::new(());
    let source = root.path().join("source");
    std::fs::write(&source, b"content").unwrap();
    let failed = [
        AddFileSpec::new(&source, "album/shared/deep/first"),
        AddFileSpec::new(root.path().join("missing"), "album/shared/deep/second"),
    ];
    assert!(
        manager
            .add_files_for_import(
                &failed,
                "password",
                Some((&guard, &scopes[0])),
                &gate,
                &context
            )
            .is_err()
    );
    assert!(directories.container.lock().unwrap().is_empty());
    assert!(
        manager
            .open_db("password")
            .unwrap()
            .resolve("album/shared")
            .unwrap()
            .is_none()
    );
    std::thread::scope(|scope| {
        for worker in 0..4 {
            let context = ImportBatchContext {
                sender: sender.clone(),
                directory_guard: Some(guard.clone()),
                directories: directories.clone(),
                owner: owner.clone(),
            };
            let manager = &manager;
            let guard = &guard;
            let directory = &scopes[0];
            let gate = &gate;
            let source = &source;
            scope.spawn(move || {
                for batch in 0..2 {
                    manager
                        .add_files_for_import(
                            &[AddFileSpec::new(
                                source,
                                format!("album/shared/deep/{worker}-{batch}"),
                            )],
                            "password",
                            Some((guard, directory)),
                            gate,
                            &context,
                        )
                        .unwrap();
                }
            });
        }
    });
    let items = receiver.try_recv_batch(16).unwrap();
    assert_eq!(items.len(), 8);
    manager
        .commit_import_batch(items, "password", &AtomicBool::new(false))
        .unwrap();
    let known = directories.container.lock().unwrap();
    assert_eq!(known.len(), 4);
    let node = manager
        .open_db("password")
        .unwrap()
        .resolve("album/shared/deep")
        .unwrap()
        .unwrap();
    assert_eq!(known["album/shared/deep"].id, node.id);
    assert_eq!(
        manager
            .open_db("password")
            .unwrap()
            .children(&node.id, 0, 100)
            .unwrap()
            .len(),
        8
    );
}
