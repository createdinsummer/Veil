//! 创建容器。支持指定空间创建并打开、父目录创建，以及终端先准备再提交。创建后的打开失败不会撤销登记。

use crate::config::AppConfig;
use crate::lifecycle::{self, CreationError};
use crate::spaces::ensure_space_available;
use crate::work::WorkType;
use crate::workflow::{WorkflowError, default_link_path, directory_is_empty};
use crate::{
    ContainerView,
    session::{Session, container_view},
    veil_ops::VeilManager,
};
use crate::{ServiceError, VeilService};
use std::path::{Path, PathBuf};
use veil_core::error::VeilError;
use veil_core::metadata::generate_veil_id;
pub use veil_protocol::command::CreatedContainer;
use zeroize::Zeroizing;

/// 先锁定目标空间，再创建并打开。失败时保留已登记的容器。
pub fn execute(
    service: &VeilService,
    space: String,
    name: String,
    password: String,
) -> std::result::Result<ContainerView, ServiceError> {
    service.run("CreateInSpace", || {
        veil_core::logging::remember_sensitive(&password);
        let _space_lock = VeilService::space_lock_for_selector(&space)?;
        let password = Zeroizing::new(password);
        let created = create_container(&space, &name, password.as_str())?;
        service.open(
            created.directory.to_string_lossy().into_owned(),
            password.to_string(),
        )
    })
}

/// 旧 Rust 入口按父目录创建并发布新会话，失败可能留下目录。
pub(crate) fn in_parent(
    service: &VeilService,
    parent: String,
    name: String,
    password: String,
) -> std::result::Result<ContainerView, ServiceError> {
    service.run("CreateContainer", || {
        veil_core::logging::remember_sensitive(&password);
        service.create(parent, name, password)
    })
}

use crate::session::{Plan, invalid_plan};
use veil_protocol::command::CreateView;
/// 校验输入并保存一次性计划。仅将展示字段和令牌交给客户端，准备失败保留旧计划。
pub fn prepare(
    service: &VeilService,
    options: CreateOptions<'_>,
) -> std::result::Result<CreateView, ServiceError> {
    service.run("PrepareCreate", || {
        let plan = prepare_create(options)?;
        let id = crate::storage::id();
        let data = CreateView {
            id: id.clone(),
            directory: plan.directory().into(),
            portable_mode: plan.portable_mode(),
        };
        service.remember(id, Plan::Create(plan), data)
    })
}

/// 核对本实例的令牌和类型后取走计划。提交失败也不得重放，需先核对落盘状态。
pub fn commit(
    service: &VeilService,
    id: &str,
    password: &str,
) -> std::result::Result<CreatedContainer, ServiceError> {
    let Plan::Create(plan) = service.take_plan(id, |p| matches!(p, Plan::Create(_)))? else {
        return Err(invalid_plan());
    };
    commit_plan(service, plan, password)
}

/// 执行已取出的计划，提交前重新检查目标状态。兼容入口复用相同的写入边界。
pub(crate) fn commit_plan(
    service: &VeilService,
    plan: CreatePlan,
    password: &str,
) -> std::result::Result<CreatedContainer, ServiceError> {
    service.run("CommitCreate", || {
        veil_core::logging::remember_sensitive(password);
        Ok(commit_create(plan, password)?)
    })
}

/// 创建容器使用的原始参数。
///
/// 字段保留调用方输入，路径规范化、工作区解析和目标目录计算由 prepare_create 完成，
/// 因此本结构本身不表示请求已经通过校验。
pub struct CreateOptions<'a> {
    /// 用户输入的容器名或 .veil-link 链接路径；不能为空。
    pub target: &'a str,
    /// 可选的链接输出路径；省略时沿用目标链接或自动生成默认路径。
    pub link_output: Option<&'a str>,
    /// 可选工作区名称；不能与 work_root 同时指定。
    pub work_name: Option<&'a str>,
    /// 可选工作区根目录；由配置层按规则解析。
    pub work_root: Option<&'a Path>,
    /// 是否创建只容纳一个容器的专属工作区；开启时必须提供 work_root。
    pub dedicated: bool,
    /// 是否强制启用便携模式；不能与工作区名称或路径选项组合。
    pub portable: bool,
}

/// 经服务层准备的创建计划，字段不能由调用方修改。
///
/// 保存配置快照、稳定容器 ID、展示名、工作区和输出路径。提交前仍会重新检查路径，因为
/// 用户确认期间磁盘内容可能变化。
pub struct CreatePlan {
    /// 保存容器和工作区登记信息的应用配置快照。
    config: AppConfig,
    /// 新容器的稳定身份标识，也用作容器目录名。
    veil_id: String,
    /// 用户在容器列表中看到的名称。
    name: String,
    /// 指向容器的链接文件输出路径。
    link_path: PathBuf,
    /// 容器所属工作区的根目录。
    work_root: PathBuf,
    /// 由工作区根目录和稳定 ID 组合得到的容器目录。
    directory: PathBuf,
    /// 工作区是否只能容纳当前这个容器。
    dedicated: bool,
    /// 根据显式选项或卷属性推导的便携标志；当前提交函数不据此改变工作区路径。
    portable_mode: bool,
}

impl CreatePlan {
    /// 借用创建计划的实际容器目标位置，供界面显示。
    /// 入参：self（&CreatePlan）为准备完成的计划。
    /// 返回值：与计划同寿命的 &Path。
    /// 异常：无错误返回。
    /// 注意事项：不创建或再次检查目录；计划准备后的外部状态可能变化。
    pub fn directory(&self) -> &Path {
        &self.directory
    }
    /// 读取创建计划推导出的便携模式标志。
    /// 入参：self（&CreatePlan）为创建计划。
    /// 返回值：bool，显式便携选项或链接位置卷被判断为外置卷时为 true。
    /// 异常：无错误返回。
    /// 注意事项：当前提交代码不根据该标志改变创建目录；空间位置仍由配置选择结果决定。
    pub fn portable_mode(&self) -> bool {
        self.portable_mode
    }
}

/// 在选定空间创建新身份容器并生成本机链接入口。
/// 入参：space（&str）为唯一空间 ID/名称；name（&str）须非空白、不超过100字符、无路径分隔符和控制字符；password（&str）为非空容器密码。
/// 返回值：成功返回 CreatedContainer，含名称、链接路径、容器目录。
/// 异常：名称无效为 InvalidName；空间、密码、链接、初始化或登记失败返回 WorkflowError。
/// 注意事项：链接放在配置目录的 links 下并随机命名；创建跨文件与应用库，初始化成功后的后续失败可能保留容器。
pub(crate) fn create_container(
    space: &str,
    name: &str,
    password: &str,
) -> Result<CreatedContainer, WorkflowError> {
    if name.trim().is_empty()
        || name.chars().count() > 100
        || name.contains(['/', '\\'])
        || name.chars().any(char::is_control)
    {
        return Err(WorkflowError::InvalidName);
    }
    ensure_space_available(space)?;
    // link：随机命名的 .veil-link 输出路径（links 目录下）。
    let link = AppConfig::config_path()?
        .parent()
        .unwrap()
        .join("links")
        .join(format!("{}.veil-link", crate::storage::id()));
    // 创建计划：目标名称、链接输出、所属空间；由计划生成新容器 ID 并确认目标不存在。
    let plan = prepare_create(CreateOptions {
        target: name,
        link_output: link.to_str(),
        work_name: Some(space),
        work_root: None,
        dedicated: false,
        portable: false,
    })?;
    // 提交创建：初始化容器库、写密文与链接、登记到空间。
    commit_create(plan, password)
}

/// 复核创建的链接路径、专属工作区、目标容器目录和本机 ID 登记。
/// 入参：plan（&CreatePlan）为待提交计划。
/// 返回值：各项检查通过返回 Ok(())。
/// 异常：链接扩展名错误/已占用、专属目录非空、容器目录占用、ID 冲突或底层查询/I/O 失败返回 WorkflowError。
/// 注意事项：此处不预留路径；后续还需原子 create_dir/create_new。ensure_veil_id_available 可能打开/初始化应用库，不能承诺绝对无副作用。
fn check_create_paths(plan: &CreatePlan) -> Result<(), WorkflowError> {
    if plan.link_path.extension().and_then(|v| v.to_str()) != Some("veil-link") {
        return Err(WorkflowError::InvalidLinkExtension(plan.link_path.clone()));
    }
    if plan.link_path.exists() {
        return Err(WorkflowError::LinkExists(plan.link_path.clone()));
    }
    if plan.dedicated && plan.work_root.exists() && !directory_is_empty(&plan.work_root)? {
        return Err(WorkflowError::DedicatedNotEmpty(plan.work_root.clone()));
    }
    if plan.directory.exists() {
        return Err(WorkflowError::ContainerExists(plan.directory.clone()));
    }
    plan.config.ensure_veil_id_available(&plan.veil_id)?;
    Ok(())
}

/// 把入口选项解析为可展示的创建计划，为后续初始化确定身份与路径。
/// 入参：options（CreateOptions）含 target 名称/链接、可选 link_output、work_name 或 work_root、dedicated、portable；工作区名称与路径互斥，专属必须给路径，便携不能搭配工作区选项。
/// 返回值：返回含新 UUID、名称、链接、工作区、目录和便携标志的 CreatePlan。
/// 异常：选项冲突、空白名称、扩展名/路径占用、工作区/卷查询或配置失败返回 WorkflowError。
/// 注意事项：不创建容器数据库或链接；配置加载和工作区选择可能创建应用库、默认空间或登记，因此不是纯只读。通用入口仅检查名称非空白，不采用 spaces 的100字符校验。
pub(crate) fn prepare_create(options: CreateOptions<'_>) -> Result<CreatePlan, WorkflowError> {
    // 工作区名称和路径定义了两种不同的选择方式，先拒绝同时传入的冲突组合。
    if options.work_name.is_some() && options.work_root.is_some() {
        return Err(WorkflowError::ConflictingWorkOptions);
    }
    if options.dedicated && options.work_root.is_none() {
        return Err(WorkflowError::DedicatedRequiresPath);
    }
    if options.portable && (options.work_name.is_some() || options.work_root.is_some()) {
        return Err(WorkflowError::PortableConflictsWork);
    }
    // 将用户目标解释为容器名或链接路径，供后续推导展示名称和默认链接位置。
    let target = Path::new(options.target);
    let name = if target.extension().and_then(|v| v.to_str()) == Some("veil-link") {
        target
            .file_stem()
            .and_then(|v| v.to_str())
            .ok_or(WorkflowError::InvalidLinkName)?
            .to_owned()
    } else if target.parent().is_some_and(|p| !p.as_os_str().is_empty()) {
        target
            .file_name()
            .and_then(|v| v.to_str())
            .ok_or(WorkflowError::InvalidName)?
            .to_owned()
    } else {
        options.target.to_owned()
    };
    if name.trim().is_empty() {
        return Err(WorkflowError::InvalidName);
    }
    // 输出路径优先级：显式链接路径、输入中已包含的链接路径、自动生成的默认路径。
    let link_path = if let Some(link) = options.link_output {
        PathBuf::from(link)
    } else if target.extension().and_then(|v| v.to_str()) == Some("veil-link") {
        target.to_path_buf()
    } else {
        default_link_path(&name)
    };
    if link_path.extension().and_then(|v| v.to_str()) != Some("veil-link") {
        return Err(WorkflowError::InvalidLinkExtension(link_path));
    }
    if link_path.exists() {
        return Err(WorkflowError::LinkExists(link_path));
    }
    // 为卷检测计算绝对链接目录；计划仍保存原 link_path，creation_work 的位置参数当前不决定工作区。
    let absolute = if link_path.is_absolute() {
        link_path.clone()
    } else {
        std::env::current_dir()?.join(&link_path)
    };
    let link_dir = absolute.parent().unwrap_or_else(|| Path::new("."));
    let (config, work) = AppConfig::creation_work(
        link_dir,
        options.work_name,
        options.work_root,
        options.dedicated,
    )?;
    let work_root = config.resolve_work_root(&work)?;
    // 未显式指定时，根据链接所在卷是否为外置卷自动选择便携规则。
    let portable_mode =
        options.portable || veil_core::volume::volume_for_path(link_dir)?.if_out_volume;
    let veil_id = generate_veil_id();
    let directory = work_root.join(&veil_id);
    let plan = CreatePlan {
        config,
        veil_id,
        name,
        link_path,
        work_root,
        directory,
        dedicated: matches!(work.work_type, WorkType::Dedicated),
        portable_mode,
    };
    check_create_paths(&plan)?;
    Ok(plan)
}

/// 提交创建计划，初始化全新加密数据库并登记入口。
/// 入参：plan（CreatePlan）被消费；password（&str）为新容器非空密码。
/// 返回值：全部创建及登记成功返回 CreatedContainer。
/// 异常：空密码、准备后路径变化、初始化、登记、链接或 I/O 失败返回 WorkflowError。
/// 注意事项：依赖生命周期层处理部分失败；初始化成功后登记失败保留数据。该入口不因 portable_mode 标志另选存储位置。
pub(crate) fn commit_create(
    plan: CreatePlan,
    password: &str,
) -> Result<CreatedContainer, WorkflowError> {
    commit_create_with_initializer(plan, password, |directory, id, name, password| {
        crate::veil_ops::VeilManager::for_veil(directory.into(), id)
            .init_veil_with_id(id, name, password)
    })
}

/// 复用创建的目录占位和登记流程，并允许调用方提供实际初始化方式。
/// 入参：plan 为消费的 CreatePlan；password 为非空密码；initialize 为 FnOnce(&Path, &str, &str, &str) -> `Result<MetaData, VeilError>`，依次收到已占位目录、ID、名称、密码。
/// 返回值：初始化和登记成功返回 CreatedContainer。
/// 异常：参数/路径冲突、回调错误、登记或链接失败映射为 WorkflowError。
/// 注意事项：回调应只初始化已占位目录并返回可信同身份元数据。回调返回 Err 时生命周期层可能递归删除该目录，即使回调已写入部分有效数据；返回 Ok 后才进入保留数据策略。
pub(crate) fn commit_create_with_initializer(
    mut plan: CreatePlan,
    password: &str,
    initialize: impl FnOnce(&Path, &str, &str, &str) -> Result<veil_core::metadata::MetaData, VeilError>,
) -> Result<CreatedContainer, WorkflowError> {
    if password.is_empty() {
        return Err(WorkflowError::PasswordEmpty);
    }
    check_create_paths(&plan)?;
    let existed = plan.work_root.exists();
    lifecycle::create_registered_container(
        &mut plan.config,
        &plan.directory,
        &plan.veil_id,
        &plan.name,
        password,
        &plan.work_root,
        existed,
        &plan.link_path,
        initialize,
    )
    .map_err(|error| match error {
        CreationError::ContainerExists(path) => WorkflowError::ContainerExists(path),
        CreationError::LinkExists(path) => WorkflowError::LinkExists(path),
        CreationError::Initialize(source) => WorkflowError::CreateFailed {
            directory: plan.directory.clone(),
            source,
        },
        CreationError::Link(source) => WorkflowError::LinkRegistrationFailed {
            path: plan.link_path.clone(),
            source: VeilError::WorkError(format!(
                "{source}；容器保留在 {}",
                plan.directory.display()
            )),
        },
        CreationError::RegisterInitialized { directory, source } => {
            WorkflowError::CreateFailed { directory, source }
        }
        CreationError::Register(source) => WorkflowError::Core(source),
    })?;
    Ok(CreatedContainer {
        name: plan.name,
        link_path: plan.link_path,
        directory: plan.directory,
    })
}

impl VeilService {
    /// 在现有父目录下创建新身份容器、登记到空间并切换主会话。
    /// 入参：parent（String）为已存在目录；name（String）trim后须1至100字符；password（String）为非空密码，转入Zeroizing并在成功时留存Session。
    /// 返回值：成功返回新容器ContainerView。
    /// 异常：参数无效、父目录解析/目录创建、容器初始化/登记/生命周期或状态锁失败返回ServiceError；初始化错误带残留path。
    /// 注意事项：持串行和会话Mutex完成磁盘/数据库流程，其他会话访问可能等待。目录创建后不自动清理所有失败；路径快照、生命周期句柄、Session分步更新，状态锁失败可部分完成，不保证原会话绝无变化。
    fn create(
        &self,
        parent: String,
        name: String,
        password: String,
    ) -> Result<ContainerView, ServiceError> {
        let _session_change = self
            .serial
            .lock()
            .map_err(|_| ServiceError::StateUnavailable)?;
        let password = Zeroizing::new(password);
        let name = name.trim();
        if name.is_empty() || name.chars().count() > 100 {
            return Err(ServiceError::InvalidInput(
                "请输入 1 至 100 个字符的容器名称",
            ));
        }
        if password.is_empty() {
            return Err(ServiceError::InvalidInput("密码不能为空"));
        }
        let parent = PathBuf::from(parent);
        if !parent.is_dir() {
            return Err(ServiceError::InvalidInput("请选择存在的存储位置"));
        }
        let parent = std::fs::canonicalize(parent).map_err(|source| ServiceError::Io {
            operation: "无法访问保存位置",
            source,
        })?;
        let id = generate_veil_id();
        let _container_lock =
            crate::storage::app::AppStore::global()?.acquire_container_shared_lock(&id)?;
        let path = parent.join(&id);
        let mut session = self
            .session
            .lock()
            .map_err(|_| ServiceError::StateUnavailable)?;
        std::fs::create_dir(&path).map_err(|source| ServiceError::Io {
            operation: "无法创建容器目录",
            source,
        })?;
        let manager = VeilManager::for_veil(path.clone(), id.clone());
        let metadata = manager
            .init_veil_with_id(&id, name, password.as_str())
            .map_err(|source| ServiceError::CreateFailed {
                path: path.clone(),
                source,
            })?;
        crate::config::AppConfig::load()?.register_directory(
            &path,
            &metadata.veil_id,
            &metadata.veil_name,
            &metadata.created_at,
        )?;
        let container_locks = Self::space_lock_for_container(&metadata.veil_id)?;
        let view = container_view(&path, &metadata);
        *self
            .directory
            .write()
            .map_err(|_| ServiceError::StateUnavailable)? = Some(path.clone());
        if let Some(previous) = session.as_ref() {
            veil_core::database::invalidate(&previous.path.join(veil_core::database::CONTAINER_DB));
        }
        *self
            .lifecycle_locks
            .lock()
            .map_err(|_| ServiceError::StateUnavailable)? = container_locks;
        *session = Some(Session {
            path,
            veil_id: id,
            password,
        });
        self.garbage.schedule();
        Ok(view)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ServiceError, ServiceRequest, ServiceResponse, VeilService};

    #[test]
    /// 验证创建计划会校验专用空间目录，并在实际提交前重新检查目标条件。
    /// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
    /// 返回值：无；正常执行至末尾表示本场景通过。
    /// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
    /// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
    fn create_requests_validate_and_recheck_dedicated_directory() {
        let temporary = tempfile::TempDir::new().unwrap();
        let work = temporary.path().join("dedicated");
        std::fs::create_dir(&work).unwrap();
        let link = temporary.path().join("test.veil-link");
        let link_text = link.to_str().unwrap();
        let service = VeilService::default();
        let options = || CreateOptions {
            target: "test",
            link_output: Some(link_text),
            work_name: None,
            work_root: Some(&work),
            dedicated: true,
            portable: false,
        };
        let plan = match service
            .execute(ServiceRequest::PrepareCreate { options: options() })
            .unwrap()
        {
            ServiceResponse::CreatePrepared(plan) => plan,
            _ => panic!("预期返回创建计划"),
        };
        std::fs::write(work.join("existing"), b"keep").unwrap();
        match service.execute(ServiceRequest::CommitCreate {
            plan,
            password: "password",
        }) {
            Err(ServiceError::Workflow(WorkflowError::DedicatedNotEmpty(path))) => {
                assert_eq!(path.canonicalize().unwrap(), work.canonicalize().unwrap())
            }
            Err(error) => panic!("错误类型不符：{error:?}"),
            Ok(_) => panic!("非空专属工作区不应允许创建"),
        }
        assert_eq!(std::fs::read(work.join("existing")).unwrap(), b"keep");
        assert!(!link.exists());
        assert!(matches!(
            service.execute(ServiceRequest::PrepareCreate { options: options() }),
            Err(ServiceError::Workflow(WorkflowError::DedicatedNotEmpty(_)))
        ));
        std::fs::remove_file(work.join("existing")).unwrap();
        let plan = match service
            .execute(ServiceRequest::PrepareCreate { options: options() })
            .unwrap()
        {
            ServiceResponse::CreatePrepared(plan) => plan,
            _ => panic!("预期返回创建计划"),
        };
        std::fs::write(&link, b"keep link").unwrap();
        assert!(
            matches!(service.execute(ServiceRequest::CommitCreate { plan, password: "password" }), Err(ServiceError::Workflow(WorkflowError::LinkExists(path))) if path == link)
        );
        assert_eq!(std::fs::read(&link).unwrap(), b"keep link");
    }
}

use crate::error::Result as CoreResult;
use crate::metadata::MetaData;
use crate::storage::container::ContainerDb;

impl VeilManager {
    /// 为新空容器生成随机身份并初始化加密数据库。
    /// 入参：name（&str）为展示名；password（&str）为非空密码；目录来自 self。
    /// 返回值：新 MetaData，含容器身份、空文件树和活动数据密钥。
    /// 异常：参数、目标库占用、密码/格式/初始化/数据库/I/O 错误返回 VeilError。
    /// 注意事项：生成的新 ID 若与已绑定 expected_veil_id 不同会被拒绝；仅创建容器数据，不在这里生成链接或应用库登记，返回含解密密钥须保密。
    pub fn init_veil(&self, name: &str, password: &str) -> CoreResult<MetaData> {
        self.init_veil_with_id(&crate::metadata::generate_veil_id(), name, password)
    }
    /// 按指定稳定身份初始化新的加密容器数据。
    /// 入参：identity（&str）为合法容器 UUID，有预期身份时须相同；name（&str）为非空白展示名；password（&str）为非空数据库密码。
    /// 返回值：创建成功返回含密钥的 MetaData。
    /// 异常：预期身份不符为 VeilIdConflict；其余创建/参数/数据库/文件错误传播。
    /// 注意事项：不是按旧ID恢复旧内容；生成新的空数据与密钥。目标已存在加密库不可覆盖，失败可能留下目录或库文件。
    pub fn init_veil_with_id(
        &self,
        identity: &str,
        name: &str,
        password: &str,
    ) -> CoreResult<MetaData> {
        if self
            .expected_veil_id
            .as_deref()
            .is_some_and(|e| e != identity)
        {
            return Err(VeilError::VeilIdConflict("初始化身份不一致".into()));
        }
        ContainerDb::create(&self.veil_dir, identity, name, password)?.metadata()
    }
}

#[cfg(test)]
mod session_tests {
    use super::*;
    use crate::{ServiceRequest, ServiceResponse};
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
    /// 验证 在测试容器上创建并取得生命周期锁，再打开会话供后续锁语义断言。
    /// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
    /// 返回值：无；正常执行至末尾表示本场景通过。
    /// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
    /// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
    fn create_lock_and_open_container() {
        #[cfg(debug_assertions)]
        veil_core::kdf::enable_fast_test_kdf();
        let root = tempfile::TempDir::new().unwrap();
        let app = VeilService::default();
        let created = container(
            app.execute(ServiceRequest::CreateContainer {
                parent: root.path().display().to_string(),
                name: "我的容器".into(),
                password: "password".into(),
            })
            .unwrap(),
        );
        assert_eq!(created.name, "我的容器");
        assert!(Path::new(&created.path).join("veil.db").exists());
        assert_eq!(
            container(app.execute(ServiceRequest::RefreshContainer).unwrap()).id,
            created.id
        );
        let source = root.path().join("example.txt");
        std::fs::write(&source, b"example").unwrap();
        VeilManager::new(PathBuf::from(&created.path))
            .add_file(&source, "password")
            .unwrap();
        let refreshed = container(app.execute(ServiceRequest::RefreshContainer).unwrap());
        assert_eq!(refreshed.files.len(), 1);
        assert_eq!(refreshed.files[0].name, "example.txt");
        assert_eq!(refreshed.files[0].version, 1);
        assert!(matches!(
            app.execute(ServiceRequest::LockContainer),
            Ok(ServiceResponse::Locked)
        ));
        assert!(matches!(
            app.execute(ServiceRequest::RefreshContainer),
            Err(ServiceError::NotOpen)
        ));
        assert!(
            app.execute(ServiceRequest::OpenContainer {
                path: created.path.clone(),
                password: "wrong".into()
            })
            .is_err()
        );
        let opened = container(
            app.execute(ServiceRequest::OpenContainer {
                path: created.path,
                password: "password".into(),
            })
            .unwrap(),
        );
        assert_eq!(opened.id, created.id);
    }
}
