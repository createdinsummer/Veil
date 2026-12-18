//! space 分类的 HTTP 入口。仅将已校验的参数传给对应服务，成功响应保持 v1 外层格式。
use super::{Routes, success};
use crate::api::{Mode, Outcome, endpoint};
use veil_protocol::params::*;
use veil_service::{VeilService, space as api};

pub(super) fn routes() -> Routes {
    Routes::new()
        .route(SPACE_LIST, endpoint(Mode::Regular, list))
        .route(SPACE_CREATE, endpoint(Mode::Regular, create))
        .route(SPACE_SET_DEFAULT, endpoint(Mode::Regular, set_default))
        .route(SPACE_DELETE, endpoint(Mode::Regular, delete))
        .route(SPACE_DELETE_RECORD, endpoint(Mode::Regular, delete_record))
}

fn list(service: &VeilService, _: Empty) -> Outcome {
    Ok(success(api::list::execute(service)?))
}

fn create(service: &VeilService, input: CreateSpace) -> Outcome {
    Ok(success(api::create::execute(
        service,
        &input.name,
        input.path.as_deref(),
    )?))
}

fn set_default(service: &VeilService, input: Id) -> Outcome {
    Ok(success(api::set_default::execute(service, &input.id)?))
}

fn delete(service: &VeilService, input: Id) -> Outcome {
    Ok(success(api::delete::execute(service, &input.id)?))
}

fn delete_record(service: &VeilService, input: Id) -> Outcome {
    Ok(success(api::delete_record::execute(service, &input.id)?))
}
