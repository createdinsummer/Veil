//! 依据生效级别及本机已展示记录判断提示资格。

use crate::{ServiceError, VeilService};
use crate::{config::HintLevel, storage::app::AppStore};
pub use veil_protocol::command::HintKind;

/// 功能：按用户提示策略筛选一条场景是否有资格显示。
/// 入参：kind: HintKind 为初始化/打包/解包/链接恢复场景；level: HintLevel 为 Full、Brief、Off。
/// 返回值：Off 全 false，Full 全 true，Brief 仅 FirstUnpack 和 LinkRecovery 为 true。
/// 异常：纯枚举匹配，不返回错误。
/// 注意事项：不读取或修改“已展示”状态，true 仅表示策略允许，还需 should_show 决定一次性提示。
fn allowed(kind: HintKind, level: HintLevel) -> bool {
    match level {
        // off：全部关闭。
        HintLevel::Off => false,
        // brief：只放行关键安全场景（首次解包、链接恢复）。
        HintLevel::Brief => matches!(kind, HintKind::FirstUnpack | HintKind::LinkRecovery),
        // full：全部放行。
        HintLevel::Full => true,
    }
}

use super::hint_level::effective_level;
/// 一次性提示先登记后返回，失败时跳过显示。
pub fn execute(
    service: &VeilService,
    kind: HintKind,
    override_value: Option<&str>,
) -> std::result::Result<bool, ServiceError> {
    service.run("ShouldShowHint", || Ok(should_show(kind, override_value)))
}

/// 功能：决定此刻是否向用户显示提示，并为非链接场景预先登记已展示状态。
/// 入参：kind: HintKind 为触发场景；override_value: `Option<&str>` 为本次提示级别覆盖文本。
/// 返回值：策略拒绝为 false；LinkRecovery 每次策略允许即 true；其他场景仅 mark_hint 首次成功登记时为 true。
/// 异常：不向外返回数据库错误，打开库或标记失败都以 false 隐藏该提示。
/// 注意事项：这是带写入的判断，标记发生在调用方真正渲染之前；后续未显示也不会自动撤销，不应重复调用它只为读取状态。
pub(crate) fn should_show(kind: HintKind, override_value: Option<&str>) -> bool {
    // 提示级别不允许直接不展示。
    if !allowed(kind, effective_level(override_value)) {
        return false;
    }
    // 链接恢复提示每次触发都展示，不落一次性标记。
    if matches!(kind, HintKind::LinkRecovery) {
        return true;
    }
    // 其余提示映射到本机记录的一次性标记键；首次调用会写入标记并返回 true。
    let key = match kind {
        HintKind::FirstInit => "first_init",
        HintKind::FirstPack => "first_pack",
        HintKind::FirstUnpack => "first_unpack",
        // 上面已提前返回，此分支逻辑上不可达。
        HintKind::LinkRecovery => unreachable!(),
    };
    AppStore::global()
        .and_then(|mut s| s.mark_hint(key))
        .unwrap_or(false)
}
