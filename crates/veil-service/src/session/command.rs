//! 当前实例的命令计划槽。定位结果可重复借用，单次计划在提交前原子取出，执行期间不持锁。

use super::{ServiceError, VeilService};
use crate::{
    commands::{ContainerHandle, PackPlan},
    link::LinkPlan,
    veil_ops::VeilManager,
    workflow::{CreatePlan, UnpackPlan},
};

/// 一个服务对应一个准备位置。容器句柄允许 shell 连续读取，其他计划只能提交一次。
pub(crate) enum Plan {
    Container(ContainerHandle),
    Create(CreatePlan),
    Pack(PackPlan),
    Unpack(UnpackPlan),
    Link(LinkPlan),
}

pub(crate) fn invalid_plan() -> ServiceError {
    ServiceError::InvalidInput("准备令牌无效或已过期")
}

impl VeilService {
    /// 视图构造失败时仍保留前一次成功准备的计划，避免签发无法传递的令牌。
    pub(crate) fn remember<T: serde::Serialize>(
        &self,
        id: String,
        plan: Plan,
        data: T,
    ) -> Result<T, ServiceError> {
        serde_json::to_writer(std::io::sink(), &data)
            .map_err(|_| ServiceError::UnexpectedResponse)?;
        *self
            .tasks
            .plan
            .lock()
            .map_err(|_| ServiceError::StateUnavailable)? = Some((id, plan));
        Ok(data)
    }
    /// 同时核对令牌和计划种类。错误种类不消费计划，已开始提交的计划不能重放。
    pub(crate) fn take_plan(
        &self,
        id: &str,
        accept: fn(&Plan) -> bool,
    ) -> Result<Plan, ServiceError> {
        self.tasks
            .plan
            .lock()
            .map_err(|_| ServiceError::StateUnavailable)?
            .take_if(|(key, p)| key == id && !matches!(p, Plan::Container(_)) && accept(p))
            .map(|(_, p)| p)
            .ok_or_else(invalid_plan)
    }
    /// 克隆轻量定位信息，不把密码和密钥写入计划槽。
    pub(crate) fn handle(&self, id: &str) -> Result<ContainerHandle, ServiceError> {
        match self
            .tasks
            .plan
            .lock()
            .map_err(|_| ServiceError::StateUnavailable)?
            .as_ref()
        {
            Some((key, Plan::Container(handle))) if key == id => Ok(handle.clone()),
            _ => Err(invalid_plan()),
        }
    }
    /// 普通定位操作在空间、容器共享锁内执行。流式传输按原规则使用管线的租约。
    pub(crate) fn with_container<T>(
        &self,
        id: &str,
        password: &str,
        work: impl FnOnce(&VeilManager) -> Result<T, ServiceError>,
    ) -> Result<T, ServiceError> {
        let handle = self.handle(id)?;
        self.run("OperatePrepared", || {
            veil_core::logging::remember_sensitive(password);
            let _locks = crate::session::space_lock_for_container(handle.id())?;
            work(&handle.manager())
        })
    }
}
