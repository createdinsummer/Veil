//! 规范化容器内逻辑路径，区分文件、目录和缺失。

use crate::error::Result as CoreResult;
use crate::veil_ops::{ContainerPathKind, VeilManager, normalize_veil_dir};
use crate::{ServiceError, VeilService};

/// 返回规范化后的实际路径及类型。
/// 核对实例句柄后在空间和容器共享锁内执行。密码仅在本次操作使用，错误沿用服务分类。
pub fn execute(
    service: &VeilService,
    id: &str,
    password: &str,
    path: &str,
) -> Result<ContainerPathKind, ServiceError> {
    service.with_container(id, password, |manager| {
        Ok(manager.path_kind(path, password)?)
    })
}

impl VeilManager {
    /// 规范化并查询容器内部路径的当前类型。
    /// 入参：path（&str）为查询路径，“.”、“/”或空统一为根；password 为容器密码。
    /// 返回值：ContainerPathKind::File/Directory/Missing，均带规范化路径。
    /// 异常：开库、路径非法或节点查询失败返回错误。
    /// 注意事项：不申请资源租约，仅查询时快照，不保证后续对象仍存在。
    pub fn path_kind(&self, path: &str, password: &str) -> CoreResult<ContainerPathKind> {
        let db = self.open_db(password)?;
        let normalized = if path == "." || path == "/" || path.is_empty() {
            String::new()
        } else {
            normalize_veil_dir(path)?
        };
        Ok(match db.resolve(&normalized)? {
            Some(n) if n.kind == "file" => ContainerPathKind::File(normalized),
            Some(_) => ContainerPathKind::Directory(normalized),
            None => ContainerPathKind::Missing(normalized),
        })
    }
}
