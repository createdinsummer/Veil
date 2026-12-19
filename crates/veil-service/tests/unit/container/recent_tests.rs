use crate::container::recent::*;
use crate::storage::app::AppStore;

#[test]
fn empty_then_newest_six_with_stable_ties() {
    let dir = crate::tempdir();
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
