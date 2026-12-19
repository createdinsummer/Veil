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
    Direction, Response, SessionImportAction, SessionImportResolution,
    command::{
        ConflictBatch, ContainerPathKind, ContainerView, FileSummary, InfoView, MetadataView,
        MovedPathKind, RemovedPathKind, TransferResult,
    },
    params::*,
};
use zeroize::Zeroizing;

/// 一个命令上下文。服务事件循环与客户端独立，终端阻塞等待输入不妨碍服务响应取消。
pub(super) struct Client {
    server: veil_http::Server,
    runtime: Runtime,
    session: Option<Zeroizing<String>>,
}

/// 传输失败不得将含口令的 JSON、认证头或响应正文附到 CLI 的错误日志。
fn transport_error(_: impl std::fmt::Display) -> CommandError {
    VeilError::WorkError("本机服务通信失败或响应格式无效".into()).into()
}

impl Client {
    /// 启动绑定到回环地址的独立实例。初始化失败直接返回，不回退到其他进程的端口。
    pub(super) fn new() -> Result<Self> {
        Ok(Self {
            server: veil_http::Server::start()?,
            session: None,
            runtime: Builder::new_current_thread().enable_all().build()?,
        })
    }

    /// 排他创建本机日志导出文件，终端只接收完成状态。
    pub(super) fn export_logs(&self, destination: std::path::PathBuf) -> Result<()> {
        self.runtime
            .block_on(self.call(DIAGNOSTICS_EXPORT_LOGS, ExportLogs { destination }))
    }

    /// 在同步命令入口等待一条动作的最终结果；流式任务另由 transfer 同时驱动控制请求。
    pub(super) fn command<T: DeserializeOwned>(
        &self,
        route: &'static str,
        params: impl serde::Serialize,
    ) -> Result<T> {
        self.runtime.block_on(self.call(route, params))
    }

    /// 用独立连接发送一条请求，长任务与冲突控制互不占用连接。
    /// 入参：route 为固定路径，params 仅含该接口参数；T 为成功载荷类型，空值使用 ()。
    /// 返回值：已解码的展示数据；异常：连接、序列化及业务失败映射为终端错误。
    /// 注意事项：断线时写入结果可能已提交，禁止自动重试。自有请求缓冲释放时清零。
    async fn call<T: DeserializeOwned>(
        &self,
        route: &'static str,
        params: impl serde::Serialize,
    ) -> Result<T> {
        let address = self.server.address();
        // 即使编码失败，参数中的 Password 也在离开作用域时清零。
        let body = Zeroizing::new(serde_json::to_vec(&params).map_err(transport_error)?);
        drop(params);
        let mut credential =
            hyper::header::HeaderValue::from_str(&format!("Bearer {}", self.server.token()))
                .map_err(transport_error)?;
        credential.set_sensitive(true);
        let mut request = hyper::Request::post(route)
            .header("host", address.to_string())
            .header("authorization", credential)
            .header("content-type", "application/json");
        if let Some(token) = &self.session {
            let mut value = hyper::header::HeaderValue::from_str(token).map_err(transport_error)?;
            value.set_sensitive(true);
            request = request.header(SESSION_HEADER, value);
        }
        let message = request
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
    /// 入参：direction 指明冲突队列；policy 保存调用方当前的默认选择。
    /// 返回值：无待决项或整批已提交为成功；异常：交互失败、明确中止或令牌过期均上抛。
    /// 注意事项：对已展示的同一批只提交一次。用户放弃时由外层请求取消，不能提交部分选择。
    async fn control(&self, direction: Direction, policy: &mut ConflictPolicy) -> Result<()> {
        let snapshot: Snapshot = self.call(TRANSFER_PROGRESS, Empty {}).await?;
        super::transfer::progress(&snapshot);
        let Some(ConflictBatch { id, conflicts, .. }) = self
            .call::<Option<ConflictBatch>>(TRANSFER_CONFLICTS, Conflicts { direction })
            .await?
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
        self.call(
            TRANSFER_RESOLVE_CONFLICTS,
            ResolveConflicts {
                direction,
                id,
                resolutions,
            },
        )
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
    let container: ContainerView = client.command(
        CONTAINER_RESOLVE_PREPARE,
        Selector {
            selector: input.into(),
        },
    )?;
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

    /// 交互命令只解锁一次。后续业务和传输控制共享同一令牌，退出时随端点一起释放。
    pub(super) fn open_session(mut self, password: &str) -> Result<Client> {
        #[derive(serde::Deserialize)]
        struct Opened {
            token: String,
        }
        let path = self
            .directory()
            .to_str()
            .ok_or_else(|| VeilError::WorkError("无法表示容器目录路径".into()))?;
        let opened: Opened = self.client.command(
            SESSION_OPEN,
            OpenContainer {
                path: path.into(),
                password: password.into(),
            },
        )?;
        self.client.session = Some(Zeroizing::new(opened.token));
        Ok(self.client)
    }

    /// 仅借用实例内的定位令牌，本次使用的口令随编码参数清零。
    fn credentials(&self, password: &str) -> Credentials {
        Credentials {
            id: self.container.id.clone(),
            password: password.into(),
        }
    }

    /// 读取容器统计与文件展示摘要，不获取原始密钥。
    pub(super) fn info(&self, password: &str) -> Result<InfoView> {
        self.client
            .command(CONTAINER_INFO, self.credentials(password))
    }
    /// 取得目录树所需的只读信息。
    pub(super) fn read_meta(&self, password: &str) -> Result<MetadataView> {
        self.client
            .command(CONTAINER_METADATA, self.credentials(password))
    }
    /// 列出文件摘要，排序与时间格式化留在终端。
    pub(super) fn list_files(&self, password: &str) -> Result<Vec<FileSummary>> {
        self.client.command(FILE_LIST, self.credentials(password))
    }
    /// 查询规范化后的逻辑路径类型。
    pub(super) fn path_kind(&self, path: &str, password: &str) -> Result<ContainerPathKind> {
        self.client.command(
            FILE_EXISTS,
            LogicalPath {
                id: self.container.id.clone(),
                password: password.into(),
                path: path.into(),
            },
        )
    }
    /// 删除并返回实际命中的节点类型，必须使用已定位容器的完整参数。
    pub(super) fn remove_path(&self, path: &str, password: &str) -> Result<RemovedPathKind> {
        self.client.command(
            FILE_DELETE,
            Delete::Mapped(LogicalPath {
                id: self.container.id.clone(),
                password: password.into(),
                path: path.into(),
            }),
        )
    }
    /// 返回实际目标路径，避免在客户端重复推导目标名称。
    pub(super) fn move_path(
        &self,
        from: &str,
        to: &str,
        password: &str,
    ) -> Result<(MovedPathKind, String)> {
        self.client.command(
            FILE_MOVE,
            MovePath {
                id: self.container.id.clone(),
                password: password.into(),
                from: from.into(),
                to: to.into(),
            },
        )
    }
    /// full 指示是否轮换数据密钥，新旧口令均在编码后清零。
    pub(super) fn change_password(&self, old: &str, new: &str, full: bool) -> Result<()> {
        self.client.command(
            CONTAINER_CHANGE_PASSWORD,
            ChangePassword {
                id: self.container.id.clone(),
                password: old.into(),
                new: new.into(),
                full,
            },
        )
    }

    /// 保留来源相对路径与用户给出的末尾分隔符，由服务解释目标。
    pub(super) fn import(
        &self,
        password: &str,
        source: &str,
        destination: Option<&str>,
        policy: &mut ConflictPolicy,
    ) -> Result<TransferResult> {
        self.client
            .transfer(
                FILE_IMPORT_MAPPED,
                ImportMapped {
                    id: self.container.id.clone(),
                    password: password.into(),
                    source: source.into(),
                    destination: destination.map(Into::into),
                },
                Direction::Import,
                policy,
            )
            .map(|(result, _)| result)
    }
    /// 使用导出方向的冲突队列，目标位置由服务复核。
    pub(super) fn export(
        &self,
        password: &str,
        name: &str,
        destination: &str,
        policy: &mut ConflictPolicy,
    ) -> Result<TransferResult> {
        self.client
            .transfer(
                FILE_EXPORT_MAPPED,
                ExportMapped {
                    id: self.container.id.clone(),
                    password: password.into(),
                    name: name.into(),
                    destination: destination.into(),
                },
                Direction::Export,
                policy,
            )
            .map(|(result, _)| result)
    }
}
impl Client {
    /// 主请求只提交一次。进度及决议使用其他连接，决定中止时先请求取消，再返回用户选择。
    pub(super) fn transfer<T: DeserializeOwned>(
        &self,
        route: &'static str,
        params: impl serde::Serialize,
        direction: Direction,
        policy: &mut ConflictPolicy,
    ) -> Result<(T, Option<Snapshot>)> {
        self.runtime.block_on(async {
            let main = self.call(route, params);
            tokio::pin!(main);
            loop {
                tokio::select! {
                    result = &mut main => {
                        // 最后一次查询只用于刷新终端，不能把已完成的传输改判为失败。
                        let progress = self.call::<Snapshot>(TRANSFER_PROGRESS, Empty {}).await.ok();
                        if let Some(snapshot) = &progress {
                            super::transfer::progress(snapshot);
                        }
                        return result.map(|value| (value, progress));
                    }
                    _ = tokio::time::sleep(Duration::from_millis(50)) => {
                        if let Err(cause) = self.control(direction, policy).await {
                            let _ = self.call::<bool>(TRANSFER_CANCEL,Empty{}).await;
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
        "INVALID_SESSION" => InvalidSession,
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
