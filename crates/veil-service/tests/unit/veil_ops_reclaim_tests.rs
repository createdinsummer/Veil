use crate::storage::id;
use crate::storage::locks::{LockManager, LockMode};
use std::fs;

#[test]
fn reclaim_only_replaced_ciphers_without_references_or_live_leases() {
    let (_root, manager, _service, _source) = crate::session_support::stream_import_fixture();
    let db = manager.open_db("password").unwrap();
    let node = db.resolve("file").unwrap().unwrap();
    let current = node.cipher().unwrap();
    let guard = LockManager::new(&manager.veil_dir, "password")
        .acquire(std::slice::from_ref(&node.id), LockMode::SharedWrite)
        .unwrap();
    let active = format!("{}_{}.enc", guard.credentials().unwrap()[0].lock_id, id());
    let replaced = format!("{}_{}.enc", id(), id());
    let unrelated = format!("{}_{}.enc", id(), id());
    for name in [&active, &replaced, &unrelated, "unrecognized.enc"] {
        fs::write(manager.veil_dir.join(name), b"keep").unwrap();
    }
    manager.reclaim_replaced(
        &db,
        [current, &active, &replaced, "unrecognized.enc"].into_iter(),
    );
    assert!(!manager.veil_dir.join(&replaced).exists());
    for name in [current, &active, &unrelated, "unrecognized.enc"] {
        assert!(manager.veil_dir.join(name).is_file(), "{name}");
    }
    drop(guard);
    manager.reclaim_replaced(&db, [active.as_str()].into_iter());
    assert!(!manager.veil_dir.join(active).exists());
}
