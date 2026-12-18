//! 校验名称与绑定目录，登记空间并返回最新快照。登记完成后的读取失败不能重试创建。

use super::list::{SpaceView, list_spaces};
use crate::{ServiceError, VeilService};
use crate::{error::VeilError, storage::app::AppStore};
use std::path::Path;

/// 创建本地空间并重新查询。路径为空时由存储层分配目录，名称保留原始空白。
pub fn execute(
    service: &VeilService,
    name: &str,
    path: Option<&Path>,
) -> Result<Vec<SpaceView>, ServiceError> {
    service.run("CreateSpace", || {
        register(name, path, AppStore::global)?;
        Ok(list_spaces()?)
    })
}

/// 登记新的本机容器存储区域。
/// 入参：name（&str）须去空白后非空、原长度不超过80字符、无控制字符；path（`Option<&Path>`）为可选绝对目录，None 由存储层创建默认位置。
/// 返回值：空间登记成功返回 Ok(())。
/// 异常：名称无效或重名、路径非绝对/非目录/被占用、文件系统或数据库失败返回 VeilError。
/// 注意事项：名称按原文保存和查重，不自动 trim；已存在路径先 canonicalize 查重，最终路径约束由存储层执行。目录创建和登记并非跨资源原子事务。
fn register(
    name: &str,
    path: Option<&Path>,
    open: impl FnOnce() -> Result<AppStore, VeilError>,
) -> Result<(), VeilError> {
    if name.trim().is_empty() || name.chars().count() > 80 || name.chars().any(char::is_control) {
        return Err(VeilError::WorkError("空间名称无效".into()));
    }

    // 先拒绝无效名称，避免仅因输入有误就初始化应用数据库。
    let mut store = open()?;
    let spaces = store.spaces()?;
    // 名称查重：同一空间名称只允许登记一次。
    if spaces.iter().any(|s| s.name == name) {
        return Err(VeilError::WorkError("空间名称已存在".into()));
    }
    if let Some(path) = path {
        // 目录必须绝对路径，否则后续按路径解析容器位置会不可靠。
        if !path.is_absolute() {
            return Err(VeilError::WorkError("空间目录必须是绝对路径".into()));
        }
        if path.try_exists()? {
            // 已存在的路径必须是文件夹。
            if !path.is_dir() {
                return Err(VeilError::WorkError("请选择文件夹作为空间目录".into()));
            }
            // 归一化路径后与其他空间的绑定目录比较，防同一目录重复登记。
            let canonical = std::fs::canonicalize(path)?;
            if spaces
                .iter()
                .any(|s| s.local_path.as_ref() == Some(&canonical))
            {
                return Err(VeilError::WorkError(
                    "此目录已用于其他空间，请选择其他目录".into(),
                ));
            }
        }
    }
    store.create_space(name, path, false)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reject_invalid_or_duplicate_bindings_and_persist_success() {
        let root = tempfile::tempdir().unwrap();
        let app = root.path().join("app");
        let dir = root.path().join("space");
        std::fs::create_dir(&dir).unwrap();
        let file = root.path().join("file");
        std::fs::write(&file, b"x").unwrap();
        let register =
            |name: &str, path: Option<&Path>| super::register(name, path, || AppStore::open(&app));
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
}
