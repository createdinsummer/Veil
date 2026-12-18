//! file 分类的 HTTP 入口。仅将已校验的参数传给对应服务，成功响应保持 v1 外层格式。
use super::{Routes, exported, success};
use crate::api::{Mode, Outcome, endpoint};
use veil_protocol::params::*;
use veil_service::{VeilService, file as api};

pub(super) fn routes() -> Routes {
    Routes::new()
        .route(FILE_LIST, endpoint(Mode::Command, list))
        .route(FILE_EXISTS, endpoint(Mode::Command, exists))
        .route(
            FILE_CREATE_DIRECTORY,
            endpoint(Mode::Regular, create_directory),
        )
        .route(FILE_IMPORT, endpoint(Mode::Regular, import_files))
        .route(FILE_IMPORT_STREAM, endpoint(Mode::Regular, import_stream))
        .route(FILE_IMPORT_MAPPED, endpoint(Mode::Command, import_mapped))
        .route(FILE_EXPORT, endpoint(Mode::Regular, export_file))
        .route(FILE_EXPORT_STREAM, endpoint(Mode::Regular, export_stream))
        .route(FILE_EXPORT_MAPPED, endpoint(Mode::Command, export_mapped))
        .route(FILE_PREVIEW, endpoint(Mode::Concurrent, preview))
        .route(
            FILE_PREVIEW_EXPORT,
            endpoint(Mode::Concurrent, preview_export),
        )
        .route(FILE_DELETE, endpoint(Mode::Regular, delete))
        .route(FILE_MOVE, endpoint(Mode::Command, move_path))
}

fn list(service: &VeilService, input: Credentials) -> Outcome {
    Ok(success(api::list::execute(
        service,
        &input.id,
        &input.password,
    )?))
}

fn exists(service: &VeilService, input: LogicalPath) -> Outcome {
    Ok(success(api::exists::execute(
        service,
        &input.id,
        &input.password,
        &input.path,
    )?))
}

fn create_directory(service: &VeilService, input: CreateDirectory) -> Outcome {
    Ok(success(api::create_directory::execute(
        service,
        &input.directory,
        &input.name,
    )?))
}

fn import_files(service: &VeilService, input: ImportFiles) -> Outcome {
    Ok(success(api::import::execute(
        service,
        input.sources,
        input.directory,
    )?))
}

fn import_stream(service: &VeilService, input: ImportFiles) -> Outcome {
    Ok(success(api::import::stream(
        service,
        input.sources,
        input.directory,
    )?))
}

fn import_mapped(service: &VeilService, input: ImportMapped) -> Outcome {
    Ok(success(api::import::mapped(
        service,
        &input.id,
        &input.password,
        &input.source,
        input.destination.as_deref(),
    )?))
}

fn export_file(service: &VeilService, input: ExportFile) -> Outcome {
    Ok(exported(api::export::execute(
        service,
        &input.name,
        &input.destination,
    )?))
}

fn export_stream(service: &VeilService, input: ExportFiles) -> Outcome {
    Ok(success(api::export::stream(
        service,
        input.names,
        input.destination,
    )?))
}

fn export_mapped(service: &VeilService, input: ExportMapped) -> Outcome {
    Ok(success(api::export::mapped(
        service,
        &input.id,
        &input.password,
        &input.name,
        &input.destination,
    )?))
}

fn preview(service: &VeilService, input: ExportFile) -> Outcome {
    Ok(exported(api::preview::execute(
        service,
        &input.name,
        &input.destination,
    )?))
}

fn preview_export(service: &VeilService, input: ExportFile) -> Outcome {
    Ok(exported(api::preview::export(
        service,
        &input.name,
        &input.destination,
    )?))
}

fn delete(service: &VeilService, input: Delete) -> Outcome {
    match input {
        Delete::Session { name } => Ok(success(api::delete::execute(service, &name)?)),
        Delete::Mapped(p) => Ok(
            match api::delete::mapped(service, &p.id, &p.password, &p.path) {
                Ok(kind) => success(kind),
                Err(e) => crate::api::service_error(e, true),
            },
        ),
    }
}

fn move_path(service: &VeilService, input: MovePath) -> Outcome {
    Ok(success(api::r#move::execute(
        service,
        &input.id,
        &input.password,
        &input.from,
        &input.to,
    )?))
}
