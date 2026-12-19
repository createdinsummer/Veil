use crate::space::delete::*;
use crate::storage::app::AppStore;

#[test]
fn refuses_database_ancestor_and_reports_irreversible_registration_failure() {
    let root = crate::tempdir();
    let mut store = AppStore::open(&root.path().join("app")).unwrap();
    let danger = store
        .create_space("danger", Some(root.path()), false)
        .unwrap();
    let mut phase = None;
    assert!(remove(&mut store, &danger.id, &mut phase).is_err());
    assert!(phase.is_none());
    let dir = root.path().join("bound");
    let id = store.create_space("bound", Some(&dir), false).unwrap().id;
    store.conn.execute_batch("CREATE TEMP TRIGGER fail_delete BEFORE DELETE ON space_info BEGIN SELECT RAISE(ABORT,'fail'); END;").unwrap();
    assert!(remove(&mut store, &id, &mut phase).is_err());
    assert_eq!(phase, Some("commit_registration"));
    assert!(!dir.exists());
    assert!(store.spaces().unwrap().iter().any(|s| s.id == id));
}
