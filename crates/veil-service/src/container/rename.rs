//! 更新容器展示名并尽力刷新本机缓存，保留身份和文件。
use crate::error::Result as CoreResult;
use crate::metadata::MetaData;
use crate::storage::invalid;

use crate::veil_ops::VeilManager;

impl VeilManager {
    /// 兼容旧的元数据回调接口，只把回调给出的名称应用到容器。
    /// 入参：password 为容器密码；update（FnOnce(&mut MetaData)）接收可修改的敏感元数据副本，业务上仅应改 veil_name。
    /// 返回值：受检查字段未被改动且名称写入成功返回 Ok(())。
    /// 异常：容器 ID、创建时间、文件数量/序列化内容或数据密钥变化时拒绝；开库/序列化比较相关及名称写入错误传播，回调 panic 不捕获。
    /// 注意事项：并未比对 directories，修改该字段不会写库也不一定报错；读取与改名非同一事务，不能宣称所有其他字段都校验不变。元数据及其 clone 含密钥副本。
    pub fn update_meta<F: FnOnce(&mut MetaData)>(
        &self,
        password: &str,
        update: F,
    ) -> CoreResult<()> {
        let mut metadata = self.read_meta(password)?;
        let old = metadata.clone();
        update(&mut metadata);
        if metadata.veil_id != old.veil_id
            || metadata.created_at != old.created_at
            || metadata.files.len() != old.files.len()
            || metadata.data_keys != old.data_keys
            || metadata
                .files
                .iter()
                .zip(&old.files)
                .any(|(a, b)| serde_json::to_string(a).ok() != serde_json::to_string(b).ok())
        {
            return Err(invalid("仅允许通过此入口修改容器名称"));
        }
        self.rename_container(&metadata.veil_name, password)
    }
    /// 更新数据库中的容器展示名，并尽力刷新本机展示缓存。
    /// 入参：name（&str）须 trim 后非空，但按原文保存；password（&str）为容器密码。
    /// 返回值：UPDATE 执行成功返回 Ok(())，不改变容器和文件身份。
    /// 异常：空白名称或开库/UPDATE失败返回错误。
    /// 注意事项：本方法不申请资源租约，也不在此校验100字符或路径分隔符；缓存刷新失败仅记日志，不撤销权威名称更新。
    pub fn rename_container(&self, name: &str, password: &str) -> CoreResult<()> {
        if name.trim().is_empty() {
            return Err(invalid("名称不能为空"));
        }
        let db = self.open_db(password)?;
        db.conn
            .execute("UPDATE div_info SET name=?1 WHERE id=1", [name])?;
        let _ = self.refresh_local_cache(&db);
        Ok(())
    }
}
