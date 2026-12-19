//! 验证密文暂存发布在取消和目标冲突时保护已有文件与源文件。

use crate::fsutil::*;
use std::{fs, io};

/// 验证复制中途取消会删除半成品目标，并保留原始源文件。
#[test]
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn cancelled_staged_copy_removes_its_partial_destination() {
    let root = tempfile::TempDir::new().unwrap();
    let source = root.path().join("source");
    let target = root.path().join("target");
    fs::write(&source, b"payload").unwrap();
    let progress = crate::progress::Progress::default();
    let _scope = progress.begin(crate::protocol::Operation::Import);
    crate::progress::start(Some(7));
    assert!(progress.request_cancel());
    let error = copy_staged_file(&source, &target).unwrap_err();
    assert!(crate::progress::is_cancelled_io(&error));
    assert!(!target.exists());
    assert_eq!(fs::read(source).unwrap(), b"payload");
}
/// 验证复制拒绝覆盖已存在目标；目标移除后复制成功并清理暂存源。
#[test]
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn staged_copy_never_overwrites_existing_file() {
    let root = tempfile::TempDir::new().unwrap();
    let source = root.path().join("source");
    let target = root.path().join("target");
    fs::write(&source, b"new").unwrap();
    fs::write(&target, b"existing").unwrap();
    assert_eq!(
        copy_staged_file(&source, &target).unwrap_err().kind(),
        io::ErrorKind::AlreadyExists
    );
    assert_eq!(fs::read(&target).unwrap(), b"existing");
    assert_eq!(fs::read(&source).unwrap(), b"new");
    fs::remove_file(&target).unwrap();
    copy_staged_file(&source, &target).unwrap();
    assert_eq!(fs::read(&target).unwrap(), b"new");
    assert!(!source.exists());
}
/// 验证排他重命名对已有文件和已有目录均拒绝替换。
#[test]
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn existing_file_and_existing_directory_are_never_replaced() {
    let root = tempfile::TempDir::new().unwrap();
    let source = root.path().join("source");
    let target = root.path().join("target");
    fs::write(&source, b"new").unwrap();
    fs::write(&target, b"keep").unwrap();
    assert!(rename_no_replace(&source, &target).is_err());
    assert_eq!(fs::read(&target).unwrap(), b"keep");
    fs::remove_file(&source).unwrap();
    fs::remove_file(&target).unwrap();
    fs::create_dir(&source).unwrap();
    fs::create_dir(&target).unwrap();
    assert!(rename_no_replace(&source, &target).is_err());
    assert!(source.is_dir());
    assert!(target.is_dir());
}
