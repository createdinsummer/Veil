//! 按精确目标、会话多选或终端输出位置导出。冲突在流式管线内等待决议；取消保留已发布文件。

use crate::error::{Result as CoreResult, VeilError};
use crate::file_ops;
use crate::storage::locks::{self, LockMode};
use crate::veil_ops::{VeilManager, fault};
use crate::version::VersionSnapshot;
use crate::{ServiceError, VeilService, session::FileTransfer};
use crate::{
    commands::{ImportConflict, ImportDecision},
    container::resolve::ContainerHandle,
    transfer::driver::Driver,
    transfer::queue::ConflictQueue,
};
use std::{path::Path, sync::Arc};
use veil_core::{progress::Snapshot, protocol::Operation};
use veil_protocol::command::TransferResult;

/// 单文件精确导出，不覆盖已有文件。返回 unstable，临时预览另行调用同一读写能力。
pub fn execute(service: &VeilService, name: &str, destination: &str) -> Result<bool, ServiceError> {
    service.session_transfer("ExportSessionFile", Operation::Export, || {
        service.with_file_session(|session, _| export_file(session, name, destination))
    })
}

/// 在当前会话上流式导出。按目录锁保护选择，离开作用域时注销队列。
pub fn stream(
    service: &VeilService,
    names: Vec<String>,
    destination: String,
) -> Result<(), ServiceError> {
    service.session_transfer("StreamSessionExport", Operation::Export, || {
        service.tasks.exports.run(|queue| {
            service.with_file_session(|session, transfer| {
                stream_export(session, transfer, queue, names, destination)
            })
        })
    })
}

fn stream_export(
    session: &crate::session::Session,
    transfer: &mut FileTransfer<'_>,
    control: &Arc<ConflictQueue<crate::export_pipeline::Work>>,
    names: Vec<String>,
    destination: String,
) -> Result<(), ServiceError> {
    let mut options = crate::storage::locks::default_options();
    options.cancellation = Some(transfer.progress.cancellation_flag());
    let manager = session.manager().clone().with_lock_options(options);
    crate::export_pipeline::run(
        &manager,
        &session.keys.database,
        names,
        Path::new(&destination),
        transfer,
        control,
        true,
    )?;

    Ok(())
}

/// 终端使用可复用句柄和单独的目标表达式。进度和冲突使用当前实例，任务退出时注销。
pub fn mapped(
    service: &VeilService,
    id: &str,
    password: &str,
    name: &str,
    destination: &Path,
) -> Result<TransferResult, ServiceError> {
    let handle = service.handle(id)?;
    service.trace("StreamExport", true, || {
        veil_core::logging::remember_sensitive(password);
        handle.export_with(
            name,
            destination,
            password,
            Driver::Network {
                progress: &service.tasks.progress,
                slot: &service.tasks.exports,
            },
        )
    })
}

impl ContainerHandle {
    /// 功能：把容器内选择路径按导出流水线解密到外部位置，串行回调处理覆盖冲突并报告进度。
    /// 入参：self: &ContainerHandle 为容器入口；name: &str 为容器内文件/目录路径，根选择语义由流水线解释；destination: &Path 为外部目标；
    /// password: &str 为本次解锁口令；decide 为逐冲突 Skip/Overwrite/Error 决策回调；report 为 Snapshot 展示回调，均在调用线程执行。
    /// 返回值：Ok(TransferResult)，总数、已处理数和跳过数来自最终进度，target 与 encrypted_name 固定为 None。
    /// 异常：密码/源路径、范围租约、目标/认证/发布、冲突拒绝、取消或工作线程异常通过 ServiceError 返回；回调 panic 不统一转换。
    /// 注意事项：同步等待所有实际工作收尾；需要明确选择 Overwrite 才继续覆盖，并且发布时还要核对目标状态。
    /// 失败或取消不撤销已发布文件；未发布临时明文按流水线资源清理策略处理，不能据返回错误推断外部目录毫无变化。
    pub fn stream_export(
        &self,
        name: &str,
        destination: &Path,
        password: &str,
        mut decide: impl FnMut(&ImportConflict) -> Result<ImportDecision, VeilError>,
        mut report: impl FnMut(Snapshot),
    ) -> Result<TransferResult, ServiceError> {
        self.export_with(
            name,
            destination,
            password,
            Driver::Local {
                decide: &mut decide,
                report: &mut report,
            },
        )
    }

    /// 以指定决议来源执行同一组路径检查、传输和统计，文件内容始终在本机管线内处理。
    pub(crate) fn export_with(
        &self,
        name: &str,
        destination: &Path,
        password: &str,
        driver: Driver<'_, crate::export_pipeline::Work>,
    ) -> Result<TransferResult, ServiceError> {
        // 与导入对称：进度对象、冲突队列、带取消标志的租约选项。
        let progress = driver.progress();
        let control = Arc::new(ConflictQueue::default());
        let mut options = crate::storage::locks::default_options();
        options.cancellation = Some(progress.cancellation_flag());
        let manager = self.manager().with_lock_options(options);
        driver.run(Operation::Export, &progress, &control, || {
            // 提前认证密码；随后执行真正的导出流水线。
            drop(manager.open_db(password)?);
            crate::export_pipeline::run(
                &manager,
                password,
                vec![name.to_owned()],
                destination,
                &mut FileTransfer::unbound(&progress),
                &control,
                true,
            )?;
            Ok(())
        })?;
        // 导出只关心数量统计，目标路径与密文名固定为空。
        let snapshot = progress.snapshot();
        Ok(TransferResult {
            total_files: snapshot.total_files,
            completed_files: snapshot.completed_files,
            skipped_files: snapshot.skipped_files,
            target: None,
            encrypted_name: None,
        })
    }
}

/// 把一个会话文件发布到精确外部目标，拒绝覆盖。
/// 入参：name 为内部文件路径；destination（&str）为非空本地文件路径。
/// 返回值：bool为底层unstable模式提示，当前申请SharedWrite，正常成功为false；不是截断或导出条数。
/// 异常：目标空、未打开、占用、不支持发布、密码/锁/解密/文件/数据库错误传播。
/// 注意事项：用Session快照完成操作，不持续持会话Mutex；单文件底层入口没有流式导出完整的父链/容器内部目标检查，调用方应提供合适位置。发布后同步失败可能已生成文件。
pub(crate) fn export_file(
    session: &crate::session::Session,
    name: &str,
    destination: &str,
) -> Result<bool, ServiceError> {
    if destination.is_empty() {
        return Err(ServiceError::InvalidInput("请选择导出位置"));
    }

    let manager = session.manager();
    Ok(manager.extract_file_without_overwrite_with_status(
        name,
        Path::new(destination),
        session.keys.database.as_str(),
    )?)
}

impl VeilManager {
    /// 将单个容器文件解密发布到本地，允许覆盖已有输出。
    /// 入参：name（&str）为内部文件路径；output（&Path）为精确本地文件位置；password 为容器密码。
    /// 返回值：完成发布、目录同步和读事务结束返回 Ok(())。
    /// 异常：源/密钥/租约、取消、认证/解密、目录/发布/同步/数据库失败返回错误。
    /// 注意事项：采用SharedWrite租约；输出无Stamp确认。发布后同步或事务结束失败也会返回Err，目标可能已经更新，不能解释为无写入。
    pub fn extract_file(&self, name: &str, output: &Path, password: &str) -> CoreResult<()> {
        self.extract_file_with_version(name, output, password)
            .map(|_| ())
    }
    /// 导出文件并返回编辑保存可绑定的基础版本。
    /// 入参：name 为内部文件路径；output 为精确输出文件，允许覆盖；password 为容器密码。
    /// 返回值：VersionSnapshot，包含读取时容器ID、稳定文件ID和内容版本链。
    /// 异常：底层解锁/等锁/认证/文件发布/同步/事务错误传播。
    /// 注意事项：保存回容器时须显式携带快照，返回版本不等于持续独占文件；不自动记录编辑会话。
    pub fn extract_file_with_version(
        &self,
        name: &str,
        output: &Path,
        password: &str,
    ) -> CoreResult<VersionSnapshot> {
        self.extract_file_inner(name, output, password, true)
            .map(|(version, _)| version)
    }
    /// 持SharedWrite租约解密到目标旁暂存文件，校验凭证后按覆盖策略发布。
    /// 入参：name 为容器内部文件路径；output 为本地文件；password 为密码；overwrite（bool）为true使用persist覆盖，false使用persist_noclobber拒绝占用。
    /// 返回值：(VersionSnapshot, bool)，后项表示是否发现ReadOnly标记；当前明确申请SharedWrite且无降级路径，成功时通常为false。
    /// 异常：解锁/执行上下文/租约/取消/认证/读写/同步/读事务错误传播；内部文件size缺失可unwrap panic。
    /// 注意事项：文件发布及父目录同步发生在校验用读事务内，发布后失败不回滚文件。与多文件导出流水线不同，本方法未做输出在容器外/父路径无链接的专项检查；调用方须提供合适目标。
    fn extract_file_inner(
        &self,
        name: &str,
        output: &Path,
        password: &str,
        overwrite: bool,
    ) -> CoreResult<(VersionSnapshot, bool)> {
        let execution = crate::ExecutionService::global()?;
        let _scope = execution.enter_task("读取文件");
        let (db, node, guard, key) = self.read_locked(name, password, LockMode::SharedWrite)?;
        let unstable = guard
            .credentials()?
            .iter()
            .any(|credential| credential.is_read_only());
        veil_core::progress::start(node.size);
        let version = VersionSnapshot {
            veil_id: db.info()?.0,
            file_id: node.id.clone(),
            version_history: node.versions()?.to_vec(),
        };
        drop(db);
        let parent = output
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        crate::fsutil::create_dir_all_durable(parent)?;
        let temporary = tempfile::NamedTempFile::new_in(parent)?.into_temp_path();
        file_ops::decrypt_file_streaming(
            &self.veil_dir.join(node.cipher()?),
            &temporary,
            &key,
            &node.nonce()?,
            node.size.unwrap(),
        )?;
        veil_core::progress::finalizing();
        fault("before_plaintext_publish");
        let credentials = guard.credentials()?;
        let mut fresh = self.open_db(password)?;
        let tx = fresh.conn.transaction()?;
        for credential in credentials {
            locks::validate(&tx, &credential, Some(LockMode::SharedWrite))?;
        }
        if overwrite {
            temporary
                .persist(output)
                .map_err(|e| VeilError::Io(e.error))?;
        } else {
            temporary
                .persist_noclobber(output)
                .map_err(|e| VeilError::Io(e.error))?;
        }
        crate::fsutil::sync_directory(parent)?;
        tx.commit()?;
        Ok((version, unstable))
    }
    /// 导出单文件且拒绝覆盖已有外部目标。
    /// 入参：name 为内部文件路径；output 为精确本地目标；password 为容器密码。
    /// 返回值：成功发布并完成同步/事务结束返回Ok(())。
    /// 异常：目标存在、平台不支持所用不覆盖发布、租约/密码/认证/文件或数据库错误传播。
    /// 注意事项：当前使用tempfile persist_noclobber，未调用多文件流水线的共享回退发布函数；已发布后同步错误仍可能返回Err。
    pub fn extract_file_without_overwrite(
        &self,
        name: &str,
        output: &Path,
        password: &str,
    ) -> CoreResult<()> {
        self.extract_file_inner(name, output, password, false)
            .map(|_| ())
    }
    /// 不覆盖导出，并透出底层读取模式提示。
    /// 入参：name 为内部文件路径；output 为精确本地目标；password 为容器密码。
    /// 返回值：bool，底层若含ReadOnly凭证则true；当前SharedWrite申请不自动降级，正常成功为false。
    /// 异常：与extract_file_inner相同的业务/文件/数据库错误传播。
    /// 注意事项：false不代表不可发生外部改动或租约永不失效；此值不是认证强度或文件持久性保证。
    pub fn extract_file_without_overwrite_with_status(
        &self,
        name: &str,
        output: &Path,
        password: &str,
    ) -> CoreResult<bool> {
        self.extract_file_inner(name, output, password, false)
            .map(|(_, unstable)| unstable)
    }
}

#[cfg(test)]
#[path = "../../tests/unit/file/export_session_tests.rs"]
mod session_tests;

#[cfg(test)]
#[path = "../../tests/unit/file/export_command_tests.rs"]
mod command_tests;
