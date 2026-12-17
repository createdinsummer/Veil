//! 用户主动导出本地诊断记录。
//! 所属模块：CLI命令适配。核心run向本机服务提交日志导出路径；依赖滚动日志、排他文件创建和同步，目标是提供可供排查的记录。
//!
//! 把滚动日志导出为JSON：默认记录WARN/ERROR，标准记录入口按脱敏规则处理敏感值，
//! 导出不对历史记录重新全面净化。文件不覆盖；Unix创建权限0600；写入失败不改变
//! 业务操作结果。省略 `--output` 时在当前目录生成带 UTC 时间的 JSON 文件。
use crate::error::Result;
use std::path::PathBuf;

/// 导出当前滚动诊断记录到一个新JSON文件。
/// 入参：output（`Option<PathBuf>`）为输出路径，None使用当前目录下UTC秒级文件名。
/// 返回值：写完JSON并sync_all成功后输出路径、返回Ok(())。
/// 异常：快照、排他创建、写入/同步失败返回已标日志的CommandError；错误后删除半成品仅尽力。
/// 注意事项：默认同秒名称可冲突，不自动加序号；不创建父目录。Unix创建权限0600，受umask影响；不额外同步父目录，不能保证断电持久性。导出含已有记录，不重新全面净化历史正文。
pub fn run(output: Option<PathBuf>) -> Result<()> {
    // 未指定路径时用当前 UTC 时间命名，避免覆盖历史导出文件。
    let output = output.unwrap_or_else(|| {
        PathBuf::from(format!(
            "veil-logs-{}.json",
            chrono::Utc::now().format("%Y%m%dT%H%M%SZ")
        ))
    });
    super::Client::new()?.export_logs(output.clone())?;
    crate::outln!("诊断日志已保存：{}", output.display());
    Ok(())
}
