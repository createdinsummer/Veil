//! 在同一容器内移动文件或目录，按实际目标更新父指针并返回最终路径。

use crate::error::{Result as CoreResult, VeilError};
use crate::storage::{
    container::{self},
    invalid,
    locks::{self, LockMode},
    now,
};
use crate::veil_ops::{MovedPathKind, VeilManager, normalize_veil_dir, split_parent};
use crate::{ServiceError, VeilService};
use rusqlite::{TransactionBehavior, params};

/// 校验新父节点和重名，在写事务中移动。
/// 核对实例句柄后在空间和容器共享锁内执行。密码仅在本次操作使用，错误沿用服务分类。
pub fn execute(
    service: &VeilService,
    id: &str,
    password: &str,
    from: &str,
    to: &str,
) -> Result<(MovedPathKind, String), ServiceError> {
    service.with_container(id, password, |manager| {
        Ok(manager.move_path(from, to, password)?)
    })
}

impl VeilManager {
    /// 在一个短写事务内改变节点的父目录、名称和更新时间。
    /// 入参：from 为内部源路径；to 为目标路径，已存在目录则落到其下沿用源名；password 为容器密码。
    /// 返回值：(MovedPathKind, String)，后项实际目标路径；源目标同一节点时返回规范化源路径。
    /// 异常：源缺失、目标文件占用、父目录缺失、资源冲突、成环或SQL/提交失败返回错误；最终同级名称唯一冲突可直接表现为数据库错误。
    /// 注意事项：事务内只检查已有范围租约冲突，不建立持续新租约；源目标相同也先检查源冲突。只改当前节点，后代路径由父链推导，版本和密文不变。
    pub fn move_path(
        &self,
        from: &str,
        to: &str,
        password: &str,
    ) -> CoreResult<(MovedPathKind, String)> {
        let from = normalize_veil_dir(from)?;
        let mut to = normalize_veil_dir(to)?;
        let mut db = self.open_db(password)?;
        let tx = db
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let n =
            container::resolve(&tx, &from)?.ok_or_else(|| VeilError::FileNotFound(from.clone()))?;
        // 目录移动检查整个目录范围的已有租约；文件移动检查自身资源，不在此新建租约行。
        let source_resource = if n.kind == "directory" {
            locks::directory_resource(&n.id)
        } else {
            n.id.clone()
        };
        // 短事务内检查源资源当前无冲突写锁，避免移动与并发写入交错。
        locks::ensure_available(&tx, &source_resource, LockMode::Write)?;
        if let Some(destination) = container::resolve(&tx, &to)? {
            // 目标就是源自身：视为成功的无操作，避免无意义报错。
            if destination.id == n.id {
                tx.commit()?;
                return Ok((
                    if n.kind == "file" {
                        MovedPathKind::File
                    } else {
                        MovedPathKind::Directory
                    },
                    from,
                ));
            }
            // 目标是文件：同名冲突；目标是目录：改落点到该目录下、沿用原名。
            if destination.kind != "directory" {
                return Err(VeilError::FileAlreadyExists(to));
            }
            to = format!("{to}/{}", n.name);
        }
        // 拆分目标为父目录路径 + 末段名称，并确认父目录真实存在。
        let (parent, name) = split_parent(&to);
        let parent = container::resolve(&tx, parent)?
            .filter(|n| n.kind == "directory")
            .ok_or_else(|| invalid("目标父目录不存在"))?;
        // 目标父目录必须可用（无冲突锁），防止与并发删除竞争。
        locks::ensure_parent_available(&tx, &parent.id)?;
        // 防环检查：从目标父目录向上回溯祖先链，若包含源节点，
        // 说明要把目录移进自己的子树，必须拒绝。
        let cycle:bool=tx.query_row("WITH RECURSIVE ancestors(id,parent_id) AS (SELECT id,parent_id FROM file_info WHERE id=?1 UNION ALL SELECT f.id,f.parent_id FROM file_info f JOIN ancestors a ON f.id=a.parent_id) SELECT EXISTS(SELECT 1 FROM ancestors WHERE id=?2)",params![parent.id,n.id],|r|r.get(0))?;
        if cycle {
            return Err(VeilError::WorkError("不能把目录移动到自身或子目录".into()));
        }
        // 移动只改这一行：父指针 + 名称 + 更新时间，后代节点与版本链不动。
        tx.execute(
            "UPDATE file_info SET parent_id=?1,name=?2,updated_at=?3 WHERE id=?4",
            params![parent.id, name, now(), n.id],
        )?;
        tx.commit()?;
        Ok((
            if n.kind == "file" {
                MovedPathKind::File
            } else {
                MovedPathKind::Directory
            },
            to,
        ))
    }
}
