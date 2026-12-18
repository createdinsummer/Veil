//! container 分类的 HTTP 入口。仅将已校验的参数传给对应服务，成功响应保持 v1 外层格式。
use super::{Routes, success};
use crate::api::{Mode, Outcome, endpoint};
use veil_protocol::params::*;
use veil_service::{VeilService, container as api};

pub(super) fn routes() -> Routes {
    Routes::new()
        .route(CONTAINER_RECENT, endpoint(Mode::Regular, recent))
        .route(CONTAINER_RESOLVE, endpoint(Mode::Command, resolve))
        .route(
            CONTAINER_RESOLVE_PREPARE,
            endpoint(Mode::Command, resolve_prepare),
        )
        .route(CONTAINER_REGISTER, endpoint(Mode::Command, register))
        .route(CONTAINER_CREATE, endpoint(Mode::Regular, create))
        .route(
            CONTAINER_CREATE_PREPARE,
            endpoint(Mode::Command, create_prepare),
        )
        .route(
            CONTAINER_CREATE_COMMIT,
            endpoint(Mode::Command, create_commit),
        )
        .route(CONTAINER_OPEN, endpoint(Mode::Regular, open))
        .route(CONTAINER_LOCK, endpoint(Mode::Concurrent, lock))
        .route(CONTAINER_REFRESH, endpoint(Mode::Concurrent, refresh))
        .route(CONTAINER_INFO, endpoint(Mode::Command, info))
        .route(CONTAINER_METADATA, endpoint(Mode::Command, metadata))
        .route(
            CONTAINER_VALIDATE_PASSWORD,
            endpoint(Mode::Command, validate_password),
        )
        .route(
            CONTAINER_CHANGE_PASSWORD,
            endpoint(Mode::Command, change_password),
        )
        .route(CONTAINER_DELETE, endpoint(Mode::Regular, delete))
}

fn recent(service: &VeilService, _: Empty) -> Outcome {
    Ok(success(api::recent::execute(service)?))
}

fn resolve(service: &VeilService, input: Selector) -> Outcome {
    api::resolve::execute(service, &input.selector)?;
    Ok(success(()))
}

fn resolve_prepare(service: &VeilService, input: Selector) -> Outcome {
    Ok(success(api::resolve::prepare(service, &input.selector)?))
}

fn register(service: &VeilService, input: RegisterContainer) -> Outcome {
    Ok(success(api::register::execute(
        service,
        &input.directory,
        &input.password,
    )?))
}

fn create(service: &VeilService, input: CreateContainer) -> Outcome {
    Ok(success(api::create::execute(
        service,
        input.space,
        input.name,
        input.password.into_string(),
    )?))
}

fn create_prepare(service: &VeilService, input: PrepareCreate) -> Outcome {
    Ok(success(api::create::prepare(
        service,
        api::create::CreateOptions {
            target: &input.target,
            link_output: input.link_output.as_deref(),
            work_name: input.work_name.as_deref(),
            work_root: input.work_root.as_deref(),
            dedicated: input.dedicated,
            portable: input.portable,
        },
    )?))
}

fn create_commit(service: &VeilService, input: Credentials) -> Outcome {
    Ok(success(api::create::commit(
        service,
        &input.id,
        &input.password,
    )?))
}

fn open(service: &VeilService, input: OpenContainer) -> Outcome {
    Ok(success(api::open::execute(
        service,
        input.path,
        input.password.into_string(),
    )?))
}

fn lock(service: &VeilService, _: Empty) -> Outcome {
    Ok(success(api::lock::execute(service)?))
}

fn refresh(service: &VeilService, _: Empty) -> Outcome {
    Ok(success(api::refresh::execute(service)?))
}

fn info(service: &VeilService, input: Credentials) -> Outcome {
    Ok(success(api::info::execute(
        service,
        &input.id,
        &input.password,
    )?))
}

fn metadata(service: &VeilService, input: Credentials) -> Outcome {
    Ok(success(api::metadata::execute(
        service,
        &input.id,
        &input.password,
    )?))
}

fn validate_password(service: &VeilService, input: ValidatePassword) -> Outcome {
    Ok(success(api::validate_password::execute(
        service,
        &input.password,
    )?))
}

fn change_password(service: &VeilService, input: ChangePassword) -> Outcome {
    Ok(success(api::change_password::execute(
        service,
        &input.id,
        &input.password,
        &input.new,
        input.full,
    )?))
}

fn delete(service: &VeilService, input: Id) -> Outcome {
    Ok(success(api::delete::execute(service, &input.id)?))
}
