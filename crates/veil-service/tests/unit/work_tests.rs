use crate::work::*;
use std::path::PathBuf;

#[test]
/// 验证工作目录和链接路径按配置文件所在目录解析，而不依赖启动时当前目录。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn paths_are_relative_to_config_directory() {
    let dir = crate::tempdir();
    let custom =
        WorkConfig::custom_work("archive".into(), PathBuf::from("../archive"), None).unwrap();
    assert_eq!(
        custom.resolve_root(dir.path()).unwrap(),
        dir.path().join("../archive")
    );
    let absolute = WorkConfig::dedicated_work(dir.path().to_path_buf()).unwrap();
    assert_eq!(absolute.resolve_root(dir.path()).unwrap(), dir.path());
}
