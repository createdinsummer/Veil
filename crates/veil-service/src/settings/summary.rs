//! 汇总 app.db 的空间和登记数量，供终端展示。

use crate::{ServiceError, VeilService};
use crate::{config::LinkRecord, error::Result, storage::app::AppStore};
use serde::Serialize;

/// 读取本机配置摘要。默认空间可能在查询时初始化。
pub fn execute(service: &VeilService) -> std::result::Result<ConfigSummary, ServiceError> {
    service.run("ReadConfigSummary", || Ok(summary()?))
}

/// 设置页展示用的配置摘要：空间列表、默认空间、容器数与链接数。
#[derive(Serialize)]
pub struct ConfigSummary {
    /// 空间及其容器列表的展示视图。
    pub spaces: Vec<crate::spaces::SpaceView>,
    /// 默认空间 ID。
    pub default_space_id: String,
    /// 已登记容器总数。
    pub container_count: usize,
    /// 链接缓存（.veil-link）总数。
    pub link_count: usize,
}

/// 功能：组装设置页需要的空间列表、默认引用和容器/链接缓存数量。
/// 入参：无，使用当前全局应用库和 spaces 展示入口。
/// 返回值：Ok(ConfigSummary)，含 spaces、default_space_id、登记数及 link_cache 条数。
/// 异常：应用库打开、默认空间初始化、空间展示或记录读取/解析失败传播 VeilError。
/// 注意事项：分次查询并可能初始化默认空间，不保证列表与计数来自同一个事务快照；链接数是缓存数量，不保证每个文件仍存在。
pub(crate) fn summary() -> Result<ConfigSummary> {
    let mut store = AppStore::global()?;
    let default = store.default_space()?;
    Ok(ConfigSummary {
        spaces: crate::space::list::list_spaces()?,
        default_space_id: default.id,
        container_count: store.registrations()?.len(),
        link_count: store.records::<LinkRecord>("link_cache", u32::MAX)?.len(),
    })
}
