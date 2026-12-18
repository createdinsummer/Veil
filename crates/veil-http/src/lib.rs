//! 文件作用：在应用进程内按需启动 Veil 本机 HTTP 服务，供同一客户端调用。
//! 所属模块：本机传输层。每次启动独占一份 VeilService、随机端口和访问凭证；
//! 同一实例的多个连接共享解锁状态、传输进度及冲突队列，不能分给不相干的客户端。
//! 核心清单：Server 管理监听线程与释放，api 处理鉴权和业务请求，events 推送进度。
//! 依赖能力：Tokio 驱动套接字，Hyper 解析 HTTP/1，Axum 处理路由和协议升级。
//! 文件内容留在本机文件系统，传输层只传递命令、路径、元数据与执行结果。

mod api;
mod events;
mod routes;

use hyper::server::conn::http1;
use hyper_util::{
    rt::{TokioIo, TokioTimer},
    service::TowerToHyperService,
};
use std::{
    io,
    net::{Ipv4Addr, SocketAddr},
    sync::Arc,
    thread::{self, JoinHandle},
    time::Duration,
};
use tokio::{
    net::TcpListener,
    runtime,
    sync::{Semaphore, oneshot},
};
use veil_service::VeilService;
use zeroize::Zeroizing;

/// 每个实例独立持有的服务状态。克隆 Arc 只延长同一份状态的生命周期。
struct Session {
    pool: Arc<veil_service::session::SessionPool<Arc<Semaphore>>>,
    /// 仅在本机调用方与服务端之间共享；不派生 Debug，不写入磁盘。
    token: Arc<Zeroizing<String>>,
    /// 同一客户端共用的容器、进度及冲突队列。
    service: VeilService,
    /// 每次只接受一个普通业务操作，独立保留控制通道，避免两个传输争用一个进度槽。
    operation: Arc<Semaphore>,
    /// 已升级的 WebSocket 脱离原 HTTP 连接任务，单独限制订阅数。
    subscribers: Arc<Semaphore>,
}

/// 本机端点的所有者。调用方保存此句柄，释放时停止接收请求并等待在途业务结束。
/// 凭证持有人能够以本进程权限操作文件与容器，禁止记录、广播或拼入 URL。
pub struct Server {
    /// 操作系统实际分配的回环地址与端口。
    address: SocketAddr,
    /// 本次启动专用的 32 字节随机数的十六进制表示。
    token: Arc<Zeroizing<String>>,
    /// 一次性停止信号，释放时取出并发送。
    stop: Option<oneshot::Sender<()>>,
    /// 监听线程所有权；仅由本句柄负责回收。
    worker: Option<JoinHandle<()>>,
}

impl Server {
    /// 创建隔离的客户端实例并绑定 127.0.0.1 的随机空闲端口。
    /// 入参：无；移动端须先完成应用数据目录配置。
    /// 返回值：已绑定的服务句柄，可立即读取地址和凭证；不自动解锁任何容器。
    /// 异常：随机源、套接字、事件循环或监听线程创建失败返回 io::Error。
    /// 注意事项：调用方负责通过可信的进程内接口交付凭证，端口号不能用于认证。
    pub fn start() -> io::Result<Self> {
        let mut secret = Zeroizing::new([0u8; 32]);
        getrandom::getrandom(&mut *secret).map_err(|_| io::Error::other("无法生成本机访问凭证"))?;
        let token = Arc::new(Zeroizing::new(hex::encode(&secret[..])));
        let runtime = runtime::Builder::new_current_thread()
            .enable_all()
            .max_blocking_threads(8)
            .build()?;
        // 先完成绑定再返回端点，避免先探测空端口、随后绑定时被其他进程占用。
        let socket = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let address = socket.local_addr()?;
        socket.set_nonblocking(true)?;
        let listener = {
            let _context = runtime.enter();
            TcpListener::from_std(socket)?
        };
        let pool = Arc::new(veil_service::session::SessionPool::new(|| {
            Arc::new(Semaphore::new(1))
        }));
        let session = Arc::new(Session {
            service: pool.client(),
            pool,
            token: Arc::clone(&token),

            operation: Arc::new(Semaphore::new(1)),
            subscribers: Arc::new(Semaphore::new(4)),
        });
        let (stop, stopped) = oneshot::channel();
        let worker = thread::Builder::new()
            .name("veil-http".into())
            .spawn(move || {
                runtime.block_on(serve(listener, Arc::clone(&session), stopped));
                // 单线程事件循环已退出，不能再提交新请求。阻塞任务可能刚入队还未登记
                // 进度，重复请求协作取消，防止停服后长任务一直等待已断开的冲突处理方。
                while session.operation.available_permits() == 0
                    || session
                        .pool
                        .any_context(|permit| permit.available_permits() == 0)
                {
                    session.service.cancel_transfer();
                    session.pool.cancel_all();
                    thread::sleep(Duration::from_millis(20));
                }
                // 销毁运行时会关闭连接并等待仍在执行的阻塞操作，之后再释放会话。
                drop(runtime);
                // 主动关闭兼容会话，其他令牌由会话池统一释放。
                let _ = veil_service::container::lock::execute(&session.service);
            })?;
        Ok(Self {
            address,
            token,
            stop: Some(stop),
            worker: Some(worker),
        })
    }

    /// 查询本实例绑定的地址，供客户端构造 HTTP 和 WebSocket URL。
    /// 入参：self 为存活句柄；返回值：SocketAddr 副本；异常：无。
    /// 注意事项：实例释放后端口可能被复用，禁止持久化地址供下次启动使用。
    pub fn address(&self) -> SocketAddr {
        self.address
    }

    /// 取得本实例的 Bearer 凭证正文，不含认证方案前缀。
    /// 入参：self 为存活句柄；返回值：借用的十六进制文本；异常：无。
    /// 注意事项：仅通过请求头传递；调用方复制的文本不会随服务端缓冲自动清零。
    pub fn token(&self) -> &str {
        &self.token
    }
}

impl Drop for Server {
    /// 停止监听并回收工作线程。
    /// 入参：self 为唯一服务句柄；返回值：无；异常：监听已停止或线程异常退出时忽略回收错误。
    /// 注意事项：同步等待，避免在界面主线程调用；协作取消不回滚已提交文件，也不强制打断打包。
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// 在当前线程接收本机连接，为每个连接单独驱动 HTTP 读写和可选的 WebSocket 升级。
/// 入参：listener 已绑定回环地址；session 为实例状态；stopped 为所有者释放信号。
/// 返回值：停止后返回 ()，随函数退出释放监听端口。
/// 异常：接收失败时短暂退避；单个请求头超时、断连或报文错误只结束该连接。
/// 注意事项：限制并发连接与请求头，业务执行时间不受读取超时限制；不记录含凭证的报文。
async fn serve(listener: TcpListener, session: Arc<Session>, mut stopped: oneshot::Receiver<()>) {
    let router = api::router(session);
    let connections = Arc::new(Semaphore::new(32));
    loop {
        let incoming = tokio::select! {
            biased;
            _ = &mut stopped => break,
            incoming = listener.accept() => incoming,
        };
        let Ok((socket, _)) = incoming else {
            tokio::time::sleep(Duration::from_millis(50)).await;
            continue;
        };
        let Ok(permit) = Arc::clone(&connections).try_acquire_owned() else {
            continue;
        };
        let handler = TowerToHyperService::new(router.clone());
        tokio::spawn(async move {
            let _permit = permit;
            let _ = http1::Builder::new()
                .timer(TokioTimer::new())
                .header_read_timeout(Duration::from_secs(10))
                .max_buf_size(32 * 1024)
                .serve_connection(TokioIo::new(socket), handler)
                .with_upgrades()
                .await;
        });
    }
}
