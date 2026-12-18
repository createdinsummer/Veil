//! 管理实例的解锁快照、生命周期锁、传输资源与计划槽。兼容请求只在 legacy 中转换。
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};
use zeroize::Zeroizing;

mod command;
mod error;
mod garbage;
mod legacy;
mod runtime;
mod view;
pub(crate) use command::{Plan, invalid_plan};
pub use error::ServiceError;
use garbage::GarbageCollectionQueue;
pub use legacy::{ServiceRequest, ServiceResponse};
pub use view::{ContainerView, FileView};
pub(crate) use view::{container_view, file_kind};

// 保留原会话模块的公开类型路径，命令行、管线和原生客户端共用同一份协议定义。
pub use veil_protocol::{SessionImportAction, SessionImportResolution};

/// 一个实例对应一个会话。克隆的句柄及新旧协议入口共享下面的状态和锁。
#[derive(Clone)]
pub struct VeilService {
    /// 当前容器、身份和密码，锁定后为 None。
    pub(crate) session: Arc<Mutex<Option<Session>>>,
    /// 前台导入和导出共用的进度及取消信号，不作为互斥锁。
    pub(crate) progress: veil_core::progress::Progress,
    /// 串行保护会话切换、锁定、移动容器和前台传输的登记。
    pub(crate) serial: Arc<Mutex<()>>,
    /// 与会话成对维护的目录快照，允许不持会话锁的读取。
    pub(crate) directory: Arc<RwLock<Option<PathBuf>>>,
    /// 本次流式导入的冲突队列，传输结束后解除登记。
    pub(crate) imports: Arc<Mutex<Option<Arc<crate::import_pipeline::ImportConflictQueue>>>>,
    /// 本次流式导出的冲突队列，与导入独立。
    pub(crate) exports: Arc<
        Mutex<Option<Arc<crate::transfer::queue::ConflictQueue<crate::export_pipeline::Work>>>>,
    >,
    /// 打开容器期间持有的共享锁，防止并发删除。
    pub(crate) lifecycle_locks: Arc<Mutex<Option<Vec<std::fs::File>>>>,
    /// 后台删除已失去引用的密文。
    pub(crate) deletions: Arc<crate::deletion_queue::PhysicalDeletionQueue>,
    /// 合并清理请求，后台复核失效密文。
    pub(crate) garbage: Arc<GarbageCollectionQueue>,
    /// 本实例的可复用定位句柄或单次提交计划。
    pub(crate) plan: Arc<Mutex<Option<(String, command::Plan)>>>,
}

impl Default for VeilService {
    /// 创建未解锁的服务状态，并启动物理删除及垃圾清理后台消费者。
    /// 入参：无。
    /// 返回值：VeilService，进度/会话/冲突登记为空，Clone后共享同一组状态。
    /// 异常：后台线程创建失败可panic，没有Result返回。
    /// 注意事项：构造会启动线程但尚不扫描容器；垃圾清理线程持有session的Arc，生命周期不应仅按服务Clone数量推断。
    fn default() -> Self {
        // 会话 Arc 同时交给清理队列的消费者，供其读取当前解锁密码做清理。
        let session = Arc::new(Mutex::new(None));
        Self {
            session: Arc::clone(&session),
            progress: Default::default(),
            serial: Default::default(),
            directory: Default::default(),
            imports: Default::default(),
            exports: Default::default(),
            lifecycle_locks: Default::default(),
            deletions: Default::default(),
            garbage: Arc::new(GarbageCollectionQueue::new(session)),
            plan: Default::default(),
        }
    }
}

impl Drop for VeilService {
    /// 在会话Arc计数恰为1时，尝试让本进程容器连接缓存失效。
    /// 入参：self（&mut VeilService）为被释放的服务句柄。
    /// 返回值：无；仅条件满足且状态锁可用、会话存在时调用invalidate。
    /// 异常：会话Mutex中毒时跳过本段，后台队列的后续析构行为由各自类型负责。
    /// 注意事项：垃圾清理消费者也持session Arc，因此“最后一个服务Clone”不必使计数为1；invalidate不通知其他进程，也不强制中止已借出连接。
    fn drop(&mut self) {
        // 仅当会话 Arc 恰好剩一个引用才进入；后台消费者也可能持有引用，不能按服务 Clone 数量推断。
        if Arc::strong_count(&self.session) == 1 {
            if let Ok(session) = self.session.lock() {
                if let Some(session) = session.as_ref() {
                    veil_core::database::invalidate(
                        &session.path.join(veil_core::database::CONTAINER_DB),
                    );
                }
            }
        }
    }
}

/// 解锁会话的快照：一次成功解锁后内存中保留的三个事实。
/// password 用 Zeroizing 包装——字符串被丢弃前先清零，降低内存泄密风险。
#[derive(Clone)]
pub(crate) struct Session {
    /// 容器目录路径（veil.db 与密文所在）。
    pub(crate) path: PathBuf,
    /// 容器稳定 ID。
    pub(crate) veil_id: String,
    /// 会话持有的密码副本，释放此包装时零化；Session.clone产生独立副本，在途任务可能晚于主会话释放。
    pub(crate) password: Zeroizing<String>,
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

    /// 复制当前解锁会话供长流程使用，取完立即释放会话Mutex。
    /// 入参：self 为服务，要求主会话存在。
    /// 返回值：Session独立副本，含路径、容器ID和Zeroizing密码字符串副本。
    /// 异常：未打开返回NotOpen；Mutex中毒为StateUnavailable。
    /// 注意事项：复制密码延长敏感数据寿命，之后锁定主会话不撤回此副本；本方法不额外取得生命周期锁，各调用路径另行协调。
    pub(crate) fn session_snapshot(&self) -> Result<Session, ServiceError> {
        self.session
            .lock()
            .map_err(|_| ServiceError::StateUnavailable)?
            .clone()
            .ok_or(ServiceError::NotOpen)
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
    pub(crate) fn space_lock_for_selector(
        selector: &str,
    ) -> Result<Vec<std::fs::File>, ServiceError> {
        let store = crate::storage::app::AppStore::global()?;
        let space_id = store
            .spaces()?
            .into_iter()
            .find(|space| space.id == selector || space.name == selector)
            .map(|space| space.id)
            .ok_or(ServiceError::InvalidInput("空间不存在"))?;
        Ok(store.acquire_space_shared_lock(&space_id)?)
    }

    /// 删除容器前仅清除本服务中同身份的主会话。
    /// 入参：identity（&str）为要比较的容器ID。
    /// 返回值：不匹配无操作也返回Ok(())；匹配则清会话、路径和生命周期句柄。
    /// 异常：串行或状态锁中毒为StateUnavailable，可能已部分清理。
    /// 注意事项：不会锁定其他服务实例或取消在途任务；若其他使用者仍持生命周期锁，后续物理删除仍可能失败。
    pub(crate) fn lock_if_open(&self, identity: &str) -> Result<(), ServiceError> {
        let _session_change = self
            .serial
            .lock()
            .map_err(|_| ServiceError::StateUnavailable)?;
        let mut session = self
            .session
            .lock()
            .map_err(|_| ServiceError::StateUnavailable)?;
        if session
            .as_ref()
            .is_some_and(|current| current.veil_id == identity)
        {
            if let Some(current) = session.as_ref() {
                veil_core::database::invalidate(
                    &current.path.join(veil_core::database::CONTAINER_DB),
                );
            }
            *session = None;
            *self
                .directory
                .write()
                .map_err(|_| ServiceError::StateUnavailable)? = None;
            *self
                .lifecycle_locks
                .lock()
                .map_err(|_| ServiceError::StateUnavailable)? = None;
        }
        Ok(())
    }

    /// 若待删空间路径与当前容器所属空间重叠，则尝试锁定此主会话。
    /// 入参：space_identity（&str）为目标空间ID。
    /// 返回值：空间未绑定/不存在、不重叠或相应会话清理成功均为Ok(())。
    /// 异常：应用库查询、记录或状态锁错误传播。
    /// 注意事项：按登记路径前缀双向比较，不canonicalize，不直接检查Session实际目录；读取身份到lock_if_open之间可切换，后者会重比ID。没有持续锁覆盖整个空间删除。
    pub(crate) fn lock_if_space_open(&self, space_identity: &str) -> Result<(), ServiceError> {
        let store = crate::storage::app::AppStore::global()?;
        let spaces = store.spaces()?;
        let Some(target_path) = spaces
            .iter()
            .find(|space| space.id == space_identity)
            .and_then(|space| space.local_path.as_deref())
        else {
            return Ok(());
        };
        let active_identity = self
            .session
            .lock()
            .map_err(|_| ServiceError::StateUnavailable)?
            .as_ref()
            .map(|session| session.veil_id.clone());
        if let Some(identity) = active_identity {
            let active_space = store
                .registrations()?
                .into_iter()
                .find(|registration| registration.div_id == identity)
                .map(|registration| registration.space_id);
            if active_space
                .as_deref()
                .and_then(|id| spaces.iter().find(|space| space.id == id))
                .and_then(|space| space.local_path.as_deref())
                .is_some_and(|active_path| {
                    active_path.starts_with(target_path) || target_path.starts_with(active_path)
                })
            {
                self.lock_if_open(&identity)?;
            }
        }
        Ok(())
    }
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
    *app.directory.write().unwrap() = Some(path.clone());
    *app.session.lock().unwrap() = Some(Session {
        path,
        veil_id: metadata.veil_id.clone(),
        password: Zeroizing::new("password".into()),
    });
    let source = root.path().join("file");
    std::fs::write(&source, b"original").unwrap();
    manager.add_file(&source, "password").unwrap();
    (root, manager, app, source)
}

#[cfg(test)]
pub(crate) use command::streaming_fixture;

#[cfg(test)]
use crate::veil_ops::VeilManager;
