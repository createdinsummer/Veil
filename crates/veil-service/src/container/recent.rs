//! 读取本机最近访问的容器。仅查 app.db 展示缓存，不解锁容器，也不刷新访问时间。

use crate::storage::app::{AppStore, RecentContainer};
use crate::{ServiceError, VeilService};

/// 返回最近六条记录。同一更新时间按记录键升序排列，坏记录会使整次查询失败。
pub fn execute(service: &VeilService) -> Result<Vec<RecentContainer>, ServiceError> {
    service.run("ListRecents", || read(&AppStore::global()?))
}

fn read(store: &AppStore) -> Result<Vec<RecentContainer>, ServiceError> {
    Ok(store.records("recent_div", 6)?)
}

#[cfg(test)]
#[path = "../../tests/unit/container/recent_tests.rs"]
mod tests;
