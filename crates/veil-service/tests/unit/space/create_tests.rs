use crate::storage::app::AppStore;
use std::path::Path;

#[test]
fn reject_invalid_or_duplicate_bindings_and_persist_success() {
    let root = crate::tempdir();
    let app = root.path().join("app");
    let dir = root.path().join("space");
    std::fs::create_dir(&dir).unwrap();
    let file = root.path().join("file");
    std::fs::write(&file, b"x").unwrap();
    let register = |name: &str, path: Option<&Path>| {
        crate::space::create::register(name, path, || AppStore::open(&app))
    };
    assert!(register(" ", None).is_err());
    assert!(!app.exists());
    for path in [Path::new("relative"), &file] {
        assert!(register("test", Some(path)).is_err());
    }
    register("test", Some(&dir)).unwrap();
    assert!(register("test", None).is_err());
    assert!(register("other", Some(&dir.join("."))).is_err());
    let spaces = AppStore::open(&app).unwrap().spaces().unwrap();
    let persisted = spaces.iter().find(|s| s.name == "test").unwrap();
    assert_eq!(persisted.local_path, Some(dir.canonicalize().unwrap()));
}
