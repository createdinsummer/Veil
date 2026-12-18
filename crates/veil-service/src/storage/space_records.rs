//! 空间登记事务中的查询和关联记录清理。只操作调用方借入的事务，提交和目录操作归调用方。

use crate::error::VeilError;
use rusqlite::OptionalExtension;
/// 要求精确 ID、已绑定的绝对路径。调用者在空间排他锁内核对目录可用性。
pub(crate) fn bound_path(
    tx: &rusqlite::Transaction<'_>,
    identity: &str,
) -> Result<std::path::PathBuf, VeilError> {
    // 读取登记的目录路径：不存在则说明空间已被删。
    let stored_path: Option<String> = tx
        .query_row(
            "SELECT local_path FROM space_info WHERE id=?1",
            [identity],
            |row| row.get(0),
        )
        .optional()?
        .ok_or_else(|| VeilError::WorkError("空间不存在".into()))?;
    let stored_path = stored_path
        .map(std::path::PathBuf::from)
        .ok_or_else(|| VeilError::WorkError("空间目录不可用".into()))?;
    if !stored_path.is_absolute() {
        return Err(VeilError::WorkError("空间目录必须是绝对路径".into()));
    }

    Ok(stored_path)
}
/// 清除关联的默认引用、容器和本地缓存。失败时由调用方回滚整个登记事务。
pub(crate) fn clear(tx: &rusqlite::Transaction<'_>, space_ids: &[String]) -> Result<(), VeilError> {
    // 若默认空间引用在被删集合里，先清除默认空间设置（避免悬空引用）。
    let default_id: Option<String> = tx
        .query_row(
            "SELECT value_json FROM system_setting WHERE key='default_space_id'",
            [],
            |row| row.get(0),
        )
        .optional()?;
    let encoded_space_ids = space_ids
        .iter()
        .map(crate::storage::json)
        .collect::<Result<Vec<_>, _>>()?;
    if default_id
        .as_ref()
        .is_some_and(|default| encoded_space_ids.iter().any(|id| id == default))
    {
        tx.execute(
            "DELETE FROM system_setting WHERE key='default_space_id'",
            [],
        )?;
    }
    let space_ids_json = crate::storage::json(&space_ids)?;
    // 清最近访问与容器状态缓存（按空间下登记的容器）。
    tx.execute(
        "DELETE FROM local_record WHERE record_type IN ('recent_div','div_state') AND record_key IN (SELECT div_id FROM space_div WHERE space_id IN (SELECT value FROM json_each(?1)))",
        [&space_ids_json],
    )?;
    // 清链接缓存（按链接正文里的容器 ID 匹配）。
    tx.execute(
        "DELETE FROM local_record WHERE record_type='link_cache' AND json_extract(value_json,'$.link.veil.veil_id') IN (SELECT div_id FROM space_div WHERE space_id IN (SELECT value FROM json_each(?1)))",
        [&space_ids_json],
    )?;
    // 清目录访问授权记录。
    tx.execute(
        "DELETE FROM local_record WHERE record_type='space_access' AND record_key IN (SELECT value FROM json_each(?1))",
        [&space_ids_json],
    )?;
    // 清容器登记（space_div 只是本机视图，删除不影响容器库本身）。
    tx.execute(
        "DELETE FROM space_div WHERE space_id IN (SELECT value FROM json_each(?1))",
        [&space_ids_json],
    )?;
    // 清空间登记；影响行数为 0 说明空间不存在（并发删除兜底）。
    if tx.execute(
        "DELETE FROM space_info WHERE id IN (SELECT value FROM json_each(?1))",
        [&space_ids_json],
    )? == 0
    {
        return Err(VeilError::WorkError("空间不存在".into()));
    }

    Ok(())
}
/// 检查删除范围是否被本机保存的容器移动意图引用。
/// 入参：tx 为当前 rusqlite::Transaction；space_ids（&[String]）每项为待删空间 ID；root（&Path）为待删目录。
/// 返回值：任一 movement 的源/目标空间 ID 命中集合或路径位于 root 下返回 true，否则 false。
/// 异常：SQL 或记录 JSON 解析失败返回 VeilError。
/// 注意事项：不向执行者探活，也不校验意图是否过期；字段存在但为 null 或缺少匹配字段的记录不会单独使结果为 true。路径比较不做 canonicalize。
pub(crate) fn space_has_active_movement(
    tx: &rusqlite::Transaction<'_>,
    space_ids: &[String],
    root: &std::path::Path,
) -> Result<bool, VeilError> {
    let mut statement = tx.prepare(
        "SELECT value_json FROM local_record WHERE record_type='div_state' AND json_type(value_json,'$.movement') IS NOT NULL",
    )?;
    // states：所有带 movement 字段的容器状态 JSON 原文。
    let states = statement
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for raw in states {
        // 逐条解析移动意图：涉及被删空间 ID 或路径落入被删目录即视为活跃移动。
        let state: serde_json::Value = crate::storage::parse(&raw)?;
        let Some(movement) = state.get("movement") else {
            continue;
        };
        // references_space：移动的源/目标空间 ID 是否在被删集合中。
        let references_space = ["source_space_id", "target_space_id"]
            .into_iter()
            .filter_map(|key| movement.get(key).and_then(serde_json::Value::as_str))
            .any(|id| space_ids.iter().any(|space| space == id));
        // includes_path：移动的源/目标路径是否落在被删目录内。
        let includes_path = ["source", "destination"]
            .into_iter()
            .filter_map(|key| movement.get(key).and_then(serde_json::Value::as_str))
            .map(std::path::Path::new)
            .any(|path| path.starts_with(root));
        if references_space || includes_path {
            return Ok(true);
        }
    }
    Ok(false)
}
