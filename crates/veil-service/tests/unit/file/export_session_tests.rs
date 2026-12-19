use crate::session_support::stream_import_fixture;
use crate::{ServiceError, VeilService};
use std::path::Path;
use veil_core::protocol::Phase;
use veil_protocol::{SessionImportAction, SessionImportResolution};

/// 为交互导出测试启动请求线程，使测试主线程能轮询/决定冲突。
/// 入参：app（&VeilService）为共享服务；names（`Vec<String>`）为内部选择；destination（&Path）为外部目标。
/// 返回值：`JoinHandle<Result<(), ServiceError>>`，等待后取得最终请求结果。
/// 异常：线程创建失败可panic，请求错误在线程结果内，线程panic经join体现。
/// 注意事项：Clone共享同一状态；路径按有损字符串传入，仅测试使用，调用方负责结束或取消任务。
fn run_stream_export(
    app: &VeilService,
    names: Vec<String>,
    destination: &Path,
) -> std::thread::JoinHandle<Result<(), ServiceError>> {
    let app = app.clone();
    let destination = destination.to_string_lossy().into_owned();
    std::thread::spawn(move || crate::file::export::stream(&app, names, destination))
}
/// 为测试轮询导出冲突批次，直到出现待审核目标。
/// 入参：app（&VeilService）为运行请求的共享服务。
/// 返回值：ConflictBatch，含本批token、目标视图和发现文件数。
/// 异常：轮询服务错误unwrap panic；观察超过20秒则请求取消并panic。
/// 注意事项：每10ms重试，单次请求耗时也算在内；超时只发取消，不保证返回前工作线程已结束。
fn await_export_conflicts(app: &VeilService) -> veil_protocol::command::ConflictBatch {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        if let Some(batch) =
            crate::transfer::conflicts::execute(app, veil_protocol::Direction::Export).unwrap()
        {
            return batch;
        }
        if std::time::Instant::now() > deadline {
            app.cancel_transfer();
            panic!("未收到导出冲突");
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}
/// 在测试中等待导出工作线程结束并读取最终业务结果。
/// 入参：app用于超时发取消；task（`JoinHandle<Result<(), ServiceError>>`）为导出线程。
/// 返回值：线程结束后返回其原Result。
/// 异常：等待观察超过20秒请求取消并panic；线程自身panic经join.unwrap使测试失败。
/// 注意事项：每10ms查is_finished；超时分支不join，协作取消不等于线程已退出。
fn await_export_end(
    app: &VeilService,
    task: std::thread::JoinHandle<Result<(), ServiceError>>,
) -> Result<(), ServiceError> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !task.is_finished() {
        if std::time::Instant::now() > deadline {
            app.cancel_transfer();
            panic!("导出未结束");
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    task.join().unwrap()
}
#[test]
/// 验证目录导出按批次分页，保留空目录，并把重复选择折叠为单次导出。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn stream_export_pages_folders_preserves_empty_directories_and_deduplicates_selection() {
    let (root, manager, app, source) = stream_import_fixture();
    let specs = (0..150)
        .map(|i| crate::veil_ops::AddFileSpec::new(&source, format!("album/{i:03}")))
        .collect::<Vec<_>>();
    manager.add_files(&specs, "password").unwrap();
    manager
        .create_directory("album/nested/empty", "password")
        .unwrap();
    let output = root.path().join("output");
    let task = run_stream_export(
        &app,
        vec!["album".into(), "album/000".into(), "album".into()],
        &output,
    );
    await_export_end(&app, task).unwrap();
    assert!(output.join("album/nested/empty").is_dir());
    for i in 0..150 {
        assert_eq!(
            std::fs::read(output.join(format!("album/{i:03}"))).unwrap(),
            b"original"
        );
    }
    let p = app.transfer_progress();
    assert_eq!(
        (
            p.total_files,
            p.completed_files,
            p.checked_files,
            p.skipped_files
        ),
        (150, 150, 150, 0)
    );
    assert!(p.scan_complete);
    assert_eq!(p.phase, Phase::Completed);
}
#[test]
/// 验证导出遇到冲突时等待用户选择，并在等待期间继续处理不冲突文件、复用目录锁。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn stream_export_waits_for_choices_and_reuses_directory_lock() {
    for action in [SessionImportAction::Skip, SessionImportAction::Overwrite] {
        let (root, manager, app, source) = stream_import_fixture();
        manager
            .add_files(
                &[
                    crate::veil_ops::AddFileSpec::new(&source, "album/same"),
                    crate::veil_ops::AddFileSpec::new(&source, "album/clear"),
                ],
                "password",
            )
            .unwrap();
        let output = root.path().join("output");
        std::fs::create_dir_all(output.join("album")).unwrap();
        std::fs::write(output.join("album/same"), b"original").unwrap();
        let task = run_stream_export(&app, vec!["album".into()], &output);
        let batch = await_export_conflicts(&app);
        assert_eq!(batch.conflicts.len(), 1);
        assert!(batch.conflicts[0].same_content);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !output.join("album/clear").exists() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let db = manager.open_db("password").unwrap();
        let resources = db
            .conn
            .prepare("SELECT resource_id FROM operation_locks")
            .unwrap()
            .query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(resources.len(), 1);
        assert!(resources[0].contains("veil-dir:"));
        let cached: i64 = db
            .conn
            .query_row("SELECT count(*) FROM file_hash", [], |r| r.get(0))
            .unwrap();
        // 夹具预先放入一个源文件，当前导出目录另有两个文件。
        assert_eq!(cached, 3);
        drop(db);
        crate::transfer::resolve_conflicts::execute(
            &app,
            veil_protocol::Direction::Export,
            &batch.id,
            vec![SessionImportResolution {
                target: batch.conflicts[0].target.clone(),
                action,
            }],
        )
        .unwrap();
        await_export_end(&app, task).unwrap();
        assert_eq!(app.transfer_progress().completed_files, 2);
        assert_eq!(
            app.transfer_progress().skipped_files,
            if matches!(action, SessionImportAction::Skip) {
                1
            } else {
                0
            }
        );
        assert_eq!(
            std::fs::read(output.join("album/same")).unwrap(),
            b"original"
        );
    }
}
#[test]
/// 验证取消时已发布文件保留，未发布的明文暂存内容被清理。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn stream_export_cancel_keeps_published_files_and_cleans_unpublished_plaintext() {
    let (root, manager, app, source) = stream_import_fixture();
    manager
        .add_files(
            &[
                crate::veil_ops::AddFileSpec::new(&source, "album/same"),
                crate::veil_ops::AddFileSpec::new(&source, "album/clear"),
            ],
            "password",
        )
        .unwrap();
    let output = root.path().join("output");
    std::fs::create_dir_all(output.join("album")).unwrap();
    std::fs::write(output.join("album/same"), b"keep").unwrap();
    let task = run_stream_export(&app, vec!["album".into()], &output);
    let _ = await_export_conflicts(&app);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while app.transfer_progress().completed_files == 0 {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(app.cancel_transfer());
    assert!(await_export_end(&app, task).is_err());
    assert_eq!(app.transfer_progress().phase, Phase::Cancelled);
    assert_eq!(std::fs::read(output.join("album/same")).unwrap(), b"keep");
    assert_eq!(
        std::fs::read(output.join("album/clear")).unwrap(),
        b"original"
    );
    assert_eq!(std::fs::read_dir(output.join("album")).unwrap().count(), 2);
    assert!(
        crate::transfer::conflicts::execute(&app, veil_protocol::Direction::Export)
            .unwrap()
            .is_none()
    );
}
#[test]
/// 验证复核后目标被外部改动时拒绝覆盖，并禁止把明文导出到容器内部。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn stream_export_rejects_changed_overwrite_target_and_internal_plaintext_destination() {
    let (root, manager, app, _) = stream_import_fixture();
    let output = root.path().join("out");
    std::fs::write(&output, b"before").unwrap();
    let task = run_stream_export(&app, vec!["file".into()], &output);
    let batch = await_export_conflicts(&app);
    std::fs::write(&output, b"changed after review").unwrap();
    crate::transfer::resolve_conflicts::execute(
        &app,
        veil_protocol::Direction::Export,
        &batch.id,
        vec![SessionImportResolution {
            target: batch.conflicts[0].target.clone(),
            action: SessionImportAction::Overwrite,
        }],
    )
    .unwrap();
    assert!(await_export_end(&app, task).is_err());
    assert_eq!(std::fs::read(&output).unwrap(), b"changed after review");
    assert_eq!(app.transfer_progress().completed_files, 0);
    assert!(
        crate::file::export::stream(
            &app,
            vec!["file".into()],
            manager
                .veil_dir
                .join("plain")
                .to_string_lossy()
                .into_owned()
        )
        .is_err()
    );
    assert!(!manager.veil_dir.join("plain").exists());
    assert_eq!(
        std::fs::read_dir(root.path())
            .unwrap()
            .filter(|e| e
                .as_ref()
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".tmp"))
            .count(),
        0
    );
}
#[test]
/// 验证密文认证失败时删除部分导出文件，已有相邻目标不受影响。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn stream_export_authentication_failure_removes_partial_plaintext() {
    let (root, manager, app, _) = stream_import_fixture();
    let node = manager
        .open_db("password")
        .unwrap()
        .resolve("file")
        .unwrap()
        .unwrap();
    let cipher = manager.veil_dir.join(node.cipher().unwrap());
    let mut bytes = std::fs::read(&cipher).unwrap();
    *bytes.last_mut().unwrap() ^= 1;
    std::fs::write(cipher, bytes).unwrap();
    let output = root.path().join("output");
    std::fs::create_dir(&output).unwrap();
    std::fs::write(output.join("keep"), b"existing").unwrap();
    assert!(
        crate::file::export::stream(
            &app,
            vec!["file".into()],
            output.join("exported").to_string_lossy().into_owned()
        )
        .is_err()
    );
    assert!(!output.join("exported").exists());
    assert_eq!(std::fs::read_dir(&output).unwrap().count(), 1);
    assert_eq!(std::fs::read(output.join("keep")).unwrap(), b"existing");
    assert_eq!(app.transfer_progress().completed_files, 0);
}

#[test]
/// 验证冲突队列达到上限后扫描仍会继续，并通过取消结束尚未决策的任务。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn stream_export_unbounded_discovery_continues_when_conflicts_are_full() {
    let (root, manager, app, source) = stream_import_fixture();
    manager
        .add_files(
            &(0..180)
                .map(|i| crate::veil_ops::AddFileSpec::new(&source, format!("album/{i:03}")))
                .collect::<Vec<_>>(),
            "password",
        )
        .unwrap();
    let output = root.path().join("output");
    std::fs::create_dir_all(output.join("album")).unwrap();
    for i in 0..180 {
        std::fs::write(output.join(format!("album/{i:03}")), b"original").unwrap();
    }
    let task = run_stream_export(&app, vec!["album".into()], &output);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        let p = app.transfer_progress();
        if p.scan_complete && p.waiting_files == 128 {
            assert_eq!(p.total_files, 180);
            break;
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(app.cancel_transfer());
    assert!(await_export_end(&app, task).is_err());
    assert_eq!(app.transfer_progress().completed_files, 0);
    assert_eq!(
        std::fs::read_dir(output.join("album")).unwrap().count(),
        180
    );
}
