//! transfer 分类的 HTTP 入口。仅将已校验的参数传给对应服务，成功响应保持 v1 外层格式。
use super::{Routes, success};
use crate::api::{Mode, Outcome, endpoint};
use veil_protocol::params::*;
use veil_service::{VeilService, transfer as api};

pub(super) fn routes() -> Routes {
    Routes::new()
        .route(TRANSFER_PROGRESS, endpoint(Mode::Concurrent, progress))
        .route(TRANSFER_CANCEL, endpoint(Mode::Concurrent, cancel))
        .route(TRANSFER_CONFLICTS, endpoint(Mode::Concurrent, conflicts))
        .route(
            TRANSFER_RESOLVE_CONFLICTS,
            endpoint(Mode::Concurrent, resolve_conflicts),
        )
}

fn progress(service: &VeilService, _: Empty) -> Outcome {
    Ok(success(service.transfer_progress()))
}

fn cancel(service: &VeilService, _: Empty) -> Outcome {
    Ok(success(service.cancel_transfer()))
}

fn conflicts(service: &VeilService, input: Conflicts) -> Outcome {
    Ok(success(api::conflicts::execute(service, input.direction)?))
}

fn resolve_conflicts(service: &VeilService, input: ResolveConflicts) -> Outcome {
    Ok(success(api::resolve_conflicts::execute(
        service,
        input.direction,
        &input.id,
        input.resolutions,
    )?))
}
