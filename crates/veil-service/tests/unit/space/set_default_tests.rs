use crate::storage::app::AppStore;

#[test]
fn invalid_switch_preserves_the_previous_default_after_reopen() {
    let root = crate::tempdir();
    let mut store = AppStore::open(root.path()).unwrap();
    store.default_space().unwrap();
    let second = store.create_space("second", None, false).unwrap();
    store.set_default_space(&second.id).unwrap();
    assert!(store.set_default_space("missing").is_err());
    drop(store);
    let mut store = AppStore::open(root.path()).unwrap();
    assert_eq!(store.default_space().unwrap().id, second.id);
}
