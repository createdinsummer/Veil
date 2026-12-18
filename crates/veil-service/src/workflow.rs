//! 创建和还原共用的路径规则、错误分类和 Rust 兼容导出。
use std::path::{Path, PathBuf};
use veil_core::error::VeilError;

impl WorkflowError {
    /// 将工作流失败原因映射为固定诊断代码。
    /// 入参：self（&WorkflowError）为业务错误。
    /// 返回值：与变体对应的 &'static str，不拼入路径或密码。
    /// 异常：无错误返回。
    /// 注意事项：代码用于日志聚合，不代替面向用户的错误正文。
    pub(crate) fn log_code(&self) -> &'static str {
        match self {
            Self::ConflictingWorkOptions => "CONFLICTING_WORK_OPTIONS",
            Self::DedicatedRequiresPath => "DEDICATED_REQUIRES_PATH",
            Self::PortableConflictsWork => "PORTABLE_CONFLICTS_WORK",
            Self::InvalidLinkName => "INVALID_LINK_NAME",
            Self::InvalidName => "INVALID_NAME",
            Self::InvalidLinkExtension(..) => "INVALID_LINK_EXTENSION",
            Self::LinkExists(..) => "LINK_EXISTS",
            Self::ContainerExists(..) => "CONTAINER_EXISTS",
            Self::DedicatedNotEmpty(..) => "DEDICATED_NOT_EMPTY",
            Self::PackageNotFound(..) => "PACKAGE_NOT_FOUND",
            Self::UnpackNameInvalid => "UNPACK_NAME_INVALID",
            Self::UnpackMissingId => "UNPACK_MISSING_ID",
            Self::UnpackDirectoryExists(..) => "UNPACK_DIRECTORY_EXISTS",
            Self::UnpackInvalidLinkExtension(..) => "UNPACK_INVALID_LINK_EXTENSION",
            Self::LinkMissingId => "LINK_MISSING_ID",
            Self::LinkInvalidExtension(..) => "LINK_INVALID_EXTENSION",
            Self::PackOutputExists(..) => "PACK_OUTPUT_EXISTS",
            Self::PasswordEmpty => "PASSWORD_EMPTY",
            Self::InvalidHintLevel => "INVALID_HINT_LEVEL",
            Self::Core(..) => "CORE",
            Self::Io(..) => "IO",
            Self::CreateFailed { .. } => "CREATE_FAILED",
            Self::LinkRegistrationFailed { .. } => "LINK_REGISTRATION_FAILED",
        }
    }
}

/// 工作流错误，调用方可映射成各自的提示。
///
/// 各错误按业务原因区分，供 CLI、桌面和移动入口共享底层流程并展示合适文案。携带路径的
/// 变体保留冲突位置；Core 和 Io 变体保留底层错误原因。
#[derive(Debug, thiserror::Error)]
pub enum WorkflowError {
    /// 同时传入工作区名称和工作区路径，二者属于互斥配置。
    #[error("不能同时指定工作区名称和路径")]
    ConflictingWorkOptions,
    /// 请求专属工作区但没有给出该工作区的目录路径。
    #[error("专属工作区需要指定路径")]
    DedicatedRequiresPath,
    /// 同时使用便携模式和工作区选项，存储策略无法合并。
    #[error("便携模式与工作区参数冲突")]
    PortableConflictsWork,
    /// 无法从目标路径中取得可用的链接文件名。
    #[error("链接名称无效")]
    InvalidLinkName,
    /// 容器名称为空或目标路径中的文件名不是有效文本。
    #[error("容器名称无效")]
    InvalidName,
    /// 新建链接的扩展名不是规定的 .veil-link。
    #[error("链接扩展名无效：{}", .0.display())]
    InvalidLinkExtension(PathBuf),
    /// 链接目标已经存在，防止替换已有入口。
    #[error("链接已存在：{}", .0.display())]
    LinkExists(PathBuf),
    /// 容器目标目录已存在，防止覆盖已有数据。
    #[error("容器目录已存在：{}", .0.display())]
    ContainerExists(PathBuf),
    /// 专属工作区已有条目，不满足单容器工作区约束。
    #[error("专属工作区非空：{}", .0.display())]
    DedicatedNotEmpty(PathBuf),
    /// 输入的加密备份包路径不存在。
    #[error("打包文件不存在：{}", .0.display())]
    PackageNotFound(PathBuf),
    /// 没有提供名称，且无法从加密包文件名推导名称。
    #[error("无法确定容器名称")]
    UnpackNameInvalid,
    /// 加密包元数据缺少用于登记容器的稳定 ID。
    #[error("打包文件缺少容器 ID")]
    UnpackMissingId,
    /// 解包目标目录被占用，或专属工作区不为空。
    #[error("解包目标已存在或专属工作区非空：{}", .0.display())]
    UnpackDirectoryExists(PathBuf),
    /// 解包产生的链接路径未使用 .veil-link 扩展名。
    #[error("解包链接扩展名无效：{}", .0.display())]
    UnpackInvalidLinkExtension(PathBuf),
    /// 要登记的链接没有关联稳定容器 ID。
    #[error("链接缺少容器 ID")]
    LinkMissingId,
    /// 既有链接操作收到扩展名不符的路径，供公共错误映射使用。
    #[error("链接扩展名无效：{}", .0.display())]
    LinkInvalidExtension(PathBuf),
    /// 备份包输出路径已经占用。
    #[error("打包文件已存在：{}", .0.display())]
    PackOutputExists(PathBuf),
    /// 调用方提供空密码，不能初始化或解密容器。
    #[error("密码不能为空")]
    PasswordEmpty,
    /// 提示级别不属于服务支持的取值。
    #[error("提示级别无效")]
    InvalidHintLevel,
    /// 容器加密、元数据或其他核心业务流程失败。
    #[error("{0}")]
    Core(#[from] VeilError),
    /// 文件系统读取或写入失败。
    #[error("{0}")]
    Io(#[from] std::io::Error),
    /// 创建目录或初始化数据库失败；directory 指向本次创建目标。
    #[error("创建容器失败 {}：{source}", directory.display())]
    CreateFailed {
        directory: PathBuf,
        #[source]
        source: VeilError,
    },
    /// 容器创建后登记链接失败；容器目录会保留以便诊断或恢复。
    #[error("登记链接失败 {}：{source}", path.display())]
    LinkRegistrationFailed {
        path: PathBuf,
        #[source]
        source: VeilError,
    },
}

pub use veil_protocol::command::{CreatedContainer, UnpackedContainer};

/// 为容器选择当前目录下尚未存在的默认链接名。
/// 入参：name（&str）为展示名；本函数不会先对首选原名做文件名清理。
/// 返回值：首选 name.veil-link；占用时用处理后的名称、秒级时间和递增序号生成候选 PathBuf。
/// 异常：无 Result 返回；理论上 u32 序号耗尽会到 unreachable! 并 panic。
/// 注意事项：current_dir 失败退回相对路径“.”；exists 不预留目标且可能把权限错误或悬空链接视为不存在，发布仍需防覆盖。
pub(crate) fn default_link_path(name: &str) -> PathBuf {
    let dir = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let default = dir.join(format!("{name}.veil-link"));
    if !default.exists() {
        return default;
    }
    let timestamp = chrono::Local::now().format("%Y%m%d%H%M%S").to_string();
    let base = crate::work::veil_name_with_suffix(name, &timestamp);
    // 同一秒内可能创建多个同名容器，逐个追加序号直到找到未占用名称。
    for index in 1u32.. {
        let file = if index == 1 {
            format!("{base}.veil-link")
        } else {
            format!("{base}-{index}.veil-link")
        };
        let candidate = dir.join(file);
        if !candidate.exists() {
            return candidate;
        }
    }
    unreachable!("默认链接名称序号不可能耗尽")
}

/// 检查专属工作区当前是否已有目录项。
/// 入参：path（&Path）为候选根目录。
/// 返回值：is_dir 为 false 时返回 false；目录能读取且无首个条目时 true。
/// 异常：读取目录或首个条目失败返回 io::Error。
/// 注意事项：不递归，只需一个条目即可判断非空；is_dir 自身吞掉的元数据错误会表现为 false。
pub(crate) fn directory_is_empty(path: &Path) -> std::io::Result<bool> {
    if !path.is_dir() {
        return Ok(false);
    }
    Ok(std::fs::read_dir(path)?.next().transpose()?.is_none())
}

pub use crate::{
    container::create::{CreateOptions, CreatePlan},
    package::unpack::{UnpackOptions, UnpackPlan},
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ServiceError, ServiceRequest, VeilService};

    #[test]
    /// 验证服务层独立执行输入校验，不依赖 CLI 层预先过滤非法请求。
    /// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
    /// 返回值：无；正常执行至末尾表示本场景通过。
    /// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
    /// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
    fn service_rejects_invalid_inputs_without_cli() {
        let service = VeilService::default();
        assert!(matches!(
            service.execute(ServiceRequest::PrepareCreate {
                options: CreateOptions {
                    target: "test",
                    link_output: None,
                    work_name: Some("default"),
                    work_root: Some(Path::new("work")),
                    dedicated: false,
                    portable: false,
                }
            }),
            Err(ServiceError::Workflow(
                WorkflowError::ConflictingWorkOptions
            ))
        ));
        assert!(matches!(
            service.execute(ServiceRequest::PrepareCreate {
                options: CreateOptions {
                    target: "test",
                    link_output: Some("invalid"),
                    work_name: None,
                    work_root: None,
                    dedicated: false,
                    portable: false,
                }
            }),
            Err(ServiceError::Workflow(WorkflowError::InvalidLinkExtension(
                _
            )))
        ));
        assert!(matches!(
            service.execute(ServiceRequest::ValidateNewPassword { password: "" }),
            Err(ServiceError::Workflow(WorkflowError::PasswordEmpty))
        ));
        let temporary = tempfile::TempDir::new().unwrap();
        let package = temporary.path().join("existing.veil");
        std::fs::write(&package, b"keep").unwrap();
        assert!(
            matches!(service.execute(ServiceRequest::PreparePack { name: "test", output: package.to_str() }), Err(ServiceError::Workflow(WorkflowError::PackOutputExists(path))) if path == package)
        );
        assert_eq!(std::fs::read(package).unwrap(), b"keep");
    }
}
