//! 仅兼容 /v1/call 的 command 标签，直接适配到各功能的具名入口。

use crate::{
    ServiceError, VeilService, container, file, link, package,
    session::{Plan, invalid_plan},
    settings,
    workflow::{CreateOptions, UnpackOptions},
};
use serde_json::Value;
use veil_protocol::command::{Command, ContainerTask};
use zeroize::Zeroizing;

/// 将已筛选的公开视图转换为命令载荷，编码失败时不附带原始数据。
fn view(value: impl serde::Serialize) -> Result<Value, ServiceError> {
    serde_json::to_value(value).map_err(|_| ServiceError::UnexpectedResponse)
}

impl VeilService {
    pub(super) fn command(&self, command: Command) -> Result<Value, ServiceError> {
        match command {
            Command::PrepareContainer { selector } => {
                view(container::resolve::prepare(self, &selector)?)
            }
            Command::PrepareCreate {
                target,
                link_output,
                work_name,
                work_root,
                dedicated,
                portable,
            } => view(container::create::prepare(
                self,
                CreateOptions {
                    target: &target,
                    link_output: link_output.as_deref(),
                    work_name: work_name.as_deref(),
                    work_root: work_root.as_deref(),
                    dedicated,
                    portable,
                },
            )?),
            Command::PreparePack { selector, output } => {
                view(package::pack::prepare(self, &selector, output.as_deref())?)
            }
            Command::PrepareUnpack {
                package_path,
                name,
                work_name,
                link_output,
            } => view(package::unpack::prepare(
                self,
                UnpackOptions {
                    package_path: &package_path,
                    name: name.as_deref(),
                    work_name: work_name.as_deref(),
                    link_output: link_output.as_deref(),
                },
            )?),
            Command::PrepareLink { target, output } => {
                view(link::create::prepare(self, &target, output.as_deref())?)
            }
            Command::Commit { id, password } => {
                let password = password.map(Zeroizing::new);
                let required = || {
                    password
                        .as_deref()
                        .map(String::as_str)
                        .ok_or(ServiceError::InvalidInput("缺少口令"))
                };
                match self.take_plan(&id, |_| true)? {
                    Plan::Create(p) => view(container::create::commit_plan(self, p, required()?)?),
                    Plan::Pack(p) => view(package::pack::commit_plan(self, p, required()?)?),
                    Plan::Unpack(p) => view(package::unpack::commit_plan(self, p, required()?)?),
                    Plan::Link(p) if password.is_none() => {
                        view(link::create::commit_plan(self, p)?)
                    }
                    _ => Err(invalid_plan()),
                }
            }
            Command::Operate { id, password, task } => {
                let pw = Zeroizing::new(password);
                match task {
                    ContainerTask::Info {} => view(container::info::execute(self, &id, &pw)?),
                    ContainerTask::Metadata {} => {
                        view(container::metadata::execute(self, &id, &pw)?)
                    }
                    ContainerTask::List {} => view(file::list::execute(self, &id, &pw)?),
                    ContainerTask::PathKind { path } => {
                        view(file::exists::execute(self, &id, &pw, &path)?)
                    }
                    ContainerTask::Remove { path } => {
                        view(file::delete::mapped(self, &id, &pw, &path)?)
                    }
                    ContainerTask::Move { from, to } => {
                        view(file::r#move::execute(self, &id, &pw, &from, &to)?)
                    }
                    ContainerTask::ChangePassword { new, full } => {
                        view(container::change_password::execute(
                            self,
                            &id,
                            &pw,
                            &Zeroizing::new(new),
                            full,
                        )?)
                    }
                    ContainerTask::Import {
                        source,
                        destination,
                    } => view(file::import::mapped(
                        self,
                        &id,
                        &pw,
                        &source,
                        destination.as_deref(),
                    )?),
                    ContainerTask::Export { name, destination } => {
                        view(file::export::mapped(self, &id, &pw, &name, &destination)?)
                    }
                }
            }
            Command::ResolveContainer { selector } => {
                container::resolve::execute(self, &selector)?;
                Ok(Value::Null)
            }
            Command::RegisterContainer {
                directory,
                password,
            } => view(container::register::execute(
                self,
                &directory,
                &Zeroizing::new(password),
            )?),
            Command::ValidatePassword { password } => view(container::validate_password::execute(
                self,
                &Zeroizing::new(password),
            )?),
            Command::ConfigSummary {} => view(settings::summary::execute(self)?),
            Command::ConfigPath {} => view(settings::path::execute(self)?),
            Command::EffectiveHintLevel { override_value } => {
                view(settings::hint_level::get(self, override_value.as_deref())?)
            }
            Command::ShouldShowHint {
                kind,
                override_value,
            } => view(settings::should_show_hint::execute(
                self,
                kind,
                override_value.as_deref(),
            )?),
            Command::SetHintLevel { level } => view(settings::hint_level::set(self, &level)?),
        }
    }
}
