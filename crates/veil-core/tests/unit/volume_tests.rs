use crate::volume::*;

#[test]
/// 验证卷路径解析既能处理已存在路径，也能定位未来路径，且解析过程不会创建目录。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn resolves_existing_and_future_paths_without_creating_them() {
    let temp = tempfile::TempDir::new().unwrap();
    let future = temp.path().join("future/work");
    assert_eq!(
        volume_for_path(temp.path()).unwrap(),
        volume_for_path(&future).unwrap()
    );
    assert!(!future.exists());
    for volume in mounted_volumes().unwrap() {
        assert!(volume.root_path.is_dir());
    }
}
