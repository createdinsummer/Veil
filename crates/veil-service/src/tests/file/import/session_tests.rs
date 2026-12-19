use super::*;
use crate::session::{Session, stream_import_fixture};
use veil_core::protocol::{Operation, Phase};
use veil_protocol::{SessionImportAction, SessionImportResolution};
use zeroize::Zeroizing;
/// 在测试后台线程运行一个来源的流式导入，保留主线程处理冲突。
/// 入参：app为服务；source（&Path）为外部文件或目录。
/// 返回值：请求线程句柄，其结果为crate::ContainerView或ServiceError。
/// 异常：线程创建失败可panic；业务错误留在线程结果。
/// 注意事项：导入到容器根，来源路径采用有损显示；调用方负责取消/等待，丢弃句柄不会自动停止线程。
fn run_stream_import(
    app: &VeilService,
    source: &Path,
) -> std::thread::JoinHandle<Result<crate::ContainerView, ServiceError>> {
    let worker = app.clone();
    let source = source.to_string_lossy().into_owned();
    std::thread::spawn(move || crate::file::import::stream(&worker, vec![source], String::new()))
}
/// 为测试轮询流式导入冲突批次，直到出现待审核目标。
/// 入参：app（&VeilService）为运行请求的共享服务。
/// 返回值：ConflictBatch，含本批token、目标视图和发现文件数。
/// 异常：轮询服务错误unwrap panic；观察超过20秒则请求取消并panic。
/// 注意事项：每10ms重试，单次请求耗时也算在内；超时只发取消，不保证返回前工作线程已结束。
fn await_stream_conflicts(app: &VeilService) -> veil_protocol::command::ConflictBatch {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        if let Some(batch) =
            crate::transfer::conflicts::execute(app, veil_protocol::Direction::Import).unwrap()
        {
            return batch;
        }
        if std::time::Instant::now() > deadline {
            app.cancel_transfer();
            panic!("未收到流式导入冲突");
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}
#[test]
/// 验证导入冲突等待用户选择期间，无冲突文件仍能分批加密提交。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn stream_import_commits_clear_files_while_waiting_for_explicit_choices() {
    let (root, manager, app, source) = stream_import_fixture();
    let folder = root.path().join("album");
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(folder.join("same"), b"original").unwrap();
    std::fs::write(folder.join("new"), b"new").unwrap();
    manager
        .add_files(
            &[crate::veil_ops::AddFileSpec::new(&source, "album/same")],
            "password",
        )
        .unwrap();
    let worker = run_stream_import(&app, &folder);
    let batch = await_stream_conflicts(&app);
    assert_eq!(batch.conflicts.len(), 1);
    assert!(batch.conflicts[0].same_content);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while manager
        .read_file_bytes("album/new", "password", 100)
        .is_err()
    {
        if std::time::Instant::now() > deadline {
            app.cancel_transfer();
            panic!("待确认文件不应阻塞其他文件提交");
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let db = manager.open_db("password").unwrap();
    let resources = db
        .conn
        .prepare("SELECT resource_id FROM operation_locks")
        .unwrap()
        .query_map([], |row| row.get::<_, String>(0))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(resources.len(), 1);
    assert!(
        resources[0].contains("veil-dir:"),
        "文件夹导入应复用目录锁，不能另加文件锁"
    );
    drop(db);
    assert!(!worker.is_finished());
    crate::transfer::resolve_conflicts::execute(
        &app,
        veil_protocol::Direction::Import,
        &batch.id,
        vec![SessionImportResolution {
            target: "album/same".into(),
            action: SessionImportAction::Skip,
        }],
    )
    .unwrap();
    worker.join().unwrap().unwrap();
    let progress = app.transfer_progress();
    assert_eq!(
        (
            progress.total_files,
            progress.completed_files,
            progress.skipped_files
        ),
        (2, 2, 1)
    );
    assert!(progress.scan_complete);
    assert_eq!(progress.waiting_files, 0);
}
#[test]
/// 验证冲突确认后源文件版本发生变化时重新生成冲突批次，要求用户再次选择。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn stream_import_rechecks_changed_versions_and_requires_another_choice() {
    let (_root, manager, app, source) = stream_import_fixture();
    let worker = run_stream_import(&app, &source);
    let batch = await_stream_conflicts(&app);
    std::fs::write(&source, b"concurrent edit").unwrap();
    manager.add_file(&source, "password").unwrap();
    crate::transfer::resolve_conflicts::execute(
        &app,
        veil_protocol::Direction::Import,
        &batch.id,
        vec![SessionImportResolution {
            target: "file".into(),
            action: SessionImportAction::Overwrite,
        }],
    )
    .unwrap();
    let again = await_stream_conflicts(&app);
    assert_ne!(again.id, batch.id);
    assert!(
        crate::transfer::resolve_conflicts::execute(
            &app,
            veil_protocol::Direction::Import,
            &batch.id,
            vec![SessionImportResolution {
                target: "file".into(),
                action: SessionImportAction::Skip
            }]
        )
        .is_err()
    );
    crate::transfer::resolve_conflicts::execute(
        &app,
        veil_protocol::Direction::Import,
        &again.id,
        vec![SessionImportResolution {
            target: "file".into(),
            action: SessionImportAction::Skip,
        }],
    )
    .unwrap();
    worker.join().unwrap().unwrap();
    assert_eq!(
        manager.read_file_bytes("file", "password", 100).unwrap(),
        b"concurrent edit"
    );
    assert_eq!(app.transfer_progress().skipped_files, 1);
}

#[test]
/// 验证导入可连续处理多个有界冲突批次，并补齐可安全计算的缺失摘要。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn stream_import_resolves_multiple_bounded_batches_and_fills_missing_hashes() {
    let (root, manager, app, source) = stream_import_fixture();
    let folder = root.path().join("batches");
    std::fs::create_dir(&folder).unwrap();
    let mut specs = Vec::new();
    for index in 0..70 {
        std::fs::write(folder.join(format!("file-{index}")), b"original").unwrap();
        specs.push(crate::veil_ops::AddFileSpec::new(
            &source,
            format!("batches/file-{index}"),
        ));
    }
    manager.add_files(&specs, "password").unwrap();
    manager
        .open_db("password")
        .unwrap()
        .conn
        .execute(
            "DELETE FROM file_hash WHERE file_id=(SELECT id FROM file_info WHERE name='file-0')",
            [],
        )
        .unwrap();
    let worker = run_stream_import(&app, &folder);
    let mut chosen = 0;
    while chosen < 70 {
        let batch = await_stream_conflicts(&app);
        assert!(batch.conflicts.len() <= 32);
        chosen += batch.conflicts.len();
        assert!(
            batch
                .conflicts
                .iter()
                .all(|file| file.same_content && file.error.is_none())
        );
        crate::transfer::resolve_conflicts::execute(
            &app,
            veil_protocol::Direction::Import,
            &batch.id,
            batch
                .conflicts
                .into_iter()
                .map(|file| SessionImportResolution {
                    target: file.target,
                    action: SessionImportAction::Skip,
                })
                .collect(),
        )
        .unwrap();
    }
    worker.join().unwrap().unwrap();
    let progress = app.transfer_progress();
    assert_eq!(
        (
            progress.completed_files,
            progress.total_files,
            progress.skipped_files
        ),
        (70, 70, 70)
    );
    assert!(
        manager
            .list_files("password")
            .unwrap()
            .iter()
            .all(|file| file.hash.is_some())
    );
}

#[test]
/// 验证冲突队列达到容量上限时文件扫描仍继续，待用户处理后再恢复提交。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn stream_import_unbounded_discovery_continues_while_conflict_queue_is_full() {
    let (root, manager, app, source) = stream_import_fixture();
    let folder = root.path().join("many");
    std::fs::create_dir(&folder).unwrap();
    let mut specs = Vec::new();
    for index in 0..600 {
        let path = folder.join(format!("file-{index}"));
        std::fs::write(&path, b"original").unwrap();
        specs.push(crate::veil_ops::AddFileSpec::new(
            &source,
            format!("many/file-{index}"),
        ));
    }
    manager.add_files(&specs, "password").unwrap();
    let worker = run_stream_import(&app, &folder);
    let _ = await_stream_conflicts(&app);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while (app.transfer_progress().waiting_files < 128 || !app.transfer_progress().scan_complete)
        && std::time::Instant::now() < deadline
    {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let progress = app.transfer_progress();
    assert_eq!(progress.waiting_files, 128);
    assert_eq!(progress.total_files, 600);
    assert!(progress.scan_complete);
    assert_eq!(progress.completed_files, 0);
    assert!(app.cancel_transfer());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !worker.is_finished() {
        assert!(std::time::Instant::now() < deadline, "取消时队列未退出");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(matches!(
        worker.join().unwrap(),
        Err(ServiceError::ImportCancelled { .. })
    ));
}

#[test]
/// 验证导入达到时间间隔后提交、结束时刷新尾批，并在取消后注销冲突队列。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn import_flushes_on_interval_finishes_last_batch_and_cleans_cancelled_queue() {
    #[cfg(debug_assertions)]
    veil_core::kdf::enable_fast_test_kdf();
    for scenario in ["timer", "count", "last", "cancel"] {
        let root = tempfile::TempDir::new().unwrap();
        let path = root.path().join("container");
        let manager = VeilManager::new(path.clone());
        let metadata = manager.init_veil("test", "password").unwrap();
        let app = VeilService::fixture(Session::unlocked(
            path.clone(),
            metadata,
            Zeroizing::new("password".into()),
            None,
        ));
        let count = if scenario == "last" { 1 } else { 24 };
        let sources = (0..count)
            .map(|index| {
                let source = root.path().join(format!("file-{index}"));
                std::fs::write(&source, vec![index as u8; 4096]).unwrap();
                source.to_string_lossy().into_owned()
            })
            .collect();
        let worker = app.clone();

        let interval = if scenario == "timer" {
            std::time::Duration::from_millis(50)
        } else {
            std::time::Duration::from_secs(10)
        };
        let threshold = if scenario == "count" { 2 } else { 100 };
        let start = std::time::Instant::now();
        let task = std::thread::spawn(move || {
            let _scope = worker.tasks.progress.begin(Operation::Import);
            worker.with_file_session(|session, transfer| {
                import_sources_with_interval(
                    transfer,
                    sources,
                    String::new(),
                    session,
                    interval,
                    threshold,
                )
            })
        });
        if scenario == "timer" {
            let limit = std::time::Instant::now() + std::time::Duration::from_secs(8);
            while app.transfer_progress().completed_files == 0 && !task.is_finished() {
                assert!(std::time::Instant::now() < limit);
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            assert!(app.transfer_progress().completed_files > 0);
            assert!(app.transfer_progress().completed_files < count as u64);
            assert!(!task.is_finished());
        }
        if scenario == "count" {
            let limit = std::time::Instant::now() + std::time::Duration::from_secs(8);
            while app.transfer_progress().completed_files < 2 && !task.is_finished() {
                assert!(std::time::Instant::now() < limit);
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            assert!(app.transfer_progress().completed_files >= 2);
            assert!(app.transfer_progress().completed_files < count as u64);
            assert!(!task.is_finished());
            assert!(start.elapsed() < interval);
        }
        if scenario == "cancel" {
            let limit = std::time::Instant::now() + std::time::Duration::from_secs(8);
            while app.transfer_progress().pending_files == 0 && !task.is_finished() {
                assert!(std::time::Instant::now() < limit);
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            assert_eq!(app.transfer_progress().completed_files, 0);
            assert!(manager.read_meta("password").unwrap().files.is_empty());
            assert!(app.cancel_transfer());
        }
        let result = task.join().unwrap();
        assert_eq!(app.transfer_progress().pending_files, 0);
        if scenario == "cancel" {
            assert!(matches!(
                result,
                Err(ServiceError::ImportCancelled { completed: 0, .. })
            ));
            assert!(manager.read_meta("password").unwrap().files.is_empty());
            assert_eq!(
                std::fs::read_dir(&path)
                    .unwrap()
                    .filter_map(Result::ok)
                    .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "enc"))
                    .count(),
                0
            );
        } else {
            assert!(result.is_ok());
            assert_eq!(app.transfer_progress().completed_files, count as u64);
            if scenario == "timer" {
                assert!(start.elapsed() >= std::time::Duration::from_millis(40));
            } else if scenario == "last" {
                assert!(start.elapsed() < interval);
            }
        }
    }
}

#[test]
/// 验证多文件准备 / 提交按批次原子处理，进度统计覆盖每个文件。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn multi_file_preparation_and_commit_are_atomic_and_count_every_file() {
    #[cfg(debug_assertions)]
    veil_core::kdf::enable_fast_test_kdf();
    for scenario in ["ok", "key", "lease"] {
        let fail = scenario != "ok";
        let root = tempfile::tempdir().unwrap();
        let manager = VeilManager::new(root.path().join("container"));
        manager.init_veil("test", "password").unwrap();
        let source = root.path().join("source");
        std::fs::write(&source, b"content").unwrap();
        let files = (0..16)
            .map(|index| {
                crate::veil_ops::AddFileSpec::new(&source, format!("album/file-{index}"))
                    .without_overwrite()
            })
            .collect::<Vec<_>>();
        let progress = veil_core::progress::Progress::default();
        let _scope = progress.begin(Operation::Import);
        veil_core::progress::start(None);
        veil_core::progress::set_file_count(files.len());
        let (sender, receiver) = veil_core::queue::BoundedQueue::new(2).split();
        let context = crate::veil_ops::ImportBatchContext {
            directories: Arc::default(),
            sender,
            directory_guard: None,
            owner: crate::execution::ExecutionService::global()
                .unwrap()
                .runtime()
                .current_context()
                .owner()
                .clone(),
        };
        manager
            .add_files_for_import(&files, "password", None, &Mutex::new(()), &context)
            .unwrap();
        assert_eq!(progress.snapshot().pending_files, 16);
        assert!(manager.list_files("password").unwrap().is_empty());
        let mut queued = receiver.recv().unwrap();
        assert_eq!(queued.file_count(), 16);
        match scenario {
            "key" => {
                queued.invalidate_key();
            }
            "lease" => {
                manager
                    .open_db("password")
                    .unwrap()
                    .conn
                    .execute(
                        "UPDATE operation_locks SET owner_token='invalidated-token'",
                        [],
                    )
                    .unwrap();
            }
            _ => {}
        }
        let result = manager.commit_import_batch(
            vec![queued],
            "password",
            &std::sync::atomic::AtomicBool::new(false),
        );
        assert_eq!(result.is_err(), fail);
        assert_eq!(progress.snapshot().pending_files, 0);
        assert_eq!(
            progress.snapshot().completed_files,
            if fail { 0 } else { 16 }
        );
        assert_eq!(
            manager.list_files("password").unwrap().len(),
            if fail { 0 } else { 16 }
        );
    }
}

#[test]
/// 验证同批密文记录要么一同提交，要么事务失败后全部回滚。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn encrypted_import_records_commit_together_or_roll_back_together() {
    #[cfg(debug_assertions)]
    veil_core::kdf::enable_fast_test_kdf();
    for fail in [false, true] {
        let root = tempfile::TempDir::new().unwrap();
        let manager = VeilManager::new(root.path().join("container"));
        manager.init_veil("test", "password").unwrap();
        let paths = [root.path().join("good"), root.path().join("bad")];
        for path in &paths {
            std::fs::write(path, b"content").unwrap();
        }
        let gate = Mutex::new(());
        let owner = crate::execution::ExecutionService::global()
            .unwrap()
            .runtime()
            .current_context()
            .owner()
            .clone();
        let (sender, receiver) = veil_core::queue::BoundedQueue::new(2).split();
        std::thread::scope(|scope| {
            let mut workers = Vec::new();
            for path in &paths {
                let sender = sender.clone();
                let gate = &gate;
                let manager = &manager;
                let owner = owner.clone();
                workers.push(scope.spawn(move || {
                    let context = crate::veil_ops::ImportBatchContext {
                        directories: Arc::default(),
                        sender,
                        directory_guard: None,
                        owner,
                    };
                    let spec = crate::veil_ops::AddFileSpec::new(
                        path,
                        path.file_name().unwrap().to_str().unwrap(),
                    )
                    .without_overwrite();
                    import_one_file(manager, &spec, "password", None, gate, &context)
                }));
            }
            let first = receiver
                .recv_timeout(std::time::Duration::from_secs(10))
                .unwrap();
            let mut second = receiver
                .recv_timeout(std::time::Duration::from_secs(10))
                .unwrap();
            for worker in workers {
                assert!(worker.join().unwrap().is_ok());
            }
            // 加密线程已退出时，待提交租约仍归属于整个导入任务。
            if !fail {
                std::thread::sleep(std::time::Duration::from_secs(6));
            }
            manager.cleanup("password").unwrap();
            let failed_name = fail.then(|| second.invalidate_key());
            assert!(manager.read_meta("password").unwrap().files.is_empty());
            let result = manager.commit_import_batch(
                vec![first, second],
                "password",
                &std::sync::atomic::AtomicBool::new(false),
            );
            if let Some(name) = &failed_name {
                assert!(
                    matches!(result, Err(veil_core::error::VeilError::ImportBatchFailed { file, .. }) if &file == name)
                );
            } else {
                assert!(result.is_ok());
            }
        });
        assert_eq!(
            manager.read_meta("password").unwrap().files.len(),
            if fail { 0 } else { 2 }
        );
        if fail {
            let db =
                crate::storage::container::ContainerDb::open(&manager.veil_dir, "password", None)
                    .unwrap();
            let hashes: i64 = db
                .conn
                .query_row("SELECT count(*) FROM file_hash", [], |row| row.get(0))
                .unwrap();
            assert_eq!(hashes, 0);
            assert_eq!(
                std::fs::read_dir(&manager.veil_dir)
                    .unwrap()
                    .filter_map(Result::ok)
                    .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "enc"))
                    .count(),
                0
            );
        }
    }
}

#[test]
/// 验证文件夹导入工作线程复用目录租约，不为每个子文件重复申请租约。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn folder_workers_reuse_the_directory_lease_without_file_leases() {
    #[cfg(debug_assertions)]
    veil_core::kdf::enable_fast_test_kdf();
    let root = tempfile::TempDir::new().unwrap();
    let manager = VeilManager::new(root.path().join("container"));
    manager.init_veil("test", "password").unwrap();
    let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (guard, directories) = manager
        .lock_import_directories(&["album".into()], "password", cancel)
        .unwrap();
    let source = root.path().join("source");
    std::fs::write(&source, b"content").unwrap();
    manager
        .add_files_in_directory(
            &[crate::veil_ops::AddFileSpec::new(&source, "album/file")],
            "password",
            &guard,
            &directories[0],
        )
        .unwrap();
    assert!(
        manager
            .add_files_in_directory(
                &[crate::veil_ops::AddFileSpec::new(&source, "other/file")],
                "password",
                &guard,
                &directories[0],
            )
            .is_err()
    );
    let db =
        crate::storage::container::ContainerDb::open(&manager.veil_dir, "password", None).unwrap();
    let resources: Vec<String> = {
        let mut query = db
            .conn
            .prepare("SELECT resource_id FROM operation_locks")
            .unwrap();
        query
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    };
    assert_eq!(
        resources,
        [guard.credentials().unwrap()[0].resource_id.clone()]
    );
    drop(db);
    drop(guard);
    assert_eq!(
        manager
            .read_file_bytes("album/file", "password", 100)
            .unwrap(),
        b"content"
    );
}

#[test]
/// 验证并行目录导入共享一把目录租约，避免同目录任务互相阻塞。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn folder_import_uses_one_directory_lease_with_parallel_workers() {
    #[cfg(debug_assertions)]
    veil_core::kdf::enable_fast_test_kdf();
    let root = tempfile::TempDir::new().unwrap();
    let path = root.path().join("container");
    let manager = VeilManager::new(path.clone());
    let metadata = manager.init_veil("test", "password").unwrap();
    let app = VeilService::fixture(Session::unlocked(
        path,
        metadata,
        Zeroizing::new("password".into()),
        None,
    ));
    let folder = root.path().join("album");
    std::fs::create_dir(&folder).unwrap();
    for index in 0..24 {
        std::fs::write(
            folder.join(format!("file-{index}")),
            vec![index as u8; 4096],
        )
        .unwrap();
    }
    crate::file::import::execute(
        &app,
        vec![folder.to_string_lossy().into_owned()],
        String::new(),
    )
    .unwrap();
    assert_eq!(app.transfer_progress().completed_files, 24);
    for index in [0, 11, 23] {
        assert_eq!(
            manager
                .read_file_bytes(&format!("album/file-{index}"), "password", 4096)
                .unwrap(),
            vec![index as u8; 4096]
        );
    }
    // 已登记哈希用于重复内容比较；再次导入应跳过相同文件。
    crate::file::import::execute(
        &app,
        vec![folder.to_string_lossy().into_owned()],
        String::new(),
    )
    .unwrap();
    assert_eq!(app.transfer_progress().skipped_files, 24);
    assert!(
        manager
            .list_files("password")
            .unwrap()
            .iter()
            .all(|file| file.hash.is_some())
    );
    std::fs::write(folder.join("file-0"), vec![99u8; 4096]).unwrap();
    assert!(matches!(
        crate::file::import::execute(
            &app,
            vec![folder.to_string_lossy().into_owned()],
            String::new()
        ),
        Err(ServiceError::ImportFileFailed {
            source: veil_core::error::VeilError::FileAlreadyExists(_),
            ..
        })
    ));
}

#[test]
/// 验证单文件和多个文件夹导入各自使用正确的锁范围。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn mixed_file_and_multiple_folder_imports_use_their_own_scopes() {
    #[cfg(debug_assertions)]
    veil_core::kdf::enable_fast_test_kdf();
    let root = tempfile::TempDir::new().unwrap();
    let path = root.path().join("container");
    let manager = VeilManager::new(path.clone());
    let metadata = manager.init_veil("test", "password").unwrap();
    let app = VeilService::fixture(Session::unlocked(
        path,
        metadata,
        Zeroizing::new("password".into()),
        None,
    ));
    let first = root.path().join("first");
    let second = root.path().join("second");
    let standalone = root.path().join("single.txt");
    std::fs::create_dir(&first).unwrap();
    std::fs::create_dir(&second).unwrap();
    std::fs::write(first.join("a"), b"a").unwrap();
    std::fs::write(second.join("b"), b"b").unwrap();
    std::fs::write(&standalone, b"single").unwrap();
    crate::file::import::execute(
        &app,
        [&first, &second, &standalone]
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect(),
        String::new(),
    )
    .unwrap();
    assert_eq!(
        manager.read_file_bytes("first/a", "password", 100).unwrap(),
        b"a"
    );
    assert_eq!(
        manager
            .read_file_bytes("second/b", "password", 100)
            .unwrap(),
        b"b"
    );
    assert_eq!(
        manager
            .read_file_bytes("single.txt", "password", 100)
            .unwrap(),
        b"single"
    );
}

#[test]
/// 验证等待目录租约期间收到取消后能够结束等待并释放登记。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn waiting_for_directory_lock_can_be_cancelled() {
    #[cfg(debug_assertions)]
    veil_core::kdf::enable_fast_test_kdf();
    let root = tempfile::TempDir::new().unwrap();
    let path = root.path().join("container");
    let manager = VeilManager::new(path.clone());
    let metadata = manager.init_veil("test", "password").unwrap();
    manager.create_directory("input", "password").unwrap();
    let root_id = crate::storage::container::ContainerDb::open(&path, "password", None)
        .unwrap()
        .root()
        .unwrap()
        .id;
    let external = crate::storage::locks::LockManager::new(&path, "password")
        .acquire_directory(&root_id, crate::storage::locks::LockMode::Write)
        .unwrap();
    let app = VeilService::fixture(Session::unlocked(
        path,
        metadata,
        Zeroizing::new("password".into()),
        None,
    ));
    let folder = root.path().join("input");
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(folder.join("file"), b"test").unwrap();
    let worker = app.clone();
    let task = std::thread::spawn(move || {
        crate::file::import::execute(
            &worker,
            vec![folder.to_string_lossy().into_owned()],
            String::new(),
        )
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while app.transfer_progress().phase != Phase::Preparing && !task.is_finished() {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let reader = app.clone();
    let (sender, receiver) = std::sync::mpsc::channel();
    let refresh = std::thread::spawn(move || {
        let _ = sender.send(crate::container::refresh::execute(&reader).is_ok());
    });
    let refreshed = receiver.recv_timeout(std::time::Duration::from_secs(3));
    assert!(app.cancel_transfer());
    assert!(matches!(
        task.join().unwrap(),
        Err(ServiceError::ImportCancelled { completed: 0, .. })
    ));
    refresh.join().unwrap();
    assert_eq!(refreshed.ok(), Some(true));
    assert_eq!(app.transfer_progress().phase, Phase::Cancelled);
    drop(external);
}

#[test]
/// 验证目录任务在文件提交前能续期共享租约，防止长任务误过期。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn shared_directory_lease_can_be_renewed_before_file_commit() {
    #[cfg(debug_assertions)]
    veil_core::kdf::enable_fast_test_kdf();
    let root = tempfile::TempDir::new().unwrap();
    let manager = VeilManager::new(root.path().join("container"));
    manager.init_veil("test", "password").unwrap();
    let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (guard, directories) = manager
        .lock_import_directories(&[String::new()], "password", cancel)
        .unwrap();
    std::thread::sleep(std::time::Duration::from_secs(6));
    let source = root.path().join("file");
    std::fs::write(&source, b"content").unwrap();
    manager
        .add_files_in_directory(
            &[crate::veil_ops::AddFileSpec::new(&source, "file")],
            "password",
            &guard,
            &directories[0],
        )
        .unwrap();
    drop(guard);
    assert_eq!(
        manager.read_file_bytes("file", "password", 100).unwrap(),
        b"content"
    );
}

#[test]
/// 验证并行处理大量小文件后没有漏项，任务进度与实际完成数一致。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn parallel_small_file_import_keeps_every_file_and_reports_progress() {
    #[cfg(debug_assertions)]
    veil_core::kdf::enable_fast_test_kdf();
    let root = tempfile::TempDir::new().unwrap();
    let path = root.path().join("container");
    let manager = VeilManager::new(path.clone());
    let metadata = manager.init_veil("test", "password").unwrap();
    let app = VeilService::fixture(Session::unlocked(
        path,
        metadata,
        Zeroizing::new("password".into()),
        None,
    ));
    let mut sources = Vec::new();
    for index in 0..12 {
        let path = root.path().join(format!("file-{index}.txt"));
        std::fs::write(&path, vec![index as u8; 4096]).unwrap();
        sources.push(path.to_string_lossy().into_owned());
    }
    crate::file::import::execute(&app, sources, "nested".into()).unwrap();
    let progress = app.transfer_progress();
    assert_eq!(
        (
            progress.phase,
            progress.completed_files,
            progress.total_files
        ),
        (Phase::Completed, 12, 12)
    );
    assert_eq!(
        (progress.processed_bytes, progress.total_bytes),
        (12 * 4096, Some(12 * 4096))
    );
    assert!((1..=4).contains(&progress.parallel_workers));
    assert_eq!(manager.read_meta("password").unwrap().files.len(), 12);
    for index in [0, 5, 11] {
        assert_eq!(
            manager
                .read_file_bytes(&format!("nested/file-{index}.txt"), "password", 4096)
                .unwrap(),
            vec![index as u8; 4096]
        );
    }
}

#[test]
/// 验证取消不会回滚已提交文件，剩余文件可在后续重新导入。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn cancelling_import_preserves_committed_files_and_allows_retry() {
    #[cfg(debug_assertions)]
    veil_core::kdf::enable_fast_test_kdf();
    let root = tempfile::TempDir::new().unwrap();
    let path = root.path().join("container");
    let manager = VeilManager::new(path.clone());
    let metadata = manager.init_veil("test", "password").unwrap();
    let app = VeilService::fixture(Session::unlocked(
        path,
        metadata,
        Zeroizing::new("password".into()),
        None,
    ));
    let mut sources = Vec::new();
    for index in 0..24 {
        let path = root.path().join(format!("file-{index}.txt"));
        std::fs::write(&path, vec![index as u8; 1024 * 1024]).unwrap();
        sources.push(path.to_string_lossy().into_owned());
    }
    let worker = app.clone();
    let worker_sources = sources.clone();
    let task = std::thread::spawn(move || {
        crate::file::import::execute(&worker, worker_sources, String::new())
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while app.transfer_progress().completed_files == 0 && !task.is_finished() {
        assert!(std::time::Instant::now() < deadline, "导入未开始");
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    assert!(app.cancel_transfer());
    let result = task.join().unwrap();
    let completed = match result {
        Err(ServiceError::ImportCancelled { completed, .. }) => completed,
        _ => panic!("预期中止导入"),
    };
    assert!(completed > 0 && completed < 24);
    assert_eq!(app.transfer_progress().phase, Phase::Cancelled);
    assert_eq!(
        manager.read_meta("password").unwrap().files.len(),
        completed as usize
    );
    crate::file::import::execute(&app, sources, String::new()).unwrap();
    assert_eq!(manager.read_meta("password").unwrap().files.len(), 24);
    assert_eq!(app.transfer_progress().skipped_files, completed);
}

#[test]
/// 验证单个文件写入提交只更新计数，不会提前把整个导入任务标记完成。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn individual_file_commit_does_not_finish_the_import_progress() {
    #[cfg(debug_assertions)]
    veil_core::kdf::enable_fast_test_kdf();
    let root = tempfile::TempDir::new().unwrap();
    let manager = VeilManager::new(root.path().join("container"));
    manager.init_veil("test", "password").unwrap();
    let source = root.path().join("file.txt");
    std::fs::write(&source, b"data").unwrap();
    let progress = veil_core::progress::Progress::default();
    let _scope = progress.begin(Operation::Import);
    veil_core::progress::start(Some(8));
    veil_core::progress::set_file_count(2);
    veil_core::progress::begin_file("file.txt");
    manager
        .add_files_without_cleanup(
            &[crate::veil_ops::AddFileSpec::new(&source, "file.txt")],
            "password",
        )
        .unwrap();
    assert_eq!(
        std::fs::read_dir(manager.veil_dir.join(".staging"))
            .unwrap()
            .count(),
        0
    );
    assert_eq!(progress.snapshot().phase, Phase::Processing);
    veil_core::progress::file_done(false);
    veil_core::progress::begin_file("next.txt");
    manager
        .add_files_without_cleanup(
            &[crate::veil_ops::AddFileSpec::new(&source, "next.txt")],
            "password",
        )
        .unwrap();
    assert_eq!(progress.snapshot().phase, Phase::Processing);
    veil_core::progress::finalizing();
    assert_eq!(progress.snapshot().phase, Phase::Finalizing);
}

#[test]
/// 验证导入去重按目标容器、目标目录和规范化来源绝对路径判断。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn duplicate_import_uses_container_target_and_selected_absolute_paths() {
    let root = tempfile::TempDir::new().unwrap();
    let source = root.path().join("source");
    std::fs::create_dir(&source).unwrap();
    let first = source.join("first.txt");
    let second = source.join("second.txt");
    std::fs::write(&first, b"first").unwrap();
    std::fs::write(&second, b"second").unwrap();

    let container = root.path().join("container");

    let first_path = first.to_string_lossy().into_owned();
    let second_path = second.to_string_lossy().into_owned();
    let directory_path = source.to_string_lossy().into_owned();
    let keys = vec![directory_path.clone(), first_path.clone()];
    let original = register_import(&container, &keys, "target").unwrap();
    std::fs::write(&first, b"changed").unwrap();
    std::fs::write(source.join("added.txt"), b"new").unwrap();

    assert!(matches!(
        register_import(&container, &[first_path, directory_path], "target"),
        Err(ServiceError::DuplicateImport)
    ));
    assert!(register_import(&container, &keys, "other").is_ok());
    assert!(register_import(&container, &[second_path], "target").is_ok());

    assert!(register_import(&root.path().join("other-container"), &keys, "target").is_ok());
    drop(original);
    assert!(register_import(&container, &keys, "target").is_ok());
}

#[test]
/// 验证部分导入成功后可重试，重试只跳过已确认相同的文件。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn partial_import_is_committed_and_retry_skips_only_matching_files() {
    #[cfg(debug_assertions)]
    veil_core::kdf::enable_fast_test_kdf();
    let root = tempfile::TempDir::new().unwrap();
    let path = root.path().join("container");
    let manager = VeilManager::new(path.clone());
    let meta = manager.init_veil("test", "password").unwrap();
    let app = VeilService::fixture(Session::unlocked(
        path,
        meta,
        Zeroizing::new("password".into()),
        None,
    ));
    let first = root.path().join("first.txt");
    let conflict = root.path().join("conflict.txt");
    let last = root.path().join("last.txt");
    std::fs::write(&first, b"first").unwrap();
    std::fs::write(&conflict, b"original").unwrap();
    manager.add_file(&conflict, "password").unwrap();
    std::fs::write(&conflict, b"changed!").unwrap();
    std::fs::write(&last, b"last").unwrap();
    let request = || {
        crate::file::import::execute(
            &app,
            [&first, &conflict, &last]
                .iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect(),
            String::new(),
        )
    };
    let error = match request() {
        Err(error) => error,
        Ok(_) => panic!("预期同名文件冲突"),
    };
    let completed = match error {
        ServiceError::ImportFileFailed {
            completed,
            skipped: 0,
            ..
        } => completed,
        _ => panic!("预期报告部分完成的导入"),
    };
    assert_eq!(
        manager.read_meta("password").unwrap().files.len(),
        completed as usize + 1
    );
    for (name, expected) in [
        ("first.txt", b"first".as_slice()),
        ("last.txt", b"last".as_slice()),
    ] {
        if let Ok(content) = manager.read_file_bytes(name, "password", 100) {
            assert_eq!(content, expected);
        }
    }
    assert_eq!(
        manager
            .read_file_bytes("conflict.txt", "password", 100)
            .unwrap(),
        b"original"
    );
    std::fs::write(&conflict, b"original").unwrap();
    request().unwrap();
    let progress = app.transfer_progress();
    assert_eq!(
        (
            progress.phase,
            progress.completed_files,
            progress.skipped_files,
            progress.total_files
        ),
        (Phase::Completed, 3, completed + 1, 3)
    );
    assert_eq!(
        manager
            .read_file_bytes("last.txt", "password", 100)
            .unwrap(),
        b"last"
    );
}

#[test]
/// 验证传输失败时进度快照进入失败状态并保留已完成统计。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn failed_transfer_reports_failed_status() {
    let (_root, _, app, _) = stream_import_fixture();

    assert!(crate::file::import::execute(&app, vec![], String::new()).is_err());
    let progress = app.transfer_progress();
    assert_eq!(progress.operation, Operation::Import);
    assert_eq!(progress.phase, Phase::Failed);
}

#[test]
fn same_source_maps_cli_directories_and_names_but_session_keeps_basename() {
    let (root, manager, service, _) = stream_import_fixture();
    let source = root.path().join("照片.jpg");
    std::fs::write(&source, b"picture").unwrap();
    let handle = ContainerHandle {
        resolved: crate::config::ResolvedVeil {
            veil_name: "test".into(),
            veil_id: manager.read_meta("password").unwrap().veil_id.clone(),
            veil_dir: manager.veil_dir.clone(),
            link_path: None,
            recovered_link: false,
        },
    };
    service
        .remember("test".into(), crate::session::Plan::Container(handle), ())
        .unwrap();
    for (destination, expected) in [
        ("相册/", "相册/照片.jpg"),
        ("相册/封面.jpg", "相册/封面.jpg"),
    ] {
        let result = mapped(&service, "test", "password", &source, Some(destination)).unwrap();
        assert_eq!(result.target.as_deref(), Some(expected));
    }
    manager.create_directory("图形端", "password").unwrap();
    stream(
        &service,
        vec![source.to_string_lossy().into_owned()],
        "图形端".into(),
    )
    .unwrap();
    for name in ["相册/照片.jpg", "相册/封面.jpg", "图形端/照片.jpg"] {
        assert_eq!(
            manager.read_file_bytes(name, "password", 1024).unwrap(),
            b"picture"
        );
    }
}
