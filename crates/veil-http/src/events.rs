//! 文件作用：以 WebSocket 文本帧推送同一服务实例的进度变化。
//! 所属模块：本机协议的只读通知通道。业务指令、冲突决议和取消仍通过 HTTP 提交。
//! 依赖能力：Axum 协议升级、Tokio 定时采样及 VeilService 共享快照。

use crate::{RequestContext, api::error};
use axum::{
    extract::{
        Extension,
        ws::{Message, WebSocket, WebSocketUpgrade, rejection::WebSocketUpgradeRejection},
    },
    http::StatusCode,
    response::Response,
};
use std::{sync::Arc, time::Duration};
use veil_protocol::Event;

/// 升级已通过公共凭证校验的 GET 请求。
/// 入参：session 提供订阅配额与进度源；upgrade 为框架校验后的握手结果。
/// 返回值：成功为 101；非法握手返回 400，订阅已满返回 429。
/// 异常：升级后断连只回收该订阅，不影响原业务请求。
/// 注意事项：通知连接不接收业务正文，对入站帧和整条消息都设置小上限。
pub(super) async fn subscribe(
    Extension(session): Extension<Arc<RequestContext>>,
    upgrade: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Response {
    let Ok(upgrade) = upgrade else {
        return error(
            StatusCode::BAD_REQUEST,
            "INVALID_UPGRADE",
            "需要 WebSocket 连接",
        );
    };
    let Ok(permit) = Arc::clone(&session.subscribers).try_acquire_owned() else {
        return error(
            StatusCode::TOO_MANY_REQUESTS,
            "TOO_MANY_SUBSCRIBERS",
            "订阅数量已达上限",
        );
    };
    upgrade
        .max_frame_size(1024)
        .max_message_size(1024)
        .on_upgrade(move |socket| async move {
            let _permit = permit;
            publish(socket, session).await;
        })
}

/// 首帧发送当前快照，随后按原生客户端的轮询间隔合并推送变化。
/// 入参：socket 为单个订阅；session 为订阅所属的客户端实例。
/// 返回值：断开后返回 ()；异常：编码、读写或写入超时只结束本订阅。
/// 注意事项：不缓存历史；短任务可能跳过中间状态，最终结果以 HTTP 响应为准。
async fn publish(mut socket: WebSocket, session: Arc<RequestContext>) {
    let mut ticks = tokio::time::interval(Duration::from_millis(150));
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut last = String::new();
    loop {
        tokio::select! {
            incoming = socket.recv() => match incoming {
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
                _ => break,
            },
            _ = ticks.tick() => {
                if session.service.session_ended() {
                    let _ = socket.send(Message::Close(None)).await;
                    break;
                }
                let event = Event::Progress(session.service.transfer_progress());
                let Ok(text) = serde_json::to_string(&event) else { break };
                if text == last { continue; }
                last.clone_from(&text);
                let send = socket.send(Message::Text(text.into()));
                if !matches!(tokio::time::timeout(Duration::from_secs(5), send).await, Ok(Ok(()))) {
                    break;
                }
            }
        }
    }
}
