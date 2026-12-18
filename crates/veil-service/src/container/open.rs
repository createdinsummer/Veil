//! 解锁并登记容器，取得生命周期锁后再次读取，成功后替换原会话。

use crate::{
    ContainerView,
    session::{Session, container_view},
    veil_ops::VeilManager,
};
use crate::{ServiceError, VeilService};
use std::path::PathBuf;
use zeroize::Zeroizing;

/// 校验口令与路径，返回新会话视图。会话切换前失败时保持原解锁状态。
pub fn execute(
    service: &VeilService,
    path: String,
    password: String,
) -> Result<ContainerView, ServiceError> {
    service.run("OpenContainer", || {
        veil_core::logging::remember_sensitive(&password);
        service.open(path, password)
    })
}

impl VeilService {
    /// 解锁并登记已有容器，取得生命周期共享锁后切换主会话。
    /// 入参：path（String）为存在的容器目录，canonicalize后保存；password（String）须非空，成功后由Session持有受零化包装副本。
    /// 返回值：ContainerView为持生命周期锁后重新读取的元数据视图。
    /// 异常：无效目录/密码、注册/读库/生命周期/状态锁失败返回ServiceError。
    /// 注意事项：串行锁与会话Mutex覆盖较长的开库和登记操作。先登记再取得锁并重读；失败可能已有本机登记/缓存变化。替换旧密码不清除其他任务快照或连接池副本。
    pub(crate) fn open(
        &self,
        path: String,
        password: String,
    ) -> Result<ContainerView, ServiceError> {
        let _session_change = self
            .serial
            .lock()
            .map_err(|_| ServiceError::StateUnavailable)?;
        let password = Zeroizing::new(password);
        if password.is_empty() {
            return Err(ServiceError::InvalidInput("请输入容器密码"));
        }
        let path = PathBuf::from(path);
        if !path.is_dir() {
            return Err(ServiceError::InvalidInput("请选择有效的容器目录"));
        }
        let path = std::fs::canonicalize(path).map_err(|source| ServiceError::Io {
            operation: "无法访问容器目录",
            source,
        })?;
        let mut session = self
            .session
            .lock()
            .map_err(|_| ServiceError::StateUnavailable)?;
        let metadata = VeilManager::new(path.clone()).read_meta(password.as_str())?;
        crate::config::AppConfig::load()?.register_directory(
            &path,
            &metadata.veil_id,
            &metadata.veil_name,
            &metadata.created_at,
        )?;
        let space_lock = Self::space_lock_for_container(&metadata.veil_id)?;
        let metadata = VeilManager::new(path.clone()).read_meta(password.as_str())?;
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
            .map_err(|_| ServiceError::StateUnavailable)? = space_lock;
        *session = Some(Session {
            path,
            veil_id: metadata.veil_id.clone(),
            password,
        });
        self.garbage.schedule();
        Ok(view)
    }
}
