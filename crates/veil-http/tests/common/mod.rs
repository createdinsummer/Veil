//! 两种协议入口共用的回环客户端。每次请求使用独立连接，始终核对禁止缓存响应头。
use serde_json::Value;
use std::{
    io::{Read, Write},
    net::TcpStream,
    time::Duration,
};
use veil_http::Server;
use veil_protocol::CALL_PATH;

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
    let mut stream = submit(server, route, headers, body);
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    let (head, data) = response.split_once("\r\n\r\n").unwrap();
    assert!(head.to_lowercase().contains("cache-control: no-store"));
    let status = head.split_whitespace().nth(1).unwrap().parse().unwrap();
    (status, serde_json::from_str(data).unwrap())
}

/// 在真实回环连接上投递带凭证的 JSON 请求。
/// 入参：server 为本客户端服务；request 为测试请求对象；返回值：状态与完整响应。
/// 异常：请求失败由 send 中的断言定位；注意事项：保留失败载荷供调用方核对错误码。
pub fn call(server: &Server, request: Value) -> (u16, Value) {
    send(
        server,
        &format!("POST {CALL_PATH}"),
        &format!(
            "Authorization: Bearer {}\r\nContent-Type: application/json; charset=utf-8\r\n",
            server.token()
        ),
        &request.to_string(),
    )
}

/// 断言一次普通业务请求成功并提取数据字段。
/// 入参：server 与 request 同 call；返回值：响应 data，允许为 null。
/// 异常：状态码或结构不符即失败；注意事项：先检查字段存在，避免将缺失误判为空。
pub fn ok(server: &Server, request: Value) -> Value {
    let (status, response) = call(server, request);
    assert_eq!(status, 200, "{response}");
    assert_eq!(response["status"], "ok");
    assert!(response["unstable"].is_boolean());
    response.get("data").unwrap().clone()
}
