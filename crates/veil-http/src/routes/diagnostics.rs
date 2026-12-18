//! diagnostics 分类的 HTTP 入口。仅将已校验的参数传给对应服务，成功响应保持 v1 外层格式。
use super::{Routes, success};
use crate::api::{Mode, Outcome, endpoint};
use veil_protocol::params::*;
use veil_service::{VeilService, diagnostics as api};

pub(super) fn routes() -> Routes {
    Routes::new().route(
        DIAGNOSTICS_EXPORT_LOGS,
        endpoint(Mode::Concurrent, export_logs),
    )
}

fn export_logs(_service: &VeilService, input: ExportLogs) -> Outcome {
    Ok(success(api::export_logs::execute(&input.destination)?))
}
