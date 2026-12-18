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
        service.install(|| unlock(path, Zeroizing::new(password)))
    })
}

/// 构造完整解锁结果，由分发入口决定注册令牌还是更新兼容会话。
pub(crate) fn unlock(
    path: String,
    password: Zeroizing<String>,
) -> Result<(std::sync::Arc<Session>, ContainerView), ServiceError> {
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
    let id = super::register::verify_and_register(&path, &password)?;
    let space_lock = crate::session::space_lock_for_container(&id)?;
    let metadata = VeilManager::for_veil(path.clone(), id).read_meta(&password)?;
    let view = container_view(&path, &metadata);
    let key = database_key(&path, &password, &metadata.veil_id)?;
    let snapshot = Session::unlocked(path, metadata, key, space_lock);
    Ok((snapshot, view))
}

/// SQLCipher 4 使用数据库头的 16 字节盐。按 core::database 的参数派生，
/// 再以原始密钥重开并核验容器身份，避免会话长期保存用户口令。
pub(super) fn database_key(
    path: &std::path::Path,
    password: &str,
    id: &str,
) -> Result<Zeroizing<String>, ServiceError> {
    use crate::storage::container::ContainerDb;
    let db = ContainerDb::open(path, password, Some(id))?;
    let raw = veil_core::database::session_key(&db.conn, password)?;
    drop(db);
    veil_core::database::invalidate_credential(
        &path.join(veil_core::database::CONTAINER_DB),
        password,
    );
    ContainerDb::open(path, &raw, Some(id))?;
    Ok(raw)
}
