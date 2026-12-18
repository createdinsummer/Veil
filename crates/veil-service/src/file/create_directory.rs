//! 在当前目录创建单级子目录，验证父节点，写入后返回刷新视图。

use crate::error::Result as CoreResult;
use crate::storage::{
    container::{self},
    locks::{self},
};
use crate::veil_ops::{VeilManager, deepest_directory, normalize_veil_dir};
use crate::{ContainerView, session::container_view};
use crate::{ServiceError, VeilService};
use rusqlite::TransactionBehavior;

/// 拒绝空名、路径段和文件类型的父节点。提交后刷新失败不会撤销创建。
pub fn execute(
    service: &VeilService,
    directory: &str,
    name: &str,
) -> std::result::Result<ContainerView, ServiceError> {
    service.run("CreateSessionDirectory", || {
        service.create_session_directory(directory, name)
    })
}

impl VeilService {
    /// 在当前会话已有父目录下创建指定名称的子目录。
    /// 入参：directory（&str）为父逻辑路径，空为根；name（&str）须非空白且不是“.”/“..”，不含“/”、反斜杠或NUL，按原文保存。
    /// 返回值：创建后ContainerView；同路径已有目录可成功复用。
    /// 异常：名称/父类型无效、未解锁、生命周期/资源冲突、数据库或刷新失败返回ServiceError。
    /// 注意事项：先查询父类型再创建，实际创建事务重检结构；持会话Mutex阻塞其他主会话操作。无100字符或一般控制字符校验，返回错误可能目录已建成。
    fn create_session_directory(
        &self,
        directory: &str,
        name: &str,
    ) -> Result<ContainerView, ServiceError> {
        if name.trim().is_empty() || name == "." || name == ".." || name.contains(['/', '\\', '\0'])
        {
            return Err(ServiceError::InvalidInput("文件夹名称无效"));
        }
        let directory = if directory.is_empty() {
            String::new()
        } else {
            crate::veil_ops::normalize_veil_dir(directory)?
        };
        let session = self
            .session
            .lock()
            .map_err(|_| ServiceError::StateUnavailable)?;
        let session = session.as_ref().ok_or(ServiceError::NotOpen)?;
        let _space_lock = Self::space_lock_for_container(&session.veil_id)?;
        let manager = VeilManager::for_veil(session.path.clone(), session.veil_id.clone());
        if !matches!(
            manager.path_kind(&directory, session.password.as_str())?,
            crate::veil_ops::ContainerPathKind::Directory(_)
        ) {
            return Err(ServiceError::InvalidInput("目标位置不是有效文件夹"));
        }
        let path = if directory.is_empty() {
            name.to_owned()
        } else {
            format!("{directory}/{name}")
        };
        manager.create_directory(&path, session.password.as_str())?;
        Ok(container_view(
            &session.path,
            &manager.read_meta(session.password.as_str())?,
        ))
    }
}

impl VeilManager {
    /// 在容器逻辑树内补建缺失的目标及中间目录。
    /// 入参：path（&str）为内部目录路径；password 为容器密码。
    /// 返回值：成功返回最终目录节点 ID（String），不是完整路径。
    /// 异常：路径无效、父链被文件占用、目录/容器范围租约冲突或数据库事务失败返回错误。
    /// 注意事项：在即时写事务检查最深已有祖先的结构修改权限再创建；不单独持有新目录的持续租约。已存在目标也走范围可用性检查。
    pub fn create_directory(&self, path: &str, password: &str) -> CoreResult<String> {
        let path = normalize_veil_dir(path)?;
        let mut db = self.open_db(password)?;
        let tx = db
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let ancestor = deepest_directory(&tx, &path)?;
        locks::ensure_parent_available(&tx, &ancestor.id)?;
        let node = container::ensure_directory(&tx, &path)?;
        tx.commit()?;
        Ok(node.id)
    }
}
