//! 文件作用：统一原生调用与本机 HTTP 的请求正文；本模块不持有会话，也不访问文件。
//! 所属模块：Veil 公共协议。operation 使用蛇形小写，路径由接收进程按本机权限解释。
//! 依赖能力：Serde 根据操作名校验字段；密码仅供业务使用，禁止输出整个请求。

use serde::{Deserialize, Serialize};

/// 会话层导入/导出冲突的用户决策动作：跳过或覆盖（中止通过整体取消表达）。
/// 序列化为小写蛇形（"skip"/"overwrite"），与客户端 JSON 协议一致。
#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionImportAction {
    /// 跳过该目标文件（保留原文件）。
    Skip,
    /// 覆盖目标文件（提交时仍会校验版本）。
    Overwrite,
}

/// 一条冲突的最终决议：目标路径 + 动作。客户端把整批决议一次性提交回来。
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionImportResolution {
    /// 冲突批次中的目标路径。
    pub target: String,
    /// 用户对该目标的决定。
    pub action: SessionImportAction,
}

/// 不派生 Debug，避免密码进入调试日志。
/// 业务定位：客户端发来的业务请求——serde 按 `operation` 字段（snake_case）
/// 把 JSON 请求分派到对应变体，未知字段一律拒绝（deny_unknown_fields）。
/// 使用场景：原生桥接与 HTTP 对请求正文各解码一次，交给同一业务分发函数。
/// 无参数操作使用空结构变体，确保额外字段也受 deny_unknown_fields 约束。
#[derive(Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    /// 需要选择器或准备令牌的命令，复用同一认证、错误和传输控制协议。
    Command { command: crate::command::Command },
    /// 向新的本机文件导出诊断快照，目标存在时拒绝覆盖。
    ExportLogs { destination: std::path::PathBuf },
    /// 列出全部空间（保险箱）及其容器。
    ListSpaces {},
    /// 列出最近使用过的容器。
    ListRecents {},
    /// 新建空间：name 为空间名，path 为可选的显式存储位置。
    CreateSpace {
        /// 展示名称或新目录单级名称，由对应服务入口校验。
        name: String,
        /// 可选空间本地目录；None由服务创建默认位置。
        path: Option<std::path::PathBuf>,
    },
    /// 删除空间并递归删除其中的容器与文件。
    DeleteSpace {
        /// 要物理删除的空间稳定ID，精确匹配，不按名称解析。
        id: String,
    },
    /// 仅删除当前不可用空间的本机记录；此请求不把磁盘目录送废纸篓，也不物理删除目录。
    DeleteSpaceRecord {
        /// 要移除本机记录的不可用空间ID。
        id: String,
    },
    /// 删除容器及其中的文件。
    DeleteContainer {
        /// 要删除的容器稳定UUID，不需在此请求中提供密码。
        id: String,
    },
    /// 在指定空间新建容器：password 即容器的主密码。
    CreateContainer {
        /// 目标空间ID或名称，由服务选择并验证。
        space: String,
        /// 展示名称或新目录单级名称，由对应服务入口校验。
        name: String,
        /// 数据库或备份包密码，成功打开后会话可能继续持有受保护副本。
        password: String,
    },
    /// 打开现有容器目录并解锁；path不是.veil备份包文件，password为数据库密码。
    OpenContainer {
        /// 本地已存在的容器目录路径，包含veil.db与密文。
        path: String,
        /// 数据库或备份包密码，成功打开后会话可能继续持有受保护副本。
        password: String,
    },
    /// 导入 .veil 打包文件到指定空间：password 为包的密码。
    ImportPackage {
        /// 本地.veil备份包文件路径。
        path: String,
        /// 目标空间ID或名称，由服务选择并验证。
        space: String,
        /// 数据库或备份包密码，成功打开后会话可能继续持有受保护副本。
        password: String,
    },
    /// 重新加载当前容器的目录状态。
    Refresh {},
    /// 清除主会话并释放其密码包装/生命周期锁；在途快照仍可能持有密码副本。
    Lock {},
    /// 一次性导入一批文件：sources 为源路径列表，directory 为目标目录。
    ImportFiles {
        /// 本地来源路径列表，每项一个文件/目录；扫描处理每项并生成逐文件任务。
        sources: Vec<String>,
        /// 容器内部父目录逻辑路径，空串表示根目录，不是本地磁盘目录。
        directory: String,
    },
    /// 流式导入（长任务版）：边扫描边导入，进度可经 transfer_progress 查询。
    StreamImportFiles {
        /// 本地来源路径列表，每项一个文件/目录；扫描处理每项并生成逐文件任务。
        sources: Vec<String>,
        /// 容器内部父目录逻辑路径，空串表示根目录，不是本地磁盘目录。
        directory: String,
    },
    /// 在当前目录下新建子目录。
    CreateDirectory {
        /// 容器内部父目录逻辑路径，空串表示根目录，不是本地磁盘目录。
        directory: String,
        /// 展示名称或新目录单级名称，由对应服务入口校验。
        name: String,
    },
    /// 查询流式导入期间产生的同名冲突批次。
    PollImportConflicts {},
    /// 提交对一批导入冲突的处置决定（覆盖/跳过）。
    ResolveImportConflicts {
        /// poll_import_conflicts返回的批次token，须仍为当前待决批次。
        id: String,
        /// 当前冲突批次的完整决定列表；每项含target与skip/overwrite，服务校验匹配和完整性。
        resolutions: Vec<SessionImportResolution>,
    },
    /// 限量预览：沿用内存预览的大小限制，结果仅写入客户端新建的私有目录。
    PreviewToPath { name: String, destination: String },
    /// 外部打开或生成缩略图时直接导出到临时文件，不占用前台传输进度槽。
    ExportPreview { name: String, destination: String },
    /// 原生内存预览专用，返回二进制；HTTP 预览须指定本机临时路径。
    PreviewFile {
        /// 容器内部文件/目录路径，用于预览、单文件导出或删除。
        name: String,
    },
    /// 一次性导出文件到目标路径。
    ExportFile {
        /// 容器内部文件/目录路径，用于预览、单文件导出或删除。
        name: String,
        /// 外部输出位置，单文件为精确文件路径，多项/包依对应业务规则解释。
        destination: String,
    },
    /// 流式导出（长任务版）：names 为要导出的文件列表。
    StreamExportFiles {
        /// 容器内部导出选择列表，每项一个文件或目录，可折叠重复后代选择。
        names: Vec<String>,
        /// 外部输出位置，单文件为精确文件路径，多项/包依对应业务规则解释。
        destination: String,
    },
    /// 查询流式导出期间产生的冲突批次。
    PollExportConflicts {},
    /// 提交对一批导出冲突的处置决定。
    ResolveExportConflicts {
        /// poll_export_conflicts返回的批次token，须仍为当前待决批次。
        id: String,
        /// 当前冲突批次的完整决定列表；每项含target与skip/overwrite，服务校验匹配和完整性。
        resolutions: Vec<SessionImportResolution>,
    },
    /// 把当前会话容器打包为.veil，非整个空间所有容器。
    ExportPackage {
        /// 外部输出位置，单文件为精确文件路径，多项/包依对应业务规则解释。
        destination: String,
    },
    /// 删除当前目录中的文件或目录。
    RemovePath {
        /// 容器内部文件/目录路径，用于预览、单文件导出或删除。
        name: String,
    },
    /// 读取用户偏好设置。
    GetPreference {
        /// 设置键名，服务按用户偏好或系统展示白名单处理。
        key: String,
    },
    /// 写入用户偏好：value为JSON，具体键、类型和值域由服务校验。
    SetPreference {
        /// 设置键名，服务按用户偏好或系统展示白名单处理。
        key: String,
        /// 对应用户偏好的JSON值，具体类型与范围按key校验。
        value: serde_json::Value,
    },
    /// 设置页展示用的系统配置（只读白名单）。
    GetSystemSetting {
        /// 设置键名，服务按用户偏好或系统展示白名单处理。
        key: String,
    },
    /// 设置页切换默认空间；业务校验仍在 veil-service。
    SetDefaultSpace {
        /// 已登记的目标默认空间ID。
        id: String,
    },
    /// 免密时长；只保存秒数到 app.db，密码仍由应用层保存在内存中。
    SetUnlockCache {
        /// 设置的秒数，允许范围由服务对应偏好键校验。
        seconds: u64,
    },
    /// 设置流式导入的自动提交间隔（秒）。
    SetImportCommitInterval {
        /// 设置的秒数，允许范围由服务对应偏好键校验。
        seconds: u64,
    },
    /// 设置流式导入达到多少文件后自动提交一次。
    SetImportCommitCount {
        /// 每批提交文件数量阈值，服务校验正值及上限。
        count: u64,
    },
    /// 查询本实例的进度快照；空闲时仍返回对象，operation 和 phase 为空串。
    TransferProgress {},
    /// 请求协作取消当前传输；成功载荷为是否首次受理，不表示文件操作已结束。
    CancelTransfer {},
}
