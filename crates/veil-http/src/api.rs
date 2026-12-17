//! 文件作用：校验本机请求、分派公共业务并生成统一的 JSON 响应。
//! 所属模块：HTTP 第一版协议。正文只包含一条请求，凭证仅从 Authorization 读取。
//! 依赖能力：Axum 路由与正文限长、Tokio 阻塞任务池、veil-service 公共业务适配。
//! 安全边界：先认证再读取业务正文，不回显反序列化错误、内部错误链或请求密码。

use crate::{Session, events};
use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::{Request as HttpRequest, State},
    http::{HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use std::{sync::Arc, time::Duration};
use subtle::ConstantTimeEq;
use veil_protocol::{CALL_PATH, EVENTS_PATH, MAX_REQUEST_BYTES, Request, Response as Reply};
use veil_service::{
    ServiceError,
    protocol::{self, Output, Payload},
};
use zeroize::Zeroizing;

/// 构造单个端点的业务和订阅路由。
/// 入参：session 是本次启动创建的唯一会话；返回值：可克隆的 Router。
/// 异常：路径均为编译期常量，路由重复注册会 panic。
/// 注意事项：鉴权中间件同时覆盖未知路径、方法错误与协议升级，不注册跨域放行规则。
pub(super) fn router(session: Arc<Session>) -> Router {
    Router::new()
        .route(CALL_PATH, post(call))
        .route(EVENTS_PATH, get(events::subscribe))
        .fallback(|| async { error(StatusCode::NOT_FOUND, "NOT_FOUND", "接口不存在") })
        .method_not_allowed_fallback(|| async {
            error(
                StatusCode::METHOD_NOT_ALLOWED,
                "METHOD_NOT_ALLOWED",
                "请求方法无效",
            )
        })
        .layer(middleware::from_fn_with_state(
            Arc::clone(&session),
            authenticate,
        ))
        .with_state(session)
}

/// 只接受一个 Bearer 请求头，并为所有响应禁用缓存。
/// 入参：session 提供预期凭证；request 为尚未读取正文的请求；next 为后续处理器。
/// 返回值：通过认证后继续路由，否则为 401；不支持把参数或凭证放到查询串。
/// 异常：凭证缺失、格式异常、重复或不匹配均给出相同响应。
/// 注意事项：回环地址只限制网络可达性，不标识调用方；固定长度令牌使用常数时间比对。
async fn authenticate(
    State(session): State<Arc<Session>>,
    request: HttpRequest,
    next: Next,
) -> Response {
    let mut headers = request.headers().get_all(header::AUTHORIZATION).iter();
    let valid = headers
        .next()
        .and_then(|value| value.as_bytes().strip_prefix(b"Bearer "))
        .is_some_and(|token| bool::from(token.ct_eq(session.token.as_bytes())))
        && headers.next().is_none();
    let mut response = if !valid {
        let mut response = error(StatusCode::UNAUTHORIZED, "UNAUTHORIZED", "访问凭证无效");
        response
            .headers_mut()
            .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
        response
    } else if request.uri().query().is_some() {
        error(StatusCode::BAD_REQUEST, "INVALID_REQUEST", "不支持查询参数")
    } else {
        next.run(request).await
    };
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// 读取一条 UTF-8 JSON 命令，执行前隔离普通业务与进度、决议等控制操作。
/// 入参：session 为当前实例；request 为已认证的 POST 请求。
/// 返回值：最终业务结果；长任务等待执行结束，调用方可另开连接发送控制操作。
/// 异常：正文类型、大小、超时或格式不合规均在业务前拒绝；工作线程 panic 转通用错误。
/// 注意事项：限制的是 JSON 字节数；分块传输也受限制。只清零本函数持有的正文副本，
/// 不保证网络栈、反序列化字段或客户端副本清零。断开 HTTP 连接不等于取消任务。
async fn call(State(session): State<Arc<Session>>, request: HttpRequest) -> Response {
    let json = request
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            value
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .eq_ignore_ascii_case("application/json")
        });
    if !json {
        return error(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "JSON_REQUIRED",
            "请使用 application/json",
        );
    }
    let body =
        match tokio::time::timeout(Duration::from_secs(10), read_body(request.into_body())).await {
            Ok(Ok(bytes)) => bytes,
            Ok(Err(response)) => return response,
            Err(_) => {
                return error(
                    StatusCode::REQUEST_TIMEOUT,
                    "REQUEST_TIMEOUT",
                    "读取请求超时",
                );
            }
        };
    let Ok(command) = serde_json::from_slice::<Request>(&body) else {
        return error(StatusCode::BAD_REQUEST, "INVALID_REQUEST", "请求格式无效");
    };
    drop(body);
    // 内存预览是旧原生接口的二进制操作。HTTP 客户端预先选择受保护的临时路径，
    // 调用 preview_to_path 或 export_preview，响应只表示完成状态。
    let permit = match command {
        Request::PreviewFile { .. } => {
            return error(
                StatusCode::BAD_REQUEST,
                "PATH_REQUIRED",
                "请使用 preview_to_path 或 export_preview 指定预览临时路径",
            );
        }
        // 刷新、锁定和临时预览不占用进度槽；导入期间仍允许浏览和锁定。
        Request::ExportLogs { .. }
        | Request::Refresh {}
        | Request::Lock {}
        | Request::PreviewToPath { .. }
        | Request::ExportPreview { .. }
        | Request::TransferProgress {}
        | Request::CancelTransfer {}
        | Request::PollImportConflicts {}
        | Request::ResolveImportConflicts { .. }
        | Request::PollExportConflicts {}
        | Request::ResolveExportConflicts { .. } => None,
        _ => match Arc::clone(&session.operation).try_acquire_owned() {
            Ok(permit) => Some(permit),
            Err(_) => return error(StatusCode::CONFLICT, "BUSY", "当前操作尚未结束"),
        },
    };
    tokio::task::spawn_blocking(move || {
        // 许可随实际业务释放；即使请求方提前断开，也不能重新占用正在使用的进度槽。
        let _permit = permit;
        let is_command = matches!(command, Request::Command { .. });
        match protocol::execute(&session.service, command) {
            Ok(Output::Json(data)) => {
                let unstable = matches!(data, Payload::ExportUnstable);
                Json(Reply::Ok { data, unstable }).into_response()
            }
            Ok(Output::Preview { .. }) => internal_error(),
            Err(cause) => service_error(cause, is_command),
        }
    })
    .await
    .unwrap_or_else(|_| internal_error())
}

/// 按原生请求同一上限收集正文，不依赖客户端声明的 Content-Length。
/// 入参：body 为可能分块的 HTTP 正文；返回值：用于解码且析构时清零的字节。
/// 异常：超过上限返回 413，其他传输错误返回 400。
/// 注意事项：读取时间由外层限制，不把接收错误详情写入响应。
async fn read_body(body: Body) -> Result<Zeroizing<Vec<u8>>, Response> {
    use std::error::Error;
    to_bytes(body, MAX_REQUEST_BYTES)
        .await
        .map(|bytes| Zeroizing::new(Vec::from(bytes)))
        .map_err(|cause| {
            if cause
                .source()
                .is_some_and(|e| e.is::<http_body_util::LengthLimitError>())
            {
                error(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "REQUEST_TOO_LARGE",
                    "请求超过 1 MiB",
                )
            } else {
                error(StatusCode::BAD_REQUEST, "INVALID_REQUEST", "读取请求失败")
            }
        })
}

/// 选择业务错误的公开状态与固定错误码。
/// 入参：cause 为服务层错误，is_command 标记可返回路径参数的命令；返回值：JSON 失败响应；异常：无。
/// 注意事项：用户输入错误可展示服务定义的静态说明，其他错误避免把路径或底层错误链传出。
fn service_error(cause: ServiceError, is_command: bool) -> Response {
    let (status, message) = match &cause {
        ServiceError::InvalidInput(message) => (StatusCode::BAD_REQUEST, *message),
        ServiceError::NotOpen => (StatusCode::CONFLICT, "请先打开容器"),
        ServiceError::DuplicateImport => (StatusCode::CONFLICT, "导入任务已存在"),
        ServiceError::ImportCancelled { .. } => (StatusCode::CONFLICT, "导入已取消"),
        ServiceError::StateUnavailable | ServiceError::UnexpectedResponse => {
            (StatusCode::INTERNAL_SERVER_ERROR, "服务状态异常")
        }
        _ => (StatusCode::UNPROCESSABLE_ENTITY, cause.protocol_message()),
    };
    let path = if is_command {
        cause.command_path()
    } else {
        None
    };
    (
        status,
        Json(Reply::<()>::Error {
            code: cause.protocol_code().into(),
            message: message.into(),
            path,
        }),
    )
        .into_response()
}

/// 生成所有路由共用的失败结构。
/// 入参：status 为 HTTP 状态；code 和 message 为固定协议码和安全提示。
/// 返回值：带 JSON 类型的响应；异常：无；注意事项：不得传入请求正文或内部异常文本。
pub(super) fn error(status: StatusCode, code: &str, message: &str) -> Response {
    (
        status,
        Json(Reply::<()>::Error {
            code: code.into(),
            message: message.into(),
            path: None,
        }),
    )
        .into_response()
}

/// 将工作线程异常或未支持的输出折叠为内部失败。
/// 入参：无；返回值：HTTP 500；异常：无；注意事项：不暴露线程 panic 内容。
fn internal_error() -> Response {
    error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "INTERNAL_ERROR",
        "本次操作未完成",
    )
}
