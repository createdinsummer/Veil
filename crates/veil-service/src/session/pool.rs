//! 会话池持有解锁信息和每个令牌独立的请求状态。只在登记与查找时锁表。
use super::{ContainerView, Resources, ServiceError, Session, TaskState, VeilService};
use std::{
    collections::HashMap,
    sync::{Arc, RwLock},
};
use zeroize::Zeroizing;

/// None 仅供旧协议的匿名入口使用；随机令牌只能选择 Some。
pub(super) type Key = Option<blake3::Hash>;

struct Binding<T> {
    session: Arc<Session>,
    tasks: Arc<TaskState>,
    context: T,
}

struct Registry<T> {
    entries: RwLock<HashMap<Key, Binding<T>>>,
    context: fn() -> T,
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
pub(super) trait Store: Send + Sync {
    fn session(&self, key: Key) -> Result<Arc<Session>, ServiceError>;
    fn active(&self) -> Vec<std::sync::Weak<Session>>;
    fn install(&self, session: Arc<Session>, tasks: Arc<TaskState>) -> Result<(), ServiceError>;
    fn close(&self, key: Key, identity: Option<&str>) -> Result<(), ServiceError>;
    fn revoke(&self, identity: &str) -> Result<(), ServiceError>;
}

impl<T: Send + Sync> Store for Registry<T> {
    fn active(&self) -> Vec<std::sync::Weak<Session>> {
        let Ok(entries) = self.entries.read() else {
            return Vec::new();
        };
        let mut seen = std::collections::HashSet::new();
        entries
            .values()
            .filter(|b| seen.insert(b.session.id()))
            .map(|b| Arc::downgrade(&b.session))
            .collect()
    }
    fn session(&self, key: Key) -> Result<Arc<Session>, ServiceError> {
        let entries = self
            .entries
            .read()
            .map_err(|_| ServiceError::StateUnavailable)?;
        entries
            .get(&key)
            .map(|b| Arc::clone(&b.session))
            .ok_or(ServiceError::NotOpen)
    }

    fn install(&self, session: Arc<Session>, tasks: Arc<TaskState>) -> Result<(), ServiceError> {
        let binding = Binding {
            session,
            tasks,
            context: (self.context)(),
        };
        let stale = {
            let mut entries = self
                .entries
                .write()
                .map_err(|_| ServiceError::StateUnavailable)?;
            entries.insert(None, binding).filter(|old| {
                !entries
                    .values()
                    .any(|b| b.session.path() == old.session.path())
            })
        };
        if let Some(old) = stale {
            old.session.release_cache();
        }
        Ok(())
    }

    fn close(&self, key: Key, identity: Option<&str>) -> Result<(), ServiceError> {
        let (removed, last) = {
            let mut entries = self
                .entries
                .write()
                .map_err(|_| ServiceError::StateUnavailable)?;
            let Some(binding) = entries.get(&key) else {
                return Ok(());
            };
            if identity.is_some_and(|id| binding.session.id() != id) {
                return Ok(());
            }
            let removed = entries.remove(&key).expect("会话在同一写锁内已确认存在");
            let last = !entries
                .values()
                .any(|b| b.session.path() == removed.session.path());
            (removed, last)
        };
        if key.is_some() {
            removed.tasks.cancel_interactive();
        }
        if last {
            removed.session.release_cache();
        }
        Ok(())
    }

    fn revoke(&self, identity: &str) -> Result<(), ServiceError> {
        let removed: Vec<_> = self
            .entries
            .write()
            .map_err(|_| ServiceError::StateUnavailable)?
            .extract_if(|_, b| b.session.id() == identity)
            .collect();
        for (_, binding) in removed {
            binding.tasks.cancel_interactive();
        }
        Ok(())
    }
}

pub struct SessionPool<T = ()> {
    registry: Arc<Registry<T>>,
    dispatcher: VeilService,
}

impl Default for SessionPool<()> {
    fn default() -> Self {
        Self::new(|| ())
    }
}

impl<T: Clone + Send + Sync + 'static> SessionPool<T> {
    pub fn new(context: fn() -> T) -> Self {
        let registry = Arc::new(Registry {
            entries: Default::default(),
            context,
        });
        let dispatcher = VeilService {
            resources: Arc::new(Resources::new(registry.clone())),
            tasks: Default::default(),
            key: None,
        };
        Self {
            registry,
            dispatcher,
        }
    }

    /// 兼容入口与令牌入口共享同一组后台资源。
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

    fn publish(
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
        let mut bytes = Zeroizing::new([0u8; 32]);
        getrandom::getrandom(&mut *bytes).map_err(|_| ServiceError::StateUnavailable)?;
        let token = Zeroizing::new(hex::encode(&*bytes));
        let key = Some(blake3::hash(token.as_bytes()));
        let binding = Binding {
            session,
            tasks: Default::default(),
            context: (self.registry.context)(),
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
        self.dispatcher.resources.garbage.schedule();
        Ok((token, view))
    }

    pub fn get(&self, token: &str) -> Result<VeilService, ServiceError> {
        self.lookup(token).map(|(service, _)| service)
    }

    pub fn lookup(&self, token: &str) -> Result<(VeilService, T), ServiceError> {
        let key = Some(blake3::hash(token.as_bytes()));
        let entries = self
            .registry
            .entries
            .read()
            .map_err(|_| ServiceError::StateUnavailable)?;
        let b = entries.get(&key).ok_or(ServiceError::NotOpen)?;
        Ok((
            VeilService {
                resources: self.dispatcher.resources.clone(),
                tasks: b.tasks.clone(),
                key,
            },
            b.context.clone(),
        ))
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::container_view;
    use veil_core::metadata::MetaData;

    #[test]
    fn clients_share_workers_but_keep_separate_tasks_and_sessions() {
        let root = tempfile::tempdir().unwrap();
        let pool = SessionPool::default();
        let meta = MetaData::new("shared".into());
        let issue = || {
            let view = container_view(root.path(), &meta);
            let session = Session::unlocked(
                root.path().to_owned(),
                meta.clone(),
                Zeroizing::new("test".into()),
                None,
            );
            pool.publish((session, view)).unwrap().0
        };
        let a = issue();
        let b = issue();
        let first = pool.get(&a).unwrap();
        let second = pool.get(&b).unwrap();
        assert!(Arc::ptr_eq(&first.resources, &second.resources));
        assert!(Arc::ptr_eq(&first.resources, &pool.client().resources));
        assert!(!Arc::ptr_eq(&first.tasks, &second.tasks));
        assert_eq!(pool.registry.active().len(), 1);
        assert!(matches!(
            pool.client().with_session(|_| Ok(())),
            Err(ServiceError::NotOpen)
        ));

        // 任务运行期间可关闭自己的令牌，已借出的会话继续有效。
        first
            .with_session(|session| {
                assert!(pool.registry.entries.try_write().is_ok());
                pool.remove(&a)?;
                assert_eq!(session.id(), meta.veil_id);
                assert!(matches!(
                    first.with_session(|_| Ok(())),
                    Err(ServiceError::NotOpen)
                ));
                second.with_session(|other| {
                    assert!(!std::ptr::eq(session, other));
                    assert_eq!(other.id(), session.id());
                    Ok(())
                })
            })
            .unwrap();
        assert!(matches!(pool.get(&a), Err(ServiceError::NotOpen)));
        pool.remove(&b).unwrap();
        assert!(pool.registry.active().is_empty());
    }
}
