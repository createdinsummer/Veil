//! 文件作用：执行本机协议中依赖选择器、两阶段计划和终端偏好的命令。
//! 所属模块：VeilService 会话。服务端保留定位与计划，调用方只持令牌和展示字段。
//! 依赖能力：已有 ServiceRequest 执行业务；流式命令复用当前实例的冲突队列与进度。
//! 安全边界：禁止把持有数据密钥的 MetaData、口令或内部句柄直接序列化。

use super::{ServiceError, ServiceRequest as R, ServiceResponse as S, VeilService};
use crate::{
    ContainerOperation as Op, ContainerOperationResult as ResultData,
    command_transfer::Driver,
    commands::{ContainerHandle, PackPlan},
    link::LinkPlan,
    workflow::{CreateOptions, CreatePlan, UnpackOptions, UnpackPlan},
};
use serde_json::Value;
use veil_core::metadata::{FileEntry, MetaData};
use veil_protocol::command::*;
use zeroize::Zeroizing;

/// 一个服务对应一个准备位置。容器句柄允许 shell 连续读取，其他计划只能提交一次。
pub(super) enum Plan {
    Container(ContainerHandle),
    Create(CreatePlan),
    Pack(PackPlan),
    Unpack(UnpackPlan),
    Link(LinkPlan),
}

/// 将已筛选的公开视图转换为命令载荷，编码失败时不附带原始数据。
fn view(value: impl serde::Serialize) -> Result<Value, ServiceError> {
    serde_json::to_value(value).map_err(|_| ServiceError::UnexpectedResponse)
}

/// 提取文件展示信息；历史版本只需要数量，不发送密文位置、摘要和随机数。
fn files(entries: &[FileEntry]) -> Vec<FileSummary> {
    entries
        .iter()
        .map(|entry| FileSummary {
            original_name: entry.original_name.clone(),
            size: entry.size,
            encrypted_at: entry.encrypted_at.clone(),
            version: entry.version_history.len(),
        })
        .collect()
}

/// 只复制终端展示所需字段，原始元数据仍按核心库的规则析构。
fn metadata(meta: &MetaData) -> MetadataView {
    MetadataView {
        veil_id: meta.veil_id.clone(),
        veil_name: meta.veil_name.clone(),
        created_at: meta.created_at.clone(),
        files: files(&meta.files),
    }
}

impl VeilService {
    /// 执行一个命令动作；创建新计划成功后才替换旧计划。
    /// 入参：command 为已解码的选择器、计划请求、容器操作或设置动作。
    /// 返回值：供本机 JSON 响应使用的展示值；无结果时为 null。
    /// 异常：计划失效、口令缺失、操作不匹配及原有业务错误直接返回。
    /// 注意事项：提交前取走计划，提交失败也不得自动重试。执行文件操作时不持计划锁。
    pub(crate) fn command(&self, command: Command) -> Result<Value, ServiceError> {
        let invalid = || ServiceError::InvalidInput("准备令牌无效或已过期");
        let response = match command {
            Command::PrepareContainer { selector } => self.execute(R::PrepareContainer {
                selector: &selector,
            })?,
            Command::PrepareCreate {
                target,
                link_output,
                work_name,
                work_root,
                dedicated,
                portable,
            } => self.execute(R::PrepareCreate {
                options: CreateOptions {
                    target: &target,
                    link_output: link_output.as_deref(),
                    work_name: work_name.as_deref(),
                    work_root: work_root.as_deref(),
                    dedicated,
                    portable,
                },
            })?,
            Command::PreparePack { selector, output } => self.execute(R::PrepareContainerPack {
                selector: &selector,
                output: output.as_deref(),
            })?,
            Command::PrepareUnpack {
                package_path,
                name,
                work_name,
                link_output,
            } => self.execute(R::PrepareUnpack {
                options: UnpackOptions {
                    package_path: &package_path,
                    name: name.as_deref(),
                    work_name: work_name.as_deref(),
                    link_output: link_output.as_deref(),
                },
            })?,
            Command::PrepareLink { target, output } => self.execute(R::PrepareLink {
                target: &target,
                output: output.as_deref(),
            })?,
            Command::Commit { id, password } => {
                let password = password.map(Zeroizing::new);
                let mut slot = self.9.lock().map_err(|_| ServiceError::StateUnavailable)?;
                let (_, plan) = slot
                    .take_if(|(key, plan)| *key == id && !matches!(plan, Plan::Container(_)))
                    .ok_or_else(invalid)?;
                drop(slot);
                let required = || {
                    password
                        .as_deref()
                        .map(String::as_str)
                        .ok_or(ServiceError::InvalidInput("缺少口令"))
                };
                self.execute(match plan {
                    Plan::Create(plan) => R::CommitCreate {
                        plan,
                        password: required()?,
                    },
                    Plan::Pack(plan) => R::CommitContainerPack {
                        plan,
                        password: required()?,
                    },
                    Plan::Unpack(plan) => R::CommitUnpack {
                        plan,
                        password: required()?,
                    },
                    Plan::Link(plan) if password.is_none() => R::CommitLink { plan },
                    _ => return Err(invalid()),
                })?
            }
            Command::Operate { id, password, task } => {
                let password = Zeroizing::new(password);
                let handle = match self
                    .9
                    .lock()
                    .map_err(|_| ServiceError::StateUnavailable)?
                    .as_ref()
                {
                    Some((key, Plan::Container(handle))) if *key == id => handle.clone(),
                    _ => return Err(invalid()),
                };
                // 命令流式管线直接使用登记队列；补齐普通 execute 入口提供的诊断上下文。
                let transfer = match &task {
                    ContainerTask::Import { .. } => Some("StreamImport"),
                    ContainerTask::Export { .. } => Some("StreamExport"),
                    _ => None,
                };
                let _request = veil_core::logging::request_scope();
                let _secrets = veil_core::logging::sensitive_scope(&[password.as_str()]);
                let started = std::time::Instant::now();
                let result = self.operate_command(&handle, &password, task);
                if let (Some(operation), Err(error)) = (transfer, &result) {
                    self.record_failure(operation, true, started, error);
                }
                return result;
            }
            Command::ResolveContainer { selector } => self.execute(R::ResolveContainer {
                selector: &selector,
            })?,
            Command::RegisterContainer {
                directory,
                password,
            } => self.execute(R::RegisterContainer {
                directory: &directory,
                password: &Zeroizing::new(password),
            })?,
            Command::ValidatePassword { password } => self.execute(R::ValidateNewPassword {
                password: &Zeroizing::new(password),
            })?,
            Command::ConfigSummary {} => self.execute(R::ReadConfigSummary)?,
            Command::ConfigPath {} => self.execute(R::ConfigPath)?,
            Command::EffectiveHintLevel { override_value } => {
                self.execute(R::EffectiveHintLevel {
                    override_value: override_value.as_deref(),
                })?
            }
            Command::ShouldShowHint {
                kind,
                override_value,
            } => self.execute(R::ShouldShowHint {
                kind,
                override_value: override_value.as_deref(),
            })?,
            Command::SetHintLevel { level } => self.execute(R::SetHintLevel { level: &level })?,
        };
        let id = crate::storage::id();
        let (plan, data) = match response {
            S::ContainerPrepared(p) => {
                let data = view(ContainerView {
                    id: id.clone(),
                    name: p.name().into(),
                    directory: p.directory().into(),
                    recovered_link: p.recovered_link().map(Into::into),
                })?;
                (Plan::Container(p), data)
            }
            S::CreatePrepared(p) => {
                let data = view(CreateView {
                    id: id.clone(),
                    directory: p.directory().into(),
                    portable_mode: p.portable_mode(),
                })?;
                (Plan::Create(p), data)
            }
            S::UnpackPrepared(p) => (
                Plan::Unpack(p),
                view(PlanView {
                    id: id.clone(),
                    recovered_link: None,
                })?,
            ),
            S::ContainerPackPrepared(p) => {
                let data = view(PlanView {
                    id: id.clone(),
                    recovered_link: p.recovered_link().map(Into::into),
                })?;
                (Plan::Pack(p), data)
            }
            S::LinkPrepared(p) => {
                let data = view(PlanView {
                    id: id.clone(),
                    recovered_link: p.recovered_link().map(Into::into),
                })?;
                (Plan::Link(p), data)
            }
            S::Created(v) => return view(v),
            S::Unpacked(v) => return view(v),
            S::ContainerPacked(v) => return view(v),
            S::LinkCreated(v) | S::ConfigPath(v) => return view(v),
            S::ConfigSummary(v) => return view(v),
            S::EffectiveHintLevel(v) | S::HintLevelSet(v) => return view(v),
            S::ShowHint(v) => return view(v),
            S::Resolved(_) | S::PasswordValid | S::Done => return Ok(Value::Null),
            _ => return Err(ServiceError::UnexpectedResponse),
        };
        *self.9.lock().map_err(|_| ServiceError::StateUnavailable)? = Some((id, plan));
        Ok(data)
    }

    /// 在服务保存的定位结果上执行一次操作。
    /// 入参：container 为核对令牌后的句柄；password 仅在本次调用期间借用；task 为动作及路径。
    /// 返回值：文件摘要、路径操作结果或传输统计；异常：沿用对应管线的失败及取消语义。
    /// 注意事项：导入需保留 CLI 的目标重命名规则，导出需保留冲突确认；两者均不接收文件正文。
    fn operate_command(
        &self,
        container: &ContainerHandle,
        password: &str,
        mut task: ContainerTask,
    ) -> Result<Value, ServiceError> {
        let new_password;
        let operation = match &mut task {
            ContainerTask::Info {} => Op::ReadInfo { password },
            ContainerTask::Metadata {} => Op::ReadMetadata { password },
            ContainerTask::List {} => Op::ListFiles { password },
            ContainerTask::PathKind { path } => Op::PathKind { path, password },
            ContainerTask::Remove { path } => Op::RemovePath { path, password },
            ContainerTask::Move { from, to } => Op::MovePath { from, to, password },
            ContainerTask::ChangePassword { new, full } => {
                new_password = Zeroizing::new(std::mem::take(new));
                Op::ChangePassword {
                    old: password,
                    new: &new_password,
                    full: *full,
                }
            }
            ContainerTask::Import {
                source,
                destination,
            } => {
                return view(container.import_with(
                    source,
                    destination.as_deref(),
                    password,
                    Driver::Network {
                        progress: &self.1,
                        slot: &self.4,
                    },
                )?);
            }
            ContainerTask::Export { name, destination } => {
                return view(container.export_with(
                    name,
                    destination,
                    password,
                    Driver::Network {
                        progress: &self.1,
                        slot: &self.5,
                    },
                )?);
            }
        };
        let S::Operation(result) = self.execute(R::OperatePrepared {
            container,
            operation,
        })?
        else {
            return Err(ServiceError::UnexpectedResponse);
        };
        match result {
            ResultData::Info(v) => view(InfoView {
                metadata: metadata(&v.metadata),
                disk_usage: v.disk_usage,
                mime_distribution: v.mime_distribution,
            }),
            ResultData::Metadata(v) => view(metadata(&v)),
            ResultData::Files(v) => view(files(&v)),
            ResultData::PathKind(v) => view(v),
            ResultData::Removed(v) => view(v),
            ResultData::Moved(kind, path) => view((kind, path)),
            ResultData::Done => Ok(Value::Null),
            _ => Err(ServiceError::UnexpectedResponse),
        }
    }
}
