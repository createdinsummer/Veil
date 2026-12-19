//! 文件作用：校验本机请求、分派公共业务并生成统一的 JSON 响应。
//! 所属模块：HTTP 第一版协议。正文只包含一条请求，端点凭证和会话令牌分别从请求头读取。
//! 依赖能力：Axum 路由与正文限长、Tokio 阻塞任务池、veil-service 公共业务适配。
//! 安全边界：先认证再读取业务正文，不回显反序列化错误、内部错误链或请求密码。

use crate::{RequestContext, events};
use axum::Extension;
use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::{MatchedPath, Request as HttpRequest, State},
    http::{HeaderValue, Method, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use std::{sync::Arc, time::Duration};
use subtle::ConstantTimeEq;
use veil_protocol::params::{
    CONTAINER_POLL, CreateContainer, OpenContainer, SESSION_CREATE, SESSION_HEADER, SESSION_OPEN,
    SESSION_UNPACK, TRANSFER_CONFLICTS, TRANSFER_PROGRESS, Unpack,
};
use veil_protocol::{EVENTS_PATH, MAX_REQUEST_BYTES, Response as Reply};
use veil_service::ServiceError;
use zeroize::Zeroizing;

/// 构造单个端点的业务和订阅路由。
/// 入参：session 是本次启动创建的端点上下文；返回值：可克隆的 Router。
/// 异常：路径均为编译期常量，路由重复注册会 panic。
/// 注意事项：鉴权中间件同时覆盖未知路径、方法错误与协议升级，不注册跨域放行规则。
pub(super) fn router(session: Arc<RequestContext>) -> Router {
    Router::new()
        .merge(crate::routes::router())
        .route(SESSION_OPEN, post(open_session))
        .route(SESSION_CREATE, post(create_session))
        .route(SESSION_UNPACK, post(unpack_session))
        .route(EVENTS_PATH, get(events::subscribe))
        .fallback(|request: HttpRequest| async {
            discard_body(request).await;
            error(StatusCode::NOT_FOUND, "NOT_FOUND", "接口不存在")
        })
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
    State(session): State<Arc<RequestContext>>,
    mut request: HttpRequest,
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
        let mut tokens = request.headers().get_all(SESSION_HEADER).iter();
        if let Some(value) = tokens.next() {
            let Ok(token) = value.to_str() else {
                return invalid_session(request).await;
            };
            if tokens.next().is_some()
                || matches!(
                    request.uri().path(),
                    SESSION_OPEN | SESSION_CREATE | SESSION_UNPACK
                )
            {
                return invalid_session(request).await;
            }
            // 只在前台请求进入时续期，早于读取正文、等待调度和业务执行。
            let foreground = request.method() == Method::POST
                && request
                    .extensions()
                    .get::<MatchedPath>()
                    .is_some_and(|path| {
                        !matches!(
                            path.as_str(),
                            CONTAINER_POLL | TRANSFER_PROGRESS | TRANSFER_CONFLICTS | EVENTS_PATH
                        )
                    });
            let selected = if foreground {
                session.pool.lookup_and_renew(token)
            } else {
                session.pool.lookup(token)
            };
            let Ok((service, operation)) = selected else {
                return invalid_session(request).await;
            };
            request.headers_mut().remove(SESSION_HEADER);
            let selected = Arc::new(RequestContext {
                service,
                operation,
                pool: session.pool.clone(),
                token: session.token.clone(),
                subscribers: session.subscribers.clone(),
            });
            request.extensions_mut().insert(selected);
            next.run(request).await
        } else {
            request.extensions_mut().insert(session);
            next.run(request).await
        }
    };
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// 普通与终端操作共享一个许可；只有终端错误允许带本地化所需的路径参数。
#[derive(Clone, Copy)]
pub(crate) enum Mode {
    Regular,
    Command,
    Concurrent,
}
pub(crate) type Outcome = Result<Response, ServiceError>;

/// 创建具名处理函数的 POST 路由。先按目标类型解码，再竞争实例内的普通请求许可。
pub(crate) fn endpoint<A: serde::de::DeserializeOwned + Send + 'static>(
    mode: Mode,
    handler: fn(&veil_service::VeilService, A) -> Outcome,
) -> axum::routing::MethodRouter<Arc<RequestContext>> {
    post(
        move |Extension(session): Extension<Arc<RequestContext>>, request: HttpRequest| async move {
            let input = match decode::<A>(request).await {
                Ok(input) => input,
                Err(response) => return response,
            };
            dispatch(session, mode, move |service| handler(service, input)).await
        },
    )
}

/// 严格限制正文为一个 JSON 对象，禁止 Serde 将数组按字段顺序解释为结构体。
/// 所有业务路由使用相同的超时、大小上限和错误响应，正文副本析构时清零。
async fn decode<A: serde::de::DeserializeOwned>(request: HttpRequest) -> Result<A, Response> {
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
        return Err(error(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "JSON_REQUIRED",
            "请使用 application/json",
        ));
    }
    let body =
        match tokio::time::timeout(Duration::from_secs(10), read_body(request.into_body())).await {
            Ok(Ok(bytes)) => bytes,
            Ok(Err(response)) => return Err(response),
            Err(_) => {
                return Err(error(
                    StatusCode::REQUEST_TIMEOUT,
                    "REQUEST_TIMEOUT",
                    "读取请求超时",
                ));
            }
        };

    let invalid = || error(StatusCode::BAD_REQUEST, "INVALID_REQUEST", "请求格式无效");
    if body.iter().find(|byte| !byte.is_ascii_whitespace()) != Some(&b'{') {
        return Err(invalid());
    }
    serde_json::from_slice(&body).map_err(|_| invalid())
}

/// 许可移交阻塞线程，在实际工作退出后释放。客户端断线不能提前让出写入许可。
async fn dispatch(
    session: Arc<RequestContext>,
    mode: Mode,
    work: impl FnOnce(&veil_service::VeilService) -> Outcome + Send + 'static,
) -> Response {
    let permit = match mode {
        Mode::Concurrent => None,
        _ => match Arc::clone(&session.operation).try_acquire_owned() {
            Ok(permit) => Some(permit),
            Err(_) => return error(StatusCode::CONFLICT, "BUSY", "当前操作尚未结束"),
        },
    };
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        work(&session.service).unwrap_or_else(|cause| {
            // 校验请求头到工作线程实际借用会话之间，令牌也可能到期。
            if matches!(cause, ServiceError::NotOpen) && session.service.session_ended() {
                invalid_session_response()
            } else {
                service_error(cause, matches!(mode, Mode::Command))
            }
        })
    })
    .await
    .unwrap_or_else(|_| internal_error())
}

/// 按协议上限收集正文，不依赖客户端声明的 Content-Length。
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
pub(crate) fn service_error(cause: ServiceError, is_command: bool) -> Response {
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

// 已完成端点认证，消费受限的请求体，避免带正文的客户端只收到 TCP reset。
async fn discard_body(request: HttpRequest) {
    let _ = tokio::time::timeout(Duration::from_secs(1), read_body(request.into_body())).await;
}

async fn invalid_session(request: HttpRequest) -> Response {
    discard_body(request).await;
    invalid_session_response()
}

fn invalid_session_response() -> Response {
    let mut response = error(StatusCode::UNAUTHORIZED, "INVALID_SESSION", "容器会话无效");
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

async fn open_session(
    State(session): State<Arc<RequestContext>>,
    request: HttpRequest,
) -> Response {
    let input = match decode::<OpenContainer>(request).await {
        Ok(v) => v,
        Err(e) => return e,
    };
    issue_session(move || session.pool.open(input.path, input.password.into_string())).await
}

async fn create_session(
    State(session): State<Arc<RequestContext>>,
    request: HttpRequest,
) -> Response {
    let input = match decode::<CreateContainer>(request).await {
        Ok(v) => v,
        Err(e) => return e,
    };
    issue_session(move || {
        session
            .pool
            .create(input.space, input.name, input.password.into_string())
    })
    .await
}

async fn unpack_session(
    State(session): State<Arc<RequestContext>>,
    request: HttpRequest,
) -> Response {
    let input = match decode::<Unpack>(request).await {
        Ok(v) => v,
        Err(e) => return e,
    };
    // 还原期间进度与取消使用端点的任务槽，许可随阻塞工作一起释放。
    let Ok(permit) = session.operation.clone().try_acquire_owned() else {
        return error(StatusCode::CONFLICT, "BUSY", "当前操作尚未结束");
    };
    issue_session(move || {
        let _permit = permit;
        session
            .pool
            .unpack(input.path, input.space, input.password.into_string())
    })
    .await
}

async fn issue_session(
    work: impl FnOnce() -> Result<(Zeroizing<String>, veil_service::ContainerView), ServiceError>
    + Send
    + 'static,
) -> Response {
    tokio::task::spawn_blocking(move || match work() {
        Ok((token, container)) => Json(Reply::Ok {
            data: serde_json::json!({"token":token.as_str(),"container":container}),
            unstable: false,
        })
        .into_response(),
        Err(e) => service_error(e, false),
    })
    .await
    .unwrap_or_else(|_| internal_error())
}
