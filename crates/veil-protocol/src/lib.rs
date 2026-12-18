//! 文件作用：定义 Veil 本机协议第一版的请求、响应与进度通知格式。
//! 所属模块：跨客户端公共数据模型。不依赖服务端、套接字或 C ABI，可独立用于 Rust 客户端。
//! 版本约定：路径选择协议版本；独立路由只含参数，兼容请求保留 operation 标签，响应载荷保留业务字段。
//! 业务边界：只传递命令、路径与元数据。文件的读取、写入及临时目录生命周期由本机处理。

pub mod command;
pub mod params;
mod request;

pub use request::{Request, SessionImportAction, SessionImportResolution};
use serde::{Deserialize, Serialize};

/// 单条 JSON 请求的字节上限，原生入口和 HTTP 共用，不限制路径所指文件的大小。
pub const MAX_REQUEST_BYTES: usize = 1024 * 1024;
/// 业务调用入口，POST 一条 Request，最终返回一条 Response。
pub const CALL_PATH: &str = "/v1/call";
/// WebSocket 订阅入口，连接建立后先发当前进度，再发有变化的快照。
pub const EVENTS_PATH: &str = "/v1/events";

/// HTTP 业务响应。按 status 分支解码，不能用 data 是否为 null 判断成功。
/// T 由具体操作决定；客户端尚未选择业务模型时可用 serde_json::Value。
#[derive(Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Response<T> {
    /// 业务执行完成，包括没有附加载荷的操作。
    Ok {
        /// 原有的列表、容器视图、进度、决议结果、偏好值或 null。
        data: T,
        /// 单文件已导出但未取得稳定读取保证；不代表文件实际发生了变化。
        unstable: bool,
    },
    /// 协议校验失败或业务未完成，调用方按 code 分支处理。
    Error {
        /// 固定英文错误码，不包含路径、密码或输入正文。
        code: String,
        /// 面向用户的说明，禁止据此解析错误类型。
        message: String,
        /// 仅定位类命令的路径错误携带展示参数；不包含数据库错误链或请求正文。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
    },
}

/// 服务主动推送的通知。客户端仍从原 HTTP 调用获取最终业务结果。
#[derive(Serialize, Deserialize)]
#[serde(tag = "event", content = "data", rename_all = "snake_case")]
pub enum Event<T> {
    /// 当前传输进度的完整快照，允许合并相邻更新，无需重放历史事件。
    Progress(T),
}

/// 传输冲突必须指明所属队列，避免误用另一方向的令牌。
#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Import,
    Export,
}
