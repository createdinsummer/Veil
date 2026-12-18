//! 对已有 Rust 调用方保留的请求和响应类型。仅在此把变体解包到相同的功能入口，新路由无需经过枚举。

use super::{ContainerView, ServiceError, SessionImportResolution, VeilService};
use crate::{container, file, link, package, settings, space, transfer, veil_ops::VeilManager};
use std::path::{Path, PathBuf};
use veil_protocol::Direction;

/// 容器会话请求协议；密码不应公开记录，成功解锁后会话持有派生密钥。
///
/// 这是既有 Rust 调用方的兼容请求协议：每个变体对应一个业务动作，参数即业务入参。
/// 带 password 的请求在 execute 入口会把密码登记为敏感信息（日志脱敏），
/// 创建/打开成功时会话只保留派生密钥，后台任务还可持快照；不写入明文本机应用库。
#[derive(strum::IntoStaticStr)]
pub enum ServiceRequest<'a> {
    /// 查询某执行身份（进程/线程/任务）的存活状态；用于锁回收时确认持有者是否结束。
    CheckExecution {
        /// 被查询的执行身份。
        owner: &'a crate::execution::ExecutionOwner,
        /// 对方进程的本机查询端点（查询其他进程的线程/任务时提供）。
        endpoint: Option<&'a crate::execution::ExecutionEndpoint>,
        /// 查询超时时间。
        timeout: std::time::Duration,
    },
    /// 在指定存储位置创建新容器并直接解锁，返回容器视图。
    CreateContainer {
        /// 存放容器的父目录（空间目录）。
        parent: String,
        /// 容器展示名称（1-100 字符）。
        name: String,
        /// 新容器密码（同时用于数据库与后续文件操作）。
        password: String,
    },
    /// 用目录路径与密码解锁已有容器（验证密码、刷新登记并建立会话）。
    OpenContainer {
        /// 容器目录路径。
        path: String,
        /// 容器密码。
        password: String,
    },
    /// 刷新当前会话容器的展示视图（重新读取文件列表），不改变会话状态。
    RefreshContainer,
    /// 锁定主会话并释放其持有的密钥/生命周期锁；在途任务快照可能仍持密钥，之后新请求需重新打开。
    LockContainer,
    /// 列出本机全部空间及其中容器（设置页/首页数据源）。
    ListSpaces,
    /// 列出最近访问的容器记录（本机 recent_div 缓存）。
    ListRecents,
    /// 读取用户偏好项（如 hint_level、layout）。
    GetUserSetting {
        /// 偏好项名称。
        key: &'a str,
    },
    /// 写入用户偏好项。
    SetUserSetting {
        /// 偏好项名称。
        key: &'a str,
        /// JSON 值（类型与范围由存储层校验）。
        value: &'a serde_json::Value,
    },
    /// 设置页展示用的系统配置；服务只放行白名单键，见 `AppStore::system_setting_view`。
    GetSystemSetting {
        /// 系统设置项名称（白名单校验）。
        key: &'a str,
    },
    /// 空间改名（不改变空间 ID 与容器归属）。
    RenameSpace {
        /// 空间稳定 ID。
        id: &'a str,
        /// 新展示名称。
        name: &'a str,
    },
    /// 设置默认空间（system_setting.default_space_id）。
    SetDefaultSpace {
        /// 要设为默认的空间 ID。
        id: &'a str,
    },
    /// 物理删除空间：删除空间目录及全部容器，并清除登记与缓存。
    DeleteSpace {
        /// 空间 ID。
        id: String,
    },
    /// 仅移除不可用空间的本机记录，保留磁盘上的全部文件。
    DeleteSpaceRecord {
        /// 空间 ID。
        id: String,
    },
    /// 删除容器：持排他生命周期锁后删除登记、缓存并递归删除整个容器目录；
    /// 容器正在使用时直接拒绝。
    DeleteContainer {
        /// 容器 ID。
        id: String,
    },
    /// 取消容器在本机的登记（不删除磁盘数据）。
    UnregisterContainer {
        /// 容器 ID。
        id: &'a str,
    },
    /// 移动（独立复制）容器到另一空间：复制 DB 与密文、登记目标、保留源。
    MoveContainer {
        /// 源容器 ID。
        id: &'a str,
        /// 目标空间 ID。
        target_space: &'a str,
        /// 源容器密码（复制时需要打开源库）。
        password: &'a str,
    },
    /// 新建空间（可选绑定本机目录）。
    CreateSpace {
        /// 空间展示名称。
        name: String,
        /// 可选自定义目录；None由存储层在应用根下创建默认空间目录，并非保持未绑定。
        path: Option<PathBuf>,
    },
    /// 在指定空间内创建容器并解锁。
    CreateInSpace {
        /// 空间 ID 或名称。
        space: String,
        /// 容器展示名称。
        name: String,
        /// 新容器密码。
        password: String,
    },
    /// 批量导入（同步等待全部完成）：把来源文件/目录导入当前会话容器。
    ImportSessionFiles {
        /// 来源路径列表（文件或文件夹，可多个）。
        sources: Vec<String>,
        /// 容器内目标目录（空串表示根目录）。
        directory: String,
    },
    /// 流式导入：后台并行处理，目标占用产生冲突时通过轮询/决策请求交互。
    StreamSessionImport {
        /// 来源路径列表。
        sources: Vec<String>,
        /// 容器内目标目录。
        directory: String,
    },
    /// 在当前会话容器内新建文件夹。
    CreateSessionDirectory {
        /// 父目录路径（空串表示根目录）。
        directory: String,
        /// 新文件夹名称。
        name: String,
    },
    /// 轮询流式导入的待决策冲突批次（无新批次时返回 None）。
    PollSessionImportConflicts,
    /// 提交一批导入冲突的逐文件决策。
    ResolveSessionImportConflicts {
        /// 冲突批次 ID（由轮询返回）。
        id: String,
        /// 每条冲突的最终决定。
        resolutions: Vec<SessionImportResolution>,
    },
    /// 预览容器内文件：读取前 16 MiB 明文用于界面展示。
    PreviewSessionFile {
        /// 容器内文件路径。
        name: String,
    },
    /// 导出单个文件到指定位置（不覆盖已有文件）。
    ExportSessionFile {
        /// 容器内文件路径。
        name: String,
        /// 本机目标路径。
        destination: String,
    },
    /// 流式导出：把容器内文件/目录批量解密到本机，冲突轮询决策。
    StreamSessionExport {
        /// 要导出的容器内路径列表（可混文件与目录）。
        names: Vec<String>,
        /// 本机目标目录。
        destination: String,
    },
    /// 轮询流式导出的待决策冲突批次。
    PollSessionExportConflicts,
    /// 提交一批导出冲突的逐文件决策。
    ResolveSessionExportConflicts {
        /// 冲突批次 ID。
        id: String,
        /// 每条冲突的最终决定。
        resolutions: Vec<SessionImportResolution>,
    },
    /// 把当前会话容器打包为加密 .veil 包。
    ExportSessionPackage {
        /// 输出包文件路径（已存在则失败）。
        destination: String,
    },
    /// 在指定空间导入 .veil 包并解锁（新设备恢复场景）。
    ImportPackageInSpace {
        /// 包文件路径。
        path: String,
        /// 目标空间 ID 或名称。
        space: String,
        /// 包密码（也是导入后容器的新密码）。
        password: String,
    },
    /// 删除当前会话容器内的文件或目录（数据库先行，密文稍后清理）。
    RemoveSessionPath {
        /// 容器内路径。
        name: String,
    },
    /// 对「未通过会话解锁」的容器执行底层操作：直接携带目录与容器 ID。
    OperateContainer {
        /// 容器目录路径。
        directory: &'a Path,
        /// 容器稳定 ID。
        veil_id: &'a str,
        /// 要执行的底层操作（添加/删除/导出等）。
        operation: crate::operations::ContainerOperation<'a>,
    },
    /// 两阶段操作的第一步：按选择器定位容器，返回可跨请求携带的句柄。
    PrepareContainer {
        /// 容器选择器（ID/名称/目录/链接路径）。
        selector: &'a str,
    },
    /// 两阶段操作的第二步：对已准备好的容器句柄执行操作。
    OperatePrepared {
        /// 上一步返回的容器句柄。
        container: &'a crate::commands::ContainerHandle,
        /// 要执行的底层操作。
        operation: crate::operations::ContainerOperation<'a>,
    },
    /// 导入准备：解析容器并收集来源路径对应的导入任务（禁止覆盖，冲突待确认）。
    PrepareImport {
        /// 容器选择器。
        selector: &'a str,
        /// 容器外来源路径（文件或文件夹）。
        source: &'a Path,
        /// 可选容器内目标目录。
        destination: Option<&'a str>,
    },
    /// 导入提交：真正执行加密写入与数据库提交。
    CommitImport {
        /// 准备阶段产出的导入计划（可能已通过冲突确认）。
        plan: crate::commands::ImportPlan,
        /// 容器密码。
        password: &'a str,
    },
    /// 打包准备：解析容器并确定输出路径（存在即失败）。
    PrepareContainerPack {
        /// 容器选择器。
        selector: &'a str,
        /// 可选输出路径。
        output: Option<&'a str>,
    },
    /// 打包提交：执行加密打包并统计结果。
    CommitContainerPack {
        /// 打包计划。
        plan: crate::commands::PackPlan,
        /// 容器密码。
        password: &'a str,
    },
    /// 把选择器解析成容器事实（ID/名称/目录/链接信息），不改变任何状态。
    ResolveContainer {
        /// 容器选择器。
        selector: &'a str,
    },
    /// 读取配置摘要（空间列表、默认空间、容器数、链接数）。
    ReadConfigSummary,
    /// 用目录与密码把容器登记到本机（新设备重新登记/首次登记场景）。
    RegisterContainer {
        /// 容器目录路径。
        directory: &'a Path,
        /// 容器密码（用于解锁读取真实身份）。
        password: &'a str,
    },
    /// 返回本机应用数据库 app.db 的完整路径。
    ConfigPath,
    /// 按文件扩展名猜测 MIME 类型（预览展示用）。
    GuessMime {
        /// 文件路径。
        path: &'a str,
    },
    /// 计算生效的提示级别（可被覆盖值 override 影响）。
    EffectiveHintLevel {
        /// 可选的临时覆盖值（如 CLI 参数）。
        override_value: Option<&'a str>,
    },
    /// 判断某类提示是否应当展示（结合提示状态记录与覆盖值）。
    ShouldShowHint {
        /// 提示类别。
        kind: crate::hints::HintKind,
        /// 可选覆盖值。
        override_value: Option<&'a str>,
    },
    /// 设置提示级别并持久化到 user_setting。
    SetHintLevel {
        /// "full" / "brief" / "off"。
        level: &'a str,
    },
    /// 链接创建第一步：解析目标容器、确定输出路径，产出计划。
    PrepareLink {
        /// 容器选择器。
        target: &'a str,
        /// 可选输出路径。
        output: Option<&'a Path>,
    },
    /// 链接创建第二步：写入链接文件并登记缓存，返回输出路径。
    CommitLink {
        /// 链接计划。
        plan: crate::link::LinkPlan,
    },
    /// 仅收集导入任务清单（不执行），供客户端预展示。
    CollectImport {
        /// 来源路径。
        source: &'a Path,
        /// 可选目标目录。
        destination: Option<&'a str>,
    },
    /// 打包准备（按容器名/选择器），仅确定输出路径并校验不存在。
    PreparePack {
        /// 容器选择器或名称。
        name: &'a str,
        /// 可选输出路径。
        output: Option<&'a str>,
    },
    /// 校验新密码非空（改密前的输入校验）。
    ValidateNewPassword {
        /// 候选新密码。
        password: &'a str,
    },
    /// 创建流程第一步：解析创建选项（位置/空间/名称），产出创建计划。
    PrepareCreate {
        /// 创建选项（空间、名称、目录等）。
        options: crate::workflow::CreateOptions<'a>,
    },
    /// 创建流程第二步：执行容器初始化并登记。
    CommitCreate {
        /// 创建计划。
        plan: crate::workflow::CreatePlan,
        /// 新容器密码。
        password: &'a str,
    },
    /// 解包流程第一步：解析包与目标空间，产出解包计划。
    PrepareUnpack {
        /// 解包选项。
        options: crate::workflow::UnpackOptions<'a>,
    },
    /// 解包流程第二步：验证密码与内容认证后发布并登记容器。
    CommitUnpack {
        /// 解包计划。
        plan: crate::workflow::UnpackPlan,
        /// 包密码。
        password: &'a str,
    },
}

impl ServiceRequest<'_> {
    /// 生成固定请求类型标签，供日志归类而不暴露参数。
    /// 入参：self（&ServiceRequest）为任意请求变体。
    /// 返回值：&'static str，与请求变体对应的固定名称。
    /// 异常：无错误返回。
    /// 注意事项：映射由 IntoStaticStr 派生宏在编译期按变体名自动生成，新增变体无需维护；
    /// 不格式化密码、路径或业务载荷；这只是操作标签，不表示请求已经成功。
    #[cfg(test)]
    fn log_operation(&self) -> &'static str {
        self.into()
    }
}

/// 业务请求的结果。
///
/// 每个变体对应一类请求的成功产物：容器视图、空间列表、预览字节、两阶段计划的
/// 句柄、冲突批次等。客户端按变体类型分发展示。
pub enum ServiceResponse {
    /// 执行身份存活状态查询结果。
    ExecutionStatus(crate::execution::Liveness),
    /// 容器展示视图（创建/解锁/刷新/导入后返回的最新列表）。
    Container(ContainerView),
    /// 容器已锁定（LockContainer 成功）。
    Locked,
    /// 空间列表视图。
    Spaces(Vec<crate::spaces::SpaceView>),
    /// 最近访问容器记录列表。
    Recents(Vec<crate::storage::app::RecentContainer>),
    /// 设置项 JSON 值。
    Setting(serde_json::Value),
    /// 预览内容（稳定状态读取：无并发写时）。
    Preview(Vec<u8>),
    /// 预览内容（不稳定状态：有其他进程持有共享写锁，内容可能随后变化）。
    PreviewUnstable(Vec<u8>),
    /// 导出完成但目标存在并发写入风险（内容已写出，供客户端提示）。
    ExportUnstable,
    /// 通用「已完成」应答（设置、删除、决策提交等）。
    Done,
    /// 底层容器操作的结果。
    Operation(crate::operations::ContainerOperationResult),
    /// 两阶段容器操作的已准备句柄。
    ContainerPrepared(crate::commands::ContainerHandle),
    /// 已准备的导入计划。
    ImportPrepared(crate::commands::ImportPlan),
    /// 导入结果（目标路径与密文名）。
    Imported(crate::commands::ImportResult),
    /// 已准备的打包计划。
    ContainerPackPrepared(crate::commands::PackPlan),
    /// 打包结果（文件数、大小等）。
    ContainerPacked(crate::commands::PackResult),
    /// 容器解析结果（ID/名称/目录/链接）。
    Resolved(crate::config::ResolvedVeil),
    /// 配置摘要。
    ConfigSummary(crate::config::ConfigSummary),
    /// 生效的提示级别。
    EffectiveHintLevel(crate::config::HintLevel),
    /// 是否应展示某提示。
    ShowHint(bool),
    /// 提示级别设置结果。
    HintLevelSet(crate::config::HintLevel),
    /// 本机应用数据库路径。
    ConfigPath(PathBuf),
    /// 猜测出的 MIME 类型（不支持时 None）。
    Mime(Option<String>),
    /// 创建流程准备产物。
    CreatePrepared(crate::workflow::CreatePlan),
    /// 创建完成的容器信息。
    Created(crate::workflow::CreatedContainer),
    /// 解包流程准备产物。
    UnpackPrepared(crate::workflow::UnpackPlan),
    /// 解包完成并登记的容器信息。
    Unpacked(crate::workflow::UnpackedContainer),
    /// 链接创建计划。
    LinkPrepared(crate::link::LinkPlan),
    /// 链接文件输出路径（创建成功）。
    LinkCreated(PathBuf),
    /// 导入任务清单（仅收集不执行）。
    ImportFiles(Vec<crate::veil_ops::AddFileSpec>),
    /// 待决策的冲突批次；None 表示当前没有待决策冲突（任务可能已结束）。
    ImportConflicts(Option<crate::import_pipeline::ConflictBatch>),
    /// 打包输出路径（准备成功）。
    PackPrepared(PathBuf),
    /// 新密码校验通过。
    PasswordValid,
}

impl VeilService {
    /// 同步兼容入口。具体功能负责执行身份、传输和诊断，返回值按原枚举包装。
    pub fn execute(&self, request: ServiceRequest<'_>) -> Result<ServiceResponse, ServiceError> {
        use ServiceRequest as R;
        use ServiceResponse as S;
        Ok(match request {
            R::ListRecents => S::Recents(container::recent::execute(self)?),
            R::ListSpaces => S::Spaces(space::list::execute(self)?),
            R::CreateSpace { name, path } => {
                S::Spaces(space::create::execute(self, &name, path.as_deref())?)
            }
            R::GetUserSetting { key } => S::Setting(settings::get::execute(self, key)?),
            R::SetUserSetting { key, value } => {
                settings::set::execute(self, key, value)?;
                S::Done
            }
            R::GetSystemSetting { key } => S::Setting(settings::system::execute(self, key)?),
            R::RenameSpace { id, name } => {
                space::rename::execute(self, id, name)?;
                S::Done
            }
            R::SetDefaultSpace { id } => {
                space::set_default::execute(self, id)?;
                S::Done
            }
            R::DeleteSpace { id } => S::Spaces(space::delete::execute(self, &id)?),
            R::DeleteSpaceRecord { id } => S::Spaces(space::delete_record::execute(self, &id)?),
            R::DeleteContainer { id } => S::Spaces(container::delete::execute(self, &id)?),
            R::UnregisterContainer { id } => {
                container::unregister::execute(self, id)?;
                S::Done
            }
            R::MoveContainer {
                id,
                target_space,
                password,
            } => {
                container::copy::execute(self, id, target_space, password)?;
                S::Done
            }
            R::CheckExecution {
                owner,
                endpoint,
                timeout,
            } => S::ExecutionStatus(crate::execution::check(self, owner, endpoint, timeout)?),
            R::CreateContainer {
                parent,
                name,
                password,
            } => S::Container(container::create::in_parent(self, parent, name, password)?),
            R::OpenContainer { path, password } => {
                S::Container(container::open::execute(self, path, password)?)
            }
            R::RefreshContainer => S::Container(container::refresh::execute(self)?),
            R::LockContainer => {
                container::lock::execute(self)?;
                S::Locked
            }
            R::CreateInSpace {
                space,
                name,
                password,
            } => S::Container(container::create::execute(self, space, name, password)?),
            R::ImportSessionFiles { sources, directory } => {
                S::Container(file::import::execute(self, sources, directory)?)
            }
            R::StreamSessionImport { sources, directory } => {
                S::Container(file::import::stream(self, sources, directory)?)
            }
            R::CreateSessionDirectory { directory, name } => {
                S::Container(file::create_directory::execute(self, &directory, &name)?)
            }
            R::PollSessionImportConflicts => {
                S::ImportConflicts(transfer::conflicts::execute(self, Direction::Import)?)
            }
            R::PollSessionExportConflicts => {
                S::ImportConflicts(transfer::conflicts::execute(self, Direction::Export)?)
            }
            R::ResolveSessionImportConflicts { id, resolutions } => {
                transfer::resolve_conflicts::execute(self, Direction::Import, &id, resolutions)?;
                S::Done
            }
            R::ResolveSessionExportConflicts { id, resolutions } => {
                transfer::resolve_conflicts::execute(self, Direction::Export, &id, resolutions)?;
                S::Done
            }
            R::PreviewSessionFile { name } => match file::preview::memory(self, &name)? {
                (bytes, true) => S::PreviewUnstable(bytes),
                (bytes, false) => S::Preview(bytes),
            },
            R::ExportSessionFile { name, destination } => {
                if file::export::execute(self, &name, &destination)? {
                    S::ExportUnstable
                } else {
                    S::Done
                }
            }
            R::StreamSessionExport { names, destination } => {
                file::export::stream(self, names, destination)?;
                S::Done
            }
            R::ExportSessionPackage { destination } => {
                package::pack::execute(self, destination)?;
                S::Done
            }
            R::ImportPackageInSpace {
                path,
                space,
                password,
            } => S::Container(package::unpack::execute(self, path, space, password)?),
            R::RemoveSessionPath { name } => S::Container(file::delete::execute(self, &name)?),
            R::OperateContainer {
                directory,
                veil_id,
                operation,
            } => S::Operation(self.run("OperateContainer", || {
                let _locks = crate::session::space_lock_for_container(veil_id)?;
                Ok(crate::operations::execute(
                    &VeilManager::for_veil(directory.into(), veil_id),
                    operation,
                )?)
            })?),
            R::OperatePrepared {
                container,
                operation,
            } => S::Operation(self.run("OperatePrepared", || {
                let _locks = crate::session::space_lock_for_container(container.id())?;
                Ok(crate::operations::execute(&container.manager(), operation)?)
            })?),
            R::PrepareContainer { selector } => {
                S::ContainerPrepared(self.run("PrepareContainer", || {
                    Ok(container::resolve::prepare_container(selector)?)
                })?)
            }
            R::PrepareImport {
                selector,
                source,
                destination,
            } => S::ImportPrepared(self.run("PrepareImport", || {
                file::import::prepare_import(selector, source, destination)
            })?),
            R::CommitImport { plan, password } => {
                S::Imported(file::import::commit_plan(self, plan, password)?)
            }
            R::PrepareContainerPack { selector, output } => {
                S::ContainerPackPrepared(self.run("PrepareContainerPack", || {
                    package::pack::prepare_pack(selector, output)
                })?)
            }
            R::CommitContainerPack { plan, password } => {
                S::ContainerPacked(package::pack::commit_plan(self, plan, password)?)
            }
            R::ResolveContainer { selector } => {
                S::Resolved(container::resolve::execute(self, selector)?)
            }
            R::ReadConfigSummary => S::ConfigSummary(settings::summary::execute(self)?),
            R::RegisterContainer {
                directory,
                password,
            } => {
                container::register::execute(self, directory, password)?;
                S::Done
            }
            R::ConfigPath => S::ConfigPath(settings::path::execute(self)?),
            R::GuessMime { path } => S::Mime(veil_core::mime::guess_mime(path)),
            R::EffectiveHintLevel { override_value } => {
                S::EffectiveHintLevel(settings::hint_level::get(self, override_value)?)
            }
            R::ShouldShowHint {
                kind,
                override_value,
            } => S::ShowHint(settings::should_show_hint::execute(
                self,
                kind,
                override_value,
            )?),
            R::SetHintLevel { level } => S::HintLevelSet(settings::hint_level::set(self, level)?),
            R::PrepareLink { target, output } => {
                S::LinkPrepared(self.run("PrepareLink", || {
                    Ok(link::create::prepare_link(target, output)?)
                })?)
            }
            R::CommitLink { plan } => S::LinkCreated(link::create::commit_plan(self, plan)?),
            R::CollectImport {
                source,
                destination,
            } => S::ImportFiles(self.run("CollectImport", || {
                Ok(file::import::collect_add_specs(source, destination)?)
            })?),
            R::PreparePack { name, output } => S::PackPrepared(
                self.run("PreparePack", || package::pack::output_path(name, output))?,
            ),
            R::ValidateNewPassword { password } => {
                container::validate_password::execute(self, password)?;
                S::PasswordValid
            }
            R::PrepareCreate { options } => S::CreatePrepared(self.run("PrepareCreate", || {
                Ok(container::create::prepare_create(options)?)
            })?),
            R::CommitCreate { plan, password } => {
                S::Created(container::create::commit_plan(self, plan, password)?)
            }
            R::PrepareUnpack { options } => S::UnpackPrepared(self.run("PrepareUnpack", || {
                Ok(package::unpack::prepare_unpack(options)?)
            })?),
            R::CommitUnpack { plan, password } => {
                S::Unpacked(package::unpack::commit_plan(self, plan, password)?)
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    /// 验证派生的日志标签与变体名一致：无字段、带字段、带密码字段的变体都只输出名称。
    /// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
    /// 返回值：无；正常执行至末尾表示本场景通过。
    /// 异常：断言失败 panic 使测试失败，不作为生产错误返回。
    /// 注意事项：标签映射由 IntoStaticStr 编译期生成，本测试防止派生行为意外变化。
    fn log_operation_labels_match_variant_names() {
        assert_eq!(ServiceRequest::ListSpaces.log_operation(), "ListSpaces");
        assert_eq!(
            ServiceRequest::GuessMime { path: "a/b.txt" }.log_operation(),
            "GuessMime"
        );
        assert_eq!(
            ServiceRequest::OpenContainer {
                path: "/tmp/veil".into(),
                password: "secret".into(),
            }
            .log_operation(),
            "OpenContainer"
        );
    }

    /// 在测试断言中取出容器视图响应，简化创建/刷新调用。
    /// 入参：response（ServiceResponse）为按值消费的服务结果。
    /// 返回值：Container变体中的ContainerView。
    /// 异常：其他变体直接panic，表示测试预期与协议不符。
    /// 注意事项：仅测试，不提供生产容错转换。
    fn container(response: ServiceResponse) -> ContainerView {
        match response {
            ServiceResponse::Container(view) => view,
            _ => panic!("预期返回容器"),
        }
    }

    #[test]
    /// 验证请求层把并发版本冲突作为可识别业务结果传回调用方。
    /// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
    /// 返回值：无；正常执行至末尾表示本场景通过。
    /// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
    /// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
    fn requests_preserve_version_conflicts() {
        use crate::operations::{ContainerOperation as Op, ContainerOperationResult as Out};
        use crate::veil_ops::AddFileSpec;
        #[cfg(debug_assertions)]
        veil_core::kdf::enable_fast_test_kdf();
        let root = tempfile::TempDir::new().unwrap();
        let service = VeilService::default();
        let created = container(
            service
                .execute(ServiceRequest::CreateContainer {
                    parent: root.path().display().to_string(),
                    name: "test".into(),
                    password: "password".into(),
                })
                .unwrap(),
        );
        let dir = Path::new(&created.path);
        let source = root.path().join("source.txt");
        std::fs::write(&source, b"one").unwrap();
        let run = |operation| {
            service.execute(ServiceRequest::OperateContainer {
                directory: dir,
                veil_id: &created.id,
                operation,
            })
        };
        let files = [AddFileSpec::new(&source, "source.txt")];
        assert!(matches!(
            run(Op::AddFiles {
                files: &files,
                password: "password"
            }),
            Ok(ServiceResponse::Operation(Out::Added(_)))
        ));
        let output = root.path().join("export.txt");
        let version = match run(Op::ExtractFileWithVersion {
            name: "source.txt",
            output: &output,
            password: "password",
        })
        .unwrap()
        {
            ServiceResponse::Operation(Out::Version(version)) => version,
            _ => panic!("预期返回版本快照"),
        };
        std::fs::write(&source, b"two").unwrap();
        run(Op::AddFiles {
            files: &files,
            password: "password",
        })
        .unwrap();
        let stale = [AddFileSpec::new(&source, "source.txt").with_base_version(version)];
        assert!(matches!(
            run(Op::AddFiles {
                files: &stale,
                password: "password"
            }),
            Err(ServiceError::Core(
                veil_core::error::VeilError::VersionConflict(_)
            ))
        ));
        let package = root.path().join("existing.veil");
        std::fs::write(&package, b"existing").unwrap();
        assert!(
            run(Op::Pack {
                output: &package,
                password: "password"
            })
            .is_err()
        );
        assert_eq!(std::fs::read(package).unwrap(), b"existing");
    }
}
