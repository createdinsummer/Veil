//! 还原包到空间。先认证、清理暂存区租约、发布并登记，图形端随后打开，终端只返回摘要。

use crate::ContainerView;
use crate::work::WorkType;
use crate::workflow::{WorkflowError, default_link_path, directory_is_empty};
use crate::{ServiceError, VeilService};
use crate::{
    config::AppConfig,
    metadata::MetaData,
    storage::{container::ContainerDb, invalid},
    veil_ops::VeilManager,
};
use std::path::{Path, PathBuf};
use veil_core::protocol::Operation;
use veil_core::{database::CONTAINER_DB, veil_package::VeilUnpacker as RawUnpacker};
pub use veil_protocol::command::UnpackedContainer;
use zeroize::Zeroizing;

/// 空间选择在持锁期间复核。已发布目录和登记不会因打开失败而回滚。
pub fn execute(
    service: &VeilService,
    path: String,
    space: String,
    password: String,
) -> Result<ContainerView, ServiceError> {
    service.trace("ImportPackageInSpace", true, || {
        veil_core::logging::remember_sensitive(&password);
        service.transfer(Operation::ImportPackage, || {
            service.install(|| unpack_session(path, space, password))
        })
    })
}

fn unpack_session(
    path: String,
    space: String,
    password: String,
) -> Result<(std::sync::Arc<crate::session::Session>, ContainerView), ServiceError> {
    let _space_lock = crate::session::space_lock_for_selector(&space)?;
    crate::spaces::ensure_space_available(&space)?;
    let password = Zeroizing::new(password);
    let link = crate::config::AppConfig::config_path()?
        .parent()
        .ok_or(ServiceError::InvalidInput("应用目录无效"))?
        .join("links")
        .join(format!("{}.veil-link", crate::storage::id()));
    let plan = prepare_unpack(UnpackOptions {
        package_path: &path,
        name: None,
        work_name: Some(&space),
        link_output: link.to_str(),
    })?;
    // 此调用成功已还原并登记容器；下面open失败不会撤销已完成的还原。
    let unpacked = commit_unpack(plan, password.as_str())?;
    crate::container::open::unlock(unpacked.directory.to_string_lossy().into_owned(), password)
}

use crate::session::{Plan, invalid_plan};
use veil_protocol::command::PlanView;
/// 校验输入并保存一次性计划。仅将展示字段和令牌交给客户端，准备失败保留旧计划。
pub fn prepare(
    service: &VeilService,
    options: UnpackOptions<'_>,
) -> std::result::Result<PlanView, ServiceError> {
    service.run("PrepareUnpack", || {
        let plan = prepare_unpack(options)?;
        let id = crate::storage::id();
        let data = PlanView {
            id: id.clone(),
            recovered_link: None,
        };
        service.remember(id, Plan::Unpack(plan), data)
    })
}

/// 核对本实例的令牌和类型后取走计划。提交失败也不得重放，需先核对落盘状态。
pub fn commit(
    service: &VeilService,
    id: &str,
    password: &str,
) -> std::result::Result<UnpackedContainer, ServiceError> {
    let Plan::Unpack(plan) = service.take_plan(id, |p| matches!(p, Plan::Unpack(_)))? else {
        return Err(invalid_plan());
    };
    commit_plan(service, plan, password)
}

/// 执行已取出的计划，提交前重新检查目标状态。兼容入口复用相同的写入边界。
pub(crate) fn commit_plan(
    service: &VeilService,
    plan: UnpackPlan,
    password: &str,
) -> std::result::Result<UnpackedContainer, ServiceError> {
    service.run("CommitUnpack", || {
        veil_core::logging::remember_sensitive(password);
        Ok(commit_unpack(plan, password)?)
    })
}

/// 解包使用的原始参数。
///
/// 该结构只承载入口提供的信息；加密包内的稳定容器 ID 要等密码验证并读取元数据后才能确定。
pub struct UnpackOptions<'a> {
    /// .veil 加密备份包的文件路径。
    pub package_path: &'a str,
    /// 可选的导入后展示名；省略时从包文件名推导。
    pub name: Option<&'a str>,
    /// 可选的目标工作区名称。
    pub work_name: Option<&'a str>,
    /// 可选的链接输出路径；省略时在当前目录生成默认链接。
    pub link_output: Option<&'a str>,
}

/// 经服务层准备的解包计划，字段不能由调用方修改。
///
/// 准备阶段尚不知道包内容器 ID，因此 veil_id 为空，directory 先表示待定位置；验证密码后，
/// commit_unpack 从加密元数据读出 ID、计算最终目录并重新校验。
pub struct UnpackPlan {
    /// 用于登记导入容器的应用配置。
    config: AppConfig,
    /// 等待解密并还原的备份包路径。
    package_path: PathBuf,
    /// 解密元数据前未知的容器稳定 ID。
    veil_id: String,
    /// 导入后展示给用户的容器名称。
    name: String,
    /// 解包完成后创建的链接路径。
    link_path: PathBuf,
    /// 容器所属工作区根目录。
    work_root: PathBuf,
    /// 解包目标目录；提交阶段会按包内稳定 ID 更新。
    directory: PathBuf,
    /// 工作区是否只能容纳当前容器。
    dedicated: bool,
}

/// 复核解包输入是否存在、专属根目录和链接输出是否可用。
/// 入参：plan（&UnpackPlan）可处于 ID 未知或已解密阶段，空 ID 时跳过本机身份占用检查。
/// 返回值：检查通过返回 Ok(())。
/// 异常：包缺失、专属目录非空、链接后缀/占用或本机 ID 冲突/底层错误返回 WorkflowError。
/// 注意事项：不检查最终 directory 是否存在，也不认证包内容；真正目标发布由解包层的不覆盖操作负责。
fn check_unpack_paths(plan: &UnpackPlan) -> Result<(), WorkflowError> {
    if !plan.package_path.exists() {
        return Err(WorkflowError::PackageNotFound(plan.package_path.clone()));
    }
    if plan.dedicated && plan.work_root.exists() && !directory_is_empty(&plan.work_root)? {
        return Err(WorkflowError::UnpackDirectoryExists(plan.work_root.clone()));
    }
    if plan.link_path.extension().and_then(|v| v.to_str()) != Some("veil-link") {
        return Err(WorkflowError::UnpackInvalidLinkExtension(
            plan.link_path.clone(),
        ));
    }
    if plan.link_path.exists() {
        return Err(WorkflowError::LinkExists(plan.link_path.clone()));
    }
    if !plan.veil_id.is_empty() {
        plan.config.ensure_veil_id_available(&plan.veil_id)?;
    }
    Ok(())
}

/// 解析还原目标及链接方案，并检查加密包外层是否可读取。
/// 入参：options（UnpackOptions）含 package_path、可选展示 name、work_name 和 link_output；名称省略时取包文件 stem 并剥去可选 .vault。
/// 返回值：返回 UnpackPlan，veil_id 为空，directory 暂为 work_root/pending。
/// 异常：包缺失、空白/无法推导名称、专属目录/链接冲突、包外层格式或配置/I/O 失败返回 WorkflowError。
/// 注意事项：不使用密码、不认证加密正文；读取外层加密元数据只做格式准备。配置/工作区选择可能写应用库或创建目录，不能承诺完全不写配置。
pub(crate) fn prepare_unpack(options: UnpackOptions<'_>) -> Result<UnpackPlan, WorkflowError> {
    let package_path = PathBuf::from(options.package_path);
    if !package_path.exists() {
        return Err(WorkflowError::PackageNotFound(package_path));
    }
    // 优先使用调用方指定的展示名；否则从包文件名推导并剥去可选的复合后缀。
    let name = if let Some(name) = options.name {
        name.to_owned()
    } else {
        let stem = package_path
            .file_stem()
            .and_then(|v| v.to_str())
            .ok_or(WorkflowError::UnpackNameInvalid)?;
        stem.strip_suffix(".vault").unwrap_or(stem).to_owned()
    };
    if name.trim().is_empty() {
        return Err(WorkflowError::UnpackNameInvalid);
    }
    let location = options
        .link_output
        .map(PathBuf::from)
        .unwrap_or(std::env::current_dir()?);
    let (config, work) = AppConfig::creation_work(&location, options.work_name, None, false)?;
    let work_root = config.resolve_work_root(&work)?;
    let dedicated = matches!(work.work_type, WorkType::Dedicated);
    if dedicated && work_root.exists() && !directory_is_empty(&work_root)? {
        return Err(WorkflowError::UnpackDirectoryExists(work_root));
    }
    VeilUnpacker::new(&package_path).read_encrypted_metadata()?;
    let link_path = options
        .link_output
        .map(PathBuf::from)
        .unwrap_or_else(|| default_link_path(&name));
    let directory = work_root.join("pending");
    let plan = UnpackPlan {
        config,
        package_path,
        veil_id: String::new(),
        name,
        link_path,
        work_root,
        directory,
        dedicated,
    };
    check_unpack_paths(&plan)?;
    Ok(plan)
}

/// 验证密码读出包内身份，再还原并登记该身份容器。
/// 入参：plan（UnpackPlan）被消费；password（&str）为包内加密数据库密码。
/// 返回值：完成验证、发布、登记及链接后返回 UnpackedContainer，含文件数、路径和展示名。
/// 异常：输入/目标冲突、密码/身份无效、包损坏、认证、I/O 或登记失败返回 WorkflowError。
/// 注意事项：同一稳定 ID 不生成新身份；目标不覆盖由 unpack_registered 保证。发布后登记失败可能保留已验证容器；该函数不把所有失败都回滚。
pub(crate) fn commit_unpack(
    mut plan: UnpackPlan,
    password: &str,
) -> Result<UnpackedContainer, WorkflowError> {
    check_unpack_paths(&plan)?;
    let (metadata, _) = VeilUnpacker::new(&plan.package_path).read_metadata(password)?;
    plan.veil_id = metadata.veil_id.clone();
    crate::work::validate_veil_id(&plan.veil_id)?;
    plan.directory = plan.work_root.join(&plan.veil_id);
    check_unpack_paths(&plan)?;
    let count = unpack_registered(
        &plan.package_path,
        &plan.directory,
        &plan.veil_id,
        &plan.name,
        password,
        &mut plan.config,
        &plan.work_root,
        &plan.link_path,
    )?;
    Ok(UnpackedContainer {
        name: plan.name,
        link_path: plan.link_path,
        directory: plan.directory,
        file_count: count,
    })
}

/// 便携包服务适配器：保存来源路径，提供数据库模型读取及完整引用/密文认证。
/// 不自行持有密码或固定暂存目录；是否使用隔离目录与何时发布，由具体方法和上层恢复流程共同决定。
pub struct VeilUnpacker {
    /// 待解包的 .veil 包文件路径。
    path: PathBuf,
}

impl VeilUnpacker {
    /// 功能：保存待导入便携包的位置，供后续读取、试密码与恢复使用。
    /// 入参：path: impl `AsRef<Path>` 为 .veil 包路径，允许相对路径。
    /// 返回值：VeilUnpacker，只持有路径副本。
    /// 异常：不读文件，不返回文件缺失或格式错误。
    /// 注意事项：每个实际操作才打开包，调用方应保持源稳定；此构造器不分配暂存目录或校验密码。
    pub fn new(path: impl AsRef<Path>) -> Self {
        Self {
            path: path.as_ref().into(),
        }
    }
    /// 功能：提取包内数据库快照建立临时试密码对象，供界面在正式恢复前反馈口令可用性。
    /// 入参：self: &VeilUnpacker，为已保存来源路径的解包器。
    /// 返回值：Ok(VeilPasswordVerifier)，内部为已写入临时文件的加密数据库副本。
    /// 异常：包头/快照段非法、包或临时文件 I/O 失败传播 VeilError。
    /// 注意事项：不展开独立密文，也未在这里验证任何口令；校验器的 false 还可能代表 I/O/格式问题，不能只解释为密码错误。
    pub fn read_password_verifier(
        &self,
    ) -> crate::error::Result<veil_core::veil_package::VeilPasswordVerifier> {
        RawUnpacker::new(&self.path).read_password_verifier()
    }
    /// 功能：读取包中的原始加密数据库段，为元数据查看或密码验证提供输入。
    /// 入参：self: &VeilUnpacker，使用其包路径。
    /// 返回值：Ok(`Vec<u8>`)，为完整数据库快照加密字节，含义不是 MetaData 模型的 JSON 序列化结果。
    /// 异常：打开/读取失败、头部或段长度非法传播 VeilError。
    /// 注意事项：委托 core 解包器，不解密、不核对后续全部密文；数据库段可能最多分配 512 MiB 内存。
    pub fn read_encrypted_metadata(&self) -> crate::error::Result<Vec<u8>> {
        RawUnpacker::new(&self.path).read_encrypted_metadata()
    }
    /// 功能：在隔离临时位置用密码打开包内数据库，获取容器身份、文件清单和密钥快照。
    /// 入参：self: &VeilUnpacker；password: &str 为预期解锁此数据库的口令。
    /// 返回值：Ok((MetaData,`Vec<u8>`))，前者为解锁查询出的模型，后者仍是原始加密数据库字节。
    /// 异常：临时目录、快照读取/写入、数据库密码/结构或元数据校验失败传播 VeilError。
    /// 注意事项：返回 MetaData 含原始文件密钥，应限制持有/复制；只读数据库模型，不验证包内所有密文标签。
    /// 临时连接先关闭，再由 PoolScope 撤销池复用，最后删除临时目录，不把解锁数据库文件写到最终容器位置。
    pub fn read_metadata(&self, password: &str) -> crate::error::Result<(MetaData, Vec<u8>)> {
        // 所有中间物都放进临时目录，绝不把解密后的数据库写进目标位置。
        let temp = tempfile::TempDir::new()?;
        let _connections = veil_core::database::PoolScope::new(temp.path().join(CONTAINER_DB));
        let bytes = self.read_encrypted_metadata()?;
        std::fs::write(temp.path().join(CONTAINER_DB), &bytes)?;
        // 以实际读表验证密码解锁包内数据库副本。
        let db = ContainerDb::open(temp.path(), password, None)?;
        Ok((db.metadata()?, bytes))
    }
    /// 功能：还原便携包并验证其数据库与全部引用密文，产出可供发布的容器元数据。
    /// 入参：self: &VeilUnpacker；directory: &Path 为调用方选择的解包目录，应是隔离暂存位置；password: &str 为数据库口令。
    /// 返回值：Ok(MetaData)，在数据库可打开、引用集合与目录条目一致、所有文件分块认证和精确长度检查通过后返回。
    /// 异常：解包结构、文件/数据库 I/O、密码/字段/引用、缺少文件身份或密钥、认证/长度及进度取消失败传播 VeilError。
    /// 注意事项：本方法直接写传入 directory，不自行创建临时守卫或原子发布；失败可能留下已经解出的文件。
    /// 会删除此副本的 operation_locks 全部运行锁记录，源包与源容器不受这条 DELETE 影响；明文只按分块短暂验证到 sink。
    pub fn unpack_verified(
        &self,
        directory: &Path,
        password: &str,
    ) -> crate::error::Result<MetaData> {
        // 底层解包：写出数据库文件与全部密文。
        RawUnpacker::new(&self.path).unpack(directory)?;
        let db = ContainerDb::open(directory, password, None)?;
        // 运行锁只对源容器及其执行者有效；恢复副本不得继承这些瞬时状态。
        db.conn.execute("DELETE FROM operation_locks", [])?;
        let metadata = db.metadata()?;
        // 数据库引用的密文文件名集合（expected）。
        let expected: std::collections::HashSet<_> = metadata
            .files
            .iter()
            .map(|f| f.encrypted_name.as_str())
            .collect();
        // 磁盘上实际存在的条目集合（actual）。
        let actual = std::fs::read_dir(directory)?
            .map(|e| e.map(|e| e.file_name().to_string_lossy().into_owned()))
            .collect::<std::io::Result<Vec<_>>>()?;
        // 实际条目数必须等于「引用密文数＋1 个数据库文件」，且每个引用密文都在。
        if actual.len() != expected.len() + 1
            || expected.iter().any(|name| !directory.join(name).is_file())
        {
            return Err(invalid("打包密文与数据库引用不一致"));
        }
        // 全部密文都验证分块认证，但不落盘明文。
        // 先算明文总字节数用于进度显示（checked_add 防溢出）。
        let total = metadata
            .files
            .iter()
            .try_fold(0u64, |total, file| total.checked_add(file.size));
        veil_core::progress::stage(veil_core::protocol::Phase::Verifying, total);
        // 逐文件验证：身份存在、密钥存在，再把密文整体解密进黑洞（sink）
        // 以触发全部块的认证校验；明文只短暂存在于分块缓冲区中，不保存成磁盘文件或整文件副本。
        for f in &metadata.files {
            let n = db
                .node(&f.file_id)?
                .ok_or_else(|| invalid("文件身份缺失"))?;
            let key = db
                .keys()?
                .into_iter()
                .find(|k| Some(&k.key_id) == n.key_id.as_ref())
                .ok_or_else(|| invalid("文件密钥缺失"))?;
            veil_core::file_ops::decrypt_file_to_writer(
                &directory.join(&f.encrypted_name),
                &mut std::io::sink(),
                &*key.material()?,
                &f.nonce,
                f.size,
            )?;
        }
        veil_core::progress::finalizing();
        Ok(metadata)
    }
}

/// 功能：在工作区暂存、验证并改名导入容器，发布完整目录后建立本机登记和链接入口。
/// 入参：package_path: &Path 为源包；veil_dir: &Path 为最终目录，必须等于 work_root/expected_id；expected_id/name/password: &str 为预期身份、新展示名和口令；
/// config: &mut AppConfig 为本机登记门面；work_root: &Path 为已准备的目标空间根；link_path: &Path 为尚不存在的链接输出。
/// 返回值：Ok(usize)，为恢复的文件条数，不含目录数。
/// 异常：目标位置/ID 冲突、暂存解包验证、身份不符、数据库改名、目录发布/同步或登记/链接失败传播 VeilError。
/// 注意事项：发布前失败由 TempDir 尽力清理；成功改名后的登记或链接失败保留已验证容器，不能据 Err 删除它或认为未发布。
/// 不把本机登记和目录重命名纳入一个原子事务；调用方须按创建/空间流程协调并发，目标目录以禁止覆盖重命名作最终保护。
pub(crate) fn unpack_registered(
    package_path: &Path,
    veil_dir: &Path,
    expected_id: &str,
    name: &str,
    password: &str,
    config: &mut AppConfig,
    work_root: &Path,
    link_path: &Path,
) -> crate::error::Result<usize> {
    // 目标位置与 ID 可用性先检查，避免解包完成后才发现冲突。
    if veil_dir != work_root.join(expected_id) || veil_dir.exists() || link_path.exists() {
        return Err(invalid("解包目标位置冲突"));
    }
    config.ensure_veil_id_available(expected_id)?;
    // 解包全程在工作根目录下的临时暂存区进行。
    let staging = tempfile::TempDir::new_in(work_root)?;
    let connections = veil_core::database::PoolScope::new(staging.path().join(CONTAINER_DB));
    let metadata = VeilUnpacker::new(package_path).unpack_verified(staging.path(), password)?;
    // 包内身份必须与预期 ID 一致，防止把 A 容器的包登记成 B。
    if metadata.veil_id != expected_id {
        return Err(invalid("容器身份不一致"));
    }
    // 把暂存副本的容器名称改成登记名（也顺带校验数据库可写）。
    VeilManager::new(staging.path().into()).rename_container(name, password)?;
    // 原子发布目录，之后登记失败时保留经过验证的数据，便于重新登记。
    drop(connections);
    crate::fsutil::rename_no_replace(staging.path(), veil_dir)?;
    crate::fsutil::sync_directory(work_root)?;
    // 发布成功后登记本机目录与链接；任一步失败数据已保留，可重新登记。
    config.register_directory(veil_dir, expected_id, name, &metadata.created_at)?;
    config.register_link_at(expected_id, name, veil_dir, link_path)?;
    Ok(metadata.files.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ServiceError, ServiceRequest, VeilService};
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
        let result = VeilService::default().execute(ServiceRequest::CommitUnpack {
            plan,
            password: "password",
        });
        assert!(
            matches!(result, Err(ServiceError::Workflow(WorkflowError::UnpackDirectoryExists(path))) if path == work)
        );
        assert_eq!(std::fs::read(work.join("existing")).unwrap(), b"keep");
        assert!(!link.exists());
    }
}
