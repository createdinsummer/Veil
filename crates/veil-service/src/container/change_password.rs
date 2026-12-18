//! 普通改密和完整密钥轮换。保留双密钥恢复检查，提交结果不确定时先确认实际状态。

use crate::error::{Result as CoreResult, VeilError};
use crate::file_ops;
use crate::storage::{
    container::{self, DataKey},
    id, invalid, json,
    locks::{self, LockMode},
    now,
};
use crate::veil_ops::{VeilManager, fault};
use crate::{ServiceError, VeilService};
use rusqlite::{TransactionBehavior, params};

/// 按 full 决定是否逐文件重新加密。
/// 核对实例句柄后在空间和容器共享锁内执行。密码仅在本次操作使用，错误沿用服务分类。
pub fn execute(
    service: &VeilService,
    id: &str,
    password: &str,
    new: &str,
    full: bool,
) -> Result<(), ServiceError> {
    service.with_container(id, password, |manager| {
        change(manager, password, new, full)?;
        if let Some(identity) = &manager.expected_veil_id {
            service.revoke(identity)?;
        }
        Ok(())
    })
}

/// 登记新旧口令供日志脱敏。完整轮换可能分步提交，中断后按持久状态恢复。
pub(crate) fn change(manager: &VeilManager, old: &str, new: &str, full: bool) -> CoreResult<()> {
    veil_core::logging::remember_sensitive(old);
    veil_core::logging::remember_sensitive(new);
    if full {
        manager.change_password_full(old, new)
    } else {
        manager.change_password(old, new)
    }
}

impl VeilManager {
    /// 仅切换SQLCipher数据库密码保护，不重加密独立文件密文。
    /// 入参：old（&str）为当前数据库密码；new（&str）为非空新密码。
    /// 返回值：重新用new打开成功即Ok(())，即使rekey曾返回错误也以可重开结果为准。
    /// 异常：等锁/旧密码/凭证/改密失败返回错误；新旧均无法打开为CommitUncertain。
    /// 注意事项：持容器Write租约，确认切换后用新密码释放；释放失败被忽略，不误报改密失败。已借出旧连接不会被主动终止，重新开库验证仍必要。
    pub fn change_password(&self, old: &str, new: &str) -> CoreResult<()> {
        let guard = self.lock_manager(old).acquire_container(LockMode::Write)?;
        let credential = guard
            .credentials()?
            .into_iter()
            .next()
            .ok_or_else(|| invalid("目录锁凭证缺失"))?;
        let db = self.open_db(old)?;
        locks::validate(&db.conn, &credential, Some(LockMode::Write))?;
        let result = veil_core::database::rekey(&db.conn, new);
        drop(db);
        if self.open_db(new).is_err() {
            if self.open_db(old).is_ok() {
                return Err(result.err().unwrap_or_else(|| {
                    VeilError::EncryptionError("密码切换未生效，原密码仍有效".into())
                }));
            }
            return Err(VeilError::CommitUncertain(std::io::Error::other(
                "无法确认数据库改密结果，请重新验证数据库",
            )));
        }
        // 改密已确认成功；释放失败时租约会过期，不能误报密码仍未修改。
        let _ = guard.release_after_rekey(new);
        fault("after_database_rekey");
        Ok(())
    }
    /// 通过持久化双密钥状态逐文件重加密，再切换数据库密码并移除旧密钥。
    /// 入参：old为原数据库密码；new为非空目标密码。旧密码仅解密失败时尝试new续做。
    /// 返回值：轮换全部文件、确认新密码且移除旧密钥后Ok(())；旧密码失败而新密码可开且只剩一把密钥时幂等成功。
    /// 异常：密码/锁/节点/活动密钥变化、重加密/发布/数据库错误传播；旧引用未清零拒绝移除密钥；内部密钥/size不变量破坏可panic。
    /// 注意事项：不是一次全局回滚事务：准备检查根范围冲突但不长期持根租约，迁移逐文件Write租约，其他文件可并发变化。每文件独立提交，以库内key_id续做；每次确认提交后只回收该文件的旧密文，残留由后续清理复核。密码切换成功但收尾失败时可能已经需要新密码。
    pub fn change_password_full(&self, old: &str, new: &str) -> CoreResult<()> {
        let execution = crate::ExecutionService::global()?;
        let _scope = execution.enter_task("完整改密");
        if new.is_empty() {
            return Err(invalid("密码不能为空"));
        }
        // 密码切换后、旧密钥移除前中断时，也允许以新密码继续。
        let (password, already_rekeyed) = match self.open_db(old) {
            Ok(_) => (old, false),
            Err(VeilError::DecryptionError(_)) => {
                self.open_db(new)?;
                (new, true)
            }
            Err(e) => return Err(e),
        };
        if already_rekeyed && self.open_db(new)?.keys()?.len() == 1 {
            // 数据库已用新密码、且只剩一把密钥：上次轮换实际已完成，幂等返回。
            return Ok(());
        }
        let mut db = self.open_db(password)?;
        let tx = db
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let root = container::resolve(&tx, "")?.ok_or_else(|| invalid("根目录缺失"))?;
        // 准备事务内检查根范围无冲突租约；这里只检查，不持有贯穿整轮轮换的根目录守卫。
        locks::ensure_available(&tx, &locks::directory_resource(&root.id), LockMode::Write)?;
        let mut keys = container::keys(&tx)?;
        if keys.len() == 1 {
            // 单密钥状态：把唯一密钥标为 retiring，再生成新 active 密钥。
            // 双密钥状态持久化后，即使崩溃也能按库内状态恢复轮换。
            keys[0].status = "retiring".into();
            keys.push(DataKey::generate());
            tx.execute(
                "UPDATE div_info SET data_keys=?1 WHERE id=1",
                [json(&keys)?],
            )?;
        }
        tx.commit()?;
        drop(db);
        fault("after_rotation_keys");
        // 阶段二：逐文件迁移。每轮挑一个仍引用旧密钥的文件处理，
        // 直到没有任何文件引用旧密钥（数据库引用是唯一进度依据）。
        loop {
            let db = self.open_db(password)?;
            let keys = db.keys()?;
            // active：当前活动（新）密钥，所有迁移目标。
            let active = keys.iter().find(|k| k.status == "active").unwrap();
            // candidate：下一个仍引用旧密钥的文件 ID；没有则迁移完成。
            let candidate: Option<String> = {
                use rusqlite::OptionalExtension;
                db.conn
                    .query_row(
                        "SELECT id FROM file_info WHERE kind='file' AND key_id<>?1 LIMIT 1",
                        [&active.key_id],
                        |r| r.get(0),
                    )
                    .optional()?
            };
            // 没有旧密钥引用，跳出循环进入改密与收尾阶段。
            let Some(identity) = candidate else {
                break;
            };
            drop(db);
            // 为这个文件申请写锁：迁移期间该文件不能被并发读写。
            let guard = self
                .lock_manager(password)
                .acquire(std::slice::from_ref(&identity), LockMode::Write)?;
            let db = self.open_db(password)?;
            let n = db
                .node(&identity)?
                .ok_or_else(|| VeilError::FileNotFound(identity.clone()))?;
            let keys = db.keys()?;
            let active = keys.iter().find(|k| k.status == "active").unwrap();
            // 等待锁期间该文件可能已被并发迁移；已用新密钥则直接跳过。
            if n.key_id.as_deref() == Some(&active.key_id) {
                continue;
            }
            // previous：该文件当前引用的旧密钥，用于解密旧密文。
            let previous = keys
                .iter()
                .find(|k| Some(&k.key_id) == n.key_id.as_ref())
                .ok_or_else(|| invalid("文件引用未知密钥"))?;
            // 取出本次写锁凭证，随后用它构造密文名与暂存目录。
            let credential = guard.credentials()?.remove(0);
            // 新密文沿用 <lock_id>_<uuid>.enc 命名约定，落盘前先写暂存区。
            let cipher = format!("{}_{}.enc", credential.lock_id, id());
            let nonce = file_ops::generate_base_nonce();
            let staging = self.veil_dir.join(".staging").join(&credential.lock_id);
            crate::fsutil::create_dir_all_durable(&staging)?;
            // 旧密钥解密 + 新密钥加密的流式重写：明文不整体进内存。
            file_ops::rewrite_staged_file(
                &*previous.material()?,
                &*active.material()?,
                &self.veil_dir.join(n.cipher()?),
                &staging.join(&cipher),
                &n.nonce()?,
                &nonce,
                n.size.unwrap(),
            )?;
            crate::fsutil::publish_staged_file(
                &staging.join(&cipher),
                &self.veil_dir.join(&cipher),
            )?;
            crate::fsutil::sync_directory(&self.veil_dir)?;
            let active_id = active.key_id.clone();
            drop(db);
            let c = guard.credentials()?.remove(0);
            let mut db = self.open_db(password)?;
            let tx = db
                .conn
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            // 提交前复核：写锁凭证仍有效、节点未被并发改动、活动密钥未变。
            locks::validate(&tx, &c, Some(LockMode::Write))?;
            if container::node(&tx, &identity)?.as_ref() != Some(&n)
                || !container::keys(&tx)?
                    .iter()
                    .any(|k| k.status == "active" && k.key_id == active_id)
            {
                return Err(VeilError::VersionConflict("轮换提交条件已变化".into()));
            }
            // 更新该文件的密文引用、密钥与 nonce；文件 ID/版本链不变。
            tx.execute("UPDATE file_info SET cipher_name=?1,key_id=?2,nonce=?3,encrypted_at=?4 WHERE id=?5",params![cipher,active_id,nonce.as_slice(),now(),identity])?;
            // 同一事务内释放写锁：提交即宣告迁移完成，密文引用与锁一致。
            locks::release_in(&tx, &c)?;
            tx.commit()?;
            guard.released_in_transaction();
            drop(guard);
            fault("after_rotation_file");
            // 新密文引用已提交，且写租约已释放。仅清理本轮取代的旧密文。
            self.reclaim_replaced(&db, n.cipher_name.as_deref().into_iter());
        }
        fault("before_database_rekey");
        // 阶段三前半：所有文件已用新密钥，切换到新数据库密码。
        self.change_password(password, new)?;
        let mut db = self.open_db(new)?;
        let tx = db
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut keys = container::keys(&tx)?;
        let active = keys
            .iter()
            .find(|k| k.status == "active")
            .unwrap()
            .key_id
            .clone();
        // 收尾前最后确认：没有任何文件仍引用旧密钥。
        let remaining: i64 = tx.query_row(
            "SELECT count(*) FROM file_info WHERE kind='file' AND key_id<>?1",
            [&active],
            |r| r.get(0),
        )?;
        if remaining != 0 {
            return Err(invalid("旧文件密钥仍被引用"));
        }
        // 从当前数据库密钥集合移除retiring旧密钥，回到单密钥；不清除其他进程已持有的密钥副本或旧备份。
        keys.retain(|k| k.status == "active");
        fault("before_retiring_key_removal");
        tx.execute(
            "UPDATE div_info SET data_keys=?1 WHERE id=1",
            [json(&keys)?],
        )?;
        tx.commit()?;
        drop(db);
        fault("after_retiring_key_removal");
        Ok(())
    }
}
