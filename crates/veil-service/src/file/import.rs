//! 文件导入。会话选择目录，终端允许映射新名字。锁和冲突队列随任务释放，取消不撤销已提交批次。

use crate::error::{Result as CoreResult, VeilError};
use crate::file_ops;
use crate::storage::{
    container::{self, DataKey, Node},
    id, invalid, json,
    locks::{self, LeaseGuard, LockMode},
    now,
};
use crate::veil_ops::{VeilManager, deepest_directory, fault, normalize_veil_dir, split_parent};
use crate::version::VersionSnapshot;
use crate::{ContainerView, session::container_view};
use crate::{ServiceError, VeilService};
use crate::{
    container::resolve::{ContainerHandle, prepare_container},
    transfer::driver::Driver,
    transfer::queue::ConflictQueue,
};
use rusqlite::{TransactionBehavior, params};
use std::sync::{Mutex, OnceLock};
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use veil_core::{progress::Snapshot, protocol::Operation};
use veil_protocol::command::TransferResult;
use walkdir::WalkDir;

/// 一次性导入。先以容器、目标目录与来源组合防重，再登记进度，按时间或数量合并提交。
pub fn execute(
    service: &VeilService,
    sources: Vec<String>,
    directory: String,
) -> Result<ContainerView, ServiceError> {
    service.trace("ImportSessionFiles", true, || {
        let guard = service.register_import(&sources, &directory)?;
        service.transfer(Operation::Import, || {
            service.import_sources(sources, directory, &guard.key.container)
        })
    })
}

/// 图形端流式导入只选择目录，不解析终端的目标命名语法。非冲突项可以先提交。
pub fn stream(
    service: &VeilService,
    sources: Vec<String>,
    directory: String,
) -> Result<ContainerView, ServiceError> {
    service.trace("StreamSessionImport", true, || {
        let guard = service.register_import(&sources, &directory)?;
        service.transfer(Operation::Import, || {
            let expected = guard.key.container.as_path();
            let session = service.session_snapshot()?;

            let _container_locks = VeilService::space_lock_for_container(&session.veil_id)?;
            if session.path != expected {
                return Err(ServiceError::InvalidInput("容器已切换，请重新导入"));
            }
            let control = Arc::new(crate::import_pipeline::ImportConflictQueue::default());
            *service
                .imports
                .lock()
                .map_err(|_| ServiceError::StateUnavailable)? = Some(Arc::clone(&control));
            let _registration = crate::transfer::driver::Registration(&service.imports);
            let mut options = crate::storage::locks::default_options();
            options.cancellation = Some(service.progress.cancellation_flag());
            let manager =
                VeilManager::for_veil(session.path, session.veil_id).with_lock_options(options);
            // 图形端没有单项重命名。管线仅提交已就绪的批次，未决冲突不堵塞其他文件。
            crate::import_pipeline::run_mapped(
                &manager,
                session.password.as_str(),
                sources,
                directory,
                &service.progress,
                &control,
                None,
            )?;
            // 已提交的文件在视图刷新失败时保留。
            Ok(container_view(
                &manager.veil_dir,
                &manager.read_meta(&session.password)?,
            ))
        })
    })
}

/// 终端使用可复用句柄和单独的目标表达式。进度和冲突使用当前实例，任务退出时注销。
pub fn mapped(
    service: &VeilService,
    id: &str,
    password: &str,
    source: &Path,
    destination: Option<&str>,
) -> Result<TransferResult, ServiceError> {
    let handle = service.handle(id)?;
    service.trace("StreamImport", true, || {
        veil_core::logging::remember_sensitive(password);
        handle.import_with(
            source,
            destination,
            password,
            Driver::Network {
                progress: &service.progress,
                slot: &service.imports,
            },
        )
    })
}

/// 只解析终端流式导入的单个目标，图形端直接把所选目录交给管线。
/// 文件的末尾分隔符表示目录，目录来源则允许映射到根。路径非法时尚未启动传输。
fn mapped_target(source: &Path, destination: Option<&str>) -> Result<String, ImportError> {
    // 来源必须先存在，否则没有可导入的内容。
    if !source.exists() {
        return Err(ImportError::SourceNotFound(source.to_owned()));
    }
    // name 是来源自身的文件名/目录名，将作为容器内的最终名称。
    let name = source
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| ImportError::InvalidDestination(source.display().to_string()))?;
    // 按来源类型推导容器内目标路径：
    // 文件 + 以 '/'/'\\' 结尾的目的地 = 把文件名拼进该目录；
    // 目录导入时 destination 是目录的新名字（不允许空串）。
    let target = if source.is_file() {
        match destination {
            Some(path) if is_directory_target(path) => {
                let path = path.trim_end_matches(['/', '\\']);
                if path.is_empty() {
                    name.to_owned()
                } else {
                    format!("{path}/{name}")
                }
            }
            Some(path) => path.to_owned(),
            None => name.to_owned(),
        }
    } else if source.is_dir() {
        match destination {
            Some("") => return Err(ImportError::InvalidDestination(String::new())),
            Some(path) => path.trim_end_matches(['/', '\\']).to_owned(),
            None => name.to_owned(),
        }
    } else {
        return Err(ImportError::NotFile(source.to_owned()));
    };
    // 规范化为容器内路径（去首尾斜杠、拒绝非法片段）；目录导入到根目录时允许空串。
    let target = if target.is_empty() && source.is_dir() {
        target
    } else {
        crate::veil_ops::normalize_veil_dir(&target)
            .map_err(|_| ImportError::InvalidDestination(target.clone()))?
    };
    Ok(target)
}

impl ContainerHandle {
    /// 功能：将一个普通文件或目录流式导入本句柄指向的容器，并把目标占用交给调用方逐条决策。
    /// 入参：self: &ContainerHandle 为已定位容器入口；source: &Path 为存在且可表示为 UTF-8 的文件/目录；destination: `Option<&str>` 为容器内目标，
    /// 文件末尾分隔符表示放入目录，目录空字符串拒绝，其他按目标映射与规范化规则处理；password: &str 为本次口令；
    /// decide: FnMut(&ImportConflict)->`Result<ImportDecision,VeilError>` 为冲突回调；report: FnMut(Snapshot) 为同步进度回调。
    /// 返回值：Ok(TransferResult)，含总量、已处理量及跳过量；单文件可附 target，确有非跳过完成项时再回查 encrypted_name。空目录的特定“无文件可添加”结果被转为成功。
    /// 异常：来源/目标、密码、流水线、冲突拒绝、取消、线程异常及完成后回查数据库失败均返回 ServiceError；回调 panic 原样传播。
    /// 注意事项：后台先 open_db 认证，再执行带文件/目录租约的导入；本方法同步等待真实收尾，不更改句柄保存的会话密码。
    /// 已提交文件在后续失败时可能保留；返回前仍会依据 source.is_file 选择单文件展示字段，调用方应保持源类型稳定。
    pub fn stream_import(
        &self,
        source: &Path,
        destination: Option<&str>,
        password: &str,
        mut decide: impl FnMut(&ImportConflict) -> Result<ImportDecision, VeilError>,
        mut report: impl FnMut(Snapshot),
    ) -> Result<TransferResult, ServiceError> {
        self.import_with(
            source,
            destination,
            password,
            Driver::Local {
                decide: &mut decide,
                report: &mut report,
            },
        )
    }

    /// 以指定决议来源执行同一组路径检查、传输和统计，文件内容始终在本机管线内处理。
    fn import_with(
        &self,
        source: &Path,
        destination: Option<&str>,
        password: &str,
        driver: Driver<'_, crate::import_pipeline::Work>,
    ) -> Result<TransferResult, ServiceError> {
        use crate::import::ImportError;
        let target = mapped_target(source, destination)?;
        // 导入流水线以字符串路径接收来源（CLI 参数风格）。
        let source_text = source
            .to_str()
            .ok_or_else(|| ImportError::InvalidDestination(source.display().to_string()))?
            .to_owned();
        // 进度对象与冲突队列：驱动线程和工作线程共享。
        let progress = driver.progress();
        let control = Arc::new(ConflictQueue::default());
        // 把取消标志挂到文件租约选项上，用户取消时等待租约的线程一并退出。
        let mut options = crate::storage::locks::default_options();
        options.cancellation = Some(progress.cancellation_flag());
        let manager = self.manager().with_lock_options(options);
        let result = driver.run(Operation::Import, &progress, &control, || {
            // 提前认证，将错误密码直接交给 CLI 错误码映射，不包装成单文件失败。
            drop(manager.open_db(password)?);
            // 真正的导入流水线：扫描来源、加密写盘、冲突入队。
            let result = crate::import_pipeline::run_mapped(
                &manager,
                password,
                vec![source_text],
                String::new(),
                &progress,
                &control,
                Some(target.clone()),
            );
            // 空文件夹视为成功（无文件可导），避免把用户误操作当成失败。
            match result {
                Err(ServiceError::InvalidInput("选择的文件夹没有可添加的文件")) => {
                    Ok(())
                }
                result => result,
            }
        });
        result?;
        let snapshot = progress.snapshot();
        // 单文件且确实完成了导入时，回查数据库取新密文文件名（随机 .enc 名）用于展示。
        let encrypted_name =
            if source.is_file() && snapshot.completed_files > snapshot.skipped_files {
                manager
                    .open_db(password)?
                    .resolve(&target)?
                    .and_then(|node| node.cipher_name)
            } else {
                None
            };
        Ok(TransferResult {
            total_files: snapshot.total_files,
            completed_files: snapshot.completed_files,
            skipped_files: snapshot.skipped_files,
            // 目录导入不返回单个目标路径。
            target: source.is_file().then_some(target),
            encrypted_name,
        })
    }
}

/// 导入任务的去重键：相同容器 + 相同来源路径集合 + 相同目标目录视为重复任务。
/// 注意只比较「用户选择的路径」，不比较文件内容——内容变化不改变任务身份。
#[derive(Clone, Hash, PartialEq, Eq)]
struct ImportKey {
    /// 容器目录（会话位置，天然区分不同容器）。
    container: PathBuf,
    /// 用户选择的来源路径集合（绝对路径、排序去重后比较）。
    source_paths: Vec<PathBuf>,
    /// 容器内目标目录（规范化后）。
    destination: String,
}

/// 取得本进程所有服务实例共用的导入去重登记簿。
/// 入参：无。
/// 返回值：`Arc<Mutex<HashSet<ImportKey>>>`，集合每项为一个尚未撤销登记的来源集合/目标/容器键。
/// 异常：无Result错误返回。
/// 注意事项：仅进程内共享，不阻止其他进程相同任务；集合只存路径身份，不比较来源内容。
fn import_registry() -> Arc<Mutex<HashSet<ImportKey>>> {
    static REGISTRY: OnceLock<Arc<Mutex<HashSet<ImportKey>>>> = OnceLock::new();
    Arc::clone(REGISTRY.get_or_init(|| Arc::new(Mutex::new(HashSet::new()))))
}

/// 导入任务登记守卫（RAII）：插入登记簿成功后持有，请求结束析构时移除自身键，
/// 保证重复判断在任务真正结束时才解除。
struct ImportGuard {
    /// 全局登记簿的引用。
    active: Arc<Mutex<HashSet<ImportKey>>>,
    /// 本任务自己的键（析构时移除）。
    key: ImportKey,
}

impl Drop for ImportGuard {
    /// 在导入请求退出时移除其去重键，允许后续重试。
    /// 入参：self（&mut ImportGuard）保存全局登记簿及本请求ImportKey。
    /// 返回值：无，移除对应HashSet条目。
    /// 异常：Mutex中毒时into_inner恢复，不返回错误。
    /// 注意事项：登记取消不撤销已经提交的导入；先前工作应在此守卫作用域结束前收敛。
    fn drop(&mut self) {
        let mut active = self
            .active
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        active.remove(&self.key);
    }
}

impl VeilService {
    /// 在执行前登记本次导入的来源集合与目标，拒绝同进程重复请求。
    /// 入参：self 提供会话目录快照；sources（&[String]）每项本地来源；directory（&str）为空表示容器根，否则规范化。
    /// 返回值：ImportGuard，持有本次唯一ImportKey，释放时移除。
    /// 异常：未解锁为NotOpen；路径解析、目标非法或状态锁中毒返回相应错误；键已存在为DuplicateImport。
    /// 注意事项：来源只std::path::absolute后排序去重，不canonicalize符号链接，不完全消除“..”；内容变化不改变任务键。容器路径从独立RwLock读，后续必须再核对会话未切换。
    fn register_import(
        &self,
        sources: &[String],
        directory: &str,
    ) -> Result<ImportGuard, ServiceError> {
        // 目标目录规范化（空串保持空串，表示根目录）。
        let destination = if directory.is_empty() {
            String::new()
        } else {
            crate::veil_ops::normalize_veil_dir(directory)?
        };
        // 会话容器目录来自字段 3 的快照（只读锁快速读取）。
        let container = self
            .directory
            .read()
            .map_err(|_| ServiceError::StateUnavailable)?
            .clone()
            .ok_or(ServiceError::NotOpen)?;
        // 来源逐一转为绝对写法；不解析符号链接，含“..”或别名的同一来源仍可能得到不同键。
        let mut source_paths = Vec::with_capacity(sources.len());
        for source in sources {
            source_paths.push(
                std::path::absolute(source).map_err(|source| ServiceError::Io {
                    operation: "无法解析导入来源路径",
                    source,
                })?,
            );
        }
        // 排序 + 去重：顺序无关、重复选择不算新任务。
        source_paths.sort();
        source_paths.dedup();
        let key = ImportKey {
            container,
            source_paths,
            destination,
        };
        let registry = import_registry();
        let mut active = registry
            .lock()
            .map_err(|_| ServiceError::StateUnavailable)?;
        // insert 返回 false 说明同键任务已在运行。
        if !active.insert(key.clone()) {
            return Err(ServiceError::DuplicateImport);
        }
        drop(active);
        Ok(ImportGuard {
            active: registry,
            key,
        })
    }
}

impl VeilService {
    /// 读取本机批量提交设置后执行普通会话导入。
    /// 入参：sources（`Vec<String>`）每项本地文件/目录；directory（String）为内部导入根，空为根；expected_container（&Path）为登记时容器目录。
    /// 返回值：成功返回导入后ContainerView。
    /// 异常：设置读取、输入/会话/文件/事务/取消或最终视图读取失败返回ServiceError。
    /// 注意事项：普通导入先收集全部文件，与流式扫描队列入口不同；提交间隔和数量取自应用设置，已提交文件不随后续失败回滚。
    fn import_sources(
        &self,
        sources: Vec<String>,
        directory: String,
        expected_container: &Path,
    ) -> Result<ContainerView, ServiceError> {
        let settings = crate::storage::app::AppStore::global()?;
        let commit_interval =
            std::time::Duration::from_secs(settings.import_commit_interval_seconds()?);
        let commit_count = settings.import_commit_count()?;
        self.import_sources_with_interval(
            sources,
            directory,
            expected_container,
            commit_interval,
            commit_count,
        )
    }

    /// 收集全部来源后并行准备密文，由调用线程按数量/时间分批提交。
    /// 入参：sources 非空来源路径列表；directory 为内部目标目录，空为根；expected_container 为必须匹配的Session目录快照；commit_interval（Duration）为本批首项后等待阈值；commit_count（usize）须大于0，为本地待提交队列项数量阈值。
    /// 返回值：处理收敛且最后元数据读取成功返回ContainerView；同名内容相同的文件可自动跳过。
    /// 异常：输入/重复或互相包含目标、会话变化/锁/密码/文件/事务错误返回ServiceError；取消及文件失败携带完成/跳过数；子线程panic传播。
    /// 注意事项：不提供交互覆盖队列；文件清单全量驻内存，完成通道容量8，阈值触发还受调度/数据库影响。commit_count=0未在此验证，调用方须保证有效以免无法推进；已提交批次保留，取消仅在cancel_requested且未全完成时报告。
    fn import_sources_with_interval(
        &self,
        sources: Vec<String>,
        directory: String,
        expected_container: &Path,
        commit_interval: std::time::Duration,
        commit_count: usize,
    ) -> Result<ContainerView, ServiceError> {
        if sources.is_empty() {
            return Err(ServiceError::InvalidInput("请选择文件或文件夹"));
        }
        let directory = if directory.is_empty() {
            String::new()
        } else {
            crate::veil_ops::normalize_veil_dir(&directory)?
        };
        let session = self
            .session
            .lock()
            .map_err(|_| ServiceError::StateUnavailable)?
            .clone()
            .ok_or(ServiceError::NotOpen)?;
        let _container_locks = Self::space_lock_for_container(&session.veil_id)?;
        if session.path != expected_container {
            return Err(ServiceError::InvalidInput("容器已切换，请重新导入"));
        }
        let manager = VeilManager::for_veil(session.path.clone(), session.veil_id.clone());
        // 全量待导入规格：每项一个本地文件及内部目标；收集完成后按索引分配给工作线程。
        let mut files = Vec::new();
        // 每个来源目录在容器里的映射根；批量持共享写租约，文件来源不增加目录范围。
        let mut directory_paths = Vec::new();
        // 本次所有文件目标逻辑路径集合，用于拒绝同名映射和文件/后代路径冲突。
        let mut targets = std::collections::HashSet::new();
        for source in sources {
            if veil_core::progress::check_cancelled().is_err() {
                return Err(ServiceError::ImportCancelled {
                    completed: 0,
                    skipped: 0,
                });
            }
            let path = Path::new(&source);
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .ok_or(ServiceError::InvalidInput("文件名称无效"))?;
            let is_directory = path.is_dir();
            let destination = if is_directory {
                if directory.is_empty() {
                    name.to_owned()
                } else {
                    format!("{directory}/{name}")
                }
            } else if directory.is_empty() {
                String::new()
            } else {
                format!("{directory}/")
            };
            if is_directory {
                directory_paths.push(destination.clone());
            }
            let collected = crate::import::collect_add_specs(
                path,
                if destination.is_empty() {
                    None
                } else {
                    Some(&destination)
                },
            )
            .map_err(|error| match error {
                crate::import::ImportError::Cancelled => ServiceError::ImportCancelled {
                    completed: 0,
                    skipped: 0,
                },
                other => ServiceError::Import(other),
            })?;
            for spec in collected {
                if !targets.insert(spec.target.clone()) {
                    return Err(ServiceError::InvalidInput("选择的文件包含相同目标路径"));
                }
                files.push(spec.without_overwrite());
            }
        }
        if files.is_empty() {
            return Err(ServiceError::InvalidInput("选择的文件夹没有可添加的文件"));
        }
        // 明文总字节估计；任一来源metadata不可得或累加溢出即改None，文件处理时仍会再次读取来源。
        let mut total = Some(0u64);
        for file in &files {
            if veil_core::progress::check_cancelled().is_err() {
                return Err(ServiceError::ImportCancelled {
                    completed: 0,
                    skipped: 0,
                });
            }
            total = total.and_then(|total| total.checked_add(file.source.metadata().ok()?.len()));
        }
        for target in &targets {
            if veil_core::progress::check_cancelled().is_err() {
                return Err(ServiceError::ImportCancelled {
                    completed: 0,
                    skipped: 0,
                });
            }
            for (index, _) in target.match_indices('/') {
                if targets.contains(&target[..index]) {
                    return Err(ServiceError::InvalidInput("选择的文件包含冲突的目标路径"));
                }
            }
        }
        directory_paths.sort();
        directory_paths.dedup();
        let (directory_guard, locked_directories) = if directory_paths.is_empty() {
            (None, Vec::new())
        } else {
            match manager.lock_import_directories(
                &directory_paths,
                session.password.as_str(),
                self.progress.cancellation_flag(),
            ) {
                Ok((guard, directories)) => (Some(Arc::new(guard)), directories),
                Err(_) if veil_core::progress::check_cancelled().is_err() => {
                    return Err(ServiceError::ImportCancelled {
                        completed: 0,
                        skipped: 0,
                    });
                }
                Err(error) => return Err(error.into()),
            }
        };
        veil_core::progress::start(total);
        veil_core::progress::set_file_count(files.len());
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        let worker_count = veil_core::progress::worker_count(files.len());
        veil_core::progress::set_parallel_workers(worker_count);
        // 下一个待领取files索引；fetch_add确保同一请求只由一个工作线程领取。
        let next = AtomicUsize::new(0);
        let stopped = AtomicBool::new(false);
        let failure = Mutex::new(None);
        let transaction_gate = Mutex::new(());
        let owner = crate::execution::ExecutionService::global()
            .map_err(|source| ServiceError::Io {
                operation: "无法初始化导入执行上下文",
                source,
            })?
            .runtime()
            .current_context()
            .owner()
            .clone();
        /// 后台工作线程的退出守卫：负责减少运行数，并在 panic 时通知任务停止。
        struct WorkerEnd<'a> {
            /// 当前并行任务仍在运行的工作线程数量。
            remaining: Arc<AtomicUsize>,
            /// 共享停止标记；线程异常退出时置为 true。
            stopped: &'a AtomicBool,
        }
        impl Drop for WorkerEnd<'_> {
            /// 在普通导入工作线程退出时减少运行数，panic时同时通知管线停止。
            /// 入参：self（&mut WorkerEnd）含共享remaining原子计数和stopped引用。
            /// 返回值：无，每个工作线程退出一次就将remaining减1。
            /// 异常：不捕获原panic，不返回错误。
            /// 注意事项：Release写入与主线程Acquire读取配合；计数为0只表示加密工作线程结束，待提交队列可能尚未清空。
            fn drop(&mut self) {
                if std::thread::panicking() {
                    self.stopped.store(true, Ordering::Release);
                }
                self.remaining.fetch_sub(1, Ordering::Release);
            }
        }
        let logging_context = veil_core::logging::capture_context();
        std::thread::scope(|scope| {
            let logging_context = &logging_context;
            // 队列及待提交批次均限制数量，避免长间隔导入时无限累积租约。
            const QUEUE_LIMIT: usize = 8;
            let (sender, receiver) = veil_core::queue::BoundedQueue::new(QUEUE_LIMIT).split();
            let remaining_workers = Arc::new(AtomicUsize::new(worker_count));
            let directories = Arc::new(crate::directory_cache::DirectoryCache::default());
            for _ in 0..worker_count {
                let progress = self.progress.clone();
                let manager = &manager;
                let files = &files;
                let next = &next;
                let stopped = &stopped;
                let failure = &failure;
                let transaction_gate = &transaction_gate;
                let password = session.password.as_str();
                let directory_guard = directory_guard.as_ref();
                let locked_directories = &locked_directories;
                let remaining_workers = Arc::clone(&remaining_workers);
                let context = crate::veil_ops::ImportBatchContext {
                    directories: directories.clone(),
                    sender: sender.clone(),
                    directory_guard: directory_guard.cloned(),
                    owner: owner.clone(),
                };
                scope.spawn(move || {
                    let _logging = logging_context.attach();
                    let _end = WorkerEnd {
                        remaining: remaining_workers,
                        stopped,
                    };
                    let _attachment = progress.attach();
                    loop {
                        if stopped.load(Ordering::Acquire)
                            || veil_core::progress::check_cancelled().is_err()
                        {
                            break;
                        }
                        let index = next.fetch_add(1, Ordering::Relaxed);
                        let Some(file) = files.get(index) else { break };
                        veil_core::progress::begin_file(&file.target);
                        let directory = locked_directories
                            .iter()
                            .filter(|directory| directory.covers(&file.target))
                            .max_by_key(|directory| directory.path_len());
                        let scoped_guard = directory_guard.map(Arc::as_ref).zip(directory);
                        match import_one_file(
                            manager,
                            file,
                            password,
                            scoped_guard,
                            transaction_gate,
                            &context,
                        ) {
                            Ok(true) => veil_core::progress::file_done(true),
                            Ok(false) => {}
                            Err(veil_core::error::VeilError::Cancelled) => {
                                stopped.store(true, Ordering::Release);
                                break;
                            }
                            Err(error) => {
                                stopped.store(true, Ordering::Release);
                                let mut failure = failure.lock().unwrap_or_else(|e| e.into_inner());
                                if failure.is_none() {
                                    *failure = Some((file.target.clone(), error));
                                }
                                break;
                            }
                        }
                    }
                });
            }
            drop(sender);
            // 当前尚未提交的QueuedImport集合；此普通流程每个队列项由import_one_file准备一份文件。
            let mut pending = Vec::new();
            // 第一项进入当前pending时设置截止时刻；后续新项不延后它，提交/取消后重置。
            let mut deadline = None;
            loop {
                let remaining = deadline
                    .map(|at: std::time::Instant| {
                        at.saturating_duration_since(std::time::Instant::now())
                    })
                    .unwrap_or(std::time::Duration::from_millis(20));
                let wait = remaining.min(std::time::Duration::from_millis(20));
                let mut disconnected = false;
                if pending.len() < commit_count {
                    match receiver.recv_batch_timeout(commit_count - pending.len(), wait) {
                        Ok(items) => {
                            if pending.is_empty() {
                                deadline = Some(std::time::Instant::now() + commit_interval);
                            }
                            pending.extend(items);
                        }
                        Err(veil_core::queue::RecvError::Closed) => disconnected = true,
                        Err(
                            veil_core::queue::RecvError::Timeout
                            | veil_core::queue::RecvError::Empty,
                        ) => {}
                        Err(veil_core::queue::RecvError::Cancelled) => disconnected = true,
                    }
                } else if !wait.is_zero() {
                    std::thread::sleep(wait);
                }
                if !pending.is_empty() {
                    if remaining_workers.load(Ordering::Acquire) == 0 {
                        if let Ok(items) = receiver.try_recv_batch(commit_count - pending.len()) {
                            pending.extend(items);
                        }
                    }
                    let stop = stopped.load(Ordering::Acquire)
                        || veil_core::progress::check_cancelled().is_err();
                    if stop
                        || disconnected
                        || pending.len() >= commit_count
                        || remaining_workers.load(Ordering::Acquire) == 0
                        || deadline.is_some_and(|at| std::time::Instant::now() >= at)
                    {
                        // 数量/时间/断连/线程结束/停止任一条件达到，取走整批处理；队列中的其他项留待下一轮。
                        let batch = std::mem::take(&mut pending);
                        deadline = None;
                        if stop {
                            VeilManager::cancel_import_batch(batch);
                        } else {
                            let first_target = batch[0].target().to_owned();
                            let _gate = transaction_gate
                                .lock()
                                .unwrap_or_else(|error| error.into_inner());
                            if let Err(error) = manager.commit_import_batch(
                                batch,
                                session.password.as_str(),
                                &stopped,
                            ) {
                                stopped.store(true, Ordering::Release);
                                if !matches!(error, veil_core::error::VeilError::Cancelled) {
                                    let name = match &error {
                                        veil_core::error::VeilError::ImportBatchFailed {
                                            file,
                                            ..
                                        } => file.clone(),
                                        _ => first_target,
                                    };
                                    let mut failure =
                                        failure.lock().unwrap_or_else(|error| error.into_inner());
                                    if failure.is_none() {
                                        *failure = Some((name, error));
                                    }
                                }
                            }
                        }
                    }
                }
                if disconnected {
                    break;
                }
            }
        });
        if let Some(guard) = directory_guard.as_ref() {
            if let Ok(credentials) = guard.credentials() {
                for credential in credentials {
                    let _ = std::fs::remove_dir(
                        manager.veil_dir.join(".staging").join(credential.lock_id),
                    );
                }
            }
        }
        let progress = self.progress.snapshot();
        let completed = progress.completed_files;
        let skipped = progress.skipped_files;
        if let Some((name, source)) = failure.into_inner().unwrap_or_else(|e| e.into_inner()) {
            drop(directory_guard);
            return Err(ServiceError::ImportFileFailed {
                name,
                completed,
                skipped,
                source,
            });
        }
        if progress.cancel_requested && completed < files.len() as u64 {
            return Err(ServiceError::ImportCancelled { completed, skipped });
        }
        veil_core::progress::finalizing();
        Ok(container_view(
            &session.path,
            &manager.read_meta(session.password.as_str())?,
        ))
    }
}

/// 尝试为单个文件准备加密并入提交队列，同名时以哈希判断是否跳过。
/// 入参：manager/password 为目标容器；file（&AddFileSpec）为本地来源及内部目标；directory_guard 为可复用目录守卫/范围；transaction_gate（&`Mutex<()>`）协调准备与提交；batch 为共享缓存/完成队列/持锁身份。
/// 返回值：true表示比较认为相同且再次观察目标存在而跳过；false表示准备结果已入队，尚未保证文件引用提交。
/// 异常：首次非同名错误传播；同名且内容不同/不可判定或比较时源目标缺失映射FileAlreadyExists；其他比较/投递错误传播。
/// 注意事项：目标比较与再次存在检查不在同一事务，仍需后续提交版本保护；同名路径若在比较后消失会再次尝试写入，失败不自动回队。
fn import_one_file(
    manager: &VeilManager,
    file: &crate::veil_ops::AddFileSpec,
    password: &str,
    directory_guard: Option<(
        &crate::storage::locks::LeaseGuard,
        &crate::veil_ops::LockedDirectory,
    )>,
    transaction_gate: &Mutex<()>,
    batch: &crate::veil_ops::ImportBatchContext,
) -> veil_core::error::Result<bool> {
    // 第一次尝试：流式加密写暂存 + 入提交批次（此处不真正提交）。
    let result = manager.add_files_for_import(
        std::slice::from_ref(file),
        password,
        directory_guard,
        transaction_gate,
        batch,
    );
    match result {
        Ok(_) => Ok(false),
        // 目标已被占用：进入内容比较流程（进度进入 verifying 阶段）。
        Err(veil_core::error::VeilError::FileAlreadyExists(_)) => {
            veil_core::progress::verifying();
            use crate::comparison::{
                ComparisonChecks, ConflictOutcome, FileInput, check_file_conflict,
                check_path_conflict,
            };
            // 只按哈希判断「内容是否相同」（省去逐字节比较）。
            let result = check_file_conflict(
                manager,
                &file.target,
                password,
                FileInput::External {
                    path: &file.source,
                    version: None,
                },
                ComparisonChecks {
                    hash: true,
                    ..Default::default()
                },
                directory_guard,
            );
            match result {
                Ok(ConflictOutcome::NoConflict) => {
                    // 内容相同：目标仍在 ⇒ 跳过；目标已被移除 ⇒ 重试写入。
                    if check_path_conflict(manager, &file.target, password, directory_guard)? {
                        Ok(true)
                    } else {
                        // 检测期间目标被移除时重新导入，不能误记为已完成。
                        manager.add_files_for_import(
                            std::slice::from_ref(file),
                            password,
                            directory_guard,
                            transaction_gate,
                            batch,
                        )?;
                        Ok(false)
                    }
                }
                // 内容不同（或文件已消失）：把冲突还原成 FileAlreadyExists 交给上层。
                Ok(_) | Err(veil_core::error::VeilError::FileNotFound(_)) => Err(
                    veil_core::error::VeilError::FileAlreadyExists(file.target.clone()),
                ),
                Err(error) => Err(error),
            }
        }
        Err(error) => Err(error),
    }
}

/// 采集阶段的错误：源不可用、目标无效、遍历失败或用户取消。
#[derive(Debug, thiserror::Error)]
pub enum ImportError {
    /// 当前目录遍历检查点发现用户取消，未返回部分请求列表。
    #[error("导入已中止")]
    Cancelled,
    /// 源路径存在性检查未通过，携带原始本地路径。
    #[error("源路径不存在：{}", .0.display())]
    SourceNotFound(PathBuf),
    /// 源是无法按普通文件或目录处理的节点，携带本地路径。
    #[error("源路径不是文件或目录：{}", .0.display())]
    NotFile(PathBuf),
    /// 目标或默认名称无法解释，携带用于提示的目标/来源描述文本。
    #[error("目标路径无效：{0}")]
    InvalidDestination(String),
    /// 目录枚举/路径转换失败；path 为来源位置，error 为底层错误文案，不是可直接安全导出的日志内容。
    #[error("无法读取目录 {}：{error}", path.display())]
    DirectoryRead { path: PathBuf, error: String },
}

impl ImportError {
    /// 功能：为采集失败提供不带路径或原始错误正文的稳定诊断分类。
    /// 入参：self: &ImportError，为取消、源缺失、非文件、目标无效或目录读取失败之一。
    /// 返回值：&'static str，对应 CANCELLED/SOURCE_NOT_FOUND/NOT_FILE/INVALID_DESTINATION/DIRECTORY_READ。
    /// 异常：枚举匹配，不返回错误。
    /// 注意事项：只分类，不记录日志或重试；错误变体中保存的明文路径仍须经过日志隐私边界。
    pub(crate) fn log_code(&self) -> &'static str {
        match self {
            Self::Cancelled => "CANCELLED",
            Self::SourceNotFound(..) => "SOURCE_NOT_FOUND",
            Self::NotFile(..) => "NOT_FILE",
            Self::InvalidDestination(..) => "INVALID_DESTINATION",
            Self::DirectoryRead { .. } => "DIRECTORY_READ",
        }
    }
}

/// 功能：把一个本地文件或目录展开成后续加密导入所需的源路径与容器内目标映射。
/// 入参：source: &Path 为存在的文件/目录；dest: `Option<&str>` 为目标：文件遇末尾 / 或反斜杠时视为目录，否则为完整路径；
/// 目录遇 None 使用源目录名，Some(空串) 拒绝，非空值去掉末尾分隔符作目标根。
/// 返回值：Ok(`Vec<AddFileSpec>`)，每项是一份普通文件的待传输请求；空目录可返回空列表，不额外生成空目录节点。
/// 异常：源不存在为 SourceNotFound、特殊节点为 NotFile、名称非 UTF-8 或目标无法拼接为 InvalidDestination；遍历失败为 DirectoryRead，目录遍历检查点取消为 Cancelled。
/// 注意事项：只采集，不加密、不写库或持有源文件句柄；源可在随后传输前变化。目录条目不跟随符号链接，显式传入的 source 文件类型判断会遵循标准路径接口语义。
/// 单文件直接给定目标会原样保存，不在此做完整容器路径校验；本函数也不保证把字符串中的每个反斜杠都转换成 /。
pub fn collect_add_specs(
    source: &Path,
    dest: Option<&str>,
) -> Result<Vec<AddFileSpec>, ImportError> {
    // 源不存在：直接报错，不把「路径字符串」当作文件内容导入。
    if !source.exists() {
        return Err(ImportError::SourceNotFound(source.to_path_buf()));
    }
    // 源是文件：目标规则见函数说明，单文件只产生一条请求。
    if source.is_file() {
        let source_name = file_name(source)?;
        let target = match dest {
            // dest 以分隔符结尾 → 视为目录，把源文件名拼进去。
            Some(dest) if is_directory_target(dest) => {
                join_veil_dir(dest.trim_end_matches(['/', '\\']), &source_name)?
            }
            // dest 是普通路径 → 直接作为完整目标路径。
            Some(dest) => dest.to_string(),
            // 未给 dest → 放在容器根目录，用源文件名。
            None => source_name,
        };

        return Ok(vec![AddFileSpec::new(source, target)]);
    }

    // 既不是文件也不是目录（如设备节点、管道）：报「不是文件」。
    if !source.is_dir() {
        return Err(ImportError::NotFile(source.to_path_buf()));
    }

    // 源是目录：先确定容器内的根目录名。
    let root_name = file_name(source)?;
    let target_root = match dest {
        // 非空 dest 作为容器内根目录（去掉末尾分隔符）。
        Some(dest) if !dest.is_empty() => dest.trim_end_matches(['/', '\\']).to_string(),
        // 空 dest：目录导入必须有明确目标，报错。
        Some(_) => return Err(ImportError::InvalidDestination(String::new())),
        // 未给 dest：用源目录名作为容器内根目录。
        None => root_name,
    };

    // 结果集合：每一条对应目录树中的一个普通文件。
    let mut specs = Vec::new();
    // 深度优先遍历源目录；不跟随符号链接，避免把链接目标当目录内容复制。
    for entry in WalkDir::new(source).follow_links(false) {
        // 每访问一个条目都检查取消标记，让长遍历可以及时中止。
        if veil_core::progress::check_cancelled().is_err() {
            return Err(ImportError::Cancelled);
        }
        // 目录项读取失败（如无权限）→ 携带具体路径与错误信息返回。
        let entry = entry.map_err(|error| ImportError::DirectoryRead {
            path: source.to_path_buf(),
            error: error.to_string(),
        })?;

        // 目录导入只收文件；目录本身由导入流水线按需创建。
        if !entry.file_type().is_file() {
            continue;
        }

        // 计算该文件相对源目录的路径，作为容器内的相对路径。
        let relative =
            entry
                .path()
                .strip_prefix(source)
                .map_err(|error| ImportError::DirectoryRead {
                    path: entry.path().to_path_buf(),
                    error: error.to_string(),
                })?;
        let relative = path_to_veil_dir(relative)?;
        // 把相对路径拼到容器内根目录下，得到完整目标路径。
        let target = if target_root.is_empty() {
            relative
        } else {
            join_veil_dir(&target_root, &relative)?
        };

        specs.push(AddFileSpec::new(entry.path(), target));
    }

    Ok(specs)
}

/// 功能：从源路径取得用于容器默认目标名的最后一段。
/// 入参：path: &Path，为本地文件或目录路径。
/// 返回值：Ok(String)，为最后文件名的 UTF-8 文本副本。
/// 异常：没有文件名或名称非 UTF-8 时返回 InvalidDestination，携带展示路径。
/// 注意事项：不访问磁盘、不清理名称里的其他特殊字符，也不验证容器目标路径规则。
fn file_name(path: &Path) -> Result<String, ImportError> {
    path.file_name()
        .and_then(|name| name.to_str())
        .map(ToOwned::to_owned)
        .ok_or_else(|| ImportError::InvalidDestination(path.display().to_string()))
}

/// 功能：解释导入目标参数是否明确要求把源文件放到一个目录下。
/// 入参：path: &str 为目标原始文本。
/// 返回值：末字符为 / 或反斜杠返回 true，其他为 false。
/// 异常：字符串检查，不返回错误。
/// 注意事项：仅按末尾字符，不查询容器目录是否存在，也不把无末尾分隔符的真实目录自动识别为目录目标。
fn is_directory_target(path: &str) -> bool {
    // 以 `/` 或 `\` 结尾的字符串按目录处理；其余按完整路径处理。
    path.ends_with('/') || path.ends_with('\\')
}

/// 功能：把容器目标根与文件相对路径合成一条非空逻辑路径。
/// 入参：prefix/suffix: &str 分别为目标根和相对后缀，只移除两者首尾的正斜杠。
/// 返回值：Ok(String)，非空部分以一个 / 连接，只有一部分时直接采用该部分。
/// 异常：两部分去掉正斜杠后都为空返回 InvalidDestination。
/// 注意事项：不会清理内部重复分隔符、反斜杠、.. 或绝对路径语义；完整合法性由后续目标校验负责。
fn join_veil_dir(prefix: &str, suffix: &str) -> Result<String, ImportError> {
    // 只去掉两部分首尾的正斜杠，避免拼接边界再多出斜杠；内部重复分隔符和反斜杠仍保留。
    let prefix = prefix.trim_matches('/');
    let suffix = suffix.trim_matches('/');
    let target = match (prefix.is_empty(), suffix.is_empty()) {
        (true, true) => String::new(),
        (true, false) => suffix.to_string(),
        (false, true) => prefix.to_string(),
        (false, false) => format!("{}/{}", prefix, suffix),
    };

    // 拼接结果为空（例如只给了 `/`）不是合法目标。
    if target.is_empty() {
        return Err(ImportError::InvalidDestination(String::new()));
    }

    Ok(target)
}

/// 功能：把目录遍历产生的本地相对组件连接成容器内路径，减少平台分隔符差异。
/// 入参：path: &Path，通常为文件相对导入源目录的路径。
/// 返回值：Ok(String)，各组件转 UTF-8 后用 / 拼接，再经 join_veil_dir 拒绝空结果。
/// 异常：任一组件非 UTF-8 或最终结果空时返回 InvalidDestination。
/// 注意事项：本工具不限定组件必须是 Normal，也不规范化业务路径；调用方应传入 strip_prefix 得到的可信相对路径。
fn path_to_veil_dir(path: &Path) -> Result<String, ImportError> {
    // 逐级收集路径组件名（每级代表容器内的一层目录）。
    let mut parts = Vec::new();
    for component in path.components() {
        let part = component
            .as_os_str()
            .to_str()
            .ok_or_else(|| ImportError::InvalidDestination(path.display().to_string()))?;
        parts.push(part);
    }

    // 用 `/` 连接各组件：容器内路径与平台无关。
    join_veil_dir("", &parts.join("/"))
}

/// 服务层准备的文件导入计划。
///
/// 业务定位：导入的「准备阶段」产物——目标容器、逐文件导入规格（来源路径、
/// 容器内目标路径、覆盖标志与基础版本）、以及冲突确认时跳过的文件数。
/// 计划对象可跨请求携带，用户决策后再提交执行。
pub struct ImportPlan {
    /// 目标容器句柄。
    container: ContainerHandle,
    /// 待导入文件列表：每个元素代表一个「外部文件 → 容器内路径」的导入任务。
    files: Vec<AddFileSpec>,
    /// 用户选择跳过的文件计数（汇总进最终导入结果）。
    skipped: usize,
}

impl ImportPlan {
    /// 取得导入计划的容器身份，供提交层协调生命周期。
    /// 入参：self（&ImportPlan）为导入计划。
    /// 返回值：&str，计划中句柄保存的容器 ID。
    /// 异常：无错误返回。
    /// 注意事项：不申请锁，不刷新定位。
    pub(crate) fn container_id(&self) -> &str {
        self.container.id()
    }

    /// 逐项询问已有目标的处理策略，并为允许覆盖的文件绑定基础版本。
    /// 入参：self（ImportPlan）被消费；password（&str）用于开库/内容哈希比较；decide（FnMut(&ImportConflict) -> `Result<ImportDecision, VeilError>`）在当前线程同步决定 Skip/Overwrite/Error。
    /// 返回值：成功返回仅保留待导入任务的新计划，累积跳过数；空闲目标强制禁止覆盖，覆盖文件绑定读取时版本。
    /// 异常：回调错误、目标变化、覆盖目录或 Error 决定、比较/密码/锁/取消/数据库/I/O 失败返回 VeilError。
    /// 注意事项：不写入文件内容，但开库/比较可能影响租约和配置资源；多个读取不在统一事务。same_content 是一次比较提示，不应替代最终版本校验。错误时不返回部分选择计划。
    pub fn resolve_conflicts(
        mut self,
        password: &str,
        mut decide: impl FnMut(&ImportConflict) -> Result<ImportDecision, VeilError>,
    ) -> Result<Self, VeilError> {
        use crate::comparison::{
            ComparisonChecks, ConflictOutcome, FileInput, check_file_conflict, check_path_conflict,
        };
        let manager = self.container.manager();
        // 重新收集通过冲突检查的文件任务。
        let mut selected = Vec::new();
        // 遍历导入任务：每个 file 是一个「外部文件 → 容器内路径」的导入项。
        for file in self.files {
            // 路径空闲：无需决策，原样保留（禁止覆盖标志，保证提交时不会误覆盖）。
            if !check_path_conflict(&manager, &file.target, password, None)? {
                selected.push(file.without_overwrite());
                continue;
            }
            // 目标被占用：读取节点判断是文件还是目录。
            let db = manager.open_db(password)?;
            let node = db
                .resolve(&file.target)?
                .ok_or_else(|| VeilError::VersionConflict("目标已变化，请重新导入".into()))?;
            let is_directory = node.kind != "file";
            // 对文件记录当前版本快照（容器 ID + 文件 ID + 版本链），
            // 作为覆盖时的基础版本，提交时校验未发生并发修改。
            let base = if is_directory {
                None
            } else {
                Some(veil_core::version::VersionSnapshot {
                    veil_id: db.info()?.0,
                    file_id: node.id.clone(),
                    version_history: node.versions()?.to_vec(),
                })
            };
            drop(db);
            // 只按哈希比较内容（不逐字节）：相同内容允许用户选择跳过。
            let outcome = check_file_conflict(
                &manager,
                &file.target,
                password,
                FileInput::External {
                    path: &file.source,
                    version: None,
                },
                ComparisonChecks {
                    hash: true,
                    ..Default::default()
                },
                None,
            )?;
            // 组装冲突信息：目标路径、内容是否相同、占用者是否为目录。
            let conflict = ImportConflict {
                error: None,
                target: file.target.clone(),
                same_content: outcome == ConflictOutcome::NoConflict,
                is_directory,
            };
            // 按用户决策分流：
            match decide(&conflict)? {
                // 跳过：只计数，不保留任务。
                ImportDecision::Skip => self.skipped += 1,
                // 覆盖文件：绑定读取时版本快照并允许覆盖已有目标；提交时验版本。
                ImportDecision::Overwrite if !is_directory => {
                    let mut file = file.with_base_version(base.unwrap());
                    file.reject_existing = false;
                    selected.push(file);
                }
                // 覆盖目录没有意义（文件不能替换目录），与 Error 决策一样直接失败。
                ImportDecision::Overwrite | ImportDecision::Error => {
                    return Err(VeilError::FileAlreadyExists(file.target));
                }
            }
        }
        // 用筛选后的任务替换原计划。
        self.files = selected;
        Ok(self)
    }
    /// 判断计划是否还有需要执行的导入任务。
    /// 入参：self（&ImportPlan）为已准备或筛选后的计划。
    /// 返回值：files 为空为 true，否则 false。
    /// 异常：无错误返回。
    /// 注意事项：为空可能是空来源，也可能全部跳过；不表示未发生过冲突或密码已验证。
    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }
    /// 透出导入目标定位时的缓存恢复提示。
    /// 入参：self（&ImportPlan）为导入计划。
    /// 返回值：Some(&Path) 表示句柄记录了恢复分支链接，否则 None。
    /// 异常：无错误返回。
    /// 注意事项：不重新恢复链接，也不证明该文件现在仍存在。
    pub fn recovered_link(&self) -> Option<&Path> {
        self.container.recovered_link()
    }
}

/// 已占用目标的比较信息；相同内容也交给调用方选择。
///
/// 业务定位：一条「导入目标已被占用」的冲突事实，供 UI 展示与决策。
/// 即使内容相同也交给调用方（可能用户想跳过而非覆盖）。
pub struct ImportConflict {
    /// 冲突的附带错误说明（本计划流程中恒为 None，供流式流程复用）。
    pub error: Option<String>,
    /// 容器内被占用的目标路径。
    pub target: String,
    /// 本次哈希比较是否得到 NoConflict；是瞬时提示，不证明最终提交前目标仍未变化。
    pub same_content: bool,
    /// 占用者是否为目录（目录不能被文件覆盖）。
    pub is_directory: bool,
}

/// 调用方对一条导入冲突的决策。
#[derive(Clone, Copy)]
pub enum ImportDecision {
    /// 覆盖已有文件（提交时校验版本未变）。
    Overwrite,
    /// 跳过该文件。
    Skip,
    /// 中止导入（视为用户拒绝）。
    Error,
}

/// 导入结果，包含展示所需的目标与密文名称。
///
/// targets 与 encrypted_names 按下标一一对应：每个目标路径对应一个新生成的
/// 随机密文文件名。
pub struct ImportResult {
    /// 冲突确认时跳过的文件数。
    pub skipped: usize,
    /// 成功导入的容器内目标路径列表。
    pub targets: Vec<String>,
    /// 与 targets 对应的密文文件名列表（如 xxxx.enc）。
    pub encrypted_names: Vec<String>,
}

/// 定位导入容器并把本地来源展开成逐文件任务。
/// 入参：selector（&str）为容器选择器；source（&Path）为本地文件或目录；destination（`Option<&str>`）为可选容器目标路径，映射规则由 collect_add_specs 处理。
/// 返回值：返回 ImportPlan，每项 AddFileSpec 强制 reject_existing，skipped 初始为0。
/// 异常：定位错误转 ServiceError；来源收集失败归入 ServiceError::Import。
/// 注意事项：不解锁容器、不写内容，尚未检测目标冲突；可直接提交禁止覆盖计划，也可先 resolve_conflicts。来源目录只收文件，不保留空目录任务。
pub(crate) fn prepare_import(
    selector: &str,
    source: &Path,
    destination: Option<&str>,
) -> Result<ImportPlan, crate::session::ServiceError> {
    let container = prepare_container(selector)?;
    // collect_add_specs 扫描来源（文件或目录树），生成逐文件导入规格。
    let files =
        collect_add_specs(source, destination).map_err(crate::session::ServiceError::Import)?;
    Ok(ImportPlan {
        container,
        files: files
            .into_iter()
            .map(AddFileSpec::without_overwrite)
            .collect(),
        skipped: 0,
    })
}

/// 旧计划提交时重新取得生命周期锁，错误不重试。
pub(crate) fn commit_plan(
    service: &VeilService,
    plan: ImportPlan,
    password: &str,
) -> std::result::Result<ImportResult, ServiceError> {
    service.run("CommitImport", || {
        veil_core::logging::remember_sensitive(password);
        let _lock = VeilService::space_lock_for_container(plan.container_id())?;
        Ok(commit_import(plan, password)?)
    })
}

/// 执行计划中的加密写入与元数据提交，并回报逐文件结果。
/// 入参：plan（ImportPlan）被消费；password（&str）为目标容器密码。
/// 返回值：返回 ImportResult：跳过数、目标路径和对应密文名，后两个列表按下标对应；空计划不打开容器库。
/// 异常：底层身份/密码/版本/覆盖限制/取消/资源锁/加密/数据库/I/O 失败返回 VeilError。
/// 注意事项：本层不重试；add_files 先提交目录创建，再统一提交这批文件引用。失败可能留下目录或不确定提交结果，不能承诺跨磁盘整体回滚；空计划成功不证明密码正确。
pub(crate) fn commit_import(plan: ImportPlan, password: &str) -> Result<ImportResult, VeilError> {
    // 目标路径列表按计划顺序收集，与密文名一一对应。
    let targets = plan.files.iter().map(|file| file.target.clone()).collect();
    let encrypted_names = if plan.files.is_empty() {
        Vec::new()
    } else {
        plan.container.manager().add_files(&plan.files, password)?
    };
    Ok(ImportResult {
        skipped: plan.skipped,
        targets,
        encrypted_names,
    })
}

/// 一次批量添加中的单个源文件和 Veil 内目标路径。
///
/// 业务定位：`veil add`（含目录递归导入展开后）中"把一个本地源文件
/// 加密写入容器内某个路径"的单条请求描述。
///
/// 各字段共同描述一条导入业务：源文件在哪儿、目标路径是什么、
/// 是否携带编辑基础版本（乐观并发控制）、是否禁止覆盖已有文件。
#[derive(Debug, Clone)]
pub struct AddFileSpec {
    /// 本地源文件路径。
    pub source: PathBuf,
    /// Veil 内的相对目标路径，使用 `/` 分隔。
    pub target: String,
    /// 可选的编辑基础版本；指定后必须与当前文件版本完全一致。
    /// 不指定时，同路径添加会直接覆盖已有文件。
    pub base_version: Option<VersionSnapshot>,
    /// 禁止覆盖容器内已存在的同名文件。
    pub reject_existing: bool,
}

impl AddFileSpec {
    /// 描述一次本地文件写入容器的请求，默认允许替换同名文件。
    /// 入参：source（impl `Into<PathBuf>`）为本地文件位置；target（impl `Into<String>`）为容器内部目标路径。
    /// 返回值：AddFileSpec，base_version=None，reject_existing=false。
    /// 异常：无 Result 返回。
    /// 注意事项：只保存原值，不验证路径或源类型；真正写入时才规范化并检查，不应把构造成功当成已授权覆盖。
    pub fn new(source: impl Into<PathBuf>, target: impl Into<String>) -> Self {
        Self {
            source: source.into(),
            target: target.into(),
            base_version: None,
            reject_existing: false,
        }
    }

    /// 为编辑保存绑定读取时的基础版本，防止过期内容覆盖新版本。
    /// 入参：self 按值消费；base_version（VersionSnapshot）为原容器/文件身份及版本链。
    /// 返回值：带基础版本约束的 AddFileSpec。
    /// 异常：无错误返回。
    /// 注意事项：不在此查库，写入时才核对；本调用不改变 reject_existing，两种限制可同时存在。
    pub fn with_base_version(mut self, base_version: VersionSnapshot) -> Self {
        self.base_version = Some(base_version);
        self
    }

    /// 将导入请求设为拒绝已存在的同名目标。
    /// 入参：self（AddFileSpec）按值消费。
    /// 返回值：reject_existing=true 的请求，其他字段保留。
    /// 异常：无错误返回。
    /// 注意事项：不立即检查容器；准备和最终应用阶段执行约束，基础版本仍保留。
    pub fn without_overwrite(mut self) -> Self {
        self.reject_existing = true;
        self
    }
}

/// 单次文件写入的完整准备结果。
///
/// 业务定位：add_files_inner 在正式加密前把每个 AddFileSpec 展开成一条
/// Pending：目标父目录、稳定文件 ID、加密密钥与 nonce 等全部确定，
/// 之后加密消费这些材料，最终提交仍会重新读取活动密钥、节点并校验租约。
///
/// 字段含义（均为加密写入所必需的业务要素）：
/// - spec：原始请求（含源路径、目标路径、版本约束）
/// - parent：目标父目录的节点 ID；name：文件在父目录下的名称
/// - base：覆盖已有文件时，该文件的旧节点记录（None 表示新建）
/// - identity：稳定文件节点 ID（覆盖沿用旧 ID，新建时随机生成）
/// - key/nonce：本轮加密使用的文件数据密钥与 12 字节基础 nonce
/// - cipher：随机命名的 .enc 密文文件名；size/hash：明文大小与哈希
/// - base_key/base_hash：旧密文对应的密钥与哈希（用于内容不变检测）
/// - unchanged：新旧大小与明文哈希一致时跳过追加版本，仍会替换密文引用
struct Pending {
    /// 原导入请求，保存本地来源、内部目标及版本/覆盖约束。
    spec: AddFileSpec,
    /// 准备事务确定的目标父目录节点ID，最终提交再次确认目录有效。
    parent: String,
    /// 该文件在父目录内的单级名称。
    name: String,
    /// 覆盖前旧Node快照；新建为None，最终提交用于检测并发变化。
    base: Option<Node>,
    /// 稳定文件ID；覆盖沿用旧ID，新建时生成。
    identity: String,
    /// 准备时选中的活动数据密钥，最终提交须仍为活动密钥。
    key: DataKey,
    /// 本轮新生成的12字节基础nonce，用于分块加密；重写内容需新值。
    nonce: [u8; 12],
    /// 本轮生成的随机密文名，开始为空，加密阶段填入。
    cipher: String,
    /// 流式加密实际读取的明文字节数，开始为0。
    size: u64,
    /// 加密同时计算的BLAKE3明文哈希文本，开始为空。
    hash: String,
    /// 旧Node引用的密钥；旧哈希缺失时用于解密旧密文计算。
    base_key: Option<DataKey>,
    /// 准备时读取的旧明文哈希缓存，None时按需现场计算。
    base_hash: Option<String>,
    /// 新旧大小与哈希一致标记，只决定是否追加内容版本，不阻止重写新密文。
    unchanged: bool,
}

/// 提交事务内共享的节点、密钥快照，不在逐文件写入时重复读取。
///
/// 业务定位：批量导入可能一次提交成百上千个文件；进入写事务后先把
/// 涉及的所有节点（父目录 + 文件）与当前活动密钥一次性读进内存，
/// 逐文件应用时直接查快照，避免在短事务内反复查询数据库。
struct ApplySnapshot {
    /// 当前活动文件密钥 ID；所有新写入必须使用它（完整改密期间防止旧密钥误提交）。
    active_key_id: String,
    /// 节点 ID → 节点记录 的快照；key 为父目录 ID 或文件 ID，
    /// value 是提交时刻的节点状态（用于校验父目录存在、文件身份与版本未变）。
    nodes: HashMap<String, Node>,
}

impl ApplySnapshot {
    /// 收集本批父节点和文件节点的事务快照，并读取当前活动密钥身份。
    /// 入参：conn（&Connection）须为当前写事务；pending 为 `IntoIterator<Item=&Pending>`，每项一份待提交文件材料。
    /// 返回值：ApplySnapshot：active_key_id 及节点 ID -> Node 映射。
    /// 异常：文件身份重复、无活动密钥或节点/密钥查询失败返回错误。
    /// 注意事项：每份文件身份只允许一次，父节点去重；缺失节点不会在此全部拒绝，后续 apply 时验证。快照只供同一事务使用。
    fn load<'a>(
        conn: &rusqlite::Connection,
        pending: impl IntoIterator<Item = &'a Pending>,
    ) -> CoreResult<Self> {
        let mut identities = HashSet::new();
        let mut files = HashSet::new();
        for file in pending {
            if !files.insert(file.identity.clone()) {
                return Err(invalid("批量文件身份重复"));
            }
            identities.insert(file.parent.clone());
            identities.insert(file.identity.clone());
        }
        let nodes = container::nodes_batch(conn, &identities.into_iter().collect::<Vec<_>>())?;
        let active_key_id = container::keys(conn)?
            .into_iter()
            .find(|key| key.status == "active")
            .ok_or_else(|| invalid("缺少活动文件密钥"))?
            .key_id
            .clone();
        Ok(Self {
            active_key_id,
            nodes,
        })
    }
}

/// 导入管线各并行加密线程共享的目录缓存、完成队列与持锁身份。
///
/// 业务定位：目录递归导入时，多个工作线程并行加密各自文件，共享
/// 目录缓存、提交队列与目录租约；本结构把这些共享资源打包传递。
pub(crate) struct ImportBatchContext {
    /// 共享目录缓存：仅在目录准备事务成功提交且目录租约覆盖时记录容器节点，避免缓存回滚项。
    pub directories: Arc<crate::directory_cache::DirectoryCache>,
    /// 提交队列的发送端：加密完成的 QueuedImport 入队，等待批量提交线程消费。
    pub sender: veil_core::queue::Sender<QueuedImport>,
    /// 覆盖整个导入目标目录的共享租约（None 表示逐文件自行持锁）。
    pub directory_guard: Option<Arc<LeaseGuard>>,
    /// 持锁执行身份：租约记在哪个进程/线程/任务名下，用于跨进程回收。
    pub owner: crate::execution::ExecutionOwner,
}

/// 已加密完成、等待批量提交的队列项。
///
/// 业务定位：导入管线的中间产物——密文已落盘但数据库引用尚未更新，
/// 批量提交线程把多个 QueuedImport 合并进一个短写事务统一应用。
pub(crate) struct QueuedImport {
    /// 这批待提交文件的全部准备数据（密文名、密钥、版本等）。
    pending: Vec<Pending>,
    /// 提交前中止时的密文清理守卫。
    cancelled_files: CancelledFiles,
    /// 覆盖本批文件的租约；提交事务内要校验其凭证仍有效。
    guard: Arc<LeaseGuard>,
    /// 共享目录租约对应的目录节点 ID（逐文件持锁时为 None）。
    directory_id: Option<String>,
    /// 加密时读到的容器身份，提交前核对防止目录被替换。
    veil_id: String,
    /// 租约是否由本次导入自行申请（true 时提交成功后由本批释放）。
    release_owned: bool,
}

impl QueuedImport {
    /// 取得待提交批次的首个目标，供失败日志标记业务对象。
    /// 入参：self（&QueuedImport）为非空待提交项。
    /// 返回值：首个 Pending.spec.target 的 &str。
    /// 异常：pending 为空会因索引越界 panic。
    /// 注意事项：内部构造方须保证非空；不是该批全部目标的汇总。
    pub(crate) fn target(&self) -> &str {
        &self.pending[0].spec.target
    }
    /// 功能：读取待提交导入批次中的文件数，供批次调度统计工作量。
    /// 入参：self 为当前 QueuedImport；pending 每项是一份已准备的导入文件。
    /// 返回值：返回 pending 的元素数，空批次为 0。
    /// 异常：不访问数据库，不返回错误。
    /// 注意事项：计数不表示这些文件已成功提交或物理发布。
    pub(crate) fn file_count(&self) -> usize {
        self.pending.len()
    }
}

#[cfg(test)]
impl QueuedImport {
    /// 为提交防御测试故意破坏首份待提交文件的密钥身份。
    /// 入参：self（&mut QueuedImport）为测试创建的非空队列项。
    /// 返回值：返回首个目标路径 String，供断言定位。
    /// 异常：空 pending 时索引 panic。
    /// 注意事项：仅 cfg(test) 可用；只改测试内存材料，不直接改数据库密钥。
    pub(crate) fn invalidate_key(&mut self) -> String {
        self.pending[0].key.key_id = "invalid".into();
        self.pending[0].spec.target.clone()
    }
}

/// 路径和节点 ID 在取得租约后共同校验，供任务内工作线程复用。
///
/// 业务定位：目录租约申请成功后，把"规范化路径 + 目录节点 ID"绑定
/// 在一起。后续每个文件写入都要先确认目标路径落在该目录锁覆盖范围内，
/// 并凭目录 ID 在租约凭证集中定位对应的目录凭证。
pub struct LockedDirectory {
    /// 规范化后的目录路径（根目录为 ""），用于判断某个目标路径是否在其子树内。
    path: String,
    /// 目录的稳定节点 ID，用于在租约凭证集中定位对应的目录凭证。
    id: String,
}

impl LockedDirectory {
    /// 将已知目录路径与节点身份包装成导出租约范围描述。
    /// 入参：path（String）为规范化容器目录路径，根为空；id（String）为该目录节点 ID。
    /// 返回值：LockedDirectory，保存路径和身份。
    /// 异常：无错误返回。
    /// 注意事项：不申请租约、不验库，调用方须先取得对应目录读租约并核对身份。
    pub(crate) fn for_export(path: String, id: String) -> Self {
        Self { path, id }
    }
    /// 借用目录范围描述绑定的节点身份。
    /// 入参：self（&LockedDirectory）为已构造范围。
    /// 返回值：&str，目录节点 ID。
    /// 异常：无错误返回。
    /// 注意事项：不证明租约仍有效或节点仍在原路径。
    pub(crate) fn id(&self) -> &str {
        &self.id
    }
    /// 判断目标逻辑路径是否位于本目录的后代范围。
    /// 入参：self 为目录描述；target（&str）应已规范化。
    /// 返回值：根描述覆盖任意路径；其他目录要求其前缀后紧跟“/”，满足为 true。
    /// 异常：无错误返回。
    /// 注意事项：非根目录自身路径不会返回 true，只匹配后代；纯字符串判断，不规范化、不查节点或验租约。
    pub(crate) fn covers(&self, target: &str) -> bool {
        self.path.is_empty()
            || target
                .strip_prefix(&self.path)
                .is_some_and(|suffix| suffix.starts_with('/'))
    }
    /// 取得目录路径的字节长度，供选择最具体的覆盖目录。
    /// 入参：self（&LockedDirectory）为范围描述。
    /// 返回值：usize，UTF-8字符串字节数，根为0。
    /// 异常：无错误返回。
    /// 注意事项：不是字符数量或路径层级数，不用于直接判断合法深度。
    pub(crate) fn path_len(&self) -> usize {
        self.path.len()
    }
}

/// 仅在提交前中止时清除本次操作创建的密文；提交结果不确定时交给常规恢复流程。
///
/// 业务定位：加密落盘与数据库提交之间隔着时间窗。若在中止/出错时
/// 数据库尚未提交，这些新密文就是无人引用的垃圾，本结构在析构时
/// 兜底删除它们；一旦事务已提交，则绝对不能删（数据库已引用）。
struct CancelledFiles {
    /// 本次生成的待清理密文路径，由容器目录拼接，未强制绝对化。
    files: Vec<PathBuf>,
    /// 本次创建的暂存目录路径，析构时尝试整目录移除。
    staging: Vec<PathBuf>,
    /// 是否必须保留密文；提交成功或结果不确定时置true，避免误删可能已引用内容。
    committed: std::cell::Cell<bool>,
}

impl Drop for CancelledFiles {
    /// 在尚需清理时尽力移除本次密文与空暂存目录。
    /// 入参：self（&mut CancelledFiles）持本次文件/暂存路径及保留标记。
    /// 返回值：无；committed=true 直接保留所有路径，false 时逐项尝试删除。
    /// 异常：删除失败被忽略，不覆盖业务错误。
    /// 注意事项：staging 仅 remove_dir，不递归删除非空目录；committed 也可能为避免不确定提交误删而置位，并非只代表已确认成功。后续需另行垃圾扫描。
    fn drop(&mut self) {
        if self.committed.get() {
            return;
        }
        for path in &self.files {
            let _ = fs::remove_file(path);
        }
        for path in &self.staging {
            let _ = fs::remove_dir(path);
        }
    }
}

impl VeilManager {
    /// 建立导入目标目录并统一申请共享写租约，之后复核路径身份。
    /// 入参：paths（&[String]）每项为规范化内部目录路径，根为空；password 为容器密码；cancellation（`Arc<AtomicBool>`）替换等锁取消信号。
    /// 返回值：(LeaseGuard, `Vec<LockedDirectory>`)，描述列表按输入顺序，租约资源内部去重。
    /// 异常：空集合、目标是文件、创建/等锁/取消/开库失败或加锁期间目录身份变化返回错误。
    /// 注意事项：缺失目录会在申请整组锁前分次创建，失败不回滚已建目录；循环前置取消依赖线程progress上下文，传入原子标志主要用于申请等待。
    pub(crate) fn lock_import_directories(
        &self,
        paths: &[String],
        password: &str,
        cancellation: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> CoreResult<(LeaseGuard, Vec<LockedDirectory>)> {
        // 结果容器：每个目标目录的 (规范化路径, 节点 ID) 配对。
        let mut directories = Vec::new();
        for path in paths {
            // 每个目标目录逐一遍历：先响应取消信号，再解析/补建目录。
            veil_core::progress::check_cancelled()?;
            let db = self.open_db(password)?;
            // 解析该目录：已存在且是目录 → 直接用；是文件 → 报错；
            // 不存在但路径非空 → 顺带创建目录链；根目录缺失 → 报错。
            let identity = match db.resolve(path)? {
                Some(node) if node.kind == "directory" => node.id,
                Some(_) => return Err(invalid("导入目标不是目录")),
                None if !path.is_empty() => {
                    drop(db);
                    self.create_directory(path, password)?
                }
                None => return Err(invalid("根目录缺失")),
            };
            directories.push(LockedDirectory {
                path: path.clone(),
                id: identity,
            });
        }
        let mut options = self.lock_options.clone();
        options.cancellation = Some(cancellation);
        let guard = self
            .lock_manager(password)
            .with_options(options)
            .acquire_directories(
                &directories
                    .iter()
                    .map(|directory| directory.id.clone())
                    .collect::<Vec<_>>(),
                LockMode::SharedWrite,
            )?;
        let db = self.open_db(password)?;
        for directory in &directories {
            if db
                .resolve(&directory.path)?
                .is_none_or(|node| node.id != directory.id || node.kind != "directory")
            {
                return Err(VeilError::VersionConflict(
                    "申请目录锁期间目标目录发生变化".into(),
                ));
            }
        }
        Ok((guard, directories))
    }
}

impl VeilManager {
    /// 将一个本地文件按原文件名写入容器根目录。
    /// 入参：path（&Path）为本地文件路径；password（&str）为容器密码。
    /// 返回值：返回写入后的随机 .enc 文件名 String。
    /// 异常：文件名无法转UTF-8或批量添加流程中的路径/源文件/密码/租约/加密/事务错误传播。
    /// 注意事项：默认允许覆盖根目录同名文件，不带编辑基础版本；保留旧文件身份并按内容变化更新版本。
    pub fn add_file(&self, path: &Path, password: &str) -> CoreResult<String> {
        let target = path
            .file_name()
            .and_then(|p| p.to_str())
            .ok_or_else(|| invalid("源文件名无效"))?;
        Ok(self
            .add_files(&[AddFileSpec::new(path, target)], password)?
            .remove(0))
    }
    /// 加密一组本地文件，并在最后一个事务中统一更新文件引用。
    /// 入参：files（&[AddFileSpec]）每项含来源、内部目标、基础版本和覆盖限制；password 为容器密码。
    /// 返回值：`Vec<String>` 按请求顺序返回各随机密文名。
    /// 异常：目标/源/版本冲突、密码/锁、取消、加密、数据库/I/O 或无法确认提交结果返回 VeilError。
    /// 注意事项：准备阶段会先提交缺失目录创建，最终文件引用统一提交；失败可能留下空目录，提交不确定时保留密文供复核。普通路径自行申请 SharedWrite 租约，并非每个文件独立提交。
    pub fn add_files(&self, files: &[AddFileSpec], password: &str) -> CoreResult<Vec<String>> {
        self.add_files_inner(files, password, true, None, None, None, None)
    }
    /// 复用编辑任务已持有的单文件共享写租约保存内容。
    /// 入参：file（&AddFileSpec）为恰好一个已有文件的替换请求；password 为容器密码；guard（&LeaseGuard）须含该文件 SharedWrite 凭证。
    /// 返回值：成功返回新密文名 String。
    /// 异常：目标不存在、守卫不匹配/失效，或底层版本/加密/事务/I/O失败返回错误。
    /// 注意事项：本函数不取得调用方守卫所有权，提交后不替调用方释放共享租约；应提供 base_version 阻止过期保存。
    pub fn add_file_with_shared_lock(
        &self,
        file: &AddFileSpec,
        password: &str,
        guard: &LeaseGuard,
    ) -> CoreResult<String> {
        Ok(self
            .add_files_inner(
                std::slice::from_ref(file),
                password,
                true,
                None,
                None,
                Some(guard),
                None,
            )?
            .remove(0))
    }
    /// 复用既有共享写目录租约，向其后代位置批量写入文件。
    /// 入参：files 为 AddFileSpec 切片；password 为容器密码；directory（&str）为目录逻辑路径，根为空；guard 须含此目录 SharedWrite 凭证。
    /// 返回值：按请求顺序返回密文名 `Vec<String>`。
    /// 异常：目录缺失/非目录、无匹配共享写凭证、范围越界及底层写入错误传播。
    /// 注意事项：非根目录自身不属于 covers 的可写文件位置，只允许后代；该方法不消费/释放外部守卫，仍需遵守版本与覆盖限制。
    pub fn add_files_with_shared_directory_lock(
        &self,
        files: &[AddFileSpec],
        password: &str,
        directory: &str,
        guard: &LeaseGuard,
    ) -> CoreResult<Vec<String>> {
        let path = if directory.is_empty() {
            String::new()
        } else {
            normalize_veil_dir(directory)?
        };
        let db = self.open_db(password)?;
        let node = db
            .resolve(&path)?
            .filter(|node| node.kind == "directory")
            .ok_or_else(|| invalid("目录不存在"))?;
        let credential = guard
            .credentials()?
            .into_iter()
            .find(|credential| {
                credential.directory_id() == Some(node.id.as_str()) && credential.is_shared_write()
            })
            .ok_or_else(|| invalid("缺少共享写锁凭证"))?;
        locks::validate(&db.conn, &credential, Some(LockMode::SharedWrite))?;
        drop(db);
        self.add_files_inner(
            files,
            password,
            true,
            Some((guard, &LockedDirectory { path, id: node.id })),
            None,
            None,
            None,
        )
    }
    #[cfg(test)]
    /// 为测试复用常规添加路径，跳过覆盖后的旧密文回收。
    /// 入参：files 为待添加请求切片；password 为容器密码。
    /// 返回值：返回与请求对应的密文名列表。
    /// 异常：与 add_files_inner 相同的业务/数据库/I/O错误传播。
    /// 注意事项：仅 cfg(test)；false 仅跳过替换后回收，不禁用 CancelledFiles 清理，不能依名称推断取消后文件一定保留。
    pub(crate) fn add_files_without_cleanup(
        &self,
        files: &[AddFileSpec],
        password: &str,
    ) -> CoreResult<Vec<String>> {
        self.add_files_inner(files, password, false, None, None, None, None)
    }
    /// 测试专用：在已持有的目录租约下向指定目录批量写入。
    #[cfg(test)]
    /// 为测试复用已锁目录的添加路径。
    /// 入参：files 为请求切片；password 为容器密码；guard 为目录租约；directory（&LockedDirectory）绑定路径与节点身份。
    /// 返回值：成功返回密文名列表。
    /// 异常：范围/凭证/版本、加密/数据库/I/O错误传播。
    /// 注意事项：仅 cfg(test)；传入 cleanup=false 跳过旧密文回收，正常清理守卫仍生效。
    pub(crate) fn add_files_in_directory(
        &self,
        files: &[AddFileSpec],
        password: &str,
        guard: &LeaseGuard,
        directory: &LockedDirectory,
    ) -> CoreResult<Vec<String>> {
        self.add_files_inner(
            files,
            password,
            false,
            Some((guard, directory)),
            None,
            None,
            None,
        )
    }
    /// 为导入流水线准备密文，并把待提交引用及租约移交完成队列。
    /// 入参：files 为本轮请求切片；password 为容器密码；directory_guard 为可复用目录守卫/范围，None自行持文件锁；transaction_gate（&`Mutex<()>`）串行化准备与提交；batch（&ImportBatchContext）含共享目录缓存、完成发送端和持有者身份。
    /// 返回值：入队成功后返回本批密文名 `Vec<String>`，不表示文件引用已提交。
    /// 异常：参数/源/版本/租约/加密/准备事务失败、队列关闭或取消返回 VeilError。
    /// 注意事项：完成队列有界，发送可能等待；准备中的目录创建已单独提交，文件引用由后续 commit_import_batch 统一提交。外部目录守卫须和 batch.directory_guard 对应。
    pub(crate) fn add_files_for_import(
        &self,
        files: &[AddFileSpec],
        password: &str,
        directory_guard: Option<(&LeaseGuard, &LockedDirectory)>,
        transaction_gate: &std::sync::Mutex<()>,
        batch: &ImportBatchContext,
    ) -> CoreResult<Vec<String>> {
        self.add_files_inner(
            files,
            password,
            false,
            directory_guard,
            Some(transaction_gate),
            None,
            Some(batch),
        )
    }
    /// 统一执行目录与文件准备、申请/复用租约、加密发布及文件引用提交或排队。
    /// 入参：files（&[AddFileSpec]）每项一份写入请求；password 为数据库密码；cleanup（bool）控制同步提交后是否复核被替换的旧密文；directory_guard 为可选目录租约/范围；transaction_gate 为可选准备/提交门锁；file_guard 为可选已有单文件共享写守卫；batch 为可选流水线上下文，Some 延后文件引用提交。
    /// 返回值：按请求顺序返回密文名；batch=None 时引用已提交或重新确认，Some 时仅保证待提交项成功入队。
    /// 异常：重复/越界目标、源非文件、类型/版本/锁冲突、取消、加密/文件/数据库/队列错误或 CommitUncertain；活动密钥等内部不变量破坏可触发 unwrap panic。
    /// 注意事项：准备事务先创建目录并提交，再在事务外加密；新密文不覆盖发布，随后最终事务验证活动密钥/父节点/版本/租约。顺序为门锁→目录缓存锁→数据库事务，取凭证避开写事务以减少锁顺序反转。提交不确定先保留密文再重读确认；失败不能承诺所有磁盘/目录变更回滚。
    fn add_files_inner(
        &self,
        files: &[AddFileSpec],
        password: &str,
        cleanup: bool,
        directory_guard: Option<(&LeaseGuard, &LockedDirectory)>,
        transaction_gate: Option<&std::sync::Mutex<()>>,
        file_guard: Option<&LeaseGuard>,
        batch: Option<&ImportBatchContext>,
    ) -> CoreResult<Vec<String>> {
        let execution = crate::ExecutionService::global()?;
        let _scope = execution.enter_task("写入文件");
        // 续租会持有凭证互斥锁并访问数据库；必须在开始数据库写事务前取出快照。
        let directory_credential = directory_guard
            .map(|(guard, directory)| {
                guard
                    .credentials()
                    .map(|credentials| (credentials, directory))
            })
            .transpose()?
            .map(|(credentials, directory)| {
                credentials
                    .into_iter()
                    .find(|credential| credential.directory_id() == Some(directory.id.as_str()))
                    .ok_or_else(|| invalid("目录锁凭证缺失"))
            })
            .transpose()?;
        let mut db = self.open_db(password)?;
        let veil_id = db.info()?.0;
        if let Some(guard) = file_guard {
            if files.len() != 1 {
                return Err(invalid("文件共享写锁只支持单个文件"));
            }
            let target = normalize_veil_dir(&files[0].target)?;
            let node = db
                .resolve(&target)?
                .filter(|node| node.kind == "file")
                .ok_or_else(|| invalid("文件不存在"))?;
            let credential = guard
                .credentials()?
                .into_iter()
                .find(|c| c.file_id() == Some(node.id.as_str()) && c.is_shared_write())
                .ok_or_else(|| invalid("缺少目标文件的共享写锁凭证"))?;
            locks::validate(
                &db.conn,
                &credential,
                Some(if credential.is_shared_write() {
                    LockMode::SharedWrite
                } else {
                    LockMode::Write
                }),
            )?;
        }
        let prepare_gate = transaction_gate
            .map(|gate| gate.lock().map_err(|_| invalid("导入事务状态不可用")))
            .transpose()?;
        // 顺序固定为事务门锁、目录缓存锁、数据库事务；仅在目录租约覆盖时复用节点。
        let mut directory_cache = batch
            .filter(|_| directory_guard.is_some())
            .map(|context| {
                context
                    .directories
                    .container
                    .lock()
                    .map_err(|_| invalid("目录缓存不可用"))
            })
            .transpose()?;
        let mut new_directories = HashMap::new();
        let tx = db
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let key_ring = container::keys(&tx)?;
        let key = key_ring
            .clone()
            .into_iter()
            .find(|k| k.status == "active")
            .unwrap();
        let normalized = files
            .iter()
            .map(|file| normalize_veil_dir(&file.target))
            .collect::<CoreResult<Vec<_>>>()?;
        let mut targets = HashSet::new();
        for target in &normalized {
            // 逐一登记规范化后的目标路径，重复路径说明请求本身冲突，直接拒绝。
            if !targets.insert(target.clone()) {
                return Err(invalid("批量目标重复"));
            }
        }
        let mut resolved = container::resolve_batch(&tx, &normalized)?;
        let mut parents = HashMap::<String, Node>::new();
        let mut pending = Vec::new();
        if let Some(credential) = &directory_credential {
            locks::validate(
                &tx,
                credential,
                Some(if credential.is_shared_write() {
                    LockMode::SharedWrite
                } else {
                    LockMode::Write
                }),
            )?;
        }
        // 逐请求准备：确定父目录、校验版本、分配文件 ID 与密钥/nonce，
        // 全部准备完后先提交目录创建；加密在事务外进行，最终提交前仍会重新开库验证。
        for (spec, target) in files.iter().zip(normalized) {
            // 目录锁只覆盖其子树；目标路径越界说明调用方配错了锁。
            if directory_guard.is_some_and(|(_, directory)| !directory.covers(&target)) {
                return Err(invalid("操作超出目录锁范围"));
            }
            if !spec.source.is_file() {
                return Err(invalid("源路径必须是文件"));
            }
            let (parent_path, name) = split_parent(&target);
            let parent = match parents.get(parent_path) {
                Some(parent) => parent.clone(),
                None => {
                    if directory_credential.is_none() {
                        let ancestor = deepest_directory(&tx, parent_path)?;
                        locks::ensure_parent_available(&tx, &ancestor.id)?;
                    }
                    let parent = if let Some(known) = directory_cache.as_deref() {
                        container::ensure_directory_cached(
                            &tx,
                            parent_path,
                            known,
                            &mut new_directories,
                        )?
                    } else {
                        container::ensure_directory(&tx, parent_path)?
                    };
                    parents.insert(parent_path.to_owned(), parent.clone());
                    parent
                }
            };
            let (node, base_hash, exact) = resolved
                .remove(&target)
                .ok_or_else(|| invalid("批量查询缺少目标路径"))?;
            if !exact && node.kind != "directory" {
                return Err(VeilError::FileAlreadyExists(target));
            }
            let base = exact.then_some(node);
            if base.as_ref().is_some_and(|n| n.kind != "file") {
                return Err(VeilError::FileAlreadyExists(target));
            }
            if spec.reject_existing && base.is_some() {
                return Err(VeilError::FileAlreadyExists(target));
            }
            if let Some(version) = &spec.base_version {
                verify_base(&veil_id, base.as_ref(), version)?;
            }
            let identity = base
                .as_ref()
                .map(|n| n.id.clone())
                .unwrap_or_else(crate::metadata::generate_file_id);
            pending.push(Pending {
                spec: spec.clone(),
                parent: parent.id,
                name: name.into(),
                base_key: base
                    .as_ref()
                    .map(|n| {
                        key_ring
                            .iter()
                            .find(|k| Some(&k.key_id) == n.key_id.as_ref())
                            .cloned()
                            .ok_or_else(|| invalid("文件引用未知密钥"))
                    })
                    .transpose()?,
                base_hash,
                base,
                identity,
                key: key.clone(),
                nonce: file_ops::generate_base_nonce(),
                cipher: String::new(),
                size: 0,
                hash: String::new(),
                unchanged: false,
            });
        }
        tx.commit()?;
        if let Some(known) = directory_cache.as_deref_mut() {
            known.extend(new_directories);
        }
        drop(directory_cache);
        drop(prepare_gate);
        drop(db);
        let own_guard = if directory_guard.is_none() && file_guard.is_none() {
            // 没有复用租约时，为每个文件申请带父目录信息的预留文件 SharedWrite 租约。
            // 父目录信息用于与目录范围比重叠，不是额外给每个父目录加一把目录锁。
            let resources = pending
                .iter()
                .map(|p| locks::pending_resource(&p.identity, &p.parent))
                .collect::<Vec<_>>();
            let manager = self.lock_manager(password);
            let guard = if let Some(context) = batch {
                manager.acquire_for(
                    &resources,
                    LockMode::SharedWrite,
                    context.owner.clone(),
                    None,
                )?
            } else {
                manager.acquire(&resources, LockMode::SharedWrite)?
            };
            Some(Arc::new(guard))
        } else {
            None
        };
        let guard = directory_guard
            .map(|(guard, _)| guard)
            .or(file_guard)
            .or(own_guard.as_deref())
            .ok_or_else(|| invalid("锁凭证缺失"))?;
        // 取出本次写入全程要用的租约凭证集合，后续加密与提交阶段共用。
        let credentials = guard.credentials()?;
        if file_guard.is_some()
            && (pending.len() != 1
                || pending[0].base.is_none()
                || !credentials.iter().any(|c| {
                    c.file_id() == Some(pending[0].identity.as_str()) && c.is_shared_write()
                }))
        {
            return Err(invalid("缺少目标文件的共享写锁凭证"));
        }
        let mut cancelled_files = CancelledFiles {
            files: Vec::new(),
            staging: Vec::new(),
            committed: std::cell::Cell::new(false),
        };
        // 申请锁可能等待其他写入完成；先复核快照，避免访问已经失去引用的旧密文。
        if pending.iter().any(|p| p.base.is_some()) {
            // 重新打开数据库：等锁期间别的进程可能已改写这些文件。
            let current = self.open_db(password)?;
            // 收集所有"覆盖已有文件"的请求身份，用于批量重读最新节点。
            let identities = pending
                .iter()
                .filter(|file| file.base.is_some())
                .map(|file| file.identity.clone())
                .collect::<Vec<_>>();
            let nodes = container::nodes_batch(&current.conn, &identities)?;
            for p in &pending {
                if let Some(base) = &p.base {
                    if nodes.get(&p.identity) != Some(base) {
                        return Err(VeilError::VersionConflict("文件在申请锁期间已变化".into()));
                    }
                }
            }
        }
        // 逐文件加密落盘：先写暂存区，再发布为随机命名 .enc 密文。
        for p in &mut pending {
            // 通知进度系统：开始处理这个目标文件。
            veil_core::progress::begin_file(&p.spec.target);
            // 从凭证集合中挑出覆盖当前文件的凭证（目录锁按目录 ID，文件锁按文件 ID）。
            let credential = if let Some((_, directory)) = directory_guard {
                credentials
                    .iter()
                    .find(|credential| credential.directory_id() == Some(directory.id.as_str()))
            } else {
                credentials
                    .iter()
                    .find(|c| c.file_id() == Some(p.identity.as_str()))
            }
            .ok_or_else(|| invalid("锁凭证缺失"))?;
            // 租约专属的暂存根目录：.staging/<lock_id>，与密文名中的 lock_id 对应。
            let lease_staging = self.veil_dir.join(".staging").join(&credential.lock_id);
            // 同一目录租约由多个工作线程共享；各文件使用自己的子目录。
            let staging = if directory_guard.is_some() || file_guard.is_some() {
                lease_staging.join(id())
            } else {
                lease_staging.clone()
            };
            if let Some(context) = batch {
                // 只缓存共享暂存目录，不为每个文件的唯一临时子目录保留缓存项。
                context.directories.ensure_filesystem(&lease_staging)?;
                if staging != lease_staging {
                    crate::fsutil::create_dir_all_durable(&staging)?;
                }
            } else {
                crate::fsutil::create_dir_all_durable(&staging)?;
            }
            cancelled_files.staging.push(staging.clone());
            // 密文名用租约ID加随机UUID，不包含原文件名；随机降低碰撞概率，真正发布仍须拒绝覆盖。
            p.cipher = format!("{}_{}.enc", credential.lock_id, id());
            let staged = staging.join(&p.cipher);
            cancelled_files.files.push(staged.clone());
            fault("before_cipher_write");
            // 流式加密：明文分块 ChaCha20-Poly1305，哈希一并计算，不整体进内存。
            let (size, hash) = file_ops::encrypt_staged_file_with_hash(
                &p.spec.source,
                &staged,
                &*p.key.material()?,
                &p.nonce,
            )?;
            p.size = size;
            p.hash = hash.to_hex().to_string();
            fault("after_cipher_write");
            // 不覆盖地发布暂存密文到容器目录；不支持原子重命名的平台可回退为排他创建并复制。
            // 此刻文件引用尚未提交，发布失败仍可能有需后续核对的磁盘结果。
            let published = self.veil_dir.join(&p.cipher);
            crate::fsutil::publish_staged_file(&staged, &published).map_err(|error| {
                if veil_core::progress::is_cancelled_io(&error) {
                    VeilError::Cancelled
                } else {
                    VeilError::Io(error)
                }
            })?;
            cancelled_files.files.push(published);
            crate::fsutil::sync_directory(&self.veil_dir)?;
            fault("after_cipher_persist");
            // 覆盖已有文件且大小相同时，比对哈希判断内容是否真的变了；
            // 相同内容不追加版本（unchanged=true），避免无意义版本膨胀。
            if let Some(base) = &p.base {
                if base.size == Some(p.size) {
                    // 旧哈希优先取缓存（file_hash 表）；没有就现场解密旧密文计算。
                    let old_hash = match p.base_hash.as_deref() {
                        Some(hash) => hash.to_owned(),
                        None => file_ops::plaintext_digest(
                            &self.veil_dir.join(base.cipher()?),
                            &*p.base_key.as_ref().unwrap().material()?,
                            &base.nonce()?,
                            p.size,
                        )?
                        .to_hex()
                        .to_string(),
                    };
                    // 旧文件的版本快照：容器身份 + 文件 ID + 内容版本链。
                    let version = VersionSnapshot {
                        veil_id: veil_id.clone(),
                        file_id: base.id.clone(),
                        version_history: base.versions()?.to_vec(),
                    };
                    use crate::comparison::{
                        ComparisonChecks, ComparisonState, FileInput, compare_files,
                    };
                    // 只按哈希比较新旧内容：相同则 unchanged=true，提交时不追加版本。
                    p.unchanged = compare_files(
                        FileInput::ContainerMetadata {
                            version: &version,
                            hash: Some(&old_hash),
                        },
                        FileInput::ContainerMetadata {
                            version: &version,
                            hash: Some(&p.hash),
                        },
                        ComparisonChecks {
                            hash: true,
                            ..Default::default()
                        },
                    )?
                    .hash
                        == Some(ComparisonState::Same);
                }
            }
        }
        veil_core::progress::check_cancelled()?;
        if let Some(batch) = batch {
            // 导入管线路径：加密结果不在此提交，而是打包入队交给批量提交线程。
            let batch_guard = match &own_guard {
                Some(guard) => Arc::clone(guard),
                None => batch
                    .directory_guard
                    .as_ref()
                    .cloned()
                    .ok_or_else(|| invalid("导入锁凭证缺失"))?,
            };
            let ciphers = pending.iter().map(|file| file.cipher.clone()).collect();
            // 队列项：待提交的 Pending 列表 + 租约守卫 + 清理守卫。
            let queued = QueuedImport {
                pending,
                guard: batch_guard,
                directory_id: directory_guard.map(|(_, directory)| directory.id.clone()),
                veil_id,
                release_owned: own_guard.is_some(),
                cancelled_files,
            };
            let count = queued.pending.len();
            for _ in 0..count {
                // 进度计数：文件进入提交队列。
                veil_core::progress::file_queued();
            }
            // 入队：发送失败（队列关闭或取消）时回退进度计数并报错。
            if let Err(error) = batch
                .sender
                .send_with(queued, || veil_core::progress::check_cancelled().is_err())
            {
                for _ in 0..count {
                    veil_core::progress::file_dequeued();
                }
                return Err(match error {
                    veil_core::queue::SendError::Cancelled(_) => VeilError::Cancelled,
                    _ => invalid("导入提交队列已关闭"),
                });
            }
            return Ok(ciphers);
        }
        // 重新打开可识别其他进程改密；旧密码连接不能提交较早启动的写入。
        let credentials = guard.credentials()?;
        let mut db = self.open_db(password)?;
        // 身份核对：写密文期间目录可能已被替换成别的容器。
        if db.info()?.0 != veil_id {
            return Err(VeilError::VeilIdConflict("写入期间容器身份已变化".into()));
        }
        // 导入场景的提交门锁：保证准备与提交阶段串行，不与批量提交线程交错。
        let commit_gate = transaction_gate
            .map(|gate| gate.lock().map_err(|_| invalid("导入事务状态不可用")))
            .transpose()?;
        let commit = veil_core::database::commit_batch(
            &mut db.conn,
            |tx| {
                Self::apply_pending(
                    tx,
                    &pending,
                    &credentials,
                    directory_guard.map(|(_, directory)| directory.id.as_str()),
                    own_guard.is_some(),
                    &veil_id,
                )?;
                veil_core::progress::check_cancelled()?;
                fault("before_metadata_commit");
                Ok(())
            },
            || {
                cancelled_files.committed.set(true);
            },
        );
        drop(commit_gate);
        let reclaim = |db: &crate::storage::container::ContainerDb| {
            if cleanup {
                self.reclaim_replaced(
                    db,
                    pending
                        .iter()
                        .filter_map(|p| p.base.as_ref()?.cipher_name.as_deref()),
                );
            }
        };
        #[cfg(feature = "fault-injection")]
        let injected_uncertainty = std::env::var_os("VEIL_TEST_COMMIT_UNCERTAIN").is_some();
        #[cfg(not(feature = "fault-injection"))]
        let injected_uncertainty = false;
        if let Err(error) = &commit {
            if !matches!(error, VeilError::CommitUncertain(_)) {
                return commit.map(|_| Vec::new());
            }
        }
        if commit.is_err() || injected_uncertainty {
            drop(db);
            // 提交错误不能等同于回滚；只在重新确认全部引用后返回成功。
            let confirmed = self.open_db(password).and_then(|db| {
                for file in &pending {
                    if db
                        .node(&file.identity)?
                        .and_then(|node| node.cipher_name)
                        .as_deref()
                        != Some(file.cipher.as_str())
                    {
                        return Ok(false);
                    }
                }
                reclaim(&db);
                Ok(true)
            });
            if !matches!(confirmed, Ok(true)) {
                log_commit_confirmation(&self.veil_dir, pending.len(), false);
                return Err(VeilError::CommitUncertain(std::io::Error::other(
                    "无法确认文件写入事务结果，请重新读取容器状态",
                )));
            }
            log_commit_confirmation(&self.veil_dir, pending.len(), true);
        } else {
            reclaim(&db);
            drop(db);
        }
        if let Some(guard) = &own_guard {
            guard.released_in_transaction();
        }
        fault("after_metadata_commit");
        // 本次写入的临时目录通常已空；仅尝试删除空目录，不碰其他任务的文件。
        for directory in &cancelled_files.staging {
            let _ = fs::remove_dir(directory);
        }
        drop(own_guard);
        Ok(pending.into_iter().map(|p| p.cipher).collect())
    }
    /// 把多个加密准备项的文件引用合并进一个写事务，验证并释放本批自行持有的租约。
    /// 入参：batch（`Vec<QueuedImport>`）每项含待提交文件、清理守卫和租约；password 为容器密码；stopped（&AtomicBool）为管线停止信号。
    /// 返回值：引用提交成功或重开数据库确认全部新密文引用后返回 Ok(())，更新出队/完成进度。
    /// 异常：取消、身份/密钥/节点/版本/租约/数据库错误传播；逐文件应用失败包装为 ImportBatchFailed；无法确认提交结果返回 CommitUncertain。
    /// 注意事项：失败不都意味着回滚：提交不确定保留密文。只有 release_owned 项在事务内释放并清空守卫，借用目录租约保留；此前准备事务创建的目录不回滚。调用方负责外层事务门锁，函数本身不取得 gate。
    pub(crate) fn commit_import_batch(
        &self,
        batch: Vec<QueuedImport>,
        password: &str,
        stopped: &AtomicBool,
    ) -> CoreResult<()> {
        let result = (|| -> CoreResult<()> {
            veil_core::progress::check_cancelled()?;
            if stopped.load(Ordering::Acquire) {
                return Err(VeilError::Cancelled);
            }
            // 与batch按下标对应的凭证快照列表；先取凭证Mutex再开写事务，避免与续租数据库等待顺序相反。
            let credentials = batch
                .iter()
                .map(|item| {
                    // 逐队列项取出租约凭证；失败时附上该批文件的展示路径。
                    item.guard
                        .credentials()
                        .map_err(|error| VeilError::ImportBatchFailed {
                            file: item.target().to_owned(),
                            source: Box::new(error),
                        })
                })
                .collect::<CoreResult<Vec<_>>>()?;
            let mut db = self.open_db(password)?;
            let identity = db.info()?.0;
            if batch.iter().any(|item| item.veil_id != identity) {
                return Err(VeilError::VeilIdConflict("导入期间容器身份已变化".into()));
            }
            let commit = veil_core::database::commit_batch(
                &mut db.conn,
                |tx| {
                    let snapshot =
                        ApplySnapshot::load(tx, batch.iter().flat_map(|item| item.pending.iter()))?;
                    // 所有待验证的（凭证、模式），目录共用时可重复；owned仅含本批负责释放的凭证引用。
                    let mut requested = Vec::new();
                    let mut owned = Vec::new();
                    for (item, credentials) in batch.iter().zip(&credentials) {
                        // 为每个队列项挑出覆盖其文件的租约凭证；自行持锁的项
                        // 同时登记到 owned，待提交成功后一并释放。
                        let group = Self::required_credentials(
                            &item.pending,
                            credentials,
                            item.directory_id.as_deref(),
                        )?;
                        if item.release_owned {
                            owned.extend(group.iter().map(|(credential, _)| *credential));
                        }
                        requested.extend(group);
                    }
                    locks::validate_many(tx, &requested)?;
                    for item in &batch {
                        for file in &item.pending {
                            // 逐文件应用提交（基于快照），失败时附上该文件路径。
                            Self::apply_pending_cached(
                                tx,
                                std::slice::from_ref(file),
                                &identity,
                                &snapshot,
                            )
                            .map_err(|error| {
                                VeilError::ImportBatchFailed {
                                    file: file.spec.target.clone(),
                                    source: Box::new(error),
                                }
                            })?;
                        }
                    }
                    locks::validate_many(tx, &requested)?;
                    locks::release_validated_many(tx, &owned)?;
                    veil_core::progress::check_cancelled()?;
                    if stopped.load(Ordering::Acquire) {
                        return Err(VeilError::Cancelled);
                    }
                    fault("before_metadata_commit");
                    Ok(())
                },
                || {
                    for item in &batch {
                        item.cancelled_files.committed.set(true);
                    }
                },
            );
            drop(db);
            #[cfg(feature = "fault-injection")]
            let commit =
                if commit.is_ok() && std::env::var_os("VEIL_TEST_COMMIT_UNCERTAIN").is_some() {
                    Err(VeilError::CommitUncertain(std::io::Error::other(
                        "模拟提交结果不确定",
                    )))
                } else {
                    commit
                };
            match commit {
                Err(VeilError::CommitUncertain(error)) => {
                    let confirmed = self.open_db(password).and_then(|db| {
                        for item in &batch {
                            for file in &item.pending {
                                if db
                                    .node(&file.identity)?
                                    .and_then(|node| node.cipher_name)
                                    .as_deref()
                                    != Some(file.cipher.as_str())
                                {
                                    return Ok(false);
                                }
                            }
                        }
                        Ok(true)
                    });
                    let files = batch.iter().map(|item| item.pending.len()).sum();
                    if !matches!(confirmed, Ok(true)) {
                        log_commit_confirmation(&self.veil_dir, files, false);
                        return Err(VeilError::CommitUncertain(error));
                    }
                    log_commit_confirmation(&self.veil_dir, files, true);
                }
                other => other?,
            }
            for item in &batch {
                if item.release_owned {
                    // 自行申请的租约已在提交事务内释放，标记守卫避免重复释放。
                    item.guard.released_in_transaction();
                }
            }
            fault("after_metadata_commit");
            Ok(())
        })();
        for item in &batch {
            for _ in &item.pending {
                veil_core::progress::file_dequeued();
            }
            if result.is_ok() {
                for directory in &item.cancelled_files.staging {
                    let _ = fs::remove_dir(directory);
                }
                for _ in &item.pending {
                    veil_core::progress::file_done(false);
                }
            }
        }
        result
    }

    /// 丢弃尚未提交的导入准备结果并回退排队进度。
    /// 入参：batch（`Vec<QueuedImport>`）为本次要放弃的完成队列项，每项可含多份文件。
    /// 返回值：无；逐文件标记出队后释放整批所有权。
    /// 异常：无错误返回；密文/空目录删除失败被守卫忽略。
    /// 注意事项：不撤销此前已提交目录，不回滚其他批次；共享守卫仅减少Arc引用，自持守卫最后释放时可能访问数据库归还租约，因此不是完全不访问数据库。
    pub(crate) fn cancel_import_batch(batch: Vec<QueuedImport>) {
        for item in &batch {
            for _ in &item.pending {
                veil_core::progress::file_dequeued();
            }
        }
        drop(batch);
    }

    /// 在已有事务中核验准备材料、更新文件引用，并按需归还租约。
    /// 入参：tx（&Transaction）为写事务；pending（&[Pending]）每项为一份准备文件；credentials 为可用凭证切片；directory_id 为可选共用目录节点ID；release_owned（bool）决定是否删除凭证对应租约行；veil_id 为期望容器ID。
    /// 返回值：全部文件应用和要求的租约释放语句执行成功为 Ok(())，尚未提交事务。
    /// 异常：快照/凭证缺失、模式/期限/密钥/版本冲突或SQL错误传播。
    /// 注意事项：调用方负责提交/回滚；两次验租约也检查耗时/时钟变化，不应描述成写事务期间其他写事务能任意撤销租约。
    fn apply_pending(
        tx: &rusqlite::Transaction<'_>,
        pending: &[Pending],
        credentials: &[locks::Credential],
        directory_id: Option<&str>,
        release_owned: bool,
        veil_id: &str,
    ) -> CoreResult<()> {
        let snapshot = ApplySnapshot::load(tx, pending)?;
        let requested = Self::required_credentials(pending, credentials, directory_id)?;
        locks::validate_many(tx, &requested)?;
        Self::apply_pending_cached(tx, pending, veil_id, &snapshot)?;
        locks::validate_many(tx, &requested)?;
        if release_owned {
            locks::release_validated_many(
                tx,
                &requested
                    .iter()
                    .map(|(credential, _)| *credential)
                    .collect::<Vec<_>>(),
            )?;
        }
        Ok(())
    }
    /// 为每份准备文件找到覆盖它的凭证和预期写模式。
    /// 入参：pending 为待写文件切片；credentials（&[Credential]）为守卫快照，借用寿命覆盖返回值；directory_id 为共用目录ID，None按文件identity寻找。
    /// 返回值：`Vec<(&Credential, Option<LockMode>)>`，每项对应一个文件，模式为SharedWrite或Write；共目录项可能重复引用同张凭证。
    /// 异常：未找到对应目录/文件凭证返回参数错误。
    /// 注意事项：本函数仅匹配资源编码，不验证有效期/令牌或目录路径覆盖；后续 validate_many 完成数据库验证。
    fn required_credentials<'a>(
        pending: &[Pending],
        credentials: &'a [locks::Credential],
        directory_id: Option<&str>,
    ) -> CoreResult<Vec<(&'a locks::Credential, Option<LockMode>)>> {
        pending
            .iter()
            .map(|file| {
                let credential = credentials
                    .iter()
                    .find(|credential| match directory_id {
                        Some(directory) => credential.directory_id() == Some(directory),
                        None => credential.file_id() == Some(file.identity.as_str()),
                    })
                    .ok_or_else(|| invalid("锁凭证缺失"))?;
                Ok((
                    credential,
                    Some(if credential.is_shared_write() {
                        LockMode::SharedWrite
                    } else {
                        LockMode::Write
                    }),
                ))
            })
            .collect()
    }
    /// 在同一提交快照下，把新密文接入文件节点并更新哈希。
    /// 入参：tx 为当前写事务；pending 为准备文件切片；veil_id 为容器身份；snapshot 为事务内装载的活动密钥ID和父/文件节点映射。
    /// 返回值：所有INSERT/UPDATE及file_hash写入成功为 Ok(())，由外层提交。
    /// 异常：活动密钥变化、父目录无效、位置/身份/版本变化、大小越界或SQL失败返回错误；新建唯一约束冲突映射FileAlreadyExists。
    /// 注意事项：不重新加密，不在此验租约；快照必须由调用方在同一事务准备。事务内只更新引用，同步覆盖在确认提交后才尝试回收旧密文。内容未变保留版本/更新时间，但仍换密文引用和加密时间。
    fn apply_pending_cached(
        tx: &rusqlite::Transaction<'_>,
        pending: &[Pending],
        veil_id: &str,
        snapshot: &ApplySnapshot,
    ) -> CoreResult<()> {
        let active_key_id = &snapshot.active_key_id;
        for p in pending {
            // 逐文件应用提交：校验活动密钥、父目录与版本后更新引用。
            if &p.key.key_id != active_key_id {
                return Err(invalid("活动文件密钥已变化，请重试"));
            }
            let parent = snapshot
                .nodes
                .get(&p.parent)
                .ok_or_else(|| invalid("父目录已删除"))?;
            if parent.kind != "directory" {
                return Err(invalid("父节点不是目录"));
            }
            // current：该文件身份的当前节点（快照版），用于覆盖场景的版本复核。
            let current = snapshot.nodes.get(&p.identity);
            let mut versions = if let Some(base) = &p.base {
                // 覆盖场景：文件必须还在原位（同父、同名），版本链仍与读取时一致。
                let current =
                    current.ok_or_else(|| VeilError::VersionConflict("文件已删除".into()))?;
                if current.parent_id != base.parent_id || current.name != base.name {
                    return Err(VeilError::VersionConflict("文件位置已变化".into()));
                }
                verify_base(
                    veil_id,
                    Some(current),
                    &VersionSnapshot {
                        veil_id: veil_id.to_owned(),
                        file_id: base.id.clone(),
                        version_history: base.versions()?.to_vec(),
                    },
                )?;
                current.cipher()?; // 覆盖前验证旧引用，事务失败时必须保留原文件。
                // 版本链从旧节点继承，改名/移动/重加密都不改变版本链。
                current.versions()?.to_vec()
            } else {
                // 新建场景：该文件身份必须尚未被占用，否则说明目标被并发创建。
                if current.is_some() {
                    return Err(VeilError::VersionConflict("文件身份已被占用".into()));
                }
                Vec::new()
            };
            // 内容有变化才追加新版本 UUID；相同内容覆盖不产生新版本。
            if !p.unchanged {
                versions.push(crate::metadata::generate_version_id());
            }
            let size = i64::try_from(p.size).map_err(|_| invalid("文件过大"))?;
            if let Some(base) = &p.base {
                // 覆盖场景：更新当前密文引用、明文大小、密钥、nonce、
                // 加密时间与版本链；updated_at 在内容未变时沿用旧时间。
                let updated = if p.unchanged { base.updated_at } else { now() };
                tx.execute("UPDATE file_info SET cipher_name=?1,size=?2,key_id=?3,nonce=?4,encrypted_at=?5,updated_at=?8,version_history=?6 WHERE id=?7",params![p.cipher,size,active_key_id,p.nonce.as_slice(),now(),json(&versions)?,p.identity,updated])?;
            } else {
                // 新建场景：插入 file_info 文件行（kind='file'，created_at=updated_at=now）。
                tx.execute(
                    "INSERT INTO file_info VALUES(?1,?2,?3,'file',?4,?4,?5,?6,?7,?8,?4,?9)",
                    params![
                        p.identity,
                        p.parent,
                        p.name,
                        now(),
                        p.cipher,
                        size,
                        active_key_id,
                        p.nonce.as_slice(),
                        json(&versions)?
                    ],
                )
                .map_err(|error| match error.sqlite_error() {
                    Some(code) if code.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE => {
                        VeilError::FileAlreadyExists(p.spec.target.clone())
                    }
                    _ => error.into(),
                })?;
            }
            // 哈希表按文件 ID 幂等写入 BLAKE3；覆盖时更新为新内容哈希。
            tx.execute("INSERT INTO file_hash(file_id,blake3) VALUES(?1,?2) ON CONFLICT(file_id) DO UPDATE SET blake3=excluded.blake3", params![p.identity, p.hash])?;
        }
        Ok(())
    }
}

/// 验证编辑基础快照仍指向当前容器中的同一文件和相同版本链。
/// 入参：identity（&str）为容器ID；node（`Option<&Node>`）为当前文件节点；base（&VersionSnapshot）为编辑开始时快照。
/// 返回值：身份和版本链均相同返回Ok(())。
/// 异常：节点缺失、容器/文件身份或版本关系不同为VersionConflict；版本链解析/验证错误传播。
/// 注意事项：仅比较内存元数据，不查新连接或申请租约；调用方应在保护最终写入的事务中提供当前节点，不比较内容哈希。
fn verify_base(identity: &str, node: Option<&Node>, base: &VersionSnapshot) -> CoreResult<()> {
    let Some(node) = node else {
        return Err(VeilError::VersionConflict("基础文件已删除".into()));
    };
    use crate::comparison::{ComparisonChecks, ComparisonState, FileInput, compare_files};
    let current = VersionSnapshot {
        veil_id: identity.to_owned(),
        file_id: node.id.clone(),
        version_history: node.versions()?.to_vec(),
    };
    // 使用当前事务中的快照比较，不重新打开数据库或申请文件租约。
    let report = compare_files(
        FileInput::ContainerMetadata {
            version: &current,
            hash: None,
        },
        FileInput::ContainerMetadata {
            version: base,
            hash: None,
        },
        ComparisonChecks {
            version: true,
            ..Default::default()
        },
    )?;
    if report.version != Some(ComparisonState::Same) {
        return Err(VeilError::VersionConflict(
            "文件身份或基础版本不匹配".into(),
        ));
    }
    Ok(())
}

/// 记录写事务结果不确定后，重新核对密文引用是否得到确认。
/// 入参：directory（&Path）为容器目录；files（usize）为涉及文件数；confirmed（bool）为引用已全部确认的结果。
/// 返回值：无，写入固定事件和脱敏路径/计数。
/// 异常：无Result错误返回。
/// 注意事项：不执行实际复核或恢复，不证明文件系统持久性；确认逻辑由调用方完成。
fn log_commit_confirmation(directory: &Path, files: usize, confirmed: bool) {
    use veil_core::logging::{self, Field, Level};
    logging::event(
        if confirmed { Level::Warn } else { Level::Error },
        "service",
        "confirm_file_commit",
        if confirmed {
            "FILE_COMMIT_RECOVERED"
        } else {
            "FILE_COMMIT_UNCONFIRMED"
        },
        "文件写入提交异常后的状态核对",
        &[
            ("database", Field::Path(directory)),
            ("file_count", Field::Count(files as u64)),
            ("phase", Field::Label("verify_metadata_references")),
            (
                "outcome",
                Field::Label(if confirmed { "committed" } else { "unknown" }),
            ),
        ],
    );
}

/// CancelledFiles 守卫的单元测试模块。
#[cfg(test)]
mod cancellation_tests {
    use super::*;
    /// 验证取消清理只删未提交密文：committed=false 的守卫析构时删文件，
    /// committed=true 的守卫析构时必须保留已提交密文。
    #[test]
    /// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
    /// 返回值：无；正常执行至末尾表示本场景通过。
    /// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
    /// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
    fn cancellation_cleans_only_uncommitted_files() {
        let root = tempfile::TempDir::new().unwrap();
        let staged_dir = root.path().join("staging");
        fs::create_dir(&staged_dir).unwrap();
        let uncommitted = root.path().join("uncommitted.enc");
        let committed = root.path().join("committed.enc");
        fs::write(&uncommitted, b"unfinished").unwrap();
        fs::write(&committed, b"finished").unwrap();
        let progress = veil_core::progress::Progress::default();
        let _scope = progress.begin(veil_core::protocol::Operation::Import);
        veil_core::progress::start(Some(1));
        assert!(progress.request_cancel());
        drop(CancelledFiles {
            files: vec![uncommitted.clone()],
            staging: vec![staged_dir.clone()],
            committed: std::cell::Cell::new(false),
        });
        drop(CancelledFiles {
            files: vec![committed.clone()],
            staging: vec![],
            committed: std::cell::Cell::new(true),
        });
        assert!(!uncommitted.exists());
        assert!(!staged_dir.exists());
        assert_eq!(fs::read(committed).unwrap(), b"finished");
    }
}

#[cfg(test)]
mod command_tests {
    use super::*;
    use crate::{ServiceRequest, ServiceResponse, session::streaming_fixture};
    use crate::{commands::PackPlan, config::ResolvedVeil, workflow::WorkflowError};
    #[test]
    /// 验证导入等待冲突选择期间其他文件仍提交，并对映射目标目录持有正确的范围锁。
    /// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
    /// 返回值：无；正常执行至末尾表示本场景通过。
    /// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
    /// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
    fn command_import_continues_while_waiting_for_a_choice_and_uses_mapped_directory_lock() {
        let (root, manager, handle) = streaming_fixture();
        let folder = root.path().join("source");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("same"), b"original").unwrap();
        std::fs::write(folder.join("clear"), b"clear").unwrap();
        manager
            .add_files(
                &[AddFileSpec::new(folder.join("same"), "renamed/same")],
                "password",
            )
            .unwrap();
        let mut snapshots = Vec::new();
        let mut choices = 0;
        let result = handle
            .stream_import(
                &folder,
                Some("renamed"),
                "password",
                |conflict| {
                    choices += 1;
                    assert_eq!(conflict.target, "renamed/same");
                    assert!(conflict.same_content);
                    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
                    while manager
                        .read_file_bytes("renamed/clear", "password", 100)
                        .is_err()
                    {
                        assert!(
                            std::time::Instant::now() < deadline,
                            "等待选择时其他文件必须继续提交"
                        );
                        std::thread::sleep(std::time::Duration::from_millis(20));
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
                    Ok(ImportDecision::Skip)
                },
                |snapshot| snapshots.push(snapshot),
            )
            .unwrap();
        assert_eq!(choices, 1);
        assert_eq!(
            (
                result.total_files,
                result.completed_files,
                result.skipped_files
            ),
            (2, 2, 1)
        );
        assert_eq!(snapshots.first().unwrap().total_files, 0);
        assert_eq!(
            snapshots.last().unwrap().phase,
            veil_core::protocol::Phase::Completed
        );
        assert!(snapshots.last().unwrap().scan_complete);
        assert!(
            manager
                .open_db("password")
                .unwrap()
                .resolve("source")
                .unwrap()
                .is_none()
        );
    }
    #[test]
    /// 验证冲突决议按文件内容保留正确结果，并拒绝基于过期批次的确认。
    /// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
    /// 返回值：无；正常执行至末尾表示本场景通过。
    /// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
    /// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
    fn import_choices_preserve_content_and_reject_stale_confirmation() {
        #[cfg(debug_assertions)]
        veil_core::kdf::enable_fast_test_kdf();
        let root = tempfile::TempDir::new().unwrap();
        let directory = root.path().join("container");
        let manager = VeilManager::new(directory.clone());
        let metadata = manager.init_veil("test", "password").unwrap();
        let handle = ContainerHandle {
            resolved: ResolvedVeil {
                veil_name: "test".into(),
                veil_id: metadata.veil_id.clone(),
                veil_dir: directory,
                link_path: None,
                recovered_link: false,
            },
        };
        let source = root.path().join("source");
        std::fs::write(&source, b"original").unwrap();
        manager
            .add_files(&[AddFileSpec::new(&source, "file")], "password")
            .unwrap();
        let plan = || ImportPlan {
            container: handle.clone(),
            files: vec![AddFileSpec::new(&source, "file").without_overwrite()],
            skipped: 0,
        };
        assert!(commit_import(plan(), "password").is_err());
        let skipped = plan()
            .resolve_conflicts("password", |conflict| {
                assert!(conflict.same_content);
                Ok(ImportDecision::Skip)
            })
            .unwrap();
        let result = commit_import(skipped, "password").unwrap();
        assert_eq!(result.skipped, 1);
        assert!(result.targets.is_empty());
        std::fs::write(&source, b"edited").unwrap();
        let confirmed = plan()
            .resolve_conflicts("password", |conflict| {
                assert!(!conflict.same_content);
                Ok(ImportDecision::Overwrite)
            })
            .unwrap();
        let concurrent = root.path().join("concurrent");
        std::fs::write(&concurrent, b"concurrent edit").unwrap();
        manager
            .add_files(&[AddFileSpec::new(&concurrent, "file")], "password")
            .unwrap();
        assert!(matches!(
            commit_import(confirmed, "password"),
            Err(VeilError::VersionConflict(_))
        ));
        assert_eq!(
            manager.read_file_bytes("file", "password", 100).unwrap(),
            b"concurrent edit"
        );
        manager.create_directory("folder", "password").unwrap();
        let directory_plan = ImportPlan {
            container: handle,
            files: vec![AddFileSpec::new(&source, "folder")],
            skipped: 0,
        };
        assert!(
            directory_plan
                .resolve_conflicts("password", |conflict| {
                    assert!(conflict.is_directory);
                    Ok(ImportDecision::Overwrite)
                })
                .is_err()
        );
    }

    #[test]
    /// 验证命令请求可执行导入和打包流程，且失败时不破坏已经存在的输出。
    /// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
    /// 返回值：无；正常执行至末尾表示本场景通过。
    /// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
    /// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
    fn import_and_pack_requests_execute_and_preserve_existing_output() {
        #[cfg(debug_assertions)]
        veil_core::kdf::enable_fast_test_kdf();
        let root = tempfile::TempDir::new().unwrap();
        let directory = root.path().join("container");
        let manager = VeilManager::new(directory.clone());
        let metadata = manager.init_veil("test", "password").unwrap();
        let handle = ContainerHandle {
            resolved: ResolvedVeil {
                veil_name: "test".into(),
                veil_id: metadata.veil_id.clone(),
                veil_dir: directory,
                link_path: None,
                recovered_link: false,
            },
        };
        let source = root.path().join("file.txt");
        std::fs::write(&source, b"hello").unwrap();
        let plan = ImportPlan {
            container: handle.clone(),
            skipped: 0,
            files: vec![AddFileSpec::new(&source, "file.txt")],
        };
        let service = VeilService::default();
        let result = service
            .execute(ServiceRequest::CommitImport {
                plan,
                password: "password",
            })
            .unwrap();
        match result {
            ServiceResponse::Imported(result) => {
                assert_eq!(result.targets, ["file.txt"]);
                assert_eq!(result.encrypted_names.len(), 1);
            }
            _ => panic!("预期返回导入结果"),
        }
        let output = root.path().join("output.veil");
        std::fs::write(&output, b"keep").unwrap();
        let plan = PackPlan {
            container: handle.clone(),
            output: output.clone(),
        };
        assert!(matches!(
            service.execute(ServiceRequest::CommitContainerPack {
                plan,
                password: "password"
            }),
            Err(ServiceError::Workflow(WorkflowError::PackOutputExists(_)))
        ));
        assert_eq!(std::fs::read(&output).unwrap(), b"keep");
        std::fs::remove_file(&output).unwrap();
        let plan = PackPlan {
            container: handle,
            output: output.clone(),
        };
        match service
            .execute(ServiceRequest::CommitContainerPack {
                plan,
                password: "password",
            })
            .unwrap()
        {
            ServiceResponse::ContainerPacked(result) => {
                assert_eq!(result.file_count, 1);
                assert!(result.size > 0);
            }
            _ => panic!("预期返回打包结果"),
        }
        assert!(output.exists());
    }
}

#[cfg(test)]
mod session_tests {
    use super::*;
    use crate::{
        ServiceRequest, ServiceResponse,
        session::{Session, stream_import_fixture},
    };
    use veil_core::protocol::{Operation, Phase};
    use veil_protocol::{SessionImportAction, SessionImportResolution};
    use zeroize::Zeroizing;
    /// 在测试后台线程运行一个来源的流式导入，保留主线程处理冲突。
    /// 入参：app为服务；source（&Path）为外部文件或目录。
    /// 返回值：请求线程句柄，其结果为ServiceResponse或ServiceError。
    /// 异常：线程创建失败可panic；业务错误留在线程结果。
    /// 注意事项：导入到容器根，来源路径采用有损显示；调用方负责取消/等待，丢弃句柄不会自动停止线程。
    fn run_stream_import(
        app: &VeilService,
        source: &Path,
    ) -> std::thread::JoinHandle<Result<ServiceResponse, ServiceError>> {
        let worker = app.clone();
        let source = source.to_string_lossy().into_owned();
        std::thread::spawn(move || {
            worker.execute(ServiceRequest::StreamSessionImport {
                sources: vec![source],
                directory: String::new(),
            })
        })
    }
    /// 为测试轮询流式导入冲突批次，直到出现待审核目标。
    /// 入参：app（&VeilService）为运行请求的共享服务。
    /// 返回值：ConflictBatch，含本批token、目标视图和发现文件数。
    /// 异常：轮询服务错误unwrap panic；观察超过20秒则请求取消并panic。
    /// 注意事项：每10ms重试，单次请求耗时也算在内；超时只发取消，不保证返回前工作线程已结束。
    fn await_stream_conflicts(app: &VeilService) -> crate::import_pipeline::ConflictBatch {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        loop {
            if let ServiceResponse::ImportConflicts(Some(batch)) = app
                .execute(ServiceRequest::PollSessionImportConflicts)
                .unwrap()
            {
                return batch;
            }
            if std::time::Instant::now() > deadline {
                app.cancel_transfer();
                panic!("未收到流式导入冲突");
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
    #[test]
    /// 验证导入冲突等待用户选择期间，无冲突文件仍能分批加密提交。
    /// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
    /// 返回值：无；正常执行至末尾表示本场景通过。
    /// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
    /// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
    fn stream_import_commits_clear_files_while_waiting_for_explicit_choices() {
        let (root, manager, app, source) = stream_import_fixture();
        let folder = root.path().join("album");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("same"), b"original").unwrap();
        std::fs::write(folder.join("new"), b"new").unwrap();
        manager
            .add_files(
                &[crate::veil_ops::AddFileSpec::new(&source, "album/same")],
                "password",
            )
            .unwrap();
        let worker = run_stream_import(&app, &folder);
        let batch = await_stream_conflicts(&app);
        assert_eq!(batch.conflicts.len(), 1);
        assert!(batch.conflicts[0].same_content);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while manager
            .read_file_bytes("album/new", "password", 100)
            .is_err()
        {
            if std::time::Instant::now() > deadline {
                app.cancel_transfer();
                panic!("待确认文件不应阻塞其他文件提交");
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let db = manager.open_db("password").unwrap();
        let resources = db
            .conn
            .prepare("SELECT resource_id FROM operation_locks")
            .unwrap()
            .query_map([], |row| row.get::<_, String>(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(resources.len(), 1);
        assert!(
            resources[0].contains("veil-dir:"),
            "文件夹导入应复用目录锁，不能另加文件锁"
        );
        drop(db);
        assert!(!worker.is_finished());
        app.execute(ServiceRequest::ResolveSessionImportConflicts {
            id: batch.id,
            resolutions: vec![SessionImportResolution {
                target: "album/same".into(),
                action: SessionImportAction::Skip,
            }],
        })
        .unwrap();
        worker.join().unwrap().unwrap();
        let progress = app.transfer_progress();
        assert_eq!(
            (
                progress.total_files,
                progress.completed_files,
                progress.skipped_files
            ),
            (2, 2, 1)
        );
        assert!(progress.scan_complete);
        assert_eq!(progress.waiting_files, 0);
    }
    #[test]
    /// 验证冲突确认后源文件版本发生变化时重新生成冲突批次，要求用户再次选择。
    /// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
    /// 返回值：无；正常执行至末尾表示本场景通过。
    /// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
    /// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
    fn stream_import_rechecks_changed_versions_and_requires_another_choice() {
        let (_root, manager, app, source) = stream_import_fixture();
        let worker = run_stream_import(&app, &source);
        let batch = await_stream_conflicts(&app);
        std::fs::write(&source, b"concurrent edit").unwrap();
        manager.add_file(&source, "password").unwrap();
        app.execute(ServiceRequest::ResolveSessionImportConflicts {
            id: batch.id.clone(),
            resolutions: vec![SessionImportResolution {
                target: "file".into(),
                action: SessionImportAction::Overwrite,
            }],
        })
        .unwrap();
        let again = await_stream_conflicts(&app);
        assert_ne!(again.id, batch.id);
        assert!(
            app.execute(ServiceRequest::ResolveSessionImportConflicts {
                id: batch.id,
                resolutions: vec![SessionImportResolution {
                    target: "file".into(),
                    action: SessionImportAction::Skip
                }]
            })
            .is_err()
        );
        app.execute(ServiceRequest::ResolveSessionImportConflicts {
            id: again.id,
            resolutions: vec![SessionImportResolution {
                target: "file".into(),
                action: SessionImportAction::Skip,
            }],
        })
        .unwrap();
        worker.join().unwrap().unwrap();
        assert_eq!(
            manager.read_file_bytes("file", "password", 100).unwrap(),
            b"concurrent edit"
        );
        assert_eq!(app.transfer_progress().skipped_files, 1);
    }

    #[test]
    /// 验证导入可连续处理多个有界冲突批次，并补齐可安全计算的缺失摘要。
    /// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
    /// 返回值：无；正常执行至末尾表示本场景通过。
    /// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
    /// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
    fn stream_import_resolves_multiple_bounded_batches_and_fills_missing_hashes() {
        let (root, manager, app, source) = stream_import_fixture();
        let folder = root.path().join("batches");
        std::fs::create_dir(&folder).unwrap();
        let mut specs = Vec::new();
        for index in 0..70 {
            std::fs::write(folder.join(format!("file-{index}")), b"original").unwrap();
            specs.push(crate::veil_ops::AddFileSpec::new(
                &source,
                format!("batches/file-{index}"),
            ));
        }
        manager.add_files(&specs, "password").unwrap();
        manager.open_db("password").unwrap().conn.execute("DELETE FROM file_hash WHERE file_id=(SELECT id FROM file_info WHERE name='file-0')", []).unwrap();
        let worker = run_stream_import(&app, &folder);
        let mut chosen = 0;
        while chosen < 70 {
            let batch = await_stream_conflicts(&app);
            assert!(batch.conflicts.len() <= 32);
            chosen += batch.conflicts.len();
            assert!(
                batch
                    .conflicts
                    .iter()
                    .all(|file| file.same_content && file.error.is_none())
            );
            app.execute(ServiceRequest::ResolveSessionImportConflicts {
                id: batch.id,
                resolutions: batch
                    .conflicts
                    .into_iter()
                    .map(|file| SessionImportResolution {
                        target: file.target,
                        action: SessionImportAction::Skip,
                    })
                    .collect(),
            })
            .unwrap();
        }
        worker.join().unwrap().unwrap();
        let progress = app.transfer_progress();
        assert_eq!(
            (
                progress.completed_files,
                progress.total_files,
                progress.skipped_files
            ),
            (70, 70, 70)
        );
        assert!(
            manager
                .list_files("password")
                .unwrap()
                .iter()
                .all(|file| file.hash.is_some())
        );
    }

    #[test]
    /// 验证冲突队列达到容量上限时文件扫描仍继续，待用户处理后再恢复提交。
    /// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
    /// 返回值：无；正常执行至末尾表示本场景通过。
    /// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
    /// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
    fn stream_import_unbounded_discovery_continues_while_conflict_queue_is_full() {
        let (root, manager, app, source) = stream_import_fixture();
        let folder = root.path().join("many");
        std::fs::create_dir(&folder).unwrap();
        let mut specs = Vec::new();
        for index in 0..600 {
            let path = folder.join(format!("file-{index}"));
            std::fs::write(&path, b"original").unwrap();
            specs.push(crate::veil_ops::AddFileSpec::new(
                &source,
                format!("many/file-{index}"),
            ));
        }
        manager.add_files(&specs, "password").unwrap();
        let worker = run_stream_import(&app, &folder);
        let _ = await_stream_conflicts(&app);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while (app.transfer_progress().waiting_files < 128
            || !app.transfer_progress().scan_complete)
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let progress = app.transfer_progress();
        assert_eq!(progress.waiting_files, 128);
        assert_eq!(progress.total_files, 600);
        assert!(progress.scan_complete);
        assert_eq!(progress.completed_files, 0);
        assert!(app.cancel_transfer());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !worker.is_finished() {
            assert!(std::time::Instant::now() < deadline, "取消时队列未退出");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(matches!(
            worker.join().unwrap(),
            Err(ServiceError::ImportCancelled { .. })
        ));
    }

    #[test]
    /// 验证导入达到时间间隔后提交、结束时刷新尾批，并在取消后注销冲突队列。
    /// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
    /// 返回值：无；正常执行至末尾表示本场景通过。
    /// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
    /// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
    fn import_flushes_on_interval_finishes_last_batch_and_cleans_cancelled_queue() {
        #[cfg(debug_assertions)]
        veil_core::kdf::enable_fast_test_kdf();
        for scenario in ["timer", "count", "last", "cancel"] {
            let root = tempfile::TempDir::new().unwrap();
            let path = root.path().join("container");
            let manager = VeilManager::new(path.clone());
            let metadata = manager.init_veil("test", "password").unwrap();
            let app = VeilService::default();
            *app.session.lock().unwrap() = Some(Session {
                path: path.clone(),
                veil_id: metadata.veil_id.clone(),
                password: Zeroizing::new("password".into()),
            });
            let count = if scenario == "last" { 1 } else { 24 };
            let sources = (0..count)
                .map(|index| {
                    let source = root.path().join(format!("file-{index}"));
                    std::fs::write(&source, vec![index as u8; 4096]).unwrap();
                    source.to_string_lossy().into_owned()
                })
                .collect();
            let worker = app.clone();
            let container = path.clone();
            let interval = if scenario == "timer" {
                std::time::Duration::from_millis(50)
            } else {
                std::time::Duration::from_secs(10)
            };
            let threshold = if scenario == "count" { 2 } else { 100 };
            let start = std::time::Instant::now();
            let task = std::thread::spawn(move || {
                let _scope = worker.progress.begin(Operation::Import);
                worker.import_sources_with_interval(
                    sources,
                    String::new(),
                    &container,
                    interval,
                    threshold,
                )
            });
            if scenario == "timer" {
                let limit = std::time::Instant::now() + std::time::Duration::from_secs(8);
                while app.transfer_progress().completed_files == 0 && !task.is_finished() {
                    assert!(std::time::Instant::now() < limit);
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                assert!(app.transfer_progress().completed_files > 0);
                assert!(app.transfer_progress().completed_files < count as u64);
                assert!(!task.is_finished());
            }
            if scenario == "count" {
                let limit = std::time::Instant::now() + std::time::Duration::from_secs(8);
                while app.transfer_progress().completed_files < 2 && !task.is_finished() {
                    assert!(std::time::Instant::now() < limit);
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                assert!(app.transfer_progress().completed_files >= 2);
                assert!(app.transfer_progress().completed_files < count as u64);
                assert!(!task.is_finished());
                assert!(start.elapsed() < interval);
            }
            if scenario == "cancel" {
                let limit = std::time::Instant::now() + std::time::Duration::from_secs(8);
                while app.transfer_progress().pending_files == 0 && !task.is_finished() {
                    assert!(std::time::Instant::now() < limit);
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                assert_eq!(app.transfer_progress().completed_files, 0);
                assert!(manager.read_meta("password").unwrap().files.is_empty());
                assert!(app.cancel_transfer());
            }
            let result = task.join().unwrap();
            assert_eq!(app.transfer_progress().pending_files, 0);
            if scenario == "cancel" {
                assert!(matches!(
                    result,
                    Err(ServiceError::ImportCancelled { completed: 0, .. })
                ));
                assert!(manager.read_meta("password").unwrap().files.is_empty());
                assert_eq!(
                    std::fs::read_dir(&path)
                        .unwrap()
                        .filter_map(Result::ok)
                        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "enc"))
                        .count(),
                    0
                );
            } else {
                assert!(result.is_ok());
                assert_eq!(app.transfer_progress().completed_files, count as u64);
                if scenario == "timer" {
                    assert!(start.elapsed() >= std::time::Duration::from_millis(40));
                } else if scenario == "last" {
                    assert!(start.elapsed() < interval);
                }
            }
        }
    }

    #[test]
    /// 验证多文件准备 / 提交按批次原子处理，进度统计覆盖每个文件。
    /// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
    /// 返回值：无；正常执行至末尾表示本场景通过。
    /// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
    /// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
    fn multi_file_preparation_and_commit_are_atomic_and_count_every_file() {
        #[cfg(debug_assertions)]
        veil_core::kdf::enable_fast_test_kdf();
        for scenario in ["ok", "key", "lease"] {
            let fail = scenario != "ok";
            let root = tempfile::tempdir().unwrap();
            let manager = VeilManager::new(root.path().join("container"));
            manager.init_veil("test", "password").unwrap();
            let source = root.path().join("source");
            std::fs::write(&source, b"content").unwrap();
            let files = (0..16)
                .map(|index| {
                    crate::veil_ops::AddFileSpec::new(&source, format!("album/file-{index}"))
                        .without_overwrite()
                })
                .collect::<Vec<_>>();
            let progress = veil_core::progress::Progress::default();
            let _scope = progress.begin(Operation::Import);
            veil_core::progress::start(None);
            veil_core::progress::set_file_count(files.len());
            let (sender, receiver) = veil_core::queue::BoundedQueue::new(2).split();
            let context = crate::veil_ops::ImportBatchContext {
                directories: Arc::default(),
                sender,
                directory_guard: None,
                owner: crate::execution::ExecutionService::global()
                    .unwrap()
                    .runtime()
                    .current_context()
                    .owner()
                    .clone(),
            };
            manager
                .add_files_for_import(&files, "password", None, &Mutex::new(()), &context)
                .unwrap();
            assert_eq!(progress.snapshot().pending_files, 16);
            assert!(manager.list_files("password").unwrap().is_empty());
            let mut queued = receiver.recv().unwrap();
            assert_eq!(queued.file_count(), 16);
            match scenario {
                "key" => {
                    queued.invalidate_key();
                }
                "lease" => {
                    manager
                        .open_db("password")
                        .unwrap()
                        .conn
                        .execute(
                            "UPDATE operation_locks SET owner_token='invalidated-token'",
                            [],
                        )
                        .unwrap();
                }
                _ => {}
            }
            let result = manager.commit_import_batch(
                vec![queued],
                "password",
                &std::sync::atomic::AtomicBool::new(false),
            );
            assert_eq!(result.is_err(), fail);
            assert_eq!(progress.snapshot().pending_files, 0);
            assert_eq!(
                progress.snapshot().completed_files,
                if fail { 0 } else { 16 }
            );
            assert_eq!(
                manager.list_files("password").unwrap().len(),
                if fail { 0 } else { 16 }
            );
        }
    }

    #[test]
    /// 验证同批密文记录要么一同提交，要么事务失败后全部回滚。
    /// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
    /// 返回值：无；正常执行至末尾表示本场景通过。
    /// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
    /// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
    fn encrypted_import_records_commit_together_or_roll_back_together() {
        #[cfg(debug_assertions)]
        veil_core::kdf::enable_fast_test_kdf();
        for fail in [false, true] {
            let root = tempfile::TempDir::new().unwrap();
            let manager = VeilManager::new(root.path().join("container"));
            manager.init_veil("test", "password").unwrap();
            let paths = [root.path().join("good"), root.path().join("bad")];
            for path in &paths {
                std::fs::write(path, b"content").unwrap();
            }
            let gate = Mutex::new(());
            let owner = crate::execution::ExecutionService::global()
                .unwrap()
                .runtime()
                .current_context()
                .owner()
                .clone();
            let (sender, receiver) = veil_core::queue::BoundedQueue::new(2).split();
            std::thread::scope(|scope| {
                let mut workers = Vec::new();
                for path in &paths {
                    let sender = sender.clone();
                    let gate = &gate;
                    let manager = &manager;
                    let owner = owner.clone();
                    workers.push(scope.spawn(move || {
                        let context = crate::veil_ops::ImportBatchContext {
                            directories: Arc::default(),
                            sender,
                            directory_guard: None,
                            owner,
                        };
                        let spec = crate::veil_ops::AddFileSpec::new(
                            path,
                            path.file_name().unwrap().to_str().unwrap(),
                        )
                        .without_overwrite();
                        import_one_file(manager, &spec, "password", None, gate, &context)
                    }));
                }
                let first = receiver
                    .recv_timeout(std::time::Duration::from_secs(10))
                    .unwrap();
                let mut second = receiver
                    .recv_timeout(std::time::Duration::from_secs(10))
                    .unwrap();
                for worker in workers {
                    assert!(worker.join().unwrap().is_ok());
                }
                // 加密线程已退出时，待提交租约仍归属于整个导入任务。
                if !fail {
                    std::thread::sleep(std::time::Duration::from_secs(6));
                }
                manager.cleanup("password").unwrap();
                let failed_name = fail.then(|| second.invalidate_key());
                assert!(manager.read_meta("password").unwrap().files.is_empty());
                let result = manager.commit_import_batch(
                    vec![first, second],
                    "password",
                    &std::sync::atomic::AtomicBool::new(false),
                );
                if let Some(name) = &failed_name {
                    assert!(
                        matches!(result, Err(veil_core::error::VeilError::ImportBatchFailed { file, .. }) if &file == name)
                    );
                } else {
                    assert!(result.is_ok());
                }
            });
            assert_eq!(
                manager.read_meta("password").unwrap().files.len(),
                if fail { 0 } else { 2 }
            );
            if fail {
                let db = crate::storage::container::ContainerDb::open(
                    &manager.veil_dir,
                    "password",
                    None,
                )
                .unwrap();
                let hashes: i64 = db
                    .conn
                    .query_row("SELECT count(*) FROM file_hash", [], |row| row.get(0))
                    .unwrap();
                assert_eq!(hashes, 0);
                assert_eq!(
                    std::fs::read_dir(&manager.veil_dir)
                        .unwrap()
                        .filter_map(Result::ok)
                        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "enc"))
                        .count(),
                    0
                );
            }
        }
    }

    #[test]
    /// 验证文件夹导入工作线程复用目录租约，不为每个子文件重复申请租约。
    /// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
    /// 返回值：无；正常执行至末尾表示本场景通过。
    /// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
    /// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
    fn folder_workers_reuse_the_directory_lease_without_file_leases() {
        #[cfg(debug_assertions)]
        veil_core::kdf::enable_fast_test_kdf();
        let root = tempfile::TempDir::new().unwrap();
        let manager = VeilManager::new(root.path().join("container"));
        manager.init_veil("test", "password").unwrap();
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (guard, directories) = manager
            .lock_import_directories(&["album".into()], "password", cancel)
            .unwrap();
        let source = root.path().join("source");
        std::fs::write(&source, b"content").unwrap();
        manager
            .add_files_in_directory(
                &[crate::veil_ops::AddFileSpec::new(&source, "album/file")],
                "password",
                &guard,
                &directories[0],
            )
            .unwrap();
        assert!(
            manager
                .add_files_in_directory(
                    &[crate::veil_ops::AddFileSpec::new(&source, "other/file")],
                    "password",
                    &guard,
                    &directories[0],
                )
                .is_err()
        );
        let db = crate::storage::container::ContainerDb::open(&manager.veil_dir, "password", None)
            .unwrap();
        let resources: Vec<String> = {
            let mut query = db
                .conn
                .prepare("SELECT resource_id FROM operation_locks")
                .unwrap();
            query
                .query_map([], |row| row.get(0))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap()
        };
        assert_eq!(
            resources,
            [guard.credentials().unwrap()[0].resource_id.clone()]
        );
        drop(db);
        drop(guard);
        assert_eq!(
            manager
                .read_file_bytes("album/file", "password", 100)
                .unwrap(),
            b"content"
        );
    }

    #[test]
    /// 验证并行目录导入共享一把目录租约，避免同目录任务互相阻塞。
    /// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
    /// 返回值：无；正常执行至末尾表示本场景通过。
    /// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
    /// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
    fn folder_import_uses_one_directory_lease_with_parallel_workers() {
        #[cfg(debug_assertions)]
        veil_core::kdf::enable_fast_test_kdf();
        let root = tempfile::TempDir::new().unwrap();
        let path = root.path().join("container");
        let manager = VeilManager::new(path.clone());
        let metadata = manager.init_veil("test", "password").unwrap();
        let app = VeilService::default();
        *app.directory.write().unwrap() = Some(path.clone());
        *app.session.lock().unwrap() = Some(Session {
            path,
            veil_id: metadata.veil_id.clone(),
            password: Zeroizing::new("password".into()),
        });
        let folder = root.path().join("album");
        std::fs::create_dir(&folder).unwrap();
        for index in 0..24 {
            std::fs::write(
                folder.join(format!("file-{index}")),
                vec![index as u8; 4096],
            )
            .unwrap();
        }
        app.execute(ServiceRequest::ImportSessionFiles {
            sources: vec![folder.to_string_lossy().into_owned()],
            directory: String::new(),
        })
        .unwrap();
        assert_eq!(app.transfer_progress().completed_files, 24);
        for index in [0, 11, 23] {
            assert_eq!(
                manager
                    .read_file_bytes(&format!("album/file-{index}"), "password", 4096)
                    .unwrap(),
                vec![index as u8; 4096]
            );
        }
        // 已登记哈希用于重复内容比较；再次导入应跳过相同文件。
        app.execute(ServiceRequest::ImportSessionFiles {
            sources: vec![folder.to_string_lossy().into_owned()],
            directory: String::new(),
        })
        .unwrap();
        assert_eq!(app.transfer_progress().skipped_files, 24);
        assert!(
            manager
                .list_files("password")
                .unwrap()
                .iter()
                .all(|file| file.hash.is_some())
        );
        std::fs::write(folder.join("file-0"), vec![99u8; 4096]).unwrap();
        assert!(matches!(
            app.execute(ServiceRequest::ImportSessionFiles {
                sources: vec![folder.to_string_lossy().into_owned()],
                directory: String::new(),
            }),
            Err(ServiceError::ImportFileFailed {
                source: veil_core::error::VeilError::FileAlreadyExists(_),
                ..
            })
        ));
    }

    #[test]
    /// 验证单文件和多个文件夹导入各自使用正确的锁范围。
    /// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
    /// 返回值：无；正常执行至末尾表示本场景通过。
    /// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
    /// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
    fn mixed_file_and_multiple_folder_imports_use_their_own_scopes() {
        #[cfg(debug_assertions)]
        veil_core::kdf::enable_fast_test_kdf();
        let root = tempfile::TempDir::new().unwrap();
        let path = root.path().join("container");
        let manager = VeilManager::new(path.clone());
        let metadata = manager.init_veil("test", "password").unwrap();
        let app = VeilService::default();
        *app.directory.write().unwrap() = Some(path.clone());
        *app.session.lock().unwrap() = Some(Session {
            path,
            veil_id: metadata.veil_id.clone(),
            password: Zeroizing::new("password".into()),
        });
        let first = root.path().join("first");
        let second = root.path().join("second");
        let standalone = root.path().join("single.txt");
        std::fs::create_dir(&first).unwrap();
        std::fs::create_dir(&second).unwrap();
        std::fs::write(first.join("a"), b"a").unwrap();
        std::fs::write(second.join("b"), b"b").unwrap();
        std::fs::write(&standalone, b"single").unwrap();
        app.execute(ServiceRequest::ImportSessionFiles {
            sources: [&first, &second, &standalone]
                .iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect(),
            directory: String::new(),
        })
        .unwrap();
        assert_eq!(
            manager.read_file_bytes("first/a", "password", 100).unwrap(),
            b"a"
        );
        assert_eq!(
            manager
                .read_file_bytes("second/b", "password", 100)
                .unwrap(),
            b"b"
        );
        assert_eq!(
            manager
                .read_file_bytes("single.txt", "password", 100)
                .unwrap(),
            b"single"
        );
    }

    #[test]
    /// 验证等待目录租约期间收到取消后能够结束等待并释放登记。
    /// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
    /// 返回值：无；正常执行至末尾表示本场景通过。
    /// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
    /// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
    fn waiting_for_directory_lock_can_be_cancelled() {
        #[cfg(debug_assertions)]
        veil_core::kdf::enable_fast_test_kdf();
        let root = tempfile::TempDir::new().unwrap();
        let path = root.path().join("container");
        let manager = VeilManager::new(path.clone());
        let metadata = manager.init_veil("test", "password").unwrap();
        manager.create_directory("input", "password").unwrap();
        let root_id = crate::storage::container::ContainerDb::open(&path, "password", None)
            .unwrap()
            .root()
            .unwrap()
            .id;
        let external = crate::storage::locks::LockManager::new(&path, "password")
            .acquire_directory(&root_id, crate::storage::locks::LockMode::Write)
            .unwrap();
        let app = VeilService::default();
        *app.directory.write().unwrap() = Some(path.clone());
        *app.session.lock().unwrap() = Some(Session {
            path,
            veil_id: metadata.veil_id.clone(),
            password: Zeroizing::new("password".into()),
        });
        let folder = root.path().join("input");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("file"), b"test").unwrap();
        let worker = app.clone();
        let task = std::thread::spawn(move || {
            worker.execute(ServiceRequest::ImportSessionFiles {
                sources: vec![folder.to_string_lossy().into_owned()],
                directory: String::new(),
            })
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while app.transfer_progress().phase != Phase::Preparing && !task.is_finished() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let reader = app.clone();
        let (sender, receiver) = std::sync::mpsc::channel();
        let refresh = std::thread::spawn(move || {
            let _ = sender.send(reader.execute(ServiceRequest::RefreshContainer).is_ok());
        });
        let refreshed = receiver.recv_timeout(std::time::Duration::from_secs(3));
        assert!(app.cancel_transfer());
        assert!(matches!(
            task.join().unwrap(),
            Err(ServiceError::ImportCancelled { completed: 0, .. })
        ));
        refresh.join().unwrap();
        assert_eq!(refreshed.ok(), Some(true));
        assert_eq!(app.transfer_progress().phase, Phase::Cancelled);
        drop(external);
    }

    #[test]
    /// 验证目录任务在文件提交前能续期共享租约，防止长任务误过期。
    /// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
    /// 返回值：无；正常执行至末尾表示本场景通过。
    /// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
    /// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
    fn shared_directory_lease_can_be_renewed_before_file_commit() {
        #[cfg(debug_assertions)]
        veil_core::kdf::enable_fast_test_kdf();
        let root = tempfile::TempDir::new().unwrap();
        let manager = VeilManager::new(root.path().join("container"));
        manager.init_veil("test", "password").unwrap();
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (guard, directories) = manager
            .lock_import_directories(&[String::new()], "password", cancel)
            .unwrap();
        std::thread::sleep(std::time::Duration::from_secs(6));
        let source = root.path().join("file");
        std::fs::write(&source, b"content").unwrap();
        manager
            .add_files_in_directory(
                &[crate::veil_ops::AddFileSpec::new(&source, "file")],
                "password",
                &guard,
                &directories[0],
            )
            .unwrap();
        drop(guard);
        assert_eq!(
            manager.read_file_bytes("file", "password", 100).unwrap(),
            b"content"
        );
    }

    #[test]
    /// 验证并行处理大量小文件后没有漏项，任务进度与实际完成数一致。
    /// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
    /// 返回值：无；正常执行至末尾表示本场景通过。
    /// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
    /// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
    fn parallel_small_file_import_keeps_every_file_and_reports_progress() {
        #[cfg(debug_assertions)]
        veil_core::kdf::enable_fast_test_kdf();
        let root = tempfile::TempDir::new().unwrap();
        let path = root.path().join("container");
        let manager = VeilManager::new(path.clone());
        let metadata = manager.init_veil("test", "password").unwrap();
        let app = VeilService::default();
        *app.directory.write().unwrap() = Some(path.clone());
        *app.session.lock().unwrap() = Some(Session {
            path,
            veil_id: metadata.veil_id.clone(),
            password: Zeroizing::new("password".into()),
        });
        let mut sources = Vec::new();
        for index in 0..12 {
            let path = root.path().join(format!("file-{index}.txt"));
            std::fs::write(&path, vec![index as u8; 4096]).unwrap();
            sources.push(path.to_string_lossy().into_owned());
        }
        app.execute(ServiceRequest::ImportSessionFiles {
            sources,
            directory: "nested".into(),
        })
        .unwrap();
        let progress = app.transfer_progress();
        assert_eq!(
            (
                progress.phase,
                progress.completed_files,
                progress.total_files
            ),
            (Phase::Completed, 12, 12)
        );
        assert_eq!(
            (progress.processed_bytes, progress.total_bytes),
            (12 * 4096, Some(12 * 4096))
        );
        assert!((1..=4).contains(&progress.parallel_workers));
        assert_eq!(manager.read_meta("password").unwrap().files.len(), 12);
        for index in [0, 5, 11] {
            assert_eq!(
                manager
                    .read_file_bytes(&format!("nested/file-{index}.txt"), "password", 4096)
                    .unwrap(),
                vec![index as u8; 4096]
            );
        }
    }

    #[test]
    /// 验证取消不会回滚已提交文件，剩余文件可在后续重新导入。
    /// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
    /// 返回值：无；正常执行至末尾表示本场景通过。
    /// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
    /// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
    fn cancelling_import_preserves_committed_files_and_allows_retry() {
        #[cfg(debug_assertions)]
        veil_core::kdf::enable_fast_test_kdf();
        let root = tempfile::TempDir::new().unwrap();
        let path = root.path().join("container");
        let manager = VeilManager::new(path.clone());
        let metadata = manager.init_veil("test", "password").unwrap();
        let app = VeilService::default();
        *app.directory.write().unwrap() = Some(path.clone());
        *app.session.lock().unwrap() = Some(Session {
            path,
            veil_id: metadata.veil_id.clone(),
            password: Zeroizing::new("password".into()),
        });
        let mut sources = Vec::new();
        for index in 0..24 {
            let path = root.path().join(format!("file-{index}.txt"));
            std::fs::write(&path, vec![index as u8; 1024 * 1024]).unwrap();
            sources.push(path.to_string_lossy().into_owned());
        }
        let worker = app.clone();
        let worker_sources = sources.clone();
        let task = std::thread::spawn(move || {
            worker.execute(ServiceRequest::ImportSessionFiles {
                sources: worker_sources,
                directory: String::new(),
            })
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while app.transfer_progress().completed_files == 0 && !task.is_finished() {
            assert!(std::time::Instant::now() < deadline, "导入未开始");
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(app.cancel_transfer());
        let result = task.join().unwrap();
        let completed = match result {
            Err(ServiceError::ImportCancelled { completed, .. }) => completed,
            _ => panic!("预期中止导入"),
        };
        assert!(completed > 0 && completed < 24);
        assert_eq!(app.transfer_progress().phase, Phase::Cancelled);
        assert_eq!(
            manager.read_meta("password").unwrap().files.len(),
            completed as usize
        );
        app.execute(ServiceRequest::ImportSessionFiles {
            sources,
            directory: String::new(),
        })
        .unwrap();
        assert_eq!(manager.read_meta("password").unwrap().files.len(), 24);
        assert_eq!(app.transfer_progress().skipped_files, completed);
    }

    #[test]
    /// 验证单个文件写入提交只更新计数，不会提前把整个导入任务标记完成。
    /// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
    /// 返回值：无；正常执行至末尾表示本场景通过。
    /// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
    /// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
    fn individual_file_commit_does_not_finish_the_import_progress() {
        #[cfg(debug_assertions)]
        veil_core::kdf::enable_fast_test_kdf();
        let root = tempfile::TempDir::new().unwrap();
        let manager = VeilManager::new(root.path().join("container"));
        manager.init_veil("test", "password").unwrap();
        let source = root.path().join("file.txt");
        std::fs::write(&source, b"data").unwrap();
        let progress = veil_core::progress::Progress::default();
        let _scope = progress.begin(Operation::Import);
        veil_core::progress::start(Some(8));
        veil_core::progress::set_file_count(2);
        veil_core::progress::begin_file("file.txt");
        manager
            .add_files_without_cleanup(
                &[crate::veil_ops::AddFileSpec::new(&source, "file.txt")],
                "password",
            )
            .unwrap();
        assert_eq!(
            std::fs::read_dir(manager.veil_dir.join(".staging"))
                .unwrap()
                .count(),
            0
        );
        assert_eq!(progress.snapshot().phase, Phase::Processing);
        veil_core::progress::file_done(false);
        veil_core::progress::begin_file("next.txt");
        manager
            .add_files_without_cleanup(
                &[crate::veil_ops::AddFileSpec::new(&source, "next.txt")],
                "password",
            )
            .unwrap();
        assert_eq!(progress.snapshot().phase, Phase::Processing);
        veil_core::progress::finalizing();
        assert_eq!(progress.snapshot().phase, Phase::Finalizing);
    }

    #[test]
    /// 验证导入去重按目标容器、目标目录和规范化来源绝对路径判断。
    /// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
    /// 返回值：无；正常执行至末尾表示本场景通过。
    /// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
    /// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
    fn duplicate_import_uses_container_target_and_selected_absolute_paths() {
        let root = tempfile::TempDir::new().unwrap();
        let source = root.path().join("source");
        std::fs::create_dir(&source).unwrap();
        let first = source.join("first.txt");
        let second = source.join("second.txt");
        std::fs::write(&first, b"first").unwrap();
        std::fs::write(&second, b"second").unwrap();
        let app = VeilService::default();
        let container = root.path().join("container");
        *app.directory.write().unwrap() = Some(container.clone());
        let first_path = first.to_string_lossy().into_owned();
        let second_path = second.to_string_lossy().into_owned();
        let directory_path = source.to_string_lossy().into_owned();
        let keys = vec![directory_path.clone(), first_path.clone()];
        let original_keys = keys.clone();
        let session_lock = app.session.lock().unwrap();
        let worker = app.clone();
        let original = std::thread::spawn(move || {
            worker.execute(ServiceRequest::ImportSessionFiles {
                sources: original_keys,
                directory: "target".into(),
            })
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !import_registry()
            .lock()
            .unwrap()
            .iter()
            .any(|key| key.container == container)
        {
            assert!(std::time::Instant::now() < deadline, "导入任务未登记");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        // 重复判断只使用所选路径，目录内容和文件内容的变化不改变任务标识。
        std::fs::write(&first, b"changed").unwrap();
        std::fs::write(source.join("added.txt"), b"new").unwrap();
        let duplicate = VeilService::default();
        *duplicate.directory.write().unwrap() = Some(container.clone());
        let (send, receive) = std::sync::mpsc::channel();
        let duplicate_thread = std::thread::spawn(move || {
            let result = duplicate.execute(ServiceRequest::ImportSessionFiles {
                sources: vec![first_path, directory_path],
                directory: "target".into(),
            });
            send.send(matches!(result, Err(ServiceError::DuplicateImport)))
                .unwrap();
        });
        let result = receive.recv_timeout(std::time::Duration::from_secs(2));
        assert!(app.register_import(&keys, "other").is_ok());
        assert!(app.register_import(&[second_path], "target").is_ok());
        let other_container = VeilService::default();
        *other_container.directory.write().unwrap() = Some(root.path().join("other-container"));
        assert!(other_container.register_import(&keys, "target").is_ok());
        drop(session_lock);
        duplicate_thread.join().unwrap();
        assert!(result.unwrap());
        assert!(matches!(
            original.join().unwrap(),
            Err(ServiceError::NotOpen)
        ));
        assert!(app.register_import(&keys, "target").is_ok());
    }

    #[test]
    /// 验证部分导入成功后可重试，重试只跳过已确认相同的文件。
    /// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
    /// 返回值：无；正常执行至末尾表示本场景通过。
    /// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
    /// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
    fn partial_import_is_committed_and_retry_skips_only_matching_files() {
        #[cfg(debug_assertions)]
        veil_core::kdf::enable_fast_test_kdf();
        let root = tempfile::TempDir::new().unwrap();
        let path = root.path().join("container");
        let manager = VeilManager::new(path.clone());
        let meta = manager.init_veil("test", "password").unwrap();
        let app = VeilService::default();
        *app.directory.write().unwrap() = Some(path.clone());
        *app.session.lock().unwrap() = Some(Session {
            path,
            veil_id: meta.veil_id.clone(),
            password: Zeroizing::new("password".into()),
        });
        let first = root.path().join("first.txt");
        let conflict = root.path().join("conflict.txt");
        let last = root.path().join("last.txt");
        std::fs::write(&first, b"first").unwrap();
        std::fs::write(&conflict, b"original").unwrap();
        manager.add_file(&conflict, "password").unwrap();
        std::fs::write(&conflict, b"changed!").unwrap();
        std::fs::write(&last, b"last").unwrap();
        let request = || ServiceRequest::ImportSessionFiles {
            sources: [&first, &conflict, &last]
                .iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect(),
            directory: String::new(),
        };
        let error = match app.execute(request()) {
            Err(error) => error,
            Ok(_) => panic!("预期同名文件冲突"),
        };
        let completed = match error {
            ServiceError::ImportFileFailed {
                completed,
                skipped: 0,
                ..
            } => completed,
            _ => panic!("预期报告部分完成的导入"),
        };
        assert_eq!(
            manager.read_meta("password").unwrap().files.len(),
            completed as usize + 1
        );
        for (name, expected) in [
            ("first.txt", b"first".as_slice()),
            ("last.txt", b"last".as_slice()),
        ] {
            if let Ok(content) = manager.read_file_bytes(name, "password", 100) {
                assert_eq!(content, expected);
            }
        }
        assert_eq!(
            manager
                .read_file_bytes("conflict.txt", "password", 100)
                .unwrap(),
            b"original"
        );
        std::fs::write(&conflict, b"original").unwrap();
        app.execute(request()).unwrap();
        let progress = app.transfer_progress();
        assert_eq!(
            (
                progress.phase,
                progress.completed_files,
                progress.skipped_files,
                progress.total_files
            ),
            (Phase::Completed, 3, completed + 1, 3)
        );
        assert_eq!(
            manager
                .read_file_bytes("last.txt", "password", 100)
                .unwrap(),
            b"last"
        );
    }

    #[test]
    /// 验证传输失败时进度快照进入失败状态并保留已完成统计。
    /// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
    /// 返回值：无；正常执行至末尾表示本场景通过。
    /// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
    /// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
    fn failed_transfer_reports_failed_status() {
        let app = VeilService::default();
        *app.directory.write().unwrap() = Some(PathBuf::from("/test/container"));
        assert!(
            app.execute(ServiceRequest::ImportSessionFiles {
                sources: vec![],
                directory: String::new()
            })
            .is_err()
        );
        let progress = app.transfer_progress();
        assert_eq!(progress.operation, Operation::Import);
        assert_eq!(progress.phase, Phase::Failed);
    }

    #[test]
    fn same_source_maps_cli_directories_and_names_but_session_keeps_basename() {
        let (root, manager, service, _) = stream_import_fixture();
        let source = root.path().join("照片.jpg");
        std::fs::write(&source, b"picture").unwrap();
        let handle = ContainerHandle {
            resolved: crate::config::ResolvedVeil {
                veil_name: "test".into(),
                veil_id: manager.read_meta("password").unwrap().veil_id.clone(),
                veil_dir: manager.veil_dir.clone(),
                link_path: None,
                recovered_link: false,
            },
        };
        service
            .remember("test".into(), crate::session::Plan::Container(handle), ())
            .unwrap();
        for (destination, expected) in [
            ("相册/", "相册/照片.jpg"),
            ("相册/封面.jpg", "相册/封面.jpg"),
        ] {
            let result = mapped(&service, "test", "password", &source, Some(destination)).unwrap();
            assert_eq!(result.target.as_deref(), Some(expected));
        }
        manager.create_directory("图形端", "password").unwrap();
        stream(
            &service,
            vec![source.to_string_lossy().into_owned()],
            "图形端".into(),
        )
        .unwrap();
        for name in ["相册/照片.jpg", "相册/封面.jpg", "图形端/照片.jpg"] {
            assert_eq!(
                manager.read_file_bytes(name, "password", 1024).unwrap(),
                b"picture"
            );
        }
    }
}
