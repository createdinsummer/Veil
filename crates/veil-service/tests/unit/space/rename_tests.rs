use crate::storage::app::AppStore;

#[test]
fn rename_keeps_binding_and_original_whitespace() {
    let root = crate::tempdir();
    let mut store = AppStore::open(root.path()).unwrap();
    let original = store.default_space().unwrap();
    assert!(store.rename_space(&original.id, " ").is_err());
    assert_eq!(store.default_space().unwrap().name, original.name);
    store.rename_space(&original.id, " 相册 ").unwrap();
    let current = store.default_space().unwrap();
    assert_eq!(current.name, " 相册 ");
    assert_eq!(current.id, original.id);
    assert_eq!(current.local_path, original.local_path);
}
