//! 读取或保存终端提示级别。运行时覆盖不改动持久偏好。

use crate::{ServiceError, VeilService};
use crate::{config::HintLevel, storage::app::AppStore};

/// 优先采用合法覆盖值，其余情况读取偏好并按默认级别回退。
pub fn get(
    service: &VeilService,
    override_value: Option<&str>,
) -> std::result::Result<HintLevel, ServiceError> {
    service.run("EffectiveHintLevel", || Ok(effective_level(override_value)))
}

/// 按规范文本保存级别，拒绝无效值，成功返回实际保存的枚举。
pub fn set(service: &VeilService, level: &str) -> std::result::Result<HintLevel, ServiceError> {
    service.run("SetHintLevel", || save(level, AppStore::global))
}

fn save(
    level: &str,
    open: impl FnOnce() -> crate::error::Result<AppStore>,
) -> Result<HintLevel, ServiceError> {
    let level = HintLevel::parse(level).ok_or(crate::workflow::WorkflowError::InvalidHintLevel)?;
    open()?.set_user_setting("hint_level", &serde_json::json!(level.as_str()))?;
    Ok(level)
}

/// 功能：合并本次命令覆盖值与用户设置，确定实际提示策略。
/// 入参：override_value: `Option<&str>` 为本次覆盖文本，按 HintLevel::parse 接受 full/brief/off 及大小写、首尾空白变体。
/// 返回值：HintLevel，有效覆盖值优先，其次本机 hint_level，所有路径无可用值时 Full。
/// 异常：不返回 Result；数据库或设置读取错误被忽略并进入默认回退。
/// 注意事项：非法覆盖文本不是报错，而是继续读设置；打开 AppStore 可能初始化本机库与默认空间。
pub(crate) fn effective_level(override_value: Option<&str>) -> HintLevel {
    override_value
        .and_then(HintLevel::parse)
        .or_else(|| {
            // 从 app.db 的用户设置读取 hint_level；任何一步失败都退回默认值。
            AppStore::global()
                .ok()?
                .user_setting("hint_level")
                .ok()?
                .as_str()
                .and_then(HintLevel::parse)
        })
        .unwrap_or(HintLevel::Full)
}
