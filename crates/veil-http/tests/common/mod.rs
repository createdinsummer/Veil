//! 回环客户端。每次请求使用独立连接，始终核对禁止缓存响应头。
use serde_json::Value;
use std::{
    io::{Read, Write},
    net::TcpStream,
    time::Duration,
};
use veil_http::Server;
use veil_protocol::params::SESSION_HEADER;

pub struct Client {
    server: Server,
    pub session: Option<String>,
}

impl Client {
    pub fn start() -> Self {
        Self {
            server: Server::start().unwrap(),
            session: None,
        }
    }
}

impl std::ops::Deref for Client {
    type Target = Server;
    fn deref(&self) -> &Server {
        &self.server
    }
}

/// 连接测试服务并限制读写等待时间，避免协议退化时测试永久阻塞。
/// 入参：server 为已启动实例；返回值：阻塞 TCP 连接。
/// 异常：连接或设置超时失败即断言失败；注意事项：只连接测试分配的回环端口。
pub fn connect(server: &Server) -> TcpStream {
    let stream = TcpStream::connect(server.address()).unwrap();
    let timeout = Some(Duration::from_secs(20));
    stream.set_read_timeout(timeout).unwrap();
    stream.set_write_timeout(timeout).unwrap();
    stream
}

/// 用指定令牌建立真实事件订阅，复用普通回环请求的超时设置。
pub fn subscribe(server: &Server, token: &str) -> tungstenite::WebSocket<TcpStream> {
    use tungstenite::client::IntoClientRequest;
    let mut request = format!("ws://{}{}", server.address(), veil_protocol::EVENTS_PATH)
        .into_client_request()
        .unwrap();
    request.headers_mut().insert(
        "authorization",
        format!("Bearer {}", server.token()).parse().unwrap(),
    );
    request
        .headers_mut()
        .insert(SESSION_HEADER, token.parse().unwrap());
    tungstenite::client(request, connect(server)).unwrap().0
}

/// 只写出请求，保留连接供普通读回或模拟停服时仍未结束的调用。
/// 入参：server、route、headers、body 分别为实例、请求行前缀、附加头和原始正文。
/// 返回值：已写入完整请求的连接；异常：写入失败即测试失败；注意事项：正文按 UTF-8 字节计数。
pub fn submit(server: &Server, route: &str, headers: &str, body: &str) -> TcpStream {
    let mut stream = connect(server);
    write!(stream, "{route} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n{headers}Content-Length: {}\r\n\r\n{body}", server.address(), body.len()).unwrap();
    stream
}

/// 按原始 HTTP 报文发送请求，以便覆盖缺失凭证、非 JSON 及超长正文。
/// 入参：server 为目标实例；route 为方法与路径；headers 为额外请求头；body 为原始正文。
/// 返回值：状态码与 JSON 响应；异常：读写或解析失败使测试失败。
/// 注意事项：每条报文使用新连接，响应头必须禁止缓存；不在断言中输出请求凭证。
pub fn send(server: &Server, route: &str, headers: &str, body: &str) -> (u16, Value) {
    receive(submit(server, route, headers, body), route)
}

pub fn receive(mut stream: TcpStream, route: &str) -> (u16, Value) {
    let mut response = String::new();
    stream
        .read_to_string(&mut response)
        .unwrap_or_else(|e| panic!("{route} {e}"));
    let (head, data) = response.split_once("\r\n\r\n").unwrap();
    assert!(head.to_lowercase().contains("cache-control: no-store"));
    let status = head.split_whitespace().nth(1).unwrap().parse().unwrap();
    (status, serde_json::from_str(data).unwrap())
}

pub fn headers(server: &Client) -> String {
    let mut headers = format!(
        "Authorization: Bearer {}\r\nContent-Type: application/json\r\n",
        server.token()
    );
    if let Some(token) = &server.session {
        headers.push_str(&format!("{SESSION_HEADER}: {token}\r\n"));
    }
    headers
}
pub fn post(server: &Client, path: &str, body: Value) -> (u16, Value) {
    send(
        server,
        &format!("POST {path}"),
        &headers(server),
        &body.to_string(),
    )
}
pub fn data(server: &Client, path: &str, body: Value) -> Value {
    let (status, response) = post(server, path, body);
    assert_eq!(status, 200, "{path} {response}");
    assert_eq!(response["status"], "ok");
    assert!(response["unstable"].is_boolean());
    response.get("data").unwrap().clone()
}
