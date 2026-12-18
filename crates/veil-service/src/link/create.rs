//! 准备并发布已登记容器的便携链接，禁止覆盖，缓存失败时需核对发布结果。

use super::{LINK_EXTENSION, VeilLink};
use crate::error::VeilError;
use crate::session::{Plan, invalid_plan};
use crate::{ServiceError, VeilService};
use std::fs;
use std::path::Path;
use std::path::PathBuf;
use veil_protocol::command::PlanView;

/// 校验输入并保存一次性计划。仅将展示字段和令牌交给客户端，准备失败保留旧计划。
pub fn prepare(
    service: &VeilService,
    target: &str,
    output: Option<&Path>,
) -> std::result::Result<PlanView, ServiceError> {
    service.run("PrepareLink", || {
        let plan = prepare_link(target, output)?;
        let id = crate::storage::id();
        let data = PlanView {
            id: id.clone(),
            recovered_link: plan.recovered_link().map(Into::into),
        };
        service.remember(id, Plan::Link(plan), data)
    })
}

/// 核对本实例的令牌和类型后取走计划。提交失败也不得重放，需先核对落盘状态。
pub fn commit(service: &VeilService, id: &str) -> std::result::Result<PathBuf, ServiceError> {
    let Plan::Link(plan) = service.take_plan(id, |p| matches!(p, Plan::Link(_)))? else {
        return Err(invalid_plan());
    };
    commit_plan(service, plan)
}

/// 执行已取出的计划，提交前重新检查目标状态。兼容入口复用相同的写入边界。
pub(crate) fn commit_plan(
    service: &VeilService,
    plan: LinkPlan,
) -> std::result::Result<PathBuf, ServiceError> {
    service.run("CommitLink", || Ok(commit_link(plan)?))
}

/// 已解析容器与输出路径，调用方不能修改计划内容。
///
/// 业务定位：链接创建的「准备阶段」产物。resolved 是解析出的容器身份与目录
/// （含该容器是否已有可复用的链接文件），output 是即将写入的链接文件位置；
/// 准备与提交两个阶段之间用户可能修改选择，但计划内容由服务层持有、外部只读。
pub struct LinkPlan {
    /// 解析出的容器：ID、展示名、实际目录，以及已有链接路径/是否需要恢复的标志。
    resolved: crate::config::ResolvedVeil,
    /// 链接文件将要写入的完整路径（.veil-link 后缀）。
    output: std::path::PathBuf,
}

impl LinkPlan {
    /// 功能：为用户提示计划解析过程中是否走过链接缓存恢复路径。
    /// 入参：self: &LinkPlan，为已经解析好容器和输出位置的计划。
    /// 返回值：resolved.recovered_link 为 true 时借用其 link_path，否则 None；标志为 true 但没有路径也返回 None。
    /// 异常：不读文件或数据库，不返回错误。
    /// 注意事项：只是计划中保存的历史信息，不重新检查链接是否存在，也不能证明恢复文件一定由本次调用创建。
    pub fn recovered_link(&self) -> Option<&Path> {
        if self.resolved.recovered_link {
            self.resolved.link_path.as_deref()
        } else {
            None
        }
    }
}

/// 功能：在准备和提交阶段拒绝缺少身份、扩展名不合规或会覆盖已有位置的链接计划。
/// 入参：plan: &LinkPlan，包含已解析容器快照及新输出路径。
/// 返回值：容器 ID 非空、输出最后扩展名精确为 veil-link 且 exists 为 false 时 Ok(())。
/// 异常：分别返回 LinkMissingId、LinkInvalidExtension 或 LinkExists。
/// 注意事项：不验证目标容器仍可用、不读取密码或最新名称；存在性检查不是原子占位，最终 save_new 仍须禁止覆盖。
fn check_link_plan(plan: &LinkPlan) -> Result<(), crate::workflow::WorkflowError> {
    use crate::workflow::WorkflowError;
    if plan.resolved.veil_id.is_empty() {
        return Err(WorkflowError::LinkMissingId);
    }
    if plan.output.extension().and_then(|ext| ext.to_str()) != Some(LINK_EXTENSION) {
        return Err(WorkflowError::LinkInvalidExtension(plan.output.clone()));
    }
    if plan.output.exists() {
        return Err(WorkflowError::LinkExists(plan.output.clone()));
    }
    Ok(())
}

/// 功能：将用户选择的容器和可选输出位置转成供后续提交使用的链接计划。
/// 入参：target: &str 为 AppConfig 支持的 ID、名称、目录或链接选择器；output: `Option<&Path>` 为新链接位置。
/// 返回值：Ok(LinkPlan)，含解析结果和通过基本校验的输出；缺省输出取当前目录下“容器展示名.veil-link”。
/// 异常：本机配置/容器解析失败经 WorkflowError 转换；ID、扩展名或已有目标检查失败返回对应链接错误。
/// 注意事项：解析可能恢复旧链接和刷新缓存，准备并非绝对无副作用；不能取得当前目录时退回相对的 .。
/// 默认文件名直接用解析出的展示名拼接，本函数不调用 safe_veil_name 清理；计划也不冻结容器和输出的后续变化。
pub(crate) fn prepare_link(
    target: &str,
    output: Option<&Path>,
) -> Result<LinkPlan, crate::workflow::WorkflowError> {
    // 加载本机配置，把选择器解析成容器（可能顺带恢复链接缓存）。
    let mut config = crate::config::AppConfig::load()?;
    let resolved = config.resolve_link_target(target)?;
    // 未指定输出时，链接落在当前目录并以容器展示名命名。
    let output = output.map(Path::to_path_buf).unwrap_or_else(|| {
        std::env::current_dir()
            .unwrap_or_else(|_| std::path::PathBuf::from("."))
            .join(format!("{}.veil-link", resolved.veil_name))
    });
    let plan = LinkPlan { resolved, output };
    check_link_plan(&plan)?;
    Ok(plan)
}

/// 功能：提交已准备的计划，创建链接入口并保存本机正文缓存。
/// 入参：plan: LinkPlan，按值消费先前准备的容器与输出位置。
/// 返回值：Ok(PathBuf) 为最终输出路径。
/// 异常：计划重新校验或 create_registered_link 的创建/缓存失败返回 WorkflowError。
/// 注意事项：重新校验只检查非空身份、扩展名和当前存在性，不重新解析容器的最新位置或名称；跨文件和数据库写入不保证整体回滚。
pub(crate) fn commit_link(
    plan: LinkPlan,
) -> Result<std::path::PathBuf, crate::workflow::WorkflowError> {
    check_link_plan(&plan)?;
    create_registered_link(&plan.resolved, &plan.output)?;
    Ok(plan.output)
}

/// 功能：为已经解析的容器复制已有链接或生成新链接，并将成功读取的正文写入本机缓存。
/// 入参：resolved: &ResolvedVeil 为调用方持有的容器信息；output: &Path 为尚不存在的新入口路径。
/// 返回值：文件创建和缓存流程均成功时 Ok(())。
/// 异常：目标已存在返回 WorkError；父目录、旧链接读取、新文件发布或缓存失败传播 VeilError。
/// 注意事项：此入口不校验输出扩展名；复用分支读取旧链接正文后直接复制，不重新对照 resolved.veil_id。
/// 复用分支缓存失败不会在这里删除新文件；新建分支的 register_link_at 也仅尽力补偿，发布后同步失败同样可能已有文件。
pub(crate) fn create_registered_link(
    resolved: &crate::config::ResolvedVeil,
    output: &Path,
) -> Result<(), VeilError> {
    // 覆盖已有链接文件会破坏其他入口，直接拒绝。
    if output.exists() {
        return Err(VeilError::WorkError("链接已存在".into()));
    }
    let mut config = crate::config::AppConfig::load()?;
    // 确保输出目录存在（链接可能放在尚未创建的目录里）。
    if let Some(parent) = output.parent() {
        fs::create_dir_all(parent)?;
    }
    // 容器已有链接文件：复制其内容（保持身份一致）到新位置并缓存；
    // 没有时按本机登记信息新建链接。
    if let Some(existing) = resolved.link_path.as_deref() {
        VeilLink::load(existing)?.save_new(output)?;
        config.cache_link(output)?;
    } else {
        config.register_link_at(
            &resolved.veil_id,
            &resolved.veil_name,
            &resolved.veil_dir,
            output,
        )?;
    }
    Ok(())
}
