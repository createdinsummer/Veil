//! 本机业务路由按领域组合。所有注册项均继承顶层鉴权、正文限制和实例资源。
use crate::RequestContext;
use axum::{
    Json, Router,
    response::{IntoResponse, Response},
};
use std::sync::Arc;
use veil_protocol::Response as Reply;
mod container;
mod diagnostics;
mod file;
mod link;
mod package;
mod settings;
mod space;
mod transfer;

type Routes = Router<Arc<RequestContext>>;
pub(crate) fn router() -> Routes {
    Router::new()
        .merge(space::routes())
        .merge(container::routes())
        .merge(file::routes())
        .merge(transfer::routes())
        .merge(package::routes())
        .merge(link::routes())
        .merge(settings::routes())
        .merge(diagnostics::routes())
}
fn success(data: impl serde::Serialize) -> Response {
    Json(Reply::Ok {
        data,
        unstable: false,
    })
    .into_response()
}
fn exported(unstable: bool) -> Response {
    Json(Reply::Ok { data: (), unstable }).into_response()
}
