//! 读取用户偏好，保留 JSON 原始类型以及未设置时的默认值。

use super::set::validate_setting;
use crate::storage::app::AppStore;
use crate::{ServiceError, VeilService};
use crate::{
    error::Result,
    storage::{
        app::{
            DEFAULT_IMPORT_COMMIT_COUNT, DEFAULT_IMPORT_COMMIT_INTERVAL_SECONDS,
            DEFAULT_UNLOCK_CACHE_SECONDS, EXTERNAL_OPEN_DEFAULTS_SETTING,
            IMPORT_COMMIT_COUNT_SETTING, IMPORT_COMMIT_INTERVAL_SETTING, UNLOCK_CACHE_SETTING,
        },
        invalid,
    },
};

/// 已知键未设置时只返回默认值。未知键和损坏的已存值都返回错误。
pub fn execute(
    service: &VeilService,
    key: &str,
) -> std::result::Result<serde_json::Value, ServiceError> {
    service.run("GetUserSetting", || {
        Ok(AppStore::global()?.user_setting(key)?)
    })
}

impl AppStore {
    /// 功能：读取并校验一项用户偏好，对尚未设置的已知键提供默认值。
    /// 入参：self: &AppStore；key: &str 只接受 hint_level、layout、view_mode、免密秒数、导入间隔/数量与默认打开应用映射。
    /// 返回值：Ok(Value)，为保存值或该键缺省值；缺省值只返回，不写回 user_setting。
    /// 异常：未知键、保存值语法/类型/范围不符返回校验错误，数据库访问失败传播 VeilError。
    /// 注意事项：无记录与坏数据不同，坏数据不会静默回退；每次查询当前库，不缓存为进程全局偏好。
    pub fn user_setting(&self, key: &str) -> Result<serde_json::Value> {
        // 服务统一定义的默认值表：未知键直接报错，不做猜测。
        let default: serde_json::Value = match key {
            "hint_level" => "full".into(),
            "layout" => "grid".into(),
            "view_mode" => "type".into(),
            UNLOCK_CACHE_SETTING => serde_json::json!(DEFAULT_UNLOCK_CACHE_SECONDS),
            IMPORT_COMMIT_INTERVAL_SETTING => {
                serde_json::json!(DEFAULT_IMPORT_COMMIT_INTERVAL_SECONDS)
            }
            IMPORT_COMMIT_COUNT_SETTING => serde_json::json!(DEFAULT_IMPORT_COMMIT_COUNT),
            EXTERNAL_OPEN_DEFAULTS_SETTING => serde_json::json!({}),
            _ => return Err(invalid("未知用户设置")),
        };

        let value = self.read_preference(key)?.unwrap_or(default);
        validate_setting(key, &value)?;
        Ok(value)
    }
    /// 功能：为解锁会话确定内存中免密凭据的保留秒数。
    /// 入参：self: &AppStore，读取 unlock_cache_seconds 用户设置。
    /// 返回值：Ok(u64)，范围 0～86400，默认 3600，0 表示关闭免密保留。
    /// 异常：数据库、JSON 或值类型/范围校验失败传播 VeilError。
    /// 注意事项：只提供策略数值，不保存密码、不设置实际定时器，也不证明其他会话已应用该值。
    pub fn unlock_cache_seconds(&self) -> Result<u64> {
        let value = self.user_setting(UNLOCK_CACHE_SETTING)?;
        value.as_u64().ok_or_else(|| invalid("免密时长无效"))
    }
    /// 功能：提供导入监听攒批的时间阈值，供批量提交策略使用。
    /// 入参：self: &AppStore，读取 import_commit_interval_seconds。
    /// 返回值：Ok(u64)，1～60 秒，默认 1。
    /// 异常：存储读取或值校验失败传播 VeilError。
    /// 注意事项：是消息进入批次后的调度阈值，不是严格事务完成时限，也不会修改已启动监听器的策略。
    pub fn import_commit_interval_seconds(&self) -> Result<u64> {
        self.user_setting(IMPORT_COMMIT_INTERVAL_SETTING)?
            .as_u64()
            .ok_or_else(|| invalid("导入提交间隔无效"))
    }
    /// 功能：提供导入批量提交的累计文件条目阈值，减少逐条写事务。
    /// 入参：self: &AppStore，读取 import_commit_count。
    /// 返回值：Ok(usize)，1～100，默认 8。
    /// 异常：数据库、JSON、范围或转为 usize 失败传播 VeilError。
    /// 注意事项：数量由队列消息的业务权重表达，不必等于通道消息数；本方法不启动队列或立即提交。
    pub fn import_commit_count(&self) -> Result<usize> {
        self.user_setting(IMPORT_COMMIT_COUNT_SETTING)?
            .as_u64()
            .and_then(|value| usize::try_from(value).ok())
            .ok_or_else(|| invalid("导入提交数量无效"))
    }
}
