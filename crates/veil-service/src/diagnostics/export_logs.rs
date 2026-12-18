//! 导出脱敏日志到本机新文件，独立于容器会话和传输进度。
use crate::ServiceError;

/// 将脱敏日志快照写到调用方选择的本机新文件。
/// 入参：output 为目标路径；返回值：文件写入并同步成功为 Ok(())。
/// 异常：读取、创建、写入与同步分别记录失败阶段，写入失败尽力删除半成品。
/// 注意事项：不创建父目录，不覆盖已有文件，也不将日志正文放进网络响应。
pub fn execute(output: &std::path::Path) -> Result<(), ServiceError> {
    use std::{fs::OpenOptions, io::Write};
    let _request = veil_core::logging::request_scope();
    // 导出滚动日志记录快照为JSON；底层可能读取现存日志文件，不只取内存缓冲。
    let data = veil_core::logging::export().map_err(|error| failed("read_log_snapshot", error))?;
    let mut options = OpenOptions::new();
    // create_new 拒绝覆盖已有文件，符合"不覆盖已有导出"的业务语义。
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // 日志可能含诊断上下文，Unix 下权限收紧为仅属主可读写。
        options.mode(0o600);
    }
    let mut file = options
        .open(output)
        .map_err(|error| failed("create_log_export", error))?;
    // 写完后请求同步文件；父目录未额外同步，实际断电持久性仍取决于平台和设备。
    let result = file.write_all(&data).and_then(|()| file.sync_all());
    drop(file);
    if let Err(error) = result {
        // 写入失败清理半成品，避免留下损坏的日志文件。
        let _ = std::fs::remove_file(output);
        return Err(failed("write_log_export", error));
    }
    Ok(())
}

/// 为日志导出失败记录固定阶段诊断并构造服务错误。
/// 入参：phase（&'static str）为内部固定步骤标签；error（io::Error）为原失败。
/// 返回值：仅含固定阶段和原始 I/O 来源的 ServiceError。
/// 异常：构造无Result返回，日志写入自身不在此返回错误。
/// 注意事项：不清理输出或恢复文件；客户端不重复记录，不改变其他容器业务状态。
fn failed(phase: &'static str, error: std::io::Error) -> ServiceError {
    veil_core::logging::failure(
        veil_core::logging::Level::Error,
        "service",
        phase,
        "LOG_EXPORT_FAILED",
        &error,
        &[],
    );
    ServiceError::Io {
        operation: phase,
        source: error,
    }
}
