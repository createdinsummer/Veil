use crate::space::delete_record::*;
use crate::storage::app::AppStore;

#[test]
fn accessible_directory_is_protected_and_offline_copy_survives() {
    let root = crate::tempdir();
    let mut store = AppStore::open(&root.path().join("app")).unwrap();
    let dir = root.path().join("bound");
    let id = store.create_space("bound", Some(&dir), false).unwrap().id;
    std::fs::write(dir.join("keep"), b"data").unwrap();
    assert!(remove(&mut store, &id).is_err());
    assert_eq!(std::fs::read(dir.join("keep")).unwrap(), b"data");
    let offline = root.path().join("offline");
    std::fs::rename(&dir, &offline).unwrap();
    remove(&mut store, &id).unwrap();
    assert!(store.spaces().unwrap().iter().all(|s| s.id != id));
    assert_eq!(std::fs::read(offline.join("keep")).unwrap(), b"data");
}
