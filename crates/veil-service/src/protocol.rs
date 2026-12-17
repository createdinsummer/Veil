//! 文件作用：把公共 JSON 请求翻译成会话服务操作，供原生桥接和本机 HTTP 共用。
//! 所属模块：会话协议适配。操作名、字段及决议由 veil-protocol 定义，业务与并发规则
//! 仍由 VeilService 执行。此处不管理裸指针、网络连接、认证凭证或 HTTP 状态码。
//! 依赖能力：服务响应按实际载荷序列化，避免大目录先展开成 JSON 树再重新编码。

use crate::{ServiceError, ServiceRequest, ServiceResponse, VeilService};
use serde::Serialize;
use veil_protocol::Request;

/// 可以直接编码的业务数据，沿用各视图原有的字段命名，不再增加 Rust 变体名。
/// HTTP 在外层附状态；旧桥接只编码此处载荷，保持 Swift 解码格式。
#[derive(Serialize)]
#[serde(untagged)]
pub enum Payload {
    /// 命令只返回可展示字段，计划和容器句柄由本次服务保存。
    Command(serde_json::Value),
    /// 打开、刷新或修改容器后的展示快照。
    Container(crate::ContainerView),
    /// 当前导入或导出冲突批次；没有待处理批次时为 JSON null。
    Conflicts(Option<crate::transfer_conflicts::ConflictBatch>),
    /// 本机空间列表。
    Spaces(Vec<crate::spaces::SpaceView>),
    /// 最近访问记录。
    Recents(Vec<crate::storage::app::RecentContainer>),
    /// 保留偏好的原始 JSON 类型。
    Setting(serde_json::Value),
    /// 当前实例的传输进度。
    Progress(veil_core::progress::Snapshot),
    /// 仅表示本次取消请求是否被接受。
    Cancelled(bool),
    /// 无附加数据的成功操作，编码为 JSON null。
    Done,
    /// 单文件已导出但未取得稳定读保证；载荷为 null，传输层另行标记。
    ExportUnstable,
}

/// 区分结构化载荷与历史原生内存预览，避免把文件字节意外序列化成 JSON 数组。
pub enum Output {
    /// 由传输层直接序列化的响应。
    Json(Payload),
    /// 仅供原生接口交回文件字节及读取稳定性标记。
    Preview {
        /// 解密后的文件内容，交给原生缓冲的调用方管理。
        bytes: Vec<u8>,
        /// 为 true 时读取未取得稳定保证，不代表文件实际已经改变。
        unstable: bool,
    },
}

/// 执行客户端公共操作，保留原始服务错误供各传输层选择展示方式。
/// 入参：service 为本客户端服务；request 为已校验字段的按值请求。
/// 返回值：成功为结构化载荷或原生预览；错误为 ServiceError。
/// 异常：业务失败原样传播，可展开的 panic 由调用边界处理。
/// 注意事项：设置项借用局部变量立即执行；长任务同步等待，冲突决议和取消需能并发进入。
pub fn execute(service: &VeilService, request: Request) -> Result<Output, ServiceError> {
    let request = match request {
        Request::Command { command } => {
            return Ok(Output::Json(Payload::Command(service.command(command)?)));
        }
        Request::ExportLogs { destination } => {
            export_logs(&destination)?;
            return Ok(Output::Json(Payload::Done));
        }
        Request::TransferProgress {} => {
            return Ok(Output::Json(Payload::Progress(service.transfer_progress())));
        }
        Request::CancelTransfer {} => {
            return Ok(Output::Json(Payload::Cancelled(service.cancel_transfer())));
        }
        Request::ListSpaces {} => ServiceRequest::ListSpaces,
        Request::ListRecents {} => ServiceRequest::ListRecents,
        Request::CreateSpace { name, path } => ServiceRequest::CreateSpace { name, path },
        Request::DeleteSpace { id } => ServiceRequest::DeleteSpace { id },
        Request::DeleteSpaceRecord { id } => ServiceRequest::DeleteSpaceRecord { id },
        Request::DeleteContainer { id } => ServiceRequest::DeleteContainer { id },
        Request::CreateContainer {
            space,
            name,
            password,
        } => ServiceRequest::CreateInSpace {
            space,
            name,
            password,
        },
        Request::OpenContainer { path, password } => {
            ServiceRequest::OpenContainer { path, password }
        }
        Request::ImportPackage {
            path,
            space,
            password,
        } => ServiceRequest::ImportPackageInSpace {
            path,
            space,
            password,
        },
        Request::Refresh {} => ServiceRequest::RefreshContainer,
        Request::Lock {} => ServiceRequest::LockContainer,
        Request::ImportFiles { sources, directory } => {
            ServiceRequest::ImportSessionFiles { sources, directory }
        }
        Request::StreamImportFiles { sources, directory } => {
            ServiceRequest::StreamSessionImport { sources, directory }
        }
        Request::CreateDirectory { directory, name } => {
            ServiceRequest::CreateSessionDirectory { directory, name }
        }
        Request::PollImportConflicts {} => ServiceRequest::PollSessionImportConflicts,
        Request::ResolveImportConflicts { id, resolutions } => {
            ServiceRequest::ResolveSessionImportConflicts { id, resolutions }
        }
        Request::PreviewToPath { name, destination } => {
            // 先按原有上限解密，成功后再发布完整文件。目标已存在时禁止覆盖。
            use std::io::Write;
            let (bytes, unstable) =
                match service.execute(ServiceRequest::PreviewSessionFile { name })? {
                    ServiceResponse::Preview(bytes) => (bytes, false),
                    ServiceResponse::PreviewUnstable(bytes) => (bytes, true),
                    _ => return Err(ServiceError::UnexpectedResponse),
                };
            let bytes = zeroize::Zeroizing::new(bytes);
            let path = std::path::Path::new(&destination);
            let parent = path
                .parent()
                .ok_or(ServiceError::InvalidInput("请选择预览位置"))?;
            let failure = |source| ServiceError::Io {
                operation: "写入临时预览",
                source,
            };
            let mut file = tempfile::NamedTempFile::new_in(parent).map_err(failure)?;
            file.write_all(&bytes).map_err(failure)?;
            file.persist_noclobber(path).map_err(|e| failure(e.error))?;
            return Ok(Output::Json(if unstable {
                Payload::ExportUnstable
            } else {
                Payload::Done
            }));
        }
        Request::ExportPreview { name, destination } => {
            let unstable = service.export_file(&name, &destination)?;
            return Ok(Output::Json(if unstable {
                Payload::ExportUnstable
            } else {
                Payload::Done
            }));
        }
        Request::PreviewFile { name } => ServiceRequest::PreviewSessionFile { name },
        Request::ExportFile { name, destination } => {
            ServiceRequest::ExportSessionFile { name, destination }
        }
        Request::StreamExportFiles { names, destination } => {
            ServiceRequest::StreamSessionExport { names, destination }
        }
        Request::PollExportConflicts {} => ServiceRequest::PollSessionExportConflicts,
        Request::ResolveExportConflicts { id, resolutions } => {
            ServiceRequest::ResolveSessionExportConflicts { id, resolutions }
        }
        Request::ExportPackage { destination } => {
            ServiceRequest::ExportSessionPackage { destination }
        }
        Request::RemovePath { name } => ServiceRequest::RemoveSessionPath { name },
        // 以下设置类请求在 service 中没有同形请求，直接内联执行后提前返回。
        Request::GetPreference { key } => {
            return translate(service.execute(ServiceRequest::GetUserSetting { key: &key }));
        }
        Request::SetPreference { key, value } => {
            return translate(service.execute(ServiceRequest::SetUserSetting {
                key: &key,
                value: &value,
            }));
        }
        Request::GetSystemSetting { key } => {
            return translate(service.execute(ServiceRequest::GetSystemSetting { key: &key }));
        }
        Request::SetDefaultSpace { id } => {
            return translate(service.execute(ServiceRequest::SetDefaultSpace { id: &id }));
        }
        // 免密时长保存为 JSON 数值型的用户设置项 unlock_cache_seconds。
        Request::SetUnlockCache { seconds } => {
            let value = serde_json::json!(seconds);
            return translate(service.execute(ServiceRequest::SetUserSetting {
                key: "unlock_cache_seconds",
                value: &value,
            }));
        }
        // 流式导入的自动提交间隔保存为 import_commit_interval_seconds。
        Request::SetImportCommitInterval { seconds } => {
            let value = serde_json::json!(seconds);
            return translate(service.execute(ServiceRequest::SetUserSetting {
                key: "import_commit_interval_seconds",
                value: &value,
            }));
        }
        // 流式导入的自动提交文件数保存为 import_commit_count。
        Request::SetImportCommitCount { count } => {
            let value = serde_json::json!(count);
            return translate(service.execute(ServiceRequest::SetUserSetting {
                key: "import_commit_count",
                value: &value,
            }));
        }
    };
    translate(service.execute(request))
}

/// 提取协议允许暴露的服务结果，拒绝内部句柄和未公开的两阶段计划。
/// 入参：result 为一次同步服务调用的返回值，按值取得数据所有权。
/// 返回值：已分类的 Output；普通完成和锁定共用空载荷。
/// 异常：未纳入公共协议的成功变体返回 UnexpectedResponse，服务错误直接传播。
/// 注意事项：此处不复制文件字节，也不把错误链写入客户端响应。
fn translate(result: Result<ServiceResponse, ServiceError>) -> Result<Output, ServiceError> {
    Ok(Output::Json(match result? {
        ServiceResponse::Container(value) => Payload::Container(value),
        ServiceResponse::ImportConflicts(value) => Payload::Conflicts(value),
        ServiceResponse::Spaces(value) => Payload::Spaces(value),
        ServiceResponse::Recents(value) => Payload::Recents(value),
        ServiceResponse::Setting(value) => Payload::Setting(value),
        ServiceResponse::Preview(bytes) => {
            return Ok(Output::Preview {
                bytes,
                unstable: false,
            });
        }
        ServiceResponse::PreviewUnstable(bytes) => {
            return Ok(Output::Preview {
                bytes,
                unstable: true,
            });
        }
        ServiceResponse::ExportUnstable => Payload::ExportUnstable,
        ServiceResponse::Done | ServiceResponse::Locked => Payload::Done,
        _ => return Err(ServiceError::UnexpectedResponse),
    }))
}

/// 将脱敏日志快照写到调用方选择的本机新文件。
/// 入参：output 为目标路径；返回值：文件写入并同步成功为 Ok(())。
/// 异常：读取、创建、写入与同步分别记录失败阶段，写入失败尽力删除半成品。
/// 注意事项：不创建父目录，不覆盖已有文件，也不将日志正文放进网络响应。
fn export_logs(output: &std::path::Path) -> Result<(), ServiceError> {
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
