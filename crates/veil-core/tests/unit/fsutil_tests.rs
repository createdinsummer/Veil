use crate::fsutil::*;
use std::fs;
use std::io::Write;

/// 验证原子替换后旧内容被完整新内容取代，且不残留临时文件。
#[test]
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn atomic_write_replaces_complete_file() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("state.bin");
    atomic_write(&path, b"old").unwrap();
    atomic_write(&path, b"new-state").unwrap();

    assert_eq!(fs::read(&path).unwrap(), b"new-state");
    // 目录里不应残留任何本项目临时文件
    assert!(
        fs::read_dir(dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .all(|entry| !is_internal_temp_name(&entry.file_name().to_string_lossy()))
    );
}

/// 验证目录树创建后目标目录可用。
#[test]
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn create_dir_all_durable_creates_nested_paths() {
    let dir = tempfile::TempDir::new().unwrap();
    let nested = dir.path().join("a").join("b").join("c");
    create_dir_all_durable(&nested).unwrap();
    assert!(nested.is_dir());
}

/// 验证 F_FULLFSYNC 不受支持时退回 fsync，导出到 exFAT、SMB 等卷仍可完成。
#[test]
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn fullfsync_unsupported_falls_back_to_fsync() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("fallback");
    let mut file = fs::File::create(&path).unwrap();
    file.write_all(b"content").unwrap();
    // 模拟文件系统不支持 F_FULLFSYNC，同步必须退回 fsync 并成功
    simulate_fullfsync_unsupported(true);
    sync_file(&file).unwrap();
    simulate_fullfsync_unsupported(false);
    assert_eq!(fs::read(&path).unwrap(), b"content");
}
