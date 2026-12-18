//! 旧 Rust 路径兼容导出。空间可用性检查由创建与还原共用。

pub use crate::container::{copy::move_container, delete::delete_container};
pub use crate::space::{
    delete::delete_space,
    delete_record::delete_space_record,
    list::{ContainerSummary, SpaceView},
};
use crate::{error::VeilError, storage::app::AppStore};

/// 确认创建或复制的目标空间能被唯一选中且当前有目录。
/// 入参：identity（&str）为精确匹配的空间 ID 或名称。
/// 返回值：恰好匹配一个且绑定路径 is_dir 为 true 时返回 Ok(())。
/// 异常：不存在、ID/名称合计多命中、未绑定或目录缺失返回 WorkError；查询错误传播。
/// 注意事项：ID 与名称并列匹配，没有 ID 优先规则；检查不加锁、不保证后续仍可用，也不测试写权限。
pub(crate) fn ensure_space_available(identity: &str) -> Result<(), VeilError> {
    let store = AppStore::global()?;
    // matches：按 ID 或名称过滤出的候选空间。
    let matches = store
        .spaces()?
        .into_iter()
        .filter(|space| space.id == identity || space.name == identity)
        .collect::<Vec<_>>();
    // 必须恰好命中一个；零个是空间不存在，多个是名称不唯一。
    if matches.len() != 1 {
        return Err(VeilError::WorkError("空间不存在或名称不唯一".into()));
    }
    let path = matches[0]
        .local_path
        .as_deref()
        .ok_or_else(|| VeilError::WorkError("空间目录不可用".into()))?;
    if !path.is_dir() {
        return Err(VeilError::WorkError(
            "空间当前不可用，请检查空间目录或重新挂载外置磁盘".into(),
        ));
    }
    Ok(())
}
