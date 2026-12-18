//! 汇总已定位容器的身份、空间用量和文件类型分布。原始元数据只供本机 Rust 使用。

use super::{disk_usage::directory_size, metadata::metadata};
use crate::error::Result as CoreResult;
use crate::metadata::MetaData;
use crate::veil_ops::VeilManager;
use crate::{ServiceError, VeilService};
use veil_protocol::command::InfoView;

/// 返回终端可展示的统计，不序列化密钥、文件摘要或随机数。
/// 核对实例句柄后在空间和容器共享锁内执行。密码仅在本次操作使用，错误沿用服务分类。
pub fn execute(service: &VeilService, id: &str, password: &str) -> Result<InfoView, ServiceError> {
    service.with_container(id, password, |manager| {
        let info = read(manager, password)?;
        Ok(InfoView {
            metadata: metadata(&info.metadata),
            disk_usage: info.disk_usage,
            mime_distribution: info.mime_distribution,
        })
    })
}

/// 容器信息及统计数据。
pub struct ContainerInfo {
    /// 容器元数据（身份、名称、创建时间、文件与目录清单、密钥材料）。
    pub metadata: MetaData,
    /// 容器目录普通文件逻辑长度之和，不等于文件系统实际分配块数。
    pub disk_usage: u64,
    /// 按 MIME 类型统计的文件数量分布，键是 MIME 类型、值是文件个数。
    pub mime_distribution: std::collections::BTreeMap<String, usize>,
}

/// 仅供内部调用。元数据与磁盘统计分次读取，文件系统变化可能导致失败。
pub(crate) fn read(manager: &VeilManager, password: &str) -> CoreResult<ContainerInfo> {
    let metadata = manager.read_meta(password)?;
    let disk_usage = directory_size(&manager.veil_dir)?;
    // 遍历全部文件条目，按扩展名猜测 MIME 类型并计数。
    let mut mime_distribution = std::collections::BTreeMap::new();
    for file in &metadata.files {
        let mime = veil_core::mime::guess_mime(&file.original_name)
            .unwrap_or_else(|| "application/octet-stream".into());
        *mime_distribution.entry(mime).or_insert(0) += 1;
    }
    Ok(ContainerInfo {
        metadata,
        disk_usage,
        mime_distribution,
    })
}
