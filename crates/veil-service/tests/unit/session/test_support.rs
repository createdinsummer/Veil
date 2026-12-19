//! 会话测试用的夹具：真实容器、已解锁服务和可复用的定位句柄。

use crate::commands::ContainerHandle;
use crate::config::ResolvedVeil;
use crate::session::*;
use crate::veil_ops::VeilManager;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use zeroize::Zeroizing;

impl VeilService {
    pub(crate) fn fixture(session: Arc<Session>) -> Self {
        let pool = SessionPool::default();
        let token = pool.insert(session, Duration::ZERO).unwrap();
        pool.get(&token).unwrap()
    }
}

/// 为会话传输测试创建真实容器、已打开服务状态和原始来源文件。
/// 入参：无。
/// 返回值：(TempDir, VeilManager, VeilService, PathBuf)：临时根守卫、管理器、手工填充Session的服务、含original字节的源文件；容器已添加同名file。
/// 异常：准备中的临时文件/数据库/写入/状态访问失败经unwrap panic。
/// 注意事项：仅测试，Debug开启进程级快速KDF；直接填Session和路径，不走正式登记/生命周期句柄设置。须保留TempDir到任务结束。
pub(crate) fn stream_import_fixture() -> (tempfile::TempDir, VeilManager, VeilService, PathBuf) {
    #[cfg(debug_assertions)]
    veil_core::kdf::enable_fast_test_kdf();
    let root = crate::tempdir();
    let path = root.path().join("container");
    let manager = VeilManager::new(path.clone());
    let metadata = manager.init_veil("test", "password").unwrap();
    let app = VeilService::fixture(Session::unlocked(
        path,
        metadata,
        Zeroizing::new("password".into()),
        None,
    ));
    let source = root.path().join("file");
    std::fs::write(&source, b"original").unwrap();
    manager.add_file(&source, "password").unwrap();
    (root, manager, app, source)
}

/// 建立流式命令测试用的真实临时加密容器与定位句柄。
/// 入参：无。
/// 返回值：(TempDir, VeilManager, ContainerHandle)，依次为目录清理守卫、未绑定预期 ID 的管理器、绑定初始化 ID 的句柄。
/// 异常：准备步骤失败通过 unwrap 引发 panic。
/// 注意事项：开启进程级快速测试 KDF，须保留 TempDir；本夹具不创建额外来源文件，由具体测试写入。
pub(crate) fn streaming_fixture() -> (tempfile::TempDir, VeilManager, ContainerHandle) {
    veil_core::kdf::enable_fast_test_kdf();
    let root = crate::tempdir();
    let directory = root.path().join("container");
    let manager = VeilManager::new(directory.clone());
    let metadata = manager.init_veil("test", "password").unwrap();
    let handle = ContainerHandle {
        resolved: ResolvedVeil {
            veil_name: "test".into(),
            veil_id: metadata.veil_id.clone(),
            veil_dir: directory,
            link_path: None,
            recovered_link: false,
        },
    };
    (root, manager, handle)
}
