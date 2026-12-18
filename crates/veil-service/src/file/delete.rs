//! 删除文件或目录子树。会话返回刷新视图并异步回收密文，已定位容器返回实际删除类型。

use crate::error::{Result as CoreResult, VeilError};
use crate::storage::locks::{self, LockMode};
use crate::veil_ops::{RemovedPathKind, VeilManager, normalize_veil_dir};
use crate::{ContainerView, session::container_view};
use crate::{ServiceError, VeilService};
use std::{fs, path::PathBuf};

/// 持会话和生命周期锁，先提交逻辑删除，提交成功后才把密文放入回收队列。
pub fn execute(
    service: &VeilService,
    name: &str,
) -> std::result::Result<ContainerView, ServiceError> {
    service.run("RemoveSessionPath", || service.remove_path(name))
}

/// 按已定位容器内的 path 删除文件或整棵子树。
/// 核对实例句柄后在空间和容器共享锁内执行。密码仅在本次操作使用，错误沿用服务分类。
pub fn mapped(
    service: &VeilService,
    id: &str,
    password: &str,
    path: &str,
) -> Result<RemovedPathKind, ServiceError> {
    service.with_container(id, password, |manager| {
        Ok(manager.remove_path(path, password)?)
    })
}

impl VeilService {
    /// 逻辑删除会话节点后投递失引用密文，并返回刷新视图。
    /// 入参：name（&str）为容器内部文件或目录路径。
    /// 返回值：删除后重新读取的ContainerView。
    /// 异常：未解锁、状态/生命周期/路径/租约/数据库错误或最后视图读取失败返回ServiceError。
    /// 注意事项：持Session Mutex直到删除与刷新结束；回收异步且队列满不反馈，最后读取失败也不恢复已删除引用。
    fn remove_path(&self, name: &str) -> Result<ContainerView, ServiceError> {
        let session = self
            .session
            .lock()
            .map_err(|_| ServiceError::StateUnavailable)?;
        let session = session.as_ref().ok_or(ServiceError::NotOpen)?;
        let _space_lock = Self::space_lock_for_container(&session.veil_id)?;
        let manager = VeilManager::for_veil(session.path.clone(), session.veil_id.clone());
        let (_, ciphers) = manager.remove_path_deferred(name, session.password.as_str())?;
        self.deletions.enqueue(ciphers);
        self.garbage.schedule();
        Ok(container_view(
            &session.path,
            &manager.read_meta(session.password.as_str())?,
        ))
    }
}

impl VeilManager {
    /// 调用通用路径删除并忽略返回类型，随后尽力同步回收密文。
    /// 入参：name 为容器内部路径；password 为容器密码。
    /// 返回值：逻辑删除成功且租约释放完成返回Ok(())，密文删除失败不影响成功。
    /// 异常：路径/类型/锁/数据库等底层错误传播。
    /// 注意事项：名称虽为remove_file，实际可删除目录及后代；无额外文件类型限制，不将物理删除失败反馈给调用方。
    pub fn remove_file(&self, name: &str, password: &str) -> CoreResult<()> {
        self.remove_path(name, password).map(|_| ())
    }
    /// 先移除文件或子树的数据库引用，再逐项尝试删除已失引用密文。
    /// 入参：path 为容器内部目标；password 为容器密码。
    /// 返回值：RemovedPathKind::File或Directory，表示逻辑删除的对象类型。
    /// 异常：逻辑删除、租约释放等错误传播；remove_file失败在此静默忽略。
    /// 注意事项：物理回收不是数据库事务的一部分，也不自动重试；返回成功可能仍有孤儿密文，需后续cleanup。
    pub fn remove_path(&self, path: &str, password: &str) -> CoreResult<RemovedPathKind> {
        let (kind, ciphers) = self.remove_path_deferred(path, password)?;
        for cipher in ciphers {
            let _ = fs::remove_file(cipher);
        }
        Ok(kind)
    }
    /// 删除指定文件/子树的目录项，返回待由调用方回收的密文路径。
    /// 入参：path（&str）为内部路径；password 为容器密码。
    /// 返回值：(RemovedPathKind, `Vec<PathBuf>`)，每条为本容器目录拼接的失引用密文位置，未强制绝对化。
    /// 异常：路径不存在/变化、租约/密码/数据库或随后释放凭证失败返回错误。
    /// 注意事项：子树扫描在写租约下进行；DELETE使用单语句隐式事务，之后release_in在另一次自动提交操作中执行，并非同一事务。释放失败时引用可能已删除且本次不返回待回收列表；空/根路径不允许normalize。
    pub(crate) fn remove_path_deferred(
        &self,
        path: &str,
        password: &str,
    ) -> CoreResult<(RemovedPathKind, Vec<PathBuf>)> {
        let execution = crate::ExecutionService::global()?;
        let _scope = execution.enter_task("删除路径");
        let path = normalize_veil_dir(path)?;
        let db = self.open_db(password)?;
        let node = db
            .resolve(&path)?
            .ok_or_else(|| VeilError::FileNotFound(path.clone()))?;
        drop(db);
        let guard = if node.kind == "directory" {
            self.lock_manager(password)
                .acquire_directory(&node.id, LockMode::Write)?
        } else {
            self.lock_manager(password)
                .acquire(std::slice::from_ref(&node.id), LockMode::Write)?
        };
        let credentials = guard.credentials()?;
        let db = self.open_db(password)?;
        for credential in &credentials {
            locks::validate(&db.conn, credential, Some(LockMode::Write))?;
        }
        let current = db.resolve(&path)?;
        if current.as_ref().map(|current| &current.id) != Some(&node.id) {
            return Err(VeilError::VersionConflict(
                "删除前目标路径已变化，请重试".into(),
            ));
        }
        // 写租约已覆盖目标资源；扫描不需要占用 SQLite 写事务。
        // 子树中每个文件当前引用的密文名；逻辑删除成功后转成待回收磁盘路径。
        let ciphers = db
            .subtree(&node.id)?
            .into_iter()
            .filter(|node| node.kind == "file")
            .map(|node| node.cipher().map(str::to_owned))
            .collect::<CoreResult<Vec<_>>>()?;
        // 单条递归 DELETE 自带 SQLite 隐式事务，无需手工 BEGIN IMMEDIATE。
        // 递归 CTE 从目标节点出发收集整棵子树，一次性删除全部目录项。
        db.conn.execute("WITH RECURSIVE tree(id) AS (SELECT id FROM file_info WHERE id=?1 UNION ALL SELECT f.id FROM file_info f JOIN tree t ON f.parent_id=t.id) DELETE FROM file_info WHERE id IN (SELECT id FROM tree)",[&node.id])?;
        for credential in &credentials {
            locks::release_in(&db.conn, credential)?;
        }
        guard.released_in_transaction();
        drop(db);
        drop(guard);
        Ok((
            if node.kind == "file" {
                RemovedPathKind::File
            } else {
                RemovedPathKind::Directory
            },
            ciphers
                .into_iter()
                .map(|cipher| self.veil_dir.join(cipher))
                .collect(),
        ))
    }
}
