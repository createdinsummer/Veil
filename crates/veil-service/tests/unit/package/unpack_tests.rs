use super::*;
use crate::{ServiceError, VeilService};
use veil_core::metadata::generate_veil_id;

#[test]
/// 验证解包准备与提交之间目标目录发生变化时，服务会在写入前再次拒绝。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn unpack_request_rechecks_dedicated_directory_before_writing() {
    let temporary = tempfile::TempDir::new().unwrap();
    let work = temporary.path().join("dedicated");
    std::fs::create_dir(&work).unwrap();
    let package = temporary.path().join("package.veil");
    std::fs::write(&package, b"unchanged").unwrap();
    let link = temporary.path().join("test.veil-link");
    let id = generate_veil_id();
    let plan = UnpackPlan {
        config: AppConfig::load_from(&temporary.path().join("app.db")).unwrap(),
        package_path: package,
        directory: work.join(&id),
        veil_id: id,
        name: "test".into(),
        link_path: link.clone(),
        work_root: work.clone(),
        dedicated: true,
    };
    std::fs::write(work.join("existing"), b"keep").unwrap();
    let result = crate::package::unpack::commit_plan(&VeilService::default(), plan, "password");
    assert!(
        matches!(result, Err(ServiceError::Workflow(WorkflowError::UnpackDirectoryExists(path))) if path == work)
    );
    assert_eq!(std::fs::read(work.join("existing")).unwrap(), b"keep");
    assert!(!link.exists());
}
