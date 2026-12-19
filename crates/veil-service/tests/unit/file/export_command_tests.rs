use crate::ServiceError;
use crate::session_support::streaming_fixture;
use crate::veil_ops::AddFileSpec;
use veil_core::error::VeilError;

#[test]
/// 验证进度回调发生 panic 时先取消后台传输，再等待线程退出，避免任务泄漏。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
/// 异常：测试准备或断言失败会 panic；场景中预期的错误由测试体捕获或核对，不作为生产错误返回。
fn command_transfer_callback_panic_cancels_the_worker_before_joining() {
    let (root, manager, handle) = streaming_fixture();
    let source = root.path().join("source");
    std::fs::write(&source, b"original").unwrap();
    manager.add_file(&source, "password").unwrap();
    let output = root.path().join("output");
    std::fs::write(&output, b"keep").unwrap();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = handle.stream_export(
            "source",
            &output,
            "password",
            |_| panic!("模拟调用方中断"),
            |_| {},
        );
    }));
    assert!(result.is_err());
    assert_eq!(std::fs::read(&output).unwrap(), b"keep");
}

#[test]
/// 验证命令行导出取消后已发布文件保留，未发布的暂存明文被清理。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn command_export_cancellation_preserves_published_files_and_cleans_staging() {
    let (root, manager, handle) = streaming_fixture();
    let source = root.path().join("source");
    std::fs::write(&source, b"original").unwrap();
    manager
        .add_files(
            &[
                AddFileSpec::new(&source, "album/same"),
                AddFileSpec::new(&source, "album/clear"),
            ],
            "password",
        )
        .unwrap();
    let output = root.path().join("out");
    std::fs::create_dir_all(output.join("album")).unwrap();
    std::fs::write(output.join("album/same"), b"keep").unwrap();
    let result = handle.stream_export(
        "album",
        &output,
        "password",
        |_| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while !output.join("album/clear").exists() {
                assert!(std::time::Instant::now() < deadline);
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            Err(VeilError::Cancelled)
        },
        |_| {},
    );
    assert!(matches!(
        result,
        Err(ServiceError::Core(VeilError::Cancelled))
    ));
    assert_eq!(std::fs::read(output.join("album/same")).unwrap(), b"keep");
    assert_eq!(
        std::fs::read(output.join("album/clear")).unwrap(),
        b"original"
    );
    assert_eq!(std::fs::read_dir(output.join("album")).unwrap().count(), 2);
}
