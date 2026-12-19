use crate::storage::app::AppStore;

#[test]
fn unregister_is_idempotent_and_preserves_identity_and_disk_contents() {
    let root = crate::tempdir();
    let mut store = AppStore::open(root.path()).unwrap();
    let space = store.default_space().unwrap();
    let id = veil_core::metadata::generate_veil_id();
    let dir = space.local_path.unwrap().join(&id);
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join("keep"), b"content").unwrap();
    store.register(&space.id, &id, "album").unwrap();
    store
        .cache_container_identity(&id, "2026-01-01T00:00:00Z")
        .unwrap();
    let identity = || {
        store
            .record::<serde_json::Value>("div_state", &id)
            .unwrap()
            .unwrap()
    };
    let before = identity();
    assert_eq!(store.registrations().unwrap().len(), 1);
    store.unregister(&id).unwrap();
    store.unregister(&id).unwrap();
    assert!(store.registrations().unwrap().is_empty());
    assert_eq!(before, identity());
    assert_eq!(std::fs::read(dir.join("keep")).unwrap(), b"content");
}
