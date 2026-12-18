//! 读取容器元数据或内部快照。对外只复制身份和文件展示字段，原始数据仍按核心库规则析构。

use crate::error::Result as CoreResult;
use crate::metadata::{FileEntry, MetaData};
use crate::storage::locks::{self, LockMode};
use crate::veil_ops::VeilManager;
use crate::{ServiceError, VeilService};
use std::fs;
use veil_protocol::command::{FileSummary, MetadataView};

/// 仅返回终端目录树使用的精简视图。
/// 核对实例句柄后在空间和容器共享锁内执行。密码仅在本次操作使用，错误沿用服务分类。
pub fn execute(
    service: &VeilService,
    id: &str,
    password: &str,
) -> Result<MetadataView, ServiceError> {
    service.with_container(id, password, |manager| {
        Ok(metadata(&manager.read_meta(password)?))
    })
}

/// 提取文件展示信息；历史版本只需要数量，不发送密文位置、摘要和随机数。
pub(crate) fn files(entries: &[FileEntry]) -> Vec<FileSummary> {
    entries
        .iter()
        .map(|entry| FileSummary {
            original_name: entry.original_name.clone(),
            size: entry.size,
            encrypted_at: entry.encrypted_at.clone(),
            version: entry.version_history.len(),
        })
        .collect()
}

/// 只复制终端展示所需字段，原始元数据仍按核心库的规则析构。
pub(crate) fn metadata(meta: &MetaData) -> MetadataView {
    MetadataView {
        veil_id: meta.veil_id.clone(),
        veil_name: meta.veil_name.clone(),
        created_at: meta.created_at.clone(),
        files: files(&meta.files),
    }
}

impl VeilManager {
    /// 读取一个事务内一致的容器身份、目录、文件引用与密钥快照。
    /// 入参：password（&str）为容器密码。
    /// 返回值：返回 MetaData，files 每项为一个文件、directories 为目录、data_keys 含解密密钥材料。
    /// 异常：开库、BEGIN、元数据读取或 ROLLBACK 失败返回错误；结束读事务失败会优先覆盖原读取结果。
    /// 注意事项：不申请内容资源租约，数据库读事务只保护表快照，不固定独立密文文件；结果不跨请求缓存，敏感密钥由调用方妥善持有。
    pub fn read_meta(&self, password: &str) -> CoreResult<MetaData> {
        let db = self.open_db(password)?;
        // 单个读事务保证目录树、文件引用、密钥集合属于同一个快照。
        db.conn.execute_batch("BEGIN DEFERRED")?;
        let result = db.metadata();
        db.conn.execute_batch("ROLLBACK")?;
        result
    }
    /// 在容器共享读租约下取得解密元数据与加密数据库主文件字节。
    /// 入参：password（&str）为容器密码。
    /// 返回值：(MetaData, `Vec<u8>`)，第二项是 veil.db 原始加密文件，不是JSON、不含独立.enc。
    /// 异常：等锁、凭证、开库、元数据或主文件读取失败返回错误。
    /// 注意事项：读前后都验租约，约束遵守协议的内容写入；非操作系统瞬时快照，不阻止租约表自身续期。整份数据库读入内存，不可当作完整备份。
    pub fn read_meta_snapshot(&self, password: &str) -> CoreResult<(MetaData, Vec<u8>)> {
        // 这是元数据快照，不是容器备份：只需在共享读租约内读取数据库文件。
        let guard = self
            .lock_manager(password)
            .acquire_container(LockMode::Read)?;
        let db = self.open_db(password)?;
        let credentials = guard.credentials()?;
        locks::validate_many(
            &db.conn,
            &credentials
                .iter()
                .map(|credential| (credential, Some(LockMode::Read)))
                .collect::<Vec<_>>(),
        )?;
        let metadata = db.metadata()?;
        let database = fs::read(self.veil_dir.join(veil_core::database::CONTAINER_DB))?;
        let credentials = guard.credentials()?;
        locks::validate_many(
            &db.conn,
            &credentials
                .iter()
                .map(|credential| (credential, Some(LockMode::Read)))
                .collect::<Vec<_>>(),
        )?;
        Ok((metadata, database))
    }
}
