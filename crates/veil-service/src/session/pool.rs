//! 会话池持有解锁信息和每个令牌独立的请求状态。表锁不跨越业务执行。
use super::{ContainerView, Resources, ServiceError, Session, TaskState, VeilService};
use crate::storage::app::AppStore;
use std::{
    collections::HashMap,
    sync::{Arc, RwLock, Weak, mpsc},
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

pub(crate) type Key = blake3::Hash;

pub(crate) struct Binding<T> {
    session: Arc<Session>,
    tasks: Arc<TaskState>,
    context: T,
    // 0 秒关闭免密重开，当前会话由客户端在离开时关闭。
    pub(crate) idle: Option<IdleTimeout>,
}

pub(crate) struct IdleTimeout {
    interval: Duration,
    pub(crate) deadline: Instant,
    // 文件传输可能在单次 I/O 或租约等待中跨过截止时间。只保护实际传输。
    pub(crate) transfers: usize,
}

impl IdleTimeout {
    fn renew(&mut self, now: Instant) {
        self.deadline = now + self.interval;
    }

    fn expired(&self, now: Instant) -> bool {
        self.transfers == 0 && now >= self.deadline
    }
}

impl<T> Binding<T> {
    fn live(&self, now: Instant) -> bool {
        self.idle.as_ref().is_none_or(|idle| !idle.expired(now))
    }
}

/// 仅由文件传输的协调线程使用，工作线程只借用进度对象。
pub(crate) struct FileTransfer<'a> {
    pub(crate) progress: &'a veil_core::progress::Progress,
    pub(crate) renewal: Option<TransferRenewal<'a>>,
}

impl<'a> FileTransfer<'a> {
    pub(crate) fn unbound(progress: &'a veil_core::progress::Progress) -> Self {
        Self {
            progress,
            renewal: None,
        }
    }

    /// 批次推进和等待共用一个检查点。每半个空闲窗口最多写一次池。
    pub(crate) fn checkpoint(&mut self) {
        if let Some(renewal) = &mut self.renewal {
            let now = Instant::now();
            if now >= renewal.next {
                renewal.store.transfer_checkpoint(renewal.key, false);
                renewal.next = now + renewal.period;
            }
        }
    }
}

pub(crate) struct TransferRenewal<'a> {
    store: &'a dyn Store,
    key: Key,
    pub(crate) next: Instant,
    period: Duration,
}

impl Drop for TransferRenewal<'_> {
    fn drop(&mut self) {
        // 成功、失败和取消都在这里结束传输，重新开始空闲计时。
        self.store.transfer_checkpoint(self.key, true);
    }
}

pub(crate) struct Registry<T> {
    pub(crate) entries: RwLock<HashMap<Key, Binding<T>>>,
    context: fn() -> T,
    wake: mpsc::Sender<Instant>,
}

impl<T> Registry<T> {
    // 即使定时清理尚未运行，过期令牌和已分发的旧句柄也无法再借用会话。
    fn with_binding<R>(
        &self,
        key: Key,
        read: impl FnOnce(&Binding<T>) -> R,
    ) -> Result<R, ServiceError> {
        let entries = self
            .entries
            .read()
            .map_err(|_| ServiceError::StateUnavailable)?;
        entries
            .get(&key)
            .filter(|b| b.live(Instant::now()))
            .map(read)
            .ok_or(ServiceError::NotOpen)
    }

    fn with_binding_mut<R>(
        &self,
        key: Key,
        update: impl FnOnce(&mut Binding<T>, Instant) -> R,
    ) -> Result<R, ServiceError> {
        let mut entries = self
            .entries
            .write()
            .map_err(|_| ServiceError::StateUnavailable)?;
        let now = Instant::now();
        entries
            .get_mut(&key)
            .filter(|b| b.live(now))
            .map(|b| update(b, now))
            .ok_or(ServiceError::NotOpen)
    }

    // 所有移除路径共享同一套清理。只在表锁内摘除条目，取消任务和释放数据库凭据放到锁外。
    fn remove_where(
        &self,
        mut matches: impl FnMut(&Key, &Binding<T>) -> bool,
    ) -> Result<(), ServiceError> {
        let mut entries = self
            .entries
            .write()
            .map_err(|_| ServiceError::StateUnavailable)?;
        let removed: Vec<_> = entries.extract_if(|key, b| matches(key, b)).collect();
        if removed.is_empty() {
            return Ok(());
        }
        let mut release: HashMap<_, _> = removed
            .iter()
            .map(|(_, b)| (b.session.path(), &b.session))
            .collect();
        for other in entries.values() {
            release.remove(other.session.path());
        }
        drop(entries);
        for (_, binding) in &removed {
            binding.tasks.cancel_interactive();
        }
        for session in release.into_values() {
            session.release_cache();
        }
        Ok(())
    }

    // 一个池共用一个计时线程。等待期间只保留弱引用，空池不轮询，新增令牌可提前唤醒。
    fn reap(registry: Weak<Self>, wake: mpsc::Receiver<Instant>) {
        let mut next: Option<Instant> = None;
        loop {
            let Some(end) = next.take() else {
                let Ok(end) = wake.recv() else { return };
                next = Some(end);
                continue;
            };
            let wait = end.saturating_duration_since(Instant::now());
            if !wait.is_zero() {
                match wake.recv_timeout(wait) {
                    Ok(added) => {
                        next = Some(end.min(added));
                        continue;
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => return,
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                }
            }
            let Some(pool) = registry.upgrade() else {
                return;
            };
            let now = Instant::now();
            if pool
                .remove_where(|_, b| {
                    let Some(idle) = &b.idle else {
                        return false;
                    };
                    // 传输结束会主动通知下一个截止时间。清理线程只移除，不续期。
                    if idle.transfers > 0 {
                        return false;
                    }
                    if idle.expired(now) {
                        return true;
                    }
                    next = Some(next.map_or(idle.deadline, |old| old.min(idle.deadline)));
                    false
                })
                .is_err()
            {
                return;
            }
        }
    }
}

impl<T> Drop for Registry<T> {
    fn drop(&mut self) {
        let entries = self
            .entries
            .get_mut()
            .unwrap_or_else(|err| err.into_inner());
        for binding in entries.values() {
            binding.session.release_cache();
        }
    }
}

/// 业务分发无需知道 HTTP 许可等传输层类型。
pub(crate) trait Store: Send + Sync {
    fn begin_file_transfer(
        &self,
        key: Key,
    ) -> Result<(Arc<Session>, Option<TransferRenewal<'_>>), ServiceError>;
    fn transfer_checkpoint(&self, key: Key, finished: bool);
    fn peek(&self, key: Key) -> Result<Arc<Session>, ServiceError>;
    fn contains(&self, key: Key) -> bool;
    fn active(&self) -> Vec<Weak<Session>>;
    fn close(&self, key: Key, identity: Option<&str>) -> Result<(), ServiceError>;
    fn revoke(&self, identity: &str) -> Result<(), ServiceError>;
}

impl<T: Send + Sync> Store for Registry<T> {
    fn contains(&self, key: Key) -> bool {
        self.with_binding(key, |_| ()).is_ok()
    }

    fn active(&self) -> Vec<Weak<Session>> {
        let Ok(entries) = self.entries.read() else {
            return Vec::new();
        };
        let mut seen = std::collections::HashSet::new();
        let now = Instant::now();
        entries
            .values()
            .filter(|b| b.live(now) && seen.insert(b.session.id()))
            .map(|b| Arc::downgrade(&b.session))
            .collect()
    }

    fn begin_file_transfer(
        &self,
        key: Key,
    ) -> Result<(Arc<Session>, Option<TransferRenewal<'_>>), ServiceError> {
        self.with_binding_mut(key, |b, now| {
            let renewal = b.idle.as_mut().map(|idle| {
                idle.transfers += 1;
                let period = idle.interval / 2;
                TransferRenewal {
                    store: self,
                    key,
                    next: now + period,
                    period,
                }
            });
            (Arc::clone(&b.session), renewal)
        })
    }

    fn transfer_checkpoint(&self, key: Key, finished: bool) {
        // 仅更新原条目。手动锁定或改密撤销后，旧任务不能重新创建会话。
        let _ = self.with_binding_mut(key, |b, now| {
            if let Some(idle) = &mut b.idle {
                idle.renew(now);
                if finished {
                    idle.transfers -= 1;
                    if idle.transfers == 0 {
                        let _ = self.wake.send(idle.deadline);
                    }
                }
            }
        });
    }

    fn peek(&self, key: Key) -> Result<Arc<Session>, ServiceError> {
        self.with_binding(key, |b| Arc::clone(&b.session))
    }

    fn close(&self, key: Key, identity: Option<&str>) -> Result<(), ServiceError> {
        self.remove_where(|k, b| *k == key && identity.is_none_or(|id| b.session.id() == id))
    }

    fn revoke(&self, identity: &str) -> Result<(), ServiceError> {
        self.remove_where(|_, b| b.session.id() == identity)
    }
}

/// 每个令牌独立绑定会话、任务状态和调用方提供的上下文。端点没有默认容器。
pub struct SessionPool<T = ()> {
    pub(crate) registry: Arc<Registry<T>>,
    dispatcher: VeilService,
}

impl Default for SessionPool<()> {
    fn default() -> Self {
        Self::new(|| ())
    }
}

impl<T: Clone + Send + Sync + 'static> SessionPool<T> {
    pub fn new(context: fn() -> T) -> Self {
        let (wake, receiver) = mpsc::channel();
        let registry = Arc::new(Registry {
            wake,
            entries: Default::default(),
            context,
        });
        let weak = Arc::downgrade(&registry);
        std::thread::spawn(move || Registry::reap(weak, receiver));
        let dispatcher = VeilService {
            resources: Arc::new(Resources::new(registry.clone())),
            tasks: Default::default(),
            session_key: None,
        };
        Self {
            registry,
            dispatcher,
        }
    }

    /// 获取无容器绑定的分发句柄，和各会话共享后台资源。
    pub fn client(&self) -> VeilService {
        self.dispatcher.clone()
    }

    pub fn open(
        &self,
        path: String,
        password: String,
    ) -> Result<(Zeroizing<String>, ContainerView), ServiceError> {
        self.dispatcher.run("OpenContainer", || {
            veil_core::logging::remember_sensitive(&password);
            let opened = crate::container::open::unlock(path, Zeroizing::new(password))?;
            self.publish(opened)
        })
    }

    pub fn create(
        &self,
        space: String,
        name: String,
        password: String,
    ) -> Result<(Zeroizing<String>, ContainerView), ServiceError> {
        self.dispatcher.run("CreateInSpace", || {
            veil_core::logging::remember_sensitive(&password);
            let opened = crate::container::create::in_space(space, name, password)?;
            self.publish(opened)
        })
    }

    pub fn create_in_parent(
        &self,
        parent: String,
        name: String,
        password: String,
    ) -> Result<(Zeroizing<String>, ContainerView), ServiceError> {
        self.dispatcher.run("CreateContainer", || {
            veil_core::logging::remember_sensitive(&password);
            self.publish(crate::container::create::in_parent(parent, name, password)?)
        })
    }

    /// 还原阶段的进度属于端点。还原并解锁成功后才签发独立令牌。
    pub fn unpack(
        &self,
        path: String,
        space: String,
        password: String,
    ) -> Result<(Zeroizing<String>, ContainerView), ServiceError> {
        self.dispatcher.trace("ImportPackageInSpace", true, || {
            veil_core::logging::remember_sensitive(&password);
            self.dispatcher
                .transfer(veil_core::protocol::Operation::ImportPackage, || {
                    self.publish(crate::package::unpack::unpack_session(
                        path, space, password,
                    )?)
                })
        })
    }

    pub(crate) fn publish(
        &self,
        (session, view): (Arc<Session>, ContainerView),
    ) -> Result<(Zeroizing<String>, ContainerView), ServiceError> {
        if session.id() != view.id
            || session.container.name != view.name
            || session.container.created_at != view.created_at
            || session.keys.data.is_empty()
        {
            return Err(ServiceError::StateUnavailable);
        }
        let seconds = AppStore::global()?.unlock_cache_seconds()?;
        let token = self.insert(session, Duration::from_secs(seconds))?;
        self.dispatcher.resources.garbage.schedule();
        Ok((token, view))
    }

    pub(crate) fn insert(
        &self,
        session: Arc<Session>,
        lifetime: Duration,
    ) -> Result<Zeroizing<String>, ServiceError> {
        let mut bytes = Zeroizing::new([0u8; 32]);
        getrandom::getrandom(&mut *bytes).map_err(|_| ServiceError::StateUnavailable)?;
        let token = Zeroizing::new(hex::encode(bytes.as_slice()));
        let key = blake3::hash(token.as_bytes());
        let deadline = (!lifetime.is_zero()).then(|| Instant::now() + lifetime);
        let binding = Binding {
            session,
            tasks: Default::default(),
            context: (self.registry.context)(),
            idle: deadline.map(|deadline| IdleTimeout {
                interval: lifetime,
                deadline,
                transfers: 0,
            }),
        };
        {
            let mut entries = self
                .registry
                .entries
                .write()
                .map_err(|_| ServiceError::StateUnavailable)?;
            let std::collections::hash_map::Entry::Vacant(slot) = entries.entry(key) else {
                return Err(ServiceError::StateUnavailable);
            };
            slot.insert(binding);
        }
        if let Some(end) = deadline {
            let _ = self.registry.wake.send(end);
        }
        Ok(token)
    }

    pub fn get(&self, token: &str) -> Result<VeilService, ServiceError> {
        self.lookup(token).map(|(service, _)| service)
    }

    /// 被动读取只校验令牌，供后台轮询和订阅使用。
    pub fn lookup(&self, token: &str) -> Result<(VeilService, T), ServiceError> {
        let key = blake3::hash(token.as_bytes());
        self.registry.with_binding(key, |b| self.dispatch(key, b))
    }

    /// HTTP 前台请求在同一次查表中校验、续期并取得分发句柄。
    pub fn lookup_and_renew(&self, token: &str) -> Result<(VeilService, T), ServiceError> {
        let key = blake3::hash(token.as_bytes());
        self.registry.with_binding_mut(key, |b, now| {
            if let Some(idle) = &mut b.idle {
                idle.renew(now);
            }
            self.dispatch(key, b)
        })
    }

    fn dispatch(&self, key: Key, binding: &Binding<T>) -> (VeilService, T) {
        (
            VeilService {
                resources: self.dispatcher.resources.clone(),
                tasks: binding.tasks.clone(),
                session_key: Some(key),
            },
            binding.context.clone(),
        )
    }

    pub fn any_context(&self, predicate: impl Fn(&T) -> bool) -> bool {
        self.registry
            .entries
            .read()
            .is_ok_and(|entries| entries.values().any(|b| predicate(&b.context)))
    }

    pub fn cancel_all(&self) {
        if let Ok(entries) = self.registry.entries.read() {
            for binding in entries.values() {
                binding.tasks.progress.request_cancel();
            }
        }
    }

    pub fn remove(&self, token: &str) -> Result<(), ServiceError> {
        crate::container::lock::execute(&self.get(token)?)
    }
}
