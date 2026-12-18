//! Service 错误分类、日志级别、终端错误参数和公开消息。禁止将原始错误链写回网络。
use std::path::PathBuf;

/// 服务层错误；调用方可以按类型决定如何展示或处理。
///
/// 各变体覆盖不同层次：参数/状态类（InvalidInput、NotOpen 等）、传输类
/// （ImportFileFailed 携带部分完成的进度，便于客户端提示「处理后可重试」）、
/// 底层透传类（Core/Workflow/Import 用 `#[from]` 自动转换底层错误）。
#[derive(Debug, thiserror::Error)]
pub enum ServiceError {
    /// 参数校验失败（面向用户的中文提示）。
    #[error("{0}")]
    InvalidInput(&'static str),
    /// 服务内部状态不可用（互斥量中毒等内部异常）。
    #[error("容器状态不可用")]
    StateUnavailable,
    /// 相同来源路径和目标目录的导入任务正在进行（防重复提交）。
    #[error("相同来源路径和目标目录的导入任务正在进行，请勿重复提交")]
    DuplicateImport,
    /// 请求需要已解锁会话但当前未解锁。
    #[error("请先打开容器")]
    NotOpen,
    /// 带业务上下文的 I/O 错误（操作名 + 底层错误）。
    #[error("{operation}：{source}")]
    Io {
        /// 正在执行的操作描述。
        operation: &'static str,
        /// 底层 I/O 错误。
        #[source]
        source: std::io::Error,
    },
    /// veil-core 底层错误（解密失败、版本冲突、锁冲突、取消等）。
    #[error("{0}")]
    Core(#[from] veil_core::error::VeilError),
    /// 创建/解包等工作流错误。
    #[error("{0}")]
    Workflow(#[from] crate::workflow::WorkflowError),
    /// 导入参数/路径错误。
    #[error("{0}")]
    Import(#[from] crate::import::ImportError),
    /// 导入过程中某个文件失败：附文件名与已完成/跳过进度，
    /// 已提交的文件保留，用户处理后重试即可续传。
    #[error(
        "导入失败：{name}；已完成 {completed} 个文件（其中跳过 {skipped} 个）：{source}。处理问题后可重新选择相同文件继续导入"
    )]
    ImportFileFailed {
        /// 失败的文件名。
        name: String,
        /// 已完成处理的文件数，包含成功提交与跳过；不是纯写入成功数。
        completed: u64,
        /// 其中被跳过的文件数。
        skipped: u64,
        /// 底层失败原因。
        #[source]
        source: veil_core::error::VeilError,
    },
    /// 用户取消导入：附已完成/跳过进度。
    #[error("导入已中止，已完成 {completed} 个文件（其中跳过 {skipped} 个）")]
    ImportCancelled { completed: u64, skipped: u64 },
    /// 容器创建失败：附残留目录路径（未自动删除，供清理/恢复）。
    #[error("容器创建未完成：{source}。目录保留在 {path}")]
    CreateFailed {
        /// 残留的容器目录。
        path: PathBuf,
        /// 失败原因。
        #[source]
        source: veil_core::error::VeilError,
    },
    /// 服务内部响应类型与请求不匹配（防御性错误，正常流程不应出现）。
    #[error("服务响应类型不符合请求")]
    UnexpectedResponse,
}

impl ServiceError {
    /// 按用户预期失败与内部故障选择本次请求的失败日志级别。
    /// 入参：self（&ServiceError）为失败；operation（&str）为固定操作标签，OpenContainer的解密错误特殊记Warn。
    /// 返回值：`Option<Level>`，None表示入口不记录此失败日志；其余返回Warn或Error。
    /// 异常：无错误返回。
    /// 注意事项：仅决定execute入口日志，底层模块可能另有日志；ImportBatchFailed会递归取内部原因，取消不记失败。
    pub(crate) fn log_level(&self, operation: &str) -> Option<veil_core::logging::Level> {
        use veil_core::logging::Level;
        match self {
            // 用户层面的预期结果，不记失败日志。
            Self::InvalidInput(_)
            | Self::DuplicateImport
            | Self::NotOpen
            | Self::ImportCancelled { .. }
            | Self::Import(
                crate::import::ImportError::Cancelled
                | crate::import::ImportError::InvalidDestination(_)
                | crate::import::ImportError::NotFile(_),
            ) => None,
            // 工作流错误按内部成分分级：I/O 与创建/登记失败必记 Error。
            Self::Workflow(error) => match error {
                crate::workflow::WorkflowError::Core(error) => core_log_level(error),
                crate::workflow::WorkflowError::Io(_)
                | crate::workflow::WorkflowError::CreateFailed { .. }
                | crate::workflow::WorkflowError::LinkRegistrationFailed { .. } => {
                    Some(Level::Error)
                }
                _ => None,
            },
            // 打开容器时密码错误是常见用户输入问题，只记 Warn。
            Self::Core(veil_core::error::VeilError::DecryptionError(_))
                if operation == "OpenContainer" =>
            {
                Some(Level::Warn)
            }
            // 其余 core 错误按核心分级表处理。
            Self::Core(error) | Self::ImportFileFailed { source: error, .. } => {
                core_log_level(error)
            }
            Self::Import(crate::import::ImportError::SourceNotFound(_)) => Some(Level::Warn),
            _ => Some(Level::Error),
        }
    }

    /// 为命令行的本地化错误模板提取路径参数。
    /// 入参：self 为业务失败；返回值：仅明确的路径类失败携带对应路径。
    /// 异常：无；注意事项：仅供已认证的命令请求使用，不能将整个错误链或密码写回响应。
    pub fn command_path(&self) -> Option<String> {
        use crate::{import::ImportError as I, workflow::WorkflowError as W};
        let path = match self {
            Self::Workflow(
                W::InvalidLinkExtension(p)
                | W::LinkExists(p)
                | W::ContainerExists(p)
                | W::DedicatedNotEmpty(p)
                | W::PackageNotFound(p)
                | W::UnpackDirectoryExists(p)
                | W::UnpackInvalidLinkExtension(p)
                | W::LinkInvalidExtension(p)
                | W::PackOutputExists(p)
                | W::CreateFailed { directory: p, .. }
                | W::LinkRegistrationFailed { path: p, .. },
            )
            | Self::Import(
                I::SourceNotFound(p) | I::NotFile(p) | I::DirectoryRead { path: p, .. },
            ) => p,
            Self::Import(I::InvalidDestination(path)) => return Some(path.clone()),
            _ => return None,
        };
        Some(path.display().to_string())
    }

    /// 提供客户端可以直接展示的业务提示；仅选择已知静态说明，不透传底层错误文本。
    /// 入参：self 是服务错误；返回值：不含调用参数和文件内容的提示；异常：无。
    /// 注意事项：密码错误和数据损坏不能总是区分，提交结果不确定时必须先核对状态。
    pub fn protocol_message(&self) -> &'static str {
        use veil_core::error::VeilError as E;
        if let Self::Core(E::WorkError(message)) = self {
            // 仅允许不含路径和插值参数的固定业务提示。其他 WorkError 可能带底层错误链。
            const PUBLIC_MESSAGES: &[&str] = &[
                "此目录已用于其他空间，请选择其他目录",
                "不能把目录移动到自身或子目录",
                "空间名称无效",
                "空间名称已存在",
                "空间目录不可用",
                "空间目录必须是绝对路径",
                "空间不存在或名称不唯一",
                "请选择文件夹作为空间目录",
                "空间当前不可用，请检查空间目录或重新挂载外置磁盘",
                "空间当前不可用，不能删除磁盘文件；可选择删除空间记录",
                "空间仍可访问，请使用删除空间以同时删除磁盘文件",
                "拒绝删除文件系统根目录或包含 Veil 数据库的目录",
                "空间中有容器正在移动，不能删除空间",
            ];
            if let Some(public) = PUBLIC_MESSAGES.iter().find(|text| **text == message) {
                return public;
            }
        }
        match self.protocol_code() {
            "DECRYPTION_ERROR" => "解密失败，可能是密码错误、数据损坏或格式不受支持",
            "FILE_ALREADY_EXISTS" | "LINK_EXISTS" | "PACK_OUTPUT_EXISTS" => "目标文件已存在",
            "VEIL_NOT_FOUND" => "找不到指定容器",
            "FILE_NOT_FOUND" | "SOURCE_NOT_FOUND" => "找不到指定文件",
            "VOLUME_UNAVAILABLE" => "存储卷不可用，请检查是否已连接",
            "LOCK_CONFLICT" => "锁冲突，请等待其他操作结束",
            "VERSION_CONFLICT" => "文件版本冲突，请刷新后再试",
            "COMMIT_UNCERTAIN" => "提交结果不确定，请先刷新并核对文件状态",
            "CANCELLED" => "操作已中止",
            "IO" => "文件读写失败，请检查路径和权限",
            "INVALID_FORMAT" => "文件或容器格式无效",
            "VEIL_NAME_AMBIGUOUS" => "容器名称不唯一，请使用链接或目录定位",
            _ => "操作未完成，请检查输入及文件状态",
        }
    }

    /// 为公共协议提供可供客户端分支处理的错误码。
    /// 入参：self 为一次业务失败；返回值：只含固定英文标识的静态字符串。
    /// 异常：无错误返回，沿用各业务模块的分类。
    /// 注意事项：服务日志将核心错误合并为 CORE，协议保留取消、版本冲突及提交结果
    /// 不确定等细分原因，避免调用方不得不解析错误文案或盲目重复写入。
    pub fn protocol_code(&self) -> &'static str {
        match self {
            Self::Core(error) | Self::Workflow(crate::workflow::WorkflowError::Core(error)) => {
                error.log_code()
            }
            _ => self.log_code(),
        }
    }

    /// 把服务错误映射为跨客户端可聚合的固定错误码。
    /// 入参：self（&ServiceError）为服务失败。
    /// 返回值：&'static str，Workflow和Import委托各自映射，Core统一为CORE。
    /// 异常：无错误返回。
    /// 注意事项：错误码不包含敏感正文，也不替代详细原因或日志级别。
    pub(crate) fn log_code(&self) -> &'static str {
        match self {
            Self::InvalidInput(..) => "INVALID_INPUT",
            Self::StateUnavailable => "STATE_UNAVAILABLE",
            Self::DuplicateImport => "DUPLICATE_IMPORT",
            Self::NotOpen => "NOT_OPEN",
            Self::Io { .. } => "IO",
            Self::Core(..) => "CORE",
            Self::Workflow(error) => error.log_code(),
            Self::Import(error) => error.log_code(),
            Self::ImportFileFailed { .. } => "IMPORT_FILE_FAILED",
            Self::ImportCancelled { .. } => "IMPORT_CANCELLED",
            Self::CreateFailed { .. } => "CREATE_FAILED",
            Self::UnexpectedResponse => "UNEXPECTED_RESPONSE",
        }
    }
}

/// 将核心业务错误归类为预期竞争、取消或内部故障。
/// 入参：error（&VeilError）为底层错误。
/// 返回值：取消为None；常见路径/版本/锁/容器/卷冲突为Warn；其余Error；批失败递归判内部原因。
/// 异常：无错误返回。
/// 注意事项：仅供日志分级，不改变对客户端返回的错误或决定自动重试。
fn core_log_level(error: &veil_core::error::VeilError) -> Option<veil_core::logging::Level> {
    use veil_core::{error::VeilError, logging::Level};
    match error {
        VeilError::Cancelled => None,
        VeilError::ImportBatchFailed { source, .. } => core_log_level(source),
        VeilError::FileAlreadyExists(_)
        | VeilError::VersionConflict(_)
        | VeilError::LockConflict { .. }
        | VeilError::FileNotFound(_)
        | VeilError::VeilNotFound(_)
        | VeilError::VeilNameAmbiguous(_)
        | VeilError::VolumeUnavailable(_) => Some(Level::Warn),
        _ => Some(Level::Error),
    }
}
