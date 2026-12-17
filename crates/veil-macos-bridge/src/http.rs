//! 文件作用：供 macOS / iOS 按需启动和停止内嵌的本机 HTTP 服务。
//! 所属模块：原生生命周期桥接。端点通过进程内调用交给 Swift，不写文件或日志。
//! 依赖能力：veil-http 管理监听、凭证与会话，VeilBuffer 沿用已有的清零释放约定。

use super::VeilBuffer;
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    ptr,
};
use veil_http::Server;

/// 启动一个只属于当前客户端的本机会话。
/// 入参：无；iOS 必须先调用 veil_configure_app_data_dir 配置沙盒目录。
/// 返回值：成功为不透明的服务指针；启动失败或可展开 panic 返回 null。
/// 异常：操作系统拒绝监听、缺少随机源或线程创建失败时不对外泄露系统详情。
/// 注意事项：每次调用创建独立会话，与 veil_client_new 的解锁状态互不共享；须配对停止。
#[unsafe(no_mangle)]
pub extern "C" fn veil_http_start() -> *mut Server {
    catch_unwind(|| {
        veil_core::logging::initialize();
        Server::start().map_or(ptr::null_mut(), |server| Box::into_raw(Box::new(server)))
    })
    .unwrap_or(ptr::null_mut())
}

/// 将服务地址和访问凭证一次性交给原生调用方。
/// 入参：server 为 veil_http_start 返回的有效句柄。
/// 返回值：成功 kind=0，JSON 含 address（含端口）与 token；失败 kind=1。
/// 异常：空指针、编码失败或捕获 panic 时返回固定提示。
/// 注意事项：复制后立即调用 veil_buffer_free；凭证不得写入日志、URL 或持久化存储。
///
/// # Safety
/// 非空 server 须由本库创建并在读取期间存活，严禁与 veil_http_stop 并发。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn veil_http_endpoint(server: *const Server) -> VeilBuffer {
    catch_unwind(AssertUnwindSafe(|| {
        let Some(server) = (unsafe { server.as_ref() }) else {
            return VeilBuffer::error("本机服务无效");
        };
        // 直接序列化借用值，避免先把凭证复制进中间 JSON 树。
        #[derive(serde::Serialize)]
        struct Endpoint<'a> {
            /// 仅含回环 IP 和端口，不含协议或路径。
            address: std::net::SocketAddr,
            /// HTTP 与 WebSocket 共用的本次启动凭证。
            token: &'a str,
        }
        let endpoint = Endpoint {
            address: server.address(),
            token: server.token(),
        };
        match serde_json::to_vec(&endpoint) {
            Ok(bytes) => VeilBuffer::new(bytes, 0),
            Err(_) => VeilBuffer::error("无法编码本机端点"),
        }
    }))
    .unwrap_or_else(|_| VeilBuffer::error("无法读取本机端点"))
}

/// 关闭监听、向在途传输请求协作取消并等待工作线程退出。
/// 入参：server 为原始服务指针；null 无操作。返回值：无。
/// 异常：捕获可展开 panic；悬空指针或重复释放属于未定义行为。
/// 注意事项：应在后台线程调用；返回前不可撤销文件授权或删除任务仍在使用的临时路径。
///
/// # Safety
/// 非空 server 必须是本库启动且尚未释放的句柄，仅可归还一次，不能与端点读取并发。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn veil_http_stop(server: *mut Server) {
    if !server.is_null() {
        let _ = catch_unwind(AssertUnwindSafe(|| drop(unsafe { Box::from_raw(server) })));
    }
}
