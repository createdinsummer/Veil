use super::*;
use crate::session::streaming_fixture;
use crate::{commands::PackPlan, config::ResolvedVeil, workflow::WorkflowError};
#[test]
/// 验证导入等待冲突选择期间其他文件仍提交，并对映射目标目录持有正确的范围锁。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn command_import_continues_while_waiting_for_a_choice_and_uses_mapped_directory_lock() {
    let (root, manager, handle) = streaming_fixture();
    let folder = root.path().join("source");
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(folder.join("same"), b"original").unwrap();
    std::fs::write(folder.join("clear"), b"clear").unwrap();
    manager
        .add_files(
            &[AddFileSpec::new(folder.join("same"), "renamed/same")],
            "password",
        )
        .unwrap();
    let mut snapshots = Vec::new();
    let mut choices = 0;
    let result = handle
        .stream_import(
            &folder,
            Some("renamed"),
            "password",
            |conflict| {
                choices += 1;
                assert_eq!(conflict.target, "renamed/same");
                assert!(conflict.same_content);
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
                while manager
                    .read_file_bytes("renamed/clear", "password", 100)
                    .is_err()
                {
                    assert!(
                        std::time::Instant::now() < deadline,
                        "等待选择时其他文件必须继续提交"
                    );
                    std::thread::sleep(std::time::Duration::from_millis(20));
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
                Ok(ImportDecision::Skip)
            },
            |snapshot| snapshots.push(snapshot),
        )
        .unwrap();
    assert_eq!(choices, 1);
    assert_eq!(
        (
            result.total_files,
            result.completed_files,
            result.skipped_files
        ),
        (2, 2, 1)
    );
    assert_eq!(snapshots.first().unwrap().total_files, 0);
    assert_eq!(
        snapshots.last().unwrap().phase,
        veil_core::protocol::Phase::Completed
    );
    assert!(snapshots.last().unwrap().scan_complete);
    assert!(
        manager
            .open_db("password")
            .unwrap()
            .resolve("source")
            .unwrap()
            .is_none()
    );
}
#[test]
/// 验证冲突决议按文件内容保留正确结果，并拒绝基于过期批次的确认。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn import_choices_preserve_content_and_reject_stale_confirmation() {
    #[cfg(debug_assertions)]
    veil_core::kdf::enable_fast_test_kdf();
    let root = tempfile::TempDir::new().unwrap();
    let directory = root.path().join("container");
    let manager = VeilManager::new(directory.clone());
    let metadata = manager.init_veil("test", "password").unwrap();
    let handle = ContainerHandle {
        resolved: ResolvedVeil {
            veil_name: "test".into(),
            veil_id: metadata.veil_id.clone(),
            veil_dir: directory,
            link_path: None,
            recovered_link: false,
        },
    };
    let source = root.path().join("source");
    std::fs::write(&source, b"original").unwrap();
    manager
        .add_files(&[AddFileSpec::new(&source, "file")], "password")
        .unwrap();
    let plan = || ImportPlan {
        container: handle.clone(),
        files: vec![AddFileSpec::new(&source, "file").without_overwrite()],
        skipped: 0,
    };
    assert!(commit_import(plan(), "password").is_err());
    let skipped = plan()
        .resolve_conflicts("password", |conflict| {
            assert!(conflict.same_content);
            Ok(ImportDecision::Skip)
        })
        .unwrap();
    let result = commit_import(skipped, "password").unwrap();
    assert_eq!(result.skipped, 1);
    assert!(result.targets.is_empty());
    std::fs::write(&source, b"edited").unwrap();
    let confirmed = plan()
        .resolve_conflicts("password", |conflict| {
            assert!(!conflict.same_content);
            Ok(ImportDecision::Overwrite)
        })
        .unwrap();
    let concurrent = root.path().join("concurrent");
    std::fs::write(&concurrent, b"concurrent edit").unwrap();
    manager
        .add_files(&[AddFileSpec::new(&concurrent, "file")], "password")
        .unwrap();
    assert!(matches!(
        commit_import(confirmed, "password"),
        Err(VeilError::VersionConflict(_))
    ));
    assert_eq!(
        manager.read_file_bytes("file", "password", 100).unwrap(),
        b"concurrent edit"
    );
    manager.create_directory("folder", "password").unwrap();
    let directory_plan = ImportPlan {
        container: handle,
        files: vec![AddFileSpec::new(&source, "folder")],
        skipped: 0,
    };
    assert!(
        directory_plan
            .resolve_conflicts("password", |conflict| {
                assert!(conflict.is_directory);
                Ok(ImportDecision::Overwrite)
            })
            .is_err()
    );
}

#[test]
/// 验证命令请求可执行导入和打包流程，且失败时不破坏已经存在的输出。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn import_and_pack_requests_execute_and_preserve_existing_output() {
    #[cfg(debug_assertions)]
    veil_core::kdf::enable_fast_test_kdf();
    let root = tempfile::TempDir::new().unwrap();
    let directory = root.path().join("container");
    let manager = VeilManager::new(directory.clone());
    let metadata = manager.init_veil("test", "password").unwrap();
    let handle = ContainerHandle {
        resolved: ResolvedVeil {
            veil_name: "test".into(),
            veil_id: metadata.veil_id.clone(),
            veil_dir: directory,
            link_path: None,
            recovered_link: false,
        },
    };
    let source = root.path().join("file.txt");
    std::fs::write(&source, b"hello").unwrap();
    let plan = ImportPlan {
        container: handle.clone(),
        skipped: 0,
        files: vec![AddFileSpec::new(&source, "file.txt")],
    };
    let service = VeilService::default();
    let result = crate::file::import::commit_plan(&service, plan, "password").unwrap();

    assert_eq!(result.targets, ["file.txt"]);
    assert_eq!(result.encrypted_names.len(), 1);

    let output = root.path().join("output.veil");
    std::fs::write(&output, b"keep").unwrap();
    let plan = PackPlan {
        container: handle.clone(),
        output: output.clone(),
    };
    assert!(matches!(
        crate::package::pack::commit_plan(&service, plan, "password"),
        Err(ServiceError::Workflow(WorkflowError::PackOutputExists(_)))
    ));
    assert_eq!(std::fs::read(&output).unwrap(), b"keep");
    std::fs::remove_file(&output).unwrap();
    let plan = PackPlan {
        container: handle,
        output: output.clone(),
    };
    let result = crate::package::pack::commit_plan(&service, plan, "password").unwrap();

    assert_eq!(result.file_count, 1);
    assert!(result.size > 0);

    assert!(output.exists());
}
