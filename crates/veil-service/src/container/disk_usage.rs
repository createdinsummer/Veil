//! 统计容器目录中普通文件的逻辑字节数，忽略符号链接。
use std::path::Path;

/// 累计容器目录下普通文件的逻辑长度，供界面展示存储规模。
/// 入参：path（&Path）为要统计的目录。
/// 返回值：成功返回 u64 字节总数，超过上限时饱和为 u64::MAX。
/// 异常：目录遍历、条目类型或元数据读取失败返回 io::Error。
/// 注意事项：递归普通目录，跳过符号链接和特殊文件；统计文件长度而非真实分配磁盘块，硬链接也可能重复计数。无快照锁，结果可能受并发变化影响。
pub(crate) fn directory_size(path: &Path) -> std::io::Result<u64> {
    // 累加已访问子树中的普通文件长度；使用饱和加法避免极端目录导致整数回绕。
    let mut total = 0u64;
    // 遍历目录条目：子目录递归累计，普通文件累加文件长度。
    for entry in std::fs::read_dir(path)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            total = total.saturating_add(directory_size(&entry.path())?);
        } else if file_type.is_file() {
            total = total.saturating_add(entry.metadata()?.len());
        }
    }
    Ok(total)
}
