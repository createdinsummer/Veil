//! package 分类的 HTTP 入口。仅将已校验的参数传给对应服务，成功响应保持 v1 外层格式。
use super::{Routes, success};
use crate::api::{Mode, Outcome, endpoint};
use veil_protocol::params::*;
use veil_service::{VeilService, package as api};

pub(super) fn routes() -> Routes {
    Routes::new()
        .route(PACKAGE_PACK, endpoint(Mode::Regular, pack))
        .route(PACKAGE_PACK_PREPARE, endpoint(Mode::Command, pack_prepare))
        .route(PACKAGE_PACK_COMMIT, endpoint(Mode::Command, pack_commit))
        .route(PACKAGE_UNPACK, endpoint(Mode::Regular, unpack))
        .route(
            PACKAGE_UNPACK_PREPARE,
            endpoint(Mode::Command, unpack_prepare),
        )
        .route(
            PACKAGE_UNPACK_COMMIT,
            endpoint(Mode::Command, unpack_commit),
        )
}

fn pack(service: &VeilService, input: Pack) -> Outcome {
    Ok(success(api::pack::execute(service, input.destination)?))
}

fn pack_prepare(service: &VeilService, input: PreparePack) -> Outcome {
    Ok(success(api::pack::prepare(
        service,
        &input.selector,
        input.output.as_deref(),
    )?))
}

fn pack_commit(service: &VeilService, input: Credentials) -> Outcome {
    Ok(success(api::pack::commit(
        service,
        &input.id,
        &input.password,
    )?))
}

fn unpack(service: &VeilService, input: Unpack) -> Outcome {
    Ok(success(api::unpack::execute(
        service,
        input.path,
        input.space,
        input.password.into_string(),
    )?))
}

fn unpack_prepare(service: &VeilService, input: PrepareUnpack) -> Outcome {
    Ok(success(api::unpack::prepare(
        service,
        api::unpack::UnpackOptions {
            package_path: &input.package_path,
            name: input.name.as_deref(),
            work_name: input.work_name.as_deref(),
            link_output: input.link_output.as_deref(),
        },
    )?))
}

fn unpack_commit(service: &VeilService, input: Credentials) -> Outcome {
    Ok(success(api::unpack::commit(
        service,
        &input.id,
        &input.password,
    )?))
}
