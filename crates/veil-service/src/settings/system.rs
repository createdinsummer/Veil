//! 按展示白名单读取系统设置，其他键拒绝访问。

use crate::storage::app::AppStore;
use crate::{ServiceError, VeilService};
use crate::{error::Result, storage::invalid};

/// 仅返回允许展示的系统设置，拒绝未知键及内部字段。
pub fn execute(
    service: &VeilService,
    key: &str,
) -> std::result::Result<serde_json::Value, ServiceError> {
    service.run("GetSystemSetting", || {
        Ok(AppStore::global()?.system_setting_view(key)?)
    })
}

impl AppStore {
    /// 功能：向设置页提供允许公开的系统配置，避免暴露任意内部键。
    /// 入参：self: &AppStore；key: &str 仅接受 device_id 或 default_space_id。
    /// 返回值：Ok(Value)，已保存 JSON 原值，缺失为 JSON null。
    /// 异常：其他键返回 InvalidFormat；查询或 JSON 解析失败传播 VeilError。
    /// 注意事项：不初始化缺失默认引用，也不重新验证设备 UUID 或空间存在性；业务核验由对应专用入口完成。
    pub fn system_setting_view(&self, key: &str) -> Result<serde_json::Value> {
        // 白名单：目前只对外暴露设备身份与默认空间。
        if !matches!(key, "device_id" | "default_space_id") {
            return Err(invalid("未知系统设置"));
        }

        Ok(self.system(key)?.unwrap_or(serde_json::Value::Null))
    }
}

#[cfg(test)]
#[path = "../../tests/unit/settings/system_tests.rs"]
mod tests;
