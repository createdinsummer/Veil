use crate::ServiceError;
use crate::workflow::*;
use std::path::Path;

#[test]
/// 验证服务层独立执行输入校验，不依赖 CLI 层预先过滤非法请求。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn service_rejects_invalid_inputs_without_cli() {
    let temporary = crate::tempdir();
    let service = crate::VeilService::default();
    assert!(matches!(
        crate::container::create::prepare(
            &service,
            CreateOptions {
                target: "test",
                link_output: None,
                work_name: Some("default"),
                work_root: Some(Path::new("work")),
                dedicated: false,
                portable: false,
            }
        ),
        Err(ServiceError::Workflow(
            WorkflowError::ConflictingWorkOptions
        ))
    ));
    assert!(matches!(
        crate::container::create::prepare(
            &service,
            CreateOptions {
                target: "test",
                link_output: Some("invalid"),
                work_name: None,
                work_root: None,
                dedicated: false,
                portable: false,
            }
        ),
        Err(ServiceError::Workflow(WorkflowError::InvalidLinkExtension(
            _
        )))
    ));
    assert!(matches!(
        crate::container::validate_password::execute(&service, ""),
        Err(ServiceError::Workflow(WorkflowError::PasswordEmpty))
    ));
    let package = temporary.path().join("existing.veil");
    std::fs::write(&package, b"keep").unwrap();
    assert!(
        matches!(crate::package::pack::output_path("test", package.to_str()), Err(ServiceError::Workflow(WorkflowError::PackOutputExists(path))) if path == package)
    );
    assert_eq!(std::fs::read(package).unwrap(), b"keep");
}
