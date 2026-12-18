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
mod tests {
    use super::*;
    #[test]
    fn empty_then_newest_six_with_stable_ties() {
        let dir = tempfile::tempdir().unwrap();
        let store = AppStore::open(dir.path()).unwrap();
        assert!(read(&store).unwrap().is_empty());
        for key in ["h", "b", "d", "a", "c", "g", "e", "f"] {
            let value = serde_json::json!({"id":key,"name":key,"path":""});
            store.conn.execute("INSERT INTO local_record(record_type,record_key,value_json,updated_at) VALUES('recent_div',?1,?2,?3)",rusqlite::params![key,value.to_string(),if key=="h"{2}else{1}]).unwrap();
        }
        let items = read(&store).unwrap();
        assert_eq!(
            items.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            ["h", "a", "b", "c", "d", "e"]
        );
    }
}
