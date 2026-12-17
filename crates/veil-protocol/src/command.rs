//! 文件作用：为带容器选择器和准备/提交阶段的命令提供公共 JSON 模型。
//! 所属模块：本机协议 v1。命令请求使用 operation=command，具体动作由 action 标识。
//! 业务边界：准备阶段只交回实例内有效的令牌和展示字段。数据库对象、密钥和计划留在服务内部。
//! 依赖能力：Serde 负责编解码；进度、取消和冲突决议沿用顶层公共请求。

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// 命令入口支持的动作。密码只用于当前请求，禁止派生 Debug 或把正文交给日志系统。
#[derive(Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Command {
    /// 按名称、标识、容器目录或 .veil-link 解析一次，返回稳定定位令牌。
    PrepareContainer { selector: String },
    /// 在已定位容器上操作；id 来自本实例最近一次 prepare_container。
    Operate {
        id: String,
        password: String,
        task: ContainerTask,
    },
    /// 准备创建，保留指定工作区、独立目录、便携模式和自定义链接的原有语义。
    PrepareCreate {
        target: String,
        link_output: Option<String>,
        work_name: Option<String>,
        work_root: Option<PathBuf>,
        dedicated: bool,
        portable: bool,
    },
    /// 准备打包，output 为空时由服务层生成默认名称。
    PreparePack {
        selector: String,
        output: Option<String>,
    },
    /// 准备还原包并生成新链接。
    PrepareUnpack {
        package_path: String,
        name: Option<String>,
        work_name: Option<String>,
        link_output: Option<String>,
    },
    /// 准备写出一个指向已登记容器的链接。
    PrepareLink {
        target: String,
        output: Option<PathBuf>,
    },
    /// 消费一次准备令牌，只有写出链接不需要提供口令。
    Commit {
        id: String,
        password: Option<String>,
    },
    /// 检查是否已有定位信息，不导出本地缓存正文。
    ResolveContainer { selector: String },
    /// 用指定口令验证容器并重新登记。
    RegisterContainer {
        directory: PathBuf,
        password: String,
    },
    /// 校验新口令，交互式二次输入的一致性仍由客户端负责。
    ValidatePassword { password: String },
    /// 返回可展示的本机配置摘要。
    ConfigSummary {},
    /// 返回本机应用数据库路径。
    ConfigPath {},
    /// 计算当前终端提示级别，环境变量由客户端显式传递。
    EffectiveHintLevel { override_value: Option<String> },
    /// 在服务端查询并登记一次性提示的展示状态。
    ShouldShowHint {
        kind: HintKind,
        override_value: Option<String>,
    },
    /// 保存提示级别；取值由服务层校验。
    SetHintLevel { level: String },
}

/// 使用已定位的容器。导入允许重命名，导出支持目标冲突处理。
#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ContainerTask {
    /// 读取展示摘要和 MIME 分布。
    Info {},
    /// 读取目录树与 shell 所需的文件摘要。
    Metadata {},
    /// 按文件列出名称、版本数、大小和加密时间。
    List {},
    /// 查询逻辑路径的类型。
    PathKind { path: String },
    /// 删除一个文件或整棵子树。
    Remove { path: String },
    /// 移动文件或目录，返回最后采用的目标路径。
    Move { from: String, to: String },
    /// 修改口令，full 为 true 时同时重新加密文件。
    ChangePassword { new: String, full: bool },
    /// 将本机来源导入容器内指定目标，空值表示使用原名。
    Import {
        source: PathBuf,
        destination: Option<String>,
    },
    /// 向本机指定位置导出容器内路径。
    Export { name: String, destination: PathBuf },
}

/// 只暴露终端展示需要的文件信息，不序列化容器密钥、随机数、内容哈希或版本链。
#[derive(Serialize, Deserialize, Clone)]
pub struct FileSummary {
    /// 容器内部逻辑路径。
    pub original_name: String,
    /// 当前版本的明文字节数。
    pub size: u64,
    /// 当前版本的时间字符串。
    pub encrypted_at: String,
    /// 历史版本数量。
    pub version: usize,
}

/// 元数据只读视图。服务内部的 MetaData 含数据密钥，禁止直接作为网络响应。
#[derive(Serialize, Deserialize)]
pub struct MetadataView {
    /// 稳定身份。
    pub veil_id: String,
    /// 容器展示名称。
    pub veil_name: String,
    /// 容器创建时间。
    pub created_at: String,
    /// 供目录树、文件列表和统计展示的摘要。
    pub files: Vec<FileSummary>,
}

/// info 在普通摘要基础上补充磁盘用量与类型计数。
#[derive(Serialize, Deserialize)]
pub struct InfoView {
    pub metadata: MetadataView,
    pub disk_usage: u64,
    pub mime_distribution: std::collections::BTreeMap<String, usize>,
}

/// 界面提示级别：Full 显示完整提示，Brief 只显示简略提示，Off 完全关闭。
/// 序列化为小写 "full"/"brief"/"off"，持久化在 app.db 的 user_setting 表。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum HintLevel {
    Full,
    Brief,
    Off,
}
impl HintLevel {
    /// 功能：把提示策略转成用户设置使用的规范文本，便于保存或展示。
    /// 入参：self: HintLevel 为 Full、Brief 或 Off 之一。
    /// 返回值：&'static str，依次为 full、brief、off。
    /// 异常：枚举匹配，不返回错误。
    /// 注意事项：只转换表示，不写入 app.db，也不检查某条具体提示是否已经展示。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Brief => "brief",
            Self::Off => "off",
        }
    }
    /// 功能：解释用户输入或本机设置中的提示策略文本。
    /// 入参：value: &str 为级别文本，允许首尾空白和 ASCII 大小写变体。
    /// 返回值：识别 full/brief/off 为 Some(HintLevel)，其他文本或空文本为 None。
    /// 异常：不访问数据库，不返回 Result。
    /// 注意事项：未知值不会在这里默认成 Full，回退或拒绝由调用方决定。
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "full" => Some(Self::Full),
            "brief" => Some(Self::Brief),
            "off" => Some(Self::Off),
            _ => None,
        }
    }
}

/// 提示场景：每种提示的业务触发点。
#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HintKind {
    /// 首次初始化容器时的入门提示。
    FirstInit,
    /// 首次打包（导出 .veil 文件）时的提示。
    FirstPack,
    /// 首次解包（从 .veil 文件导入）时的安全提示。
    FirstUnpack,
    /// 链接缺失后通过本机缓存恢复等恢复入口的提示；此枚举本身不要求重新输入密码。
    LinkRecovery,
}

/// 删除操作命中的路径类型。
///
/// 业务定位：告诉调用方这次 `rm` 删掉的是一个文件还是整个目录，
/// 前端据此决定是刷新单个文件条目还是整个目录子树。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemovedPathKind {
    /// 删除的是单个文件。
    File,
    /// 删除的是目录及其全部文件。
    Directory,
}

/// 移动操作命中的路径类型。
///
/// 业务定位：告诉调用方这次 `mv` 移动的是文件还是目录；
/// 目录移动只改父指针，不批量重写后代完整路径。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MovedPathKind {
    /// 移动的是单个文件。
    File,
    /// 移动的是目录及其全部子文件。
    Directory,
}

/// 容器内路径的类型。
///
/// 业务定位：查询"容器里这个路径是什么"的结果枚举，
/// 携带规范化后的实际路径，供界面决定展示与后续操作。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContainerPathKind {
    /// 该路径指向一个文件，携带规范化后的文件路径。
    File(String),
    /// 该路径指向一个目录，携带规范化后的目录路径。
    Directory(String),
    /// 该路径在容器中不存在，携带规范化后的查询路径。
    Missing(String),
}

/// 一次流式导入/导出的最终统计结果，供调用方（CLI/桌面端）展示。
#[derive(Serialize, Deserialize)]
pub struct TransferResult {
    /// 本次传输计划处理的文件总数（扫描完成后才稳定）。
    pub total_files: u64,
    /// 已处理文件数，包含跳过项；非跳过完成数量可在需要时用 completed_files - skipped_files 解释。
    pub completed_files: u64,
    /// 被跳过的文件数：内容相同或用户选择跳过。
    pub skipped_files: u64,
    /// 单文件导入的映射目标，跳过也可有值；目录导入或导出为空，结束时还会检查源是否仍为文件。
    pub target: Option<String>,
    /// 单文件导入成功后该文件的密文文件名（如 xxxx.enc）；导出时为空。
    pub encrypted_name: Option<String>,
}

/// 创建结果，供调用方展示。
#[derive(Serialize, Deserialize)]
pub struct CreatedContainer {
    /// 创建后的容器展示名称。
    pub name: String,
    /// 用户打开容器时使用的链接路径。
    pub link_path: PathBuf,
    /// 实际保存加密数据的目录。
    pub directory: PathBuf,
}
/// 解包结果，供调用方展示。
#[derive(Serialize, Deserialize)]
pub struct UnpackedContainer {
    /// 导入后的容器展示名称。
    pub name: String,
    /// 导入后生成的链接路径。
    pub link_path: PathBuf,
    /// 还原出的加密容器目录。
    pub directory: PathBuf,
    /// 本次从包中成功还原的文件数。
    pub file_count: usize,
}

/// 打包结果：容器名、关联链接路径、输出包路径、文件数与包大小（用于展示）。
#[derive(Serialize, Deserialize)]
pub struct PackResult {
    /// 容器展示名称。
    pub name: String,
    /// 与容器关联的链接文件路径（若有）。
    pub link_path: Option<PathBuf>,
    /// 最终生成的 .veil 包路径。
    pub output: PathBuf,
    /// 包内文件总数。
    pub file_count: usize,
    /// 包文件大小（字节）。
    pub size: u64,
}

/// 选择器的公开解析结果。id 只标识本实例中的句柄，不等同于容器的永久身份。
#[derive(Serialize, Deserialize)]
pub struct ContainerView {
    pub id: String,
    pub name: String,
    pub directory: PathBuf,
    pub recovered_link: Option<PathBuf>,
}

/// 创建前需先展示实际存储目录及便携模式，再由用户确认口令。
#[derive(Serialize, Deserialize)]
pub struct CreateView {
    pub id: String,
    pub directory: PathBuf,
    pub portable_mode: bool,
}

/// 打包、解包和写出链接的准备结果。解包不涉及丢失链接的恢复。
#[derive(Serialize, Deserialize)]
pub struct PlanView {
    pub id: String,
    pub recovered_link: Option<PathBuf>,
}

/// 单条冲突的展示视图：目标路径、内容是否相同、是否目录、附加错误。
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConflictView {
    /// 导入时为容器内目标路径，导出时为普通文件系统目标位置；用于向用户展示并精确关联选择。
    pub target: String,
    /// 比较阶段观察到双方内容是否相同，供用户决定跳过；实际继续执行前仍需按业务规则再检查源和目标。
    pub same_content: bool,
    /// 冲突目标是否是目录（目录不能选择「覆盖」）。
    pub is_directory: bool,
    /// 冲突之外的附加错误说明（有错误时也不允许覆盖）。
    pub error: Option<String>,
}
/// 一次展示给用户的冲突批次。
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConflictBatch {
    /// 批次令牌：用户提交选择时必须原样带回，防止对旧批次作答。
    pub id: String,
    /// 本次传输的总文件数（用于界面显示进度）。
    pub total_files: u64,
    /// 本批次要用户处理的冲突清单。
    pub conflicts: Vec<ConflictView>,
}
