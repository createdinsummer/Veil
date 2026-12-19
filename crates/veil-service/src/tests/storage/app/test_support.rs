//! 本机应用库模块的测试专用辅助。

use super::*;

pub(super) fn app_data_dir() -> Result<PathBuf> {
    static TEST_DIRECTORY: OnceLock<tempfile::TempDir> = OnceLock::new();
    Ok(TEST_DIRECTORY
        .get_or_init(|| tempfile::TempDir::new().expect("测试目录"))
        .path()
        .into())
}
