//! 按精确目标、会话多选或终端输出位置导出。冲突在流式管线内等待决议；取消保留已发布文件。

use crate::error::{Result as CoreResult, VeilError};
use crate::file_ops;
use crate::storage::locks::{self, LockMode};
use crate::veil_ops::{VeilManager, fault};
use crate::version::VersionSnapshot;
use crate::{ServiceError, VeilService};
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
    service.trace("ExportSessionFile", true, || {
        service.transfer(Operation::Export, || service.export_file(name, destination))
    })
}

/// 在当前会话上流式导出。按目录锁保护选择，离开作用域时注销队列。
pub fn stream(
    service: &VeilService,
    names: Vec<String>,
    destination: String,
) -> Result<(), ServiceError> {
    service.trace("StreamSessionExport", true, || {
        service.transfer(Operation::Export, || {
            let session = service.session_snapshot()?;

            let _container_locks = VeilService::space_lock_for_container(&session.veil_id)?;
            let control = Arc::new(crate::transfer::queue::ConflictQueue::default());
            *service
                .exports
                .lock()
                .map_err(|_| ServiceError::StateUnavailable)? = Some(Arc::clone(&control));

            let _registration = crate::transfer::driver::Registration(&service.exports);
            let mut options = crate::storage::locks::default_options();
            options.cancellation = Some(service.progress.cancellation_flag());
            let manager =
                VeilManager::for_veil(session.path, session.veil_id).with_lock_options(options);
            crate::export_pipeline::run(
                &manager,
                &session.password,
                names,
                Path::new(&destination),
                &service.progress,
                &control,
                true,
            )?;

            Ok(())
        })
    })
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
                progress: &service.progress,
                slot: &service.exports,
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
                &progress,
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

impl VeilService {
    /// 把一个会话文件发布到精确外部目标，拒绝覆盖。
    /// 入参：name 为内部文件路径；destination（&str）为非空本地文件路径。
    /// 返回值：bool为底层unstable模式提示，当前申请SharedWrite，正常成功为false；不是截断或导出条数。
    /// 异常：目标空、未打开、占用、不支持发布、密码/锁/解密/文件/数据库错误传播。
    /// 注意事项：用Session快照完成操作，不持续持会话Mutex；单文件底层入口没有流式导出完整的父链/容器内部目标检查，调用方应提供合适位置。发布后同步失败可能已生成文件。
    pub(crate) fn export_file(&self, name: &str, destination: &str) -> Result<bool, ServiceError> {
        if destination.is_empty() {
            return Err(ServiceError::InvalidInput("请选择导出位置"));
        }
        let session = self.session_snapshot()?;
        let manager = VeilManager::for_veil(session.path.clone(), session.veil_id.clone());
        Ok(manager.extract_file_without_overwrite_with_status(
            name,
            Path::new(destination),
            session.password.as_str(),
        )?)
    }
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
mod session_tests {
    use super::*;
    use crate::{ServiceRequest, ServiceResponse, session::stream_import_fixture};
    use veil_core::protocol::Phase;
    use veil_protocol::{SessionImportAction, SessionImportResolution};
    /// 为交互导出测试启动请求线程，使测试主线程能轮询/决定冲突。
    /// 入参：app（&VeilService）为共享服务；names（`Vec<String>`）为内部选择；destination（&Path）为外部目标。
    /// 返回值：`JoinHandle<Result<ServiceResponse, ServiceError>>`，等待后取得最终请求结果。
    /// 异常：线程创建失败可panic，请求错误在线程结果内，线程panic经join体现。
    /// 注意事项：Clone共享同一状态；路径按有损字符串传入，仅测试使用，调用方负责结束或取消任务。
    fn run_stream_export(
        app: &VeilService,
        names: Vec<String>,
        destination: &Path,
    ) -> std::thread::JoinHandle<Result<ServiceResponse, ServiceError>> {
        let app = app.clone();
        let destination = destination.to_string_lossy().into_owned();
        std::thread::spawn(move || {
            app.execute(ServiceRequest::StreamSessionExport { names, destination })
        })
    }
    /// 为测试轮询导出冲突批次，直到出现待审核目标。
    /// 入参：app（&VeilService）为运行请求的共享服务。
    /// 返回值：ConflictBatch，含本批token、目标视图和发现文件数。
    /// 异常：轮询服务错误unwrap panic；观察超过20秒则请求取消并panic。
    /// 注意事项：每10ms重试，单次请求耗时也算在内；超时只发取消，不保证返回前工作线程已结束。
    fn await_export_conflicts(app: &VeilService) -> crate::import_pipeline::ConflictBatch {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        loop {
            if let ServiceResponse::ImportConflicts(Some(batch)) = app
                .execute(ServiceRequest::PollSessionExportConflicts)
                .unwrap()
            {
                return batch;
            }
            if std::time::Instant::now() > deadline {
                app.cancel_transfer();
                panic!("未收到导出冲突");
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
    /// 在测试中等待导出工作线程结束并读取最终业务结果。
    /// 入参：app用于超时发取消；task（`JoinHandle<Result<ServiceResponse, ServiceError>>`）为导出线程。
    /// 返回值：线程结束后返回其原Result。
    /// 异常：等待观察超过20秒请求取消并panic；线程自身panic经join.unwrap使测试失败。
    /// 注意事项：每10ms查is_finished；超时分支不join，协作取消不等于线程已退出。
    fn await_export_end(
        app: &VeilService,
        task: std::thread::JoinHandle<Result<ServiceResponse, ServiceError>>,
    ) -> Result<ServiceResponse, ServiceError> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while !task.is_finished() {
            if std::time::Instant::now() > deadline {
                app.cancel_transfer();
                panic!("导出未结束");
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        task.join().unwrap()
    }
    #[test]
    /// 验证目录导出按批次分页，保留空目录，并把重复选择折叠为单次导出。
    /// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
    /// 返回值：无；正常执行至末尾表示本场景通过。
    /// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
    /// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
    fn stream_export_pages_folders_preserves_empty_directories_and_deduplicates_selection() {
        let (root, manager, app, source) = stream_import_fixture();
        let specs = (0..150)
            .map(|i| crate::veil_ops::AddFileSpec::new(&source, format!("album/{i:03}")))
            .collect::<Vec<_>>();
        manager.add_files(&specs, "password").unwrap();
        manager
            .create_directory("album/nested/empty", "password")
            .unwrap();
        let output = root.path().join("output");
        let task = run_stream_export(
            &app,
            vec!["album".into(), "album/000".into(), "album".into()],
            &output,
        );
        await_export_end(&app, task).unwrap();
        assert!(output.join("album/nested/empty").is_dir());
        for i in 0..150 {
            assert_eq!(
                std::fs::read(output.join(format!("album/{i:03}"))).unwrap(),
                b"original"
            );
        }
        let p = app.transfer_progress();
        assert_eq!(
            (
                p.total_files,
                p.completed_files,
                p.checked_files,
                p.skipped_files
            ),
            (150, 150, 150, 0)
        );
        assert!(p.scan_complete);
        assert_eq!(p.phase, Phase::Completed);
    }
    #[test]
    /// 验证导出遇到冲突时等待用户选择，并在等待期间继续处理不冲突文件、复用目录锁。
    /// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
    /// 返回值：无；正常执行至末尾表示本场景通过。
    /// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
    /// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
    fn stream_export_waits_for_choices_and_reuses_directory_lock() {
        for action in [SessionImportAction::Skip, SessionImportAction::Overwrite] {
            let (root, manager, app, source) = stream_import_fixture();
            manager
                .add_files(
                    &[
                        crate::veil_ops::AddFileSpec::new(&source, "album/same"),
                        crate::veil_ops::AddFileSpec::new(&source, "album/clear"),
                    ],
                    "password",
                )
                .unwrap();
            let output = root.path().join("output");
            std::fs::create_dir_all(output.join("album")).unwrap();
            std::fs::write(output.join("album/same"), b"original").unwrap();
            let task = run_stream_export(&app, vec!["album".into()], &output);
            let batch = await_export_conflicts(&app);
            assert_eq!(batch.conflicts.len(), 1);
            assert!(batch.conflicts[0].same_content);
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while !output.join("album/clear").exists() {
                assert!(std::time::Instant::now() < deadline);
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            let db = manager.open_db("password").unwrap();
            let resources = db
                .conn
                .prepare("SELECT resource_id FROM operation_locks")
                .unwrap()
                .query_map([], |r| r.get::<_, String>(0))
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap();
            assert_eq!(resources.len(), 1);
            assert!(resources[0].contains("veil-dir:"));
            let cached: i64 = db
                .conn
                .query_row("SELECT count(*) FROM file_hash", [], |r| r.get(0))
                .unwrap();
            // 夹具预先放入一个源文件，当前导出目录另有两个文件。
            assert_eq!(cached, 3);
            drop(db);
            app.execute(ServiceRequest::ResolveSessionExportConflicts {
                id: batch.id,
                resolutions: vec![SessionImportResolution {
                    target: batch.conflicts[0].target.clone(),
                    action,
                }],
            })
            .unwrap();
            await_export_end(&app, task).unwrap();
            assert_eq!(app.transfer_progress().completed_files, 2);
            assert_eq!(
                app.transfer_progress().skipped_files,
                if matches!(action, SessionImportAction::Skip) {
                    1
                } else {
                    0
                }
            );
            assert_eq!(
                std::fs::read(output.join("album/same")).unwrap(),
                b"original"
            );
        }
    }
    #[test]
    /// 验证取消时已发布文件保留，未发布的明文暂存内容被清理。
    /// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
    /// 返回值：无；正常执行至末尾表示本场景通过。
    /// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
    /// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
    fn stream_export_cancel_keeps_published_files_and_cleans_unpublished_plaintext() {
        let (root, manager, app, source) = stream_import_fixture();
        manager
            .add_files(
                &[
                    crate::veil_ops::AddFileSpec::new(&source, "album/same"),
                    crate::veil_ops::AddFileSpec::new(&source, "album/clear"),
                ],
                "password",
            )
            .unwrap();
        let output = root.path().join("output");
        std::fs::create_dir_all(output.join("album")).unwrap();
        std::fs::write(output.join("album/same"), b"keep").unwrap();
        let task = run_stream_export(&app, vec!["album".into()], &output);
        let _ = await_export_conflicts(&app);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while app.transfer_progress().completed_files == 0 {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(app.cancel_transfer());
        assert!(await_export_end(&app, task).is_err());
        assert_eq!(app.transfer_progress().phase, Phase::Cancelled);
        assert_eq!(std::fs::read(output.join("album/same")).unwrap(), b"keep");
        assert_eq!(
            std::fs::read(output.join("album/clear")).unwrap(),
            b"original"
        );
        assert_eq!(std::fs::read_dir(output.join("album")).unwrap().count(), 2);
        assert!(matches!(
            app.execute(ServiceRequest::PollSessionExportConflicts)
                .unwrap(),
            ServiceResponse::ImportConflicts(None)
        ));
    }
    #[test]
    /// 验证复核后目标被外部改动时拒绝覆盖，并禁止把明文导出到容器内部。
    /// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
    /// 返回值：无；正常执行至末尾表示本场景通过。
    /// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
    /// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
    fn stream_export_rejects_changed_overwrite_target_and_internal_plaintext_destination() {
        let (root, manager, app, _) = stream_import_fixture();
        let output = root.path().join("out");
        std::fs::write(&output, b"before").unwrap();
        let task = run_stream_export(&app, vec!["file".into()], &output);
        let batch = await_export_conflicts(&app);
        std::fs::write(&output, b"changed after review").unwrap();
        app.execute(ServiceRequest::ResolveSessionExportConflicts {
            id: batch.id,
            resolutions: vec![SessionImportResolution {
                target: batch.conflicts[0].target.clone(),
                action: SessionImportAction::Overwrite,
            }],
        })
        .unwrap();
        assert!(await_export_end(&app, task).is_err());
        assert_eq!(std::fs::read(&output).unwrap(), b"changed after review");
        assert_eq!(app.transfer_progress().completed_files, 0);
        assert!(
            app.execute(ServiceRequest::StreamSessionExport {
                names: vec!["file".into()],
                destination: manager
                    .veil_dir
                    .join("plain")
                    .to_string_lossy()
                    .into_owned()
            })
            .is_err()
        );
        assert!(!manager.veil_dir.join("plain").exists());
        assert_eq!(
            std::fs::read_dir(root.path())
                .unwrap()
                .filter(|e| e
                    .as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".tmp"))
                .count(),
            0
        );
    }
    #[test]
    /// 验证密文认证失败时删除部分导出文件，已有相邻目标不受影响。
    /// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
    /// 返回值：无；正常执行至末尾表示本场景通过。
    /// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
    /// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
    fn stream_export_authentication_failure_removes_partial_plaintext() {
        let (root, manager, app, _) = stream_import_fixture();
        let node = manager
            .open_db("password")
            .unwrap()
            .resolve("file")
            .unwrap()
            .unwrap();
        let cipher = manager.veil_dir.join(node.cipher().unwrap());
        let mut bytes = std::fs::read(&cipher).unwrap();
        *bytes.last_mut().unwrap() ^= 1;
        std::fs::write(cipher, bytes).unwrap();
        let output = root.path().join("output");
        std::fs::create_dir(&output).unwrap();
        std::fs::write(output.join("keep"), b"existing").unwrap();
        assert!(
            app.execute(ServiceRequest::StreamSessionExport {
                names: vec!["file".into()],
                destination: output.join("exported").to_string_lossy().into_owned(),
            })
            .is_err()
        );
        assert!(!output.join("exported").exists());
        assert_eq!(std::fs::read_dir(&output).unwrap().count(), 1);
        assert_eq!(std::fs::read(output.join("keep")).unwrap(), b"existing");
        assert_eq!(app.transfer_progress().completed_files, 0);
    }

    #[test]
    /// 验证冲突队列达到上限后扫描仍会继续，并通过取消结束尚未决策的任务。
    /// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
    /// 返回值：无；正常执行至末尾表示本场景通过。
    /// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
    /// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
    fn stream_export_unbounded_discovery_continues_when_conflicts_are_full() {
        let (root, manager, app, source) = stream_import_fixture();
        manager
            .add_files(
                &(0..180)
                    .map(|i| crate::veil_ops::AddFileSpec::new(&source, format!("album/{i:03}")))
                    .collect::<Vec<_>>(),
                "password",
            )
            .unwrap();
        let output = root.path().join("output");
        std::fs::create_dir_all(output.join("album")).unwrap();
        for i in 0..180 {
            std::fs::write(output.join(format!("album/{i:03}")), b"original").unwrap();
        }
        let task = run_stream_export(&app, vec!["album".into()], &output);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        loop {
            let p = app.transfer_progress();
            if p.scan_complete && p.waiting_files == 128 {
                assert_eq!(p.total_files, 180);
                break;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(app.cancel_transfer());
        assert!(await_export_end(&app, task).is_err());
        assert_eq!(app.transfer_progress().completed_files, 0);
        assert_eq!(
            std::fs::read_dir(output.join("album")).unwrap().count(),
            180
        );
    }
}

#[cfg(test)]
mod command_tests {
    use super::*;
    use crate::session::streaming_fixture;
    use crate::veil_ops::AddFileSpec;
    #[test]
    /// 验证进度回调发生 panic 时先取消后台传输，再等待线程退出，避免任务泄漏。
    /// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
    /// 返回值：无；正常执行至末尾表示本场景通过。
    /// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
    /// 异常：测试准备或断言失败会 panic；场景中预期的错误由测试体捕获或核对，不作为生产错误返回。
    fn command_transfer_callback_panic_cancels_the_worker_before_joining() {
        let (root, manager, handle) = streaming_fixture();
        let source = root.path().join("source");
        std::fs::write(&source, b"original").unwrap();
        manager.add_file(&source, "password").unwrap();
        let output = root.path().join("output");
        std::fs::write(&output, b"keep").unwrap();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = handle.stream_export(
                "source",
                &output,
                "password",
                |_| panic!("模拟调用方中断"),
                |_| {},
            );
        }));
        assert!(result.is_err());
        assert_eq!(std::fs::read(&output).unwrap(), b"keep");
    }

    #[test]
    /// 验证命令行导出取消后已发布文件保留，未发布的暂存明文被清理。
    /// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
    /// 返回值：无；正常执行至末尾表示本场景通过。
    /// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
    /// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
    fn command_export_cancellation_preserves_published_files_and_cleans_staging() {
        let (root, manager, handle) = streaming_fixture();
        let source = root.path().join("source");
        std::fs::write(&source, b"original").unwrap();
        manager
            .add_files(
                &[
                    AddFileSpec::new(&source, "album/same"),
                    AddFileSpec::new(&source, "album/clear"),
                ],
                "password",
            )
            .unwrap();
        let output = root.path().join("out");
        std::fs::create_dir_all(output.join("album")).unwrap();
        std::fs::write(output.join("album/same"), b"keep").unwrap();
        let result = handle.stream_export(
            "album",
            &output,
            "password",
            |_| {
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
                while !output.join("album/clear").exists() {
                    assert!(std::time::Instant::now() < deadline);
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                Err(VeilError::Cancelled)
            },
            |_| {},
        );
        assert!(matches!(
            result,
            Err(ServiceError::Core(VeilError::Cancelled))
        ));
        assert_eq!(std::fs::read(output.join("album/same")).unwrap(), b"keep");
        assert_eq!(
            std::fs::read(output.join("album/clear")).unwrap(),
            b"original"
        );
        assert_eq!(std::fs::read_dir(output.join("album")).unwrap().count(), 2);
    }
}
