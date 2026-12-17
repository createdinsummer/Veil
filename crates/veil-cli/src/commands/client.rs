//! 文件作用：通过本机回环 HTTP 调用 Veil，统一处理响应、进度与冲突。
//! 所属模块：CLI 传输适配。同步终端保留提问及提示职责，不在此层打开容器数据库。
//! 依赖能力：内嵌服务提供随机端口和实例凭证，Hyper 直连该端口，不查询代理、不跟随重定向。
//! 生命周期：同一个 Client 完成准备与提交。退出时释放监听端点和未消费的计划。

use super::add::{ConflictPolicy, ImportDecision, decide_conflict};
use crate::error::{CommandError, ErrorCode, Result};
use http_body_util::{BodyExt, Full};
use hyper::{body::Bytes, client::conn::http1};
use hyper_util::rt::TokioIo;
use serde::de::DeserializeOwned;
use std::{path::Path, time::Duration};
use tokio::{
    net::TcpStream,
    runtime::{Builder, Runtime},
};
use veil_core::{error::VeilError, progress::Snapshot};
use veil_protocol::{
    CALL_PATH, Request, Response, SessionImportAction, SessionImportResolution, command::*,
};
use zeroize::{Zeroize, Zeroizing};

/// 一个命令上下文。服务事件循环与客户端独立，终端阻塞等待输入不妨碍服务响应取消。
pub(super) struct Client {
    server: veil_http::Server,
    runtime: Runtime,
}

/// 传输失败不得将含口令的 JSON、认证头或响应正文附到 CLI 的错误日志。
fn transport_error(_: impl std::fmt::Display) -> CommandError {
    VeilError::WorkError("本机服务通信失败或响应格式无效".into()).into()
}

/// 编码请求并尽早清理终端从 SecretString 复制出来的临时口令。
/// 入参：request 为本次命令或控制请求；返回值：发送完毕后清零的 JSON 缓冲。
/// 异常：编码失败仍清理已取得的口令；注意事项：不保证系统套接字及依赖库的副本清零。
fn encode(mut request: Request) -> Result<Zeroizing<Vec<u8>>> {
    let encoded = serde_json::to_vec(&request);
    if let Request::Command { command } = &mut request {
        match command {
            Command::Operate { password, task, .. } => {
                password.zeroize();
                if let ContainerTask::ChangePassword { new, .. } = task {
                    new.zeroize();
                }
            }
            Command::Commit {
                password: Some(password),
                ..
            }
            | Command::RegisterContainer { password, .. }
            | Command::ValidatePassword { password } => password.zeroize(),
            _ => {}
        }
    }
    encoded.map(Zeroizing::new).map_err(transport_error)
}

impl Client {
    /// 启动绑定到回环地址的独立实例。初始化失败直接返回，不回退到其他进程的端口。
    pub(super) fn new() -> Result<Self> {
        Ok(Self {
            server: veil_http::Server::start()?,
            runtime: Builder::new_current_thread().enable_all().build()?,
        })
    }

    /// 排他创建本机日志导出文件，终端只接收完成状态。
    pub(super) fn export_logs(&self, destination: std::path::PathBuf) -> Result<()> {
        self.runtime
            .block_on(self.call(Request::ExportLogs { destination }))
    }

    /// 在同步命令入口等待一条动作的最终结果；流式任务另由 transfer 同时驱动控制请求。
    pub(super) fn command<T: DeserializeOwned>(&self, command: Command) -> Result<T> {
        self.runtime
            .block_on(self.call(Request::Command { command }))
    }

    /// 用独立连接发送一条请求，长任务与冲突控制互不占用连接。
    /// 入参：request 为公共协议请求；T 为成功载荷类型，空值使用 ()。
    /// 返回值：已解码的展示数据；异常：连接、序列化及业务失败映射为终端错误。
    /// 注意事项：断线时写入结果可能已提交，禁止自动重试。自有请求缓冲释放时清零。
    async fn call<T: DeserializeOwned>(&self, request: Request) -> Result<T> {
        let address = self.server.address();
        let body = encode(request)?;
        let mut credential =
            hyper::header::HeaderValue::from_str(&format!("Bearer {}", self.server.token()))
                .map_err(transport_error)?;
        credential.set_sensitive(true);
        let message = hyper::Request::post(CALL_PATH)
            .header("host", address.to_string())
            .header("authorization", credential)
            .header("content-type", "application/json")
            .body(Full::new(Bytes::from_owner(body)))
            .map_err(transport_error)?;
        let socket = TcpStream::connect(address).await?;
        let (mut sender, connection) = http1::handshake(TokioIo::new(socket))
            .await
            .map_err(transport_error)?;
        tokio::spawn(async move {
            let _ = connection.await;
        });
        let response = sender
            .send_request(message)
            .await
            .map_err(transport_error)?;
        let bytes = response
            .into_body()
            .collect()
            .await
            .map_err(transport_error)?
            .to_bytes();
        match serde_json::from_slice::<Response<T>>(&bytes).map_err(transport_error)? {
            Response::Ok { data, .. } => Ok(data),
            Response::Error {
                code,
                message,
                path,
            } => Err(command_error(&code, message, path)),
        }
    }

    /// 轮询当前进度和一批待决冲突，沿用终端的逐项选择和“后续全部”策略。
    /// 入参：import 指明冲突队列；policy 保存调用方当前的默认选择。
    /// 返回值：无待决项或整批已提交为成功；异常：交互失败、明确中止或令牌过期均上抛。
    /// 注意事项：对已展示的同一批只提交一次。用户放弃时由外层请求取消，不能提交部分选择。
    async fn control(&self, import: bool, policy: &mut ConflictPolicy) -> Result<()> {
        let snapshot: Snapshot = self.call(Request::TransferProgress {}).await?;
        super::transfer::progress(snapshot);
        let poll = if import {
            Request::PollImportConflicts {}
        } else {
            Request::PollExportConflicts {}
        };
        let Some(ConflictBatch { id, conflicts, .. }) =
            self.call::<Option<ConflictBatch>>(poll).await?
        else {
            return Ok(());
        };
        let mut resolutions = Vec::with_capacity(conflicts.len());
        for conflict in conflicts {
            let action = match decide_conflict(&conflict, policy)? {
                ImportDecision::Skip => SessionImportAction::Skip,
                ImportDecision::Overwrite => SessionImportAction::Overwrite,
                ImportDecision::Error => {
                    return Err(VeilError::FileAlreadyExists(conflict.target).into());
                }
            };
            resolutions.push(SessionImportResolution {
                target: conflict.target,
                action,
            });
        }
        self.call(if import {
            Request::ResolveImportConflicts { id, resolutions }
        } else {
            Request::ResolveExportConflicts { id, resolutions }
        })
        .await
    }
}

/// 已完成定位的客户端；仅持服务生成的令牌和展示字段，shell 多轮交互复用同一次定位。
pub struct CliContainer {
    client: Client,
    container: ContainerView,
}

/// 按名称、标识、链接或目录定位容器，使用服务返回的恢复路径显示一次提示。
/// 入参：input 为原始选择器；返回值：绑定当前实例的客户端；异常：定位或连接失败上抛。
/// 注意事项：未解锁时不读取密钥；服务返回的目录只作展示，不作为后续操作的身份凭据。
pub fn resolve_veil(input: &str) -> Result<CliContainer> {
    let client = Client::new()?;
    let container: ContainerView = client.command(Command::PrepareContainer {
        selector: input.into(),
    })?;
    if let Some(path) = container.recovered_link.as_deref() {
        crate::hints::show_link_recovery_hint(path);
    }
    Ok(CliContainer { client, container })
}

impl CliContainer {
    /// 返回定位时的展示名称。
    pub fn name(&self) -> &str {
        &self.container.name
    }
    /// 返回 info 使用的容器目录快照。
    pub fn directory(&self) -> &Path {
        &self.container.directory
    }

    /// 每个动作携带同一定位令牌和本次输入的口令，不在客户端缓存解锁结果。
    fn operation(&self, password: &str, task: ContainerTask) -> Command {
        Command::Operate {
            id: self.container.id.clone(),
            password: password.into(),
            task,
        }
    }

    /// 读取容器统计与文件展示摘要，不获取原始密钥。
    pub(super) fn info(&self, password: &str) -> Result<InfoView> {
        self.client
            .command(self.operation(password, ContainerTask::Info {}))
    }
    /// 取得目录树和交互终端需要的只读信息。
    pub(super) fn read_meta(&self, password: &str) -> Result<MetadataView> {
        self.client
            .command(self.operation(password, ContainerTask::Metadata {}))
    }
    /// 列出文件摘要，排序与时间格式化留在终端。
    pub(super) fn list_files(&self, password: &str) -> Result<Vec<FileSummary>> {
        self.client
            .command(self.operation(password, ContainerTask::List {}))
    }
    /// 查询规范化后的逻辑路径类型。
    pub(super) fn path_kind(&self, path: &str, password: &str) -> Result<ContainerPathKind> {
        self.client
            .command(self.operation(password, ContainerTask::PathKind { path: path.into() }))
    }
    /// 删除并返回实际命中的节点类型。
    pub(super) fn remove_path(&self, path: &str, password: &str) -> Result<RemovedPathKind> {
        self.client
            .command(self.operation(password, ContainerTask::Remove { path: path.into() }))
    }
    /// 返回移动后的最终路径，避免在客户端重复推导目标名称。
    pub(super) fn move_path(
        &self,
        from: &str,
        to: &str,
        password: &str,
    ) -> Result<(MovedPathKind, String)> {
        self.client.command(self.operation(
            password,
            ContainerTask::Move {
                from: from.into(),
                to: to.into(),
            },
        ))
    }
    /// 变更口令，full 指示是否轮换数据密钥。
    pub(super) fn change_password(&self, old: &str, new: &str, full: bool) -> Result<()> {
        self.client.command(self.operation(
            old,
            ContainerTask::ChangePassword {
                new: new.into(),
                full,
            },
        ))
    }

    /// 一次提交导入或导出，在等待结果期间用其他连接接收进度并处理冲突。
    /// 入参：password 为本次口令，task 只含源和目标路径，policy 为命令行冲突策略。
    /// 返回值：真实完成统计；异常：用户主动中止时优先保留决策原因。
    /// 注意事项：主请求固定在同一 Future，定时器触发不会再次提交；取消不回滚已完成文件。
    pub(super) fn transfer(
        &self,
        password: &str,
        task: ContainerTask,
        policy: &mut ConflictPolicy,
    ) -> Result<TransferResult> {
        let import = matches!(task, ContainerTask::Import { .. });
        let command = self.operation(password, task);
        self.client.runtime.block_on(async {
            let main = self.client.call(Request::Command { command });
            tokio::pin!(main);
            loop {
                tokio::select! {
                    result = &mut main => {
                        // 最后一次查询只用于刷新终端，不能把已完成的传输改判为失败。
                        if let Ok(snapshot) = self.client.call(Request::TransferProgress {}).await {
                            super::transfer::progress(snapshot);
                        }
                        return result;
                    }
                    _ = tokio::time::sleep(Duration::from_millis(50)) => {
                        if let Err(cause) = self.client.control(import, policy).await {
                            let _ = self.client.call::<bool>(Request::CancelTransfer {}).await;
                            return Err(cause);
                        }
                    }
                }
            }
        })
    }
}

/// 将协议固定错误码还原为原有终端分类，保留本地化、退出状态和服务已记录标记。
/// 入参：code 来自响应外层；message 是服务筛选后的可展示提示。
/// 返回值：CLI 错误；异常：未知分类使用通用工作错误，避免因服务新增分类而中断解码。
fn command_error(code: &str, message: String, path: Option<String>) -> CommandError {
    use ErrorCode::*;
    let kind = match code {
        "SOURCE_NOT_FOUND" => AddSourceNotFound,
        "NOT_FILE" => AddNotFile,
        "INVALID_DESTINATION" => AddInvalidDestination,
        "DIRECTORY_READ" => AddDirectoryReadFailed,
        "CONFLICTING_WORK_OPTIONS" => InitConflictingWorkOptions,
        "DEDICATED_REQUIRES_PATH" => InitDedicatedRequiresWorkPath,
        "PORTABLE_CONFLICTS_WORK" => InitPortableConflictsWork,
        "INVALID_LINK_NAME" => InitInvalidLinkName,
        "INVALID_NAME" => InitInvalidVeilName,
        "INVALID_LINK_EXTENSION" => InitInvalidLinkExtension,
        "LINK_EXISTS" => LinkOutputExists,
        "CONTAINER_EXISTS" => InitVeilExists,
        "DEDICATED_NOT_EMPTY" => InitDedicatedPathNotEmpty,
        "PACKAGE_NOT_FOUND" => UnpackVeilNotFound,
        "UNPACK_NAME_INVALID" => UnpackNameExtractFailed,
        "UNPACK_MISSING_ID" => UnpackMissingVeilId,
        "UNPACK_DIRECTORY_EXISTS" => UnpackDirectoryExists,
        "UNPACK_INVALID_LINK_EXTENSION" => UnpackInvalidLinkExtension,
        "LINK_MISSING_ID" => LinkMissingVeilId,
        "LINK_INVALID_EXTENSION" => LinkInvalidExtension,
        "PACK_OUTPUT_EXISTS" => PackOutputExists,
        "PASSWORD_EMPTY" => PasswordEmpty,
        "INVALID_HINT_LEVEL" => ConfigInvalidLevel,
        "CREATE_FAILED" => InitWorkCreateFailed,
        "LINK_REGISTRATION_FAILED" => InitLinkRegistrationFailed,
        "DATABASE" | "DATABASE_POOL" | "CONFIG_ERROR" => Config,
        "IO" | "COMMIT_UNCERTAIN" => Io,
        "FORMAT" => Format,
        "VEIL_NOT_FOUND" => VeilNotFound,
        "INVALID_FORMAT" => InvalidFormat,
        "SERIALIZATION_ERROR" => Serialization,
        "ENCRYPTION_ERROR" => Encryption,
        "DECRYPTION_ERROR" => Decryption,
        "KEY_DERIVATION_ERROR" => KeyDerivation,
        "FILE_NOT_FOUND" => FileNotFound,
        "FILE_ALREADY_EXISTS" => FileAlreadyExists,
        "VOLUME_UNAVAILABLE" => VolumeUnavailable,
        "VEIL_ID_CONFLICT" => VeilIdConflict,
        "VEIL_NAME_AMBIGUOUS" => VeilNameAmbiguous,
        _ => Work,
    };
    CommandError::coded(kind)
        .param("path", path.unwrap_or_default())
        .param("error", message)
        .already_reported()
}
