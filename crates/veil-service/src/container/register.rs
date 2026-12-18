//! 先用口令读取容器，再登记其身份、目录与展示信息。解锁失败不写入登记。

use crate::{ServiceError, VeilService};

/// 用指定口令验证目录中的元数据。身份冲突或登记写入失败时保留容器文件。
pub fn execute(
    service: &VeilService,
    directory: &std::path::Path,
    password: &str,
) -> Result<(), ServiceError> {
    service.run("RegisterContainer", || {
        veil_core::logging::remember_sensitive(password);
        let metadata = crate::veil_ops::VeilManager::new(directory.into()).read_meta(password)?;
        crate::config::AppConfig::load()?.register_directory(
            directory,
            &metadata.veil_id,
            &metadata.veil_name,
            &metadata.created_at,
        )?;
        Ok(())
    })
}
