//! link 分类的 HTTP 入口。仅将已校验的参数传给对应服务，成功响应保持 v1 外层格式。
use super::{Routes, success};
use crate::api::{Mode, Outcome, endpoint};
use veil_protocol::params::*;
use veil_service::{VeilService, link as api};

pub(super) fn routes() -> Routes {
    Routes::new()
        .route(LINK_CREATE_PREPARE, endpoint(Mode::Command, create_prepare))
        .route(LINK_CREATE_COMMIT, endpoint(Mode::Command, create_commit))
}

fn create_prepare(service: &VeilService, input: PrepareLink) -> Outcome {
    Ok(success(api::create::prepare(
        service,
        &input.target,
        input.output.as_deref(),
    )?))
}

fn create_commit(service: &VeilService, input: Id) -> Outcome {
    Ok(success(api::create::commit(service, &input.id)?))
}
