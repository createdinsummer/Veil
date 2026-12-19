//! CancelledFiles 守卫的单元测试模块。

use crate::file::import::*;
use std::fs;

/// 验证取消清理只删未提交密文：committed=false 的守卫析构时删文件，
/// committed=true 的守卫析构时必须保留已提交密文。
#[test]
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn cancellation_cleans_only_uncommitted_files() {
    let root = crate::tempdir();
    let staged_dir = root.path().join("staging");
    fs::create_dir(&staged_dir).unwrap();
    let uncommitted = root.path().join("uncommitted.enc");
    let committed = root.path().join("committed.enc");
    fs::write(&uncommitted, b"unfinished").unwrap();
    fs::write(&committed, b"finished").unwrap();
    let progress = veil_core::progress::Progress::default();
    let _scope = progress.begin(veil_core::protocol::Operation::Import);
    veil_core::progress::start(Some(1));
    assert!(progress.request_cancel());
    drop(CancelledFiles {
        files: vec![uncommitted.clone()],
        staging: vec![staged_dir.clone()],
        committed: std::cell::Cell::new(false),
    });
    drop(CancelledFiles {
        files: vec![committed.clone()],
        staging: vec![],
        committed: std::cell::Cell::new(true),
    });
    assert!(!uncommitted.exists());
    assert!(!staged_dir.exists());
    assert_eq!(fs::read(committed).unwrap(), b"finished");
}
