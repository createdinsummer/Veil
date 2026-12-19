//! 导出一致的加密包。会话、终端和 Rust 入口共用容器读租约及禁止覆盖发布规则。

use crate::{ServiceError, VeilService};
use crate::{
    container::resolve::{ContainerHandle, prepare_container},
    error::VeilError,
    workflow::WorkflowError,
};
use crate::{
    storage::locks::{self, LockMode},
    veil_ops::VeilManager,
};
use std::path::{Path, PathBuf};
use veil_core::protocol::Operation;
use veil_core::{database::CONTAINER_DB, veil_package::VeilPackageWriter};

/// 按指定文件名导出当前会话，不覆盖已有文件。失败时不自动重试。
pub fn execute(service: &VeilService, destination: String) -> Result<(), ServiceError> {
    service.session_transfer("ExportSessionPackage", Operation::ExportPackage, || {
        service.with_file_session(|session, transfer| pack_session(session, transfer, destination))
    })
}

fn pack_session(
    session: &crate::session::Session,
    transfer: &mut crate::session::FileTransfer<'_>,
    destination: String,
) -> Result<(), ServiceError> {
    crate::package::VeilPacker::new(destination)
        .without_overwrite()
        .pack_with_checkpoints(session.manager(), &session.keys.database, || {
            transfer.checkpoint()
        })?;
    Ok(())
}

use crate::session::{Plan, invalid_plan};
use veil_protocol::command::PlanView;
/// 校验输入并保存一次性计划。仅将展示字段和令牌交给客户端，准备失败保留旧计划。
pub fn prepare(
    service: &VeilService,
    selector: &str,
    output: Option<&str>,
) -> std::result::Result<PlanView, ServiceError> {
    service.run("PrepareContainerPack", || {
        let plan = prepare_pack(selector, output)?;
        let id = crate::storage::id();
        let data = PlanView {
            id: id.clone(),
            recovered_link: plan.recovered_link().map(Into::into),
        };
        service.remember(id, Plan::Pack(plan), data)
    })
}

/// 核对本实例的令牌和类型后取走计划。提交失败也不得重放，需先核对落盘状态。
pub fn commit(
    service: &VeilService,
    id: &str,
    password: &str,
) -> std::result::Result<PackResult, ServiceError> {
    let Plan::Pack(plan) = service.take_plan(id, |p| matches!(p, Plan::Pack(_)))? else {
        return Err(invalid_plan());
    };
    commit_plan(service, plan, password)
}

/// 执行已取出的计划，提交前重新检查目标状态。
pub(crate) fn commit_plan(
    service: &VeilService,
    plan: PackPlan,
    password: &str,
) -> std::result::Result<PackResult, ServiceError> {
    service.run("CommitContainerPack", || {
        veil_core::logging::remember_sensitive(password);
        let _locks = crate::session::space_lock_for_container(plan.container_id())?;
        commit_pack(plan, password)
    })
}

/// 准备备份路径，默认使用容器展示名。此处只检查占用，不预留输出路径。
pub(crate) fn output_path(name: &str, output: Option<&str>) -> Result<PathBuf, ServiceError> {
    let path = output
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(format!("{name}.vault.veil")));
    if path.exists() {
        return Err(WorkflowError::PackOutputExists(path).into());
    }
    Ok(path)
}

/// 服务层准备的打包计划：目标容器与输出 .veil 包路径（准备阶段产物）。
pub struct PackPlan {
    /// 目标容器句柄。
    pub(crate) container: ContainerHandle,
    /// 输出包文件路径（准备时校验尚不存在）。
    pub(crate) output: PathBuf,
}

impl PackPlan {
    /// 取得打包计划的容器身份，供提交层协调生命周期。
    /// 入参：self（&PackPlan）为打包计划。
    /// 返回值：&str，计划中句柄保存的容器 ID。
    /// 异常：无错误返回。
    /// 注意事项：不申请锁，不检查输出占用。
    pub(crate) fn container_id(&self) -> &str {
        self.container.id()
    }

    /// 透出打包目标定位时的缓存恢复提示。
    /// 入参：self（&PackPlan）为打包计划。
    /// 返回值：Some(&Path) 表示句柄记录了恢复分支链接，否则 None。
    /// 异常：无错误返回。
    /// 注意事项：不重新恢复链接，也不检查输出包。
    pub fn recovered_link(&self) -> Option<&Path> {
        self.container.recovered_link()
    }
}
pub use veil_protocol::command::PackResult;

/// 确定待备份容器与包输出位置，并拒绝已观察到的输出占用。
/// 入参：selector（&str）为容器选择器；output（`Option<&str>`）为显式路径，可无 .veil 后缀；None 使用当前目录下原容器名加 .vault.veil。
/// 返回值：返回保存容器句柄和输出 PathBuf 的 PackPlan。
/// 异常：定位失败或输出已存在返回 ServiceError，后者为 WorkflowError::PackOutputExists。
/// 注意事项：默认名称不在此做文件名清理；exists 检查不预留输出，真正提交仍须不覆盖发布。定位可能更新配置或恢复链接。
pub(crate) fn prepare_pack(
    selector: &str,
    output: Option<&str>,
) -> Result<PackPlan, crate::session::ServiceError> {
    let container = prepare_container(selector)?;

    let output = output_path(container.name(), output)?;
    Ok(PackPlan { container, output })
}

/// 重新检查输出后生成容器加密备份包，并统计发布结果。
/// 入参：plan（PackPlan）按值消费；password（&str）为容器密码。
/// 返回值：成功返回 PackResult，含定位名称/链接、输出路径、引用文件数及包文件字节数。
/// 异常：观察到占用及打包返回的 Io(AlreadyExists) 映射为 PackOutputExists；其他打包及读取输出元数据错误传播为 ServiceError。
/// 注意事项：without_overwrite 处理检查后竞争；包已发布后同步或统计失败也可能返回错误，因此返回 Err 不等于没有生成文件。
pub(crate) fn commit_pack(
    plan: PackPlan,
    password: &str,
) -> Result<PackResult, crate::session::ServiceError> {
    // 提交时再查一次：两阶段之间可能有其他进程写入了同名文件。
    if plan.output.exists() {
        return Err(WorkflowError::PackOutputExists(plan.output).into());
    }
    let manager = plan.container.manager();
    // 打包器带 without_overwrite：底层拒绝覆盖已存在文件。
    let pack = crate::package::VeilPacker::new(&plan.output)
        .without_overwrite()
        .pack_container(&manager, password);
    // 并发创建导致的 AlreadyExists 统一映射成「输出已存在」工作流错误。
    if let Err(VeilError::Io(ref error)) = pack
        && error.kind() == std::io::ErrorKind::AlreadyExists
    {
        return Err(WorkflowError::PackOutputExists(plan.output).into());
    }
    // count 是包内文件数；再取元数据得包大小。
    let count = pack?;
    let size = std::fs::metadata(&plan.output)
        .map_err(VeilError::Io)?
        .len();
    Ok(PackResult {
        name: plan.container.resolved.veil_name,
        link_path: plan.container.resolved.link_path,
        output: plan.output,
        file_count: count,
        size,
    })
}

/// .veil 包的导出器：在容器级读租约下输出一致快照。
pub struct VeilPacker {
    /// 输出包文件路径。
    output_path: PathBuf,
    /// 是否允许覆盖已存在的输出文件（默认允许）。
    overwrite: bool,
    /// 租约等待选项（超时与取消）。
    options: veil_core::locking::LockOptions,
}

impl VeilPacker {
    /// 功能：为容器备份保存输出位置和默认租约等待策略。
    /// 入参：output: impl `AsRef<Path>` 为目标包路径，可为相对路径。
    /// 返回值：VeilPacker，默认 overwrite=true，等锁选项采用 service 默认 30 秒期限。
    /// 异常：不创建文件、不申请租约、不返回错误。
    /// 注意事项：调用方若需保护已有备份，应在实际 pack_container 前使用 without_overwrite；构造成功不代表目录可写或空间足够。
    pub fn new(output: impl AsRef<Path>) -> Self {
        Self {
            output_path: output.as_ref().into(),
            overwrite: true,
            options: crate::storage::locks::default_options(),
        }
    }
    /// 功能：配置导出时保护已有备份文件，避免默认替换行为。
    /// 入参：self: VeilPacker，按值修改当前构造器策略。
    /// 返回值：VeilPacker，overwrite=false，其他路径和锁等待策略不变。
    /// 异常：不访问磁盘，不返回错误。
    /// 注意事项：只决定最后发布方式，不立即检查目标，也不创建占位；冲突可能在全部写包完成后才报告。
    pub fn without_overwrite(mut self) -> Self {
        self.overwrite = false;
        self
    }
    /// 功能：为后续导出申请容器读租约设置等待期限与取消标志。
    /// 入参：self: VeilPacker；options: LockOptions，timeout=None 可无限等，cancellation 为可共享原子取消条件。
    /// 返回值：更新 options 的 VeilPacker。
    /// 异常：只保存配置，不返回错误或申请租约。
    /// 注意事项：不改变租约有效期/续租周期，不代表包流式复制中的任意阻塞 I/O 都可被此选项强制终止。
    pub fn with_lock_options(mut self, options: veil_core::locking::LockOptions) -> Self {
        self.options = options;
        self
    }
    /// 功能：在容器级共享读租约下导出数据库快照和被引用密文，形成一份一致来源的备份包。
    /// 入参：self: &VeilPacker 为输出及覆盖/等待策略；manager: &VeilManager 提供源目录，内部新建管理器并应用本导出器选项；password: &str 为容器数据库口令。
    /// 返回值：Ok(usize)，为包内文件条数；完整临时包发布成功且 core 写入器收尾成功才返回。
    /// 异常：等锁/取消、数据库密码或结构、两次凭证核验、源快照/密文读取、目标写入/覆盖或同步失败传播 VeilError。
    /// 注意事项：前后验证读凭证，持守卫保护遵守同租约协议的写入；数据库字节整块读入内存，独立密文按流复制。
    /// 导出不对全部密文重新解密认证；最终发布后目录同步失败仍可能返回 Err，此时输出已存在。进度取消只在具体检查点生效。
    pub fn pack_container(
        &self,
        manager: &VeilManager,
        password: &str,
    ) -> crate::error::Result<usize> {
        self.pack_with_checkpoints(manager, password, || {})
    }

    // 只有会话导出传入续期检查点。命令行和直接调用打包器无需会话。
    fn pack_with_checkpoints(
        &self,
        manager: &VeilManager,
        password: &str,
        mut checkpoint: impl FnMut(),
    ) -> crate::error::Result<usize> {
        let manager =
            VeilManager::new(manager.veil_dir.clone()).with_lock_options(self.options.clone());
        // 容器级读租约固定数据库与密文文件的同一版本；密文直接流式写入包，
        // 不再复制整个容器到临时目录。
        let guard = manager
            .lock_manager(password)
            .acquire_container(LockMode::Read)?;
        checkpoint();
        let db = manager.open_db(password)?;
        // 打包开始前校验一次凭证，确保拿到的是真实有效的读租约。
        let credentials = guard.credentials()?;
        locks::validate_many(
            &db.conn,
            &credentials
                .iter()
                .map(|credential| (credential, Some(LockMode::Read)))
                .collect::<Vec<_>>(),
        )?;
        // 读租约保护遵守协议的内容写入，整读当前数据库文件作为快照；
        // 不在这里调用 SQLite backup，不能把此方法理解为允许绕过租约直接复制任意正在改写的库。
        let database = std::fs::read(manager.veil_dir.join(CONTAINER_DB))?;
        let metadata = db.metadata()?;
        // 估算总字节数用于进度条：所有密文文件长度之和。
        let total = metadata.files.iter().try_fold(0u64, |total, file| {
            checkpoint();
            total.checked_add(
                std::fs::metadata(manager.veil_dir.join(&file.encrypted_name))
                    .ok()?
                    .len(),
            )
        });
        veil_core::progress::stage(veil_core::protocol::Phase::Packing, total);
        // 先写数据库快照段，再逐个流式追加密文段。
        let mut writer = VeilPackageWriter::new(&self.output_path, &database)?;
        for f in &metadata.files {
            checkpoint();
            writer.add_file(&f.encrypted_name, &manager.veil_dir.join(&f.encrypted_name))?;
        }
        checkpoint();
        // 结束前再次校验凭证：期间租约若失效（如被回收），不能产出不一致的包。
        let credentials = guard.credentials()?;
        locks::validate_many(
            &db.conn,
            &credentials
                .iter()
                .map(|credential| (credential, Some(LockMode::Read)))
                .collect::<Vec<_>>(),
        )?;
        veil_core::progress::finalizing();
        // 按配置决定是否允许覆盖输出文件。
        if self.overwrite {
            writer.finish()?;
        } else {
            writer.finish_without_overwrite()?;
        }
        Ok(metadata.files.len())
    }
}
