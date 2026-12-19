use crate::ServiceError;
use crate::container::create::*;
use crate::workflow::WorkflowError;

#[test]
/// 验证创建计划会校验专用空间目录，并在实际提交前重新检查目标条件。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn create_requests_validate_and_recheck_dedicated_directory() {
    let temporary = crate::tempdir();
    let work = temporary.path().join("dedicated");
    std::fs::create_dir(&work).unwrap();
    let link = temporary.path().join("test.veil-link");
    let link_text = link.to_str().unwrap();
    let service = crate::VeilService::default();
    let options = || CreateOptions {
        target: "test",
        link_output: Some(link_text),
        work_name: None,
        work_root: Some(&work),
        dedicated: true,
        portable: false,
    };
    let plan = crate::container::create::prepare(&service, options()).unwrap();
    std::fs::write(work.join("existing"), b"keep").unwrap();
    match crate::container::create::commit(&service, &plan.id, "password") {
        Err(ServiceError::Workflow(WorkflowError::DedicatedNotEmpty(path))) => {
            assert_eq!(path.canonicalize().unwrap(), work.canonicalize().unwrap())
        }
        Err(error) => panic!("错误类型不符：{error:?}"),
        Ok(_) => panic!("非空专属工作区不应允许创建"),
    }
    assert_eq!(std::fs::read(work.join("existing")).unwrap(), b"keep");
    assert!(!link.exists());
    assert!(matches!(
        crate::container::create::prepare(&service, options()),
        Err(ServiceError::Workflow(WorkflowError::DedicatedNotEmpty(_)))
    ));
    std::fs::remove_file(work.join("existing")).unwrap();
    let plan = crate::container::create::prepare(&service, options()).unwrap();
    std::fs::write(&link, b"keep link").unwrap();
    assert!(
        matches!(crate::container::create::commit(&service,&plan.id,"password"), Err(ServiceError::Workflow(WorkflowError::LinkExists(path))) if path == link)
    );
    assert_eq!(std::fs::read(&link).unwrap(), b"keep link");
}
