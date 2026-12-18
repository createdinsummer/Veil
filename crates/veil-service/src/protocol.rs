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
    Conflicts(Option<crate::transfer::queue::ConflictBatch>),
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
            crate::diagnostics::export_logs::execute(&destination)?;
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
            let unstable = crate::file::preview::execute(service, &name, &destination)?;
            return Ok(Output::Json(if unstable {
                Payload::ExportUnstable
            } else {
                Payload::Done
            }));
        }
        Request::ExportPreview { name, destination } => {
            let unstable = crate::file::preview::export(service, &name, &destination)?;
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

mod command;
