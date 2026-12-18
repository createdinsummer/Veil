//! 只解析当前应用库路径，不打开或创建文件。

use crate::{ServiceError, VeilService};

/// 返回应用配置文件的路径。无法确定数据目录时保留路径解析错误。
pub fn execute(service: &VeilService) -> Result<std::path::PathBuf, ServiceError> {
    service.run(
        "ConfigPath",
        || Ok(crate::config::AppConfig::config_path()?),
    )
}
