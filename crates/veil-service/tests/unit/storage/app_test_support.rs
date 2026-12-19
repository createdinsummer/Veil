//! 在第一次创建服务测试目录时，将应用库固定到当前进程专用的临时目录。
use std::sync::OnceLock;
use tempfile::TempDir;

pub(crate) fn tempdir() -> TempDir {
    static ROOT: OnceLock<TempDir> = OnceLock::new();
    let root = ROOT.get_or_init(|| {
        let root = tempfile::tempdir().unwrap();
        crate::storage::app::configure_app_data_dir(root.path().to_owned()).unwrap();
        root
    });
    tempfile::tempdir_in(root).unwrap()
}
