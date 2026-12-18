//! 管理实例的解锁快照、生命周期锁、传输资源与计划槽。兼容请求只在 legacy 中转换。
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use zeroize::Zeroizing;

mod command;
mod pool;
pub use pool::SessionPool;
mod error;
mod garbage;
mod legacy;
mod runtime;
mod view;
pub(crate) use command::{Plan, invalid_plan};
pub use error::ServiceError;
pub(crate) use garbage::GarbageCollectionQueue;
pub use legacy::{ServiceRequest, ServiceResponse};
pub use view::{ContainerView, FileView};
pub(crate) use view::{container_view, file_kind};

// 保留原会话模块的公开类型路径，命令行、管线和原生客户端共用同一份协议定义。
pub use veil_protocol::{SessionImportAction, SessionImportResolution};

/// 分发句柄。客户端选择令牌只改变请求目标，不创建新的后台线程。
#[derive(Clone)]
pub struct VeilService {
    pub(crate) resources: Arc<Resources>,
    pub(crate) tasks: Arc<TaskState>,
    key: pool::Key,
}

pub(crate) struct Resources {
    sessions: Arc<dyn pool::Store>,
    pub(crate) deletions: crate::deletion_queue::PhysicalDeletionQueue,
    pub(crate) garbage: GarbageCollectionQueue,
}

impl Resources {
    fn new(sessions: Arc<dyn pool::Store>) -> Self {
        Self {
            garbage: GarbageCollectionQueue::new(Arc::downgrade(&sessions)),
            sessions,
            deletions: Default::default(),
        }
    }
}

#[derive(Default)]
pub(crate) struct TaskState {
    pub(crate) progress: veil_core::progress::Progress,
    pub(crate) serial: Mutex<()>,
    pub(crate) imports: crate::transfer::driver::ConflictSlot<crate::import_pipeline::Work>,
    pub(crate) exports: crate::transfer::driver::ConflictSlot<crate::export_pipeline::Work>,
    plan: Mutex<Option<(String, command::Plan)>>,
}

impl TaskState {
    fn cancel_interactive(&self) {
        if self.imports.current().is_ok_and(|q| q.is_some())
            || self.exports.current().is_ok_and(|q| q.is_some())
        {
            self.progress.request_cancel();
        }
    }
}

impl Default for VeilService {
    fn default() -> Self {
        SessionPool::default().client()
    }
}

/// 一次解锁的不可变快照；多个任务借用同一份密钥。
pub(crate) struct Session {
    pub(crate) container: ContainerInfo,
    pub(crate) keys: SessionKeys,
    _leases: Option<Vec<std::fs::File>>,
}

pub(crate) struct ContainerInfo {
    manager: crate::veil_ops::VeilManager,
    pub(crate) name: String,
    pub(crate) created_at: String,
}

pub(crate) struct SessionKeys {
    pub(crate) database: Zeroizing<String>,
    data: Zeroizing<Vec<[u8; 32]>>,
}

impl Session {
    pub(crate) fn unlocked(
        path: PathBuf,
        mut meta: veil_core::metadata::MetaData,
        database: Zeroizing<String>,
        leases: Option<Vec<std::fs::File>>,
    ) -> Arc<Self> {
        Arc::new(Self {
            container: ContainerInfo {
                manager: crate::veil_ops::VeilManager::for_veil(
                    path,
                    std::mem::take(&mut meta.veil_id),
                ),
                name: std::mem::take(&mut meta.veil_name),
                created_at: std::mem::take(&mut meta.created_at),
            },
            keys: SessionKeys {
                database,
                data: Zeroizing::new(std::mem::take(&mut meta.data_keys)),
            },
            _leases: leases,
        })
    }

    pub(crate) fn release_cache(&self) {
        veil_core::database::invalidate_credential(
            &self.path().join(veil_core::database::CONTAINER_DB),
            &self.keys.database,
        );
    }

    pub(crate) fn manager(&self) -> &crate::veil_ops::VeilManager {
        &self.container.manager
    }

    pub(crate) fn path(&self) -> &std::path::Path {
        &self.container.manager.veil_dir
    }

    fn id(&self) -> &str {
        self.container
            .manager
            .expected_veil_id
            .as_deref()
            .expect("解锁会话始终绑定容器身份")
    }
}

impl VeilService {
    /// 启动本进程执行身份查询入口，供其他进程核对租约持有者。
    /// 入参：self 为服务句柄，本方法不需要已解锁会话。
    /// 返回值：成功返回ExecutionServer，包含回环端点与凭证。
    /// 异常：执行运行时初始化、监听/随机凭证/线程创建失败返回io::Error。
    /// 注意事项：调用方须持有返回句柄保持服务；不是服务全局自动单例，释放句柄将同步停止对应监听线程。
    pub fn listen_execution(&self) -> std::io::Result<crate::execution::ExecutionServer> {
        crate::execution::ExecutionService::global()?.listen()
    }

    /// 取得一次会话引用，释放池锁后再分发，业务全程借用同一个会话。
    pub(crate) fn with_session<R>(
        &self,
        work: impl FnOnce(&Session) -> Result<R, ServiceError>,
    ) -> Result<R, ServiceError> {
        let session = self.resources.sessions.session(self.key)?;
        work(&session)
    }

    pub(crate) fn run_session<R>(
        &self,
        label: &'static str,
        work: impl FnOnce(&Session) -> Result<R, ServiceError>,
    ) -> Result<R, ServiceError> {
        self.run(label, || self.with_session(work))
    }

    /// 只有旧协议可替换匿名会话。先检查目标再执行，避免拒绝请求前已创建磁盘文件。
    pub(crate) fn install(
        &self,
        open: impl FnOnce() -> Result<(Arc<Session>, ContainerView), ServiceError>,
    ) -> Result<ContainerView, ServiceError> {
        if self.key.is_some() {
            return Err(ServiceError::InvalidInput("请另建会话"));
        }
        let _change = self
            .tasks
            .serial
            .lock()
            .map_err(|_| ServiceError::StateUnavailable)?;
        let (session, view) = open()?;
        self.resources
            .sessions
            .install(session, self.tasks.clone())?;
        self.resources.garbage.schedule();
        Ok(view)
    }

    #[cfg(test)]
    pub(crate) fn set_fixture(&self, session: Arc<Session>) {
        self.resources
            .sessions
            .install(session, self.tasks.clone())
            .unwrap()
    }

    pub(crate) fn revoke(&self, id: &str) -> Result<(), ServiceError> {
        self.resources.sessions.revoke(id)
    }

    pub(crate) fn close(&self, identity: Option<&str>) -> Result<(), ServiceError> {
        let _change = self
            .tasks
            .serial
            .lock()
            .map_err(|_| ServiceError::StateUnavailable)?;
        self.resources.sessions.close(self.key, identity)
    }
}

/// 为已登记容器取得空间共享锁和容器生命周期共享锁，避免删除期间使用。
/// 入参：identity（&str）为容器稳定ID。
/// 返回值：已登记返回Some(`Vec<File>`)，每项为必须持有的OS锁句柄；未登记返回None。
/// 异常：movement字段存在（含null）、应用库/记录解析或锁获取失败返回ServiceError。
/// 注意事项：读取移动状态/登记与取得锁非单事务；未登记None不自动保护外部目录。共享锁不等于业务文件租约，也不阻止独立复制。
pub(crate) fn space_lock_for_container(
    identity: &str,
) -> Result<Option<Vec<std::fs::File>>, ServiceError> {
    let store = crate::storage::app::AppStore::global()?;
    if store
        .record::<serde_json::Value>("div_state", identity)?
        .is_some_and(|state| state.get("movement").is_some())
    {
        return Err(ServiceError::Core(crate::storage::invalid(
            "容器正在移动，请稍后重试",
        )));
    }
    let Some(registration) = store
        .registrations()?
        .into_iter()
        .find(|registration| registration.div_id == identity)
    else {
        return Ok(None);
    };
    let mut locks = store.acquire_space_shared_lock(&registration.space_id)?;
    locks.push(store.acquire_container_shared_lock(identity)?);
    Ok(Some(locks))
}

/// 按空间ID或名称选择首个匹配项并持其共享生命周期锁。
/// 入参：selector（&str）为精确空间ID或名称。
/// 返回值：`Vec<File>`，持有至业务结束，释放句柄归还OS锁。
/// 异常：无匹配为InvalidInput；应用库或锁操作失败传播。
/// 注意事项：使用find，不检测多命中/ID优先；后续业务可再做唯一性校验，不能仅凭此函数认为选择唯一。
pub(crate) fn space_lock_for_selector(selector: &str) -> Result<Vec<std::fs::File>, ServiceError> {
    let store = crate::storage::app::AppStore::global()?;
    let space_id = store
        .spaces()?
        .into_iter()
        .find(|space| space.id == selector || space.name == selector)
        .map(|space| space.id)
        .ok_or(ServiceError::InvalidInput("空间不存在"))?;
    Ok(store.acquire_space_shared_lock(&space_id)?)
}

/// 先核对空间路径，再按容器身份关闭。关闭时复核身份，防止误关刚切换的兼容会话。
pub(crate) fn lock_if_space_open(
    service: &VeilService,
    space_identity: &str,
) -> Result<(), ServiceError> {
    let target = match service.with_session(|session| {
        overlapping_container(
            &crate::storage::app::AppStore::global()?,
            space_identity,
            session.id(),
        )
    }) {
        Ok(target) => target,
        Err(ServiceError::NotOpen) => None,
        Err(error) => return Err(error),
    };
    if let Some(id) = target {
        service.close(Some(&id))?;
    }
    Ok(())
}

fn overlapping_container(
    store: &crate::storage::app::AppStore,
    space_identity: &str,
    id: &str,
) -> Result<Option<String>, ServiceError> {
    let spaces = store.spaces()?;
    let path = |identity: &str| {
        spaces
            .iter()
            .find(|space| space.id == identity)
            .and_then(|space| space.local_path.as_deref())
    };
    let Some(target) = path(space_identity) else {
        return Ok(None);
    };
    let registration = store.registrations()?.into_iter().find(|r| r.div_id == id);
    Ok(registration
        .filter(|r| {
            path(&r.space_id)
                .is_some_and(|active| active.starts_with(target) || target.starts_with(active))
        })
        .map(|r| r.div_id))
}

#[cfg(test)]
/// 为会话传输测试创建真实容器、已打开服务状态和原始来源文件。
/// 入参：无。
/// 返回值：(TempDir, VeilManager, VeilService, PathBuf)：临时根守卫、管理器、手工填充Session的服务、含original字节的源文件；容器已添加同名file。
/// 异常：准备中的临时文件/数据库/写入/状态访问失败经unwrap panic。
/// 注意事项：仅测试，Debug开启进程级快速KDF；直接填Session和路径，不走正式登记/生命周期句柄设置。须保留TempDir到任务结束。
pub(crate) fn stream_import_fixture() -> (tempfile::TempDir, VeilManager, VeilService, PathBuf) {
    #[cfg(debug_assertions)]
    veil_core::kdf::enable_fast_test_kdf();
    let root = tempfile::TempDir::new().unwrap();
    let path = root.path().join("container");
    let manager = VeilManager::new(path.clone());
    let metadata = manager.init_veil("test", "password").unwrap();
    let app = VeilService::default();

    app.set_fixture(Session::unlocked(
        path,
        metadata,
        Zeroizing::new("password".into()),
        None,
    ));
    let source = root.path().join("file");
    std::fs::write(&source, b"original").unwrap();
    manager.add_file(&source, "password").unwrap();
    (root, manager, app, source)
}

#[cfg(test)]
pub(crate) use command::streaming_fixture;

#[cfg(test)]
use crate::veil_ops::VeilManager;
