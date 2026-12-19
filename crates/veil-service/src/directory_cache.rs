//! 单次文件传输共享的目录缓存，任务结束后释放。
//!
//! 缓存服务于一个文件传输任务（如整目录导入）：
//! - container：容器库中「已经提交」的目录节点快照，避免每次导入都重新
//!   查询目录树；只有对应目录锁覆盖、且事务提交成功后才写入；
//! - filesystem：文件系统上「已确认创建成功」的目录路径，避免任务内部
//!   多个工作线程并发重复创建同一目录。
//! 缓存只对本任务有效，任务结束即随上下文销毁，不跨请求保留。
//! 所属模块：导入/导出任务的目录复用；核心类型 DirectoryCache 和 ensure_filesystem 负责缓存与创建。
//! 依赖能力：容器 Node、进程内 Mutex、HashMap 以及目录创建/同步；目标是减少同任务重复查询和创建，
//! 不是监视文件系统变化的服务。container 为公开内部映射，其“提交后写入”约束由调用方执行。
use crate::{
    error::Result,
    storage::{container::Node, invalid},
};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Mutex,
};

/// 单任务多工作线程共用的目录缓存，减少导入节点查找与导出目录创建。
/// container 的键为容器逻辑路径、值为已提交目录 Node；filesystem 的键为原样本地路径、值为空占位。
/// 两个映射各自一把 Mutex，容器缓存的租约覆盖和提交顺序由调用方保证；不对外部变更自动失效。
#[derive(Default)]
pub(crate) struct DirectoryCache {
    /// 仅缓存目录锁覆盖的容器节点；事务提交成功后才能写入。
    pub container: Mutex<HashMap<String, Node>>,
    // 文件系统目录缓存：键是调用方传入的已确认存在的路径及其祖先，值是空占位；
    // 不主动转换为绝对路径，不同写法的同一目录可能分别占用缓存项。
    // 任务内多线程共用一把互斥锁串行化「检查-创建-记录」。
    filesystem: Mutex<HashMap<PathBuf, ()>>,
}
impl DirectoryCache {
    /// 确保一个本地输出目录已建立，并在本任务内复用检查结果。
    /// 入参：self（&DirectoryCache）为任务共享缓存；path（&Path）为可相对或绝对的目录路径，保留调用方原写法。
    /// 返回值：命中缓存或创建/确认目录并完成同步请求后返回 Ok(())。
    /// 异常：缓存 Mutex 中毒、目标类型无效、目录创建或同步失败返回 VeilError。
    /// 注意事项：持 filesystem 锁覆盖查缓存、磁盘创建和插入，其他工作线程会等待；失败不记缓存，但已创建目录可能保留。命中后不重新查磁盘，外部删除/替换不会自动失效。
    pub fn ensure_filesystem(&self, path: &Path) -> Result<()> {
        // 先查缓存：本次任务已经确认存在的目录直接放行，不再碰文件系统。
        let mut known = self
            .filesystem
            .lock()
            .map_err(|_| invalid("目录缓存不可用"))?;
        if known.contains_key(path) {
            return Ok(());
        }
        // 缓存未命中才创建目录，并请求同步新目录项对应的父目录。
        crate::fsutil::create_dir_all_durable(path)?;
        // 逐层记录目标及非空祖先；每一项代表本次创建成功后可复用的目录路径。
        for ancestor in path.ancestors().filter(|p| !p.as_os_str().is_empty()) {
            known.insert(ancestor.to_owned(), ());
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "../tests/unit/directory_cache_tests.rs"]
mod tests;
