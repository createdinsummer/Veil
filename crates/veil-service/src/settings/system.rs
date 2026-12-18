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
mod tests {
    use super::*;
    /// 功能：验证系统设置视图只放行白名单键（device_id/default_space_id），未知键报错。
    /// 入参：无；测试自行构造空间、设置或路径样本。
    /// 返回值：无；所有断言通过即场景验证成功。
    /// 异常：准备数据或调用失败、断言不符时 panic，使测试失败。
    /// 注意事项：用于验证本场景边界，不代表其他设置或路径形状也被接受。
    #[test]
    fn system_setting_view_only_exposes_whitelisted_keys() {
        let directory = tempfile::tempdir().unwrap();
        let mut store = AppStore::open(directory.path()).unwrap();
        let default_space = store.default_space().unwrap();
        let device = store.system_setting_view("device_id").unwrap();
        assert!(veil_core::metadata::is_uuid_v4(device.as_str().unwrap()));
        assert_eq!(
            store
                .system_setting_view("default_space_id")
                .unwrap()
                .as_str(),
            Some(default_space.id.as_str())
        );
        assert!(store.system_setting_view("unknown_key").is_err());
    }
}
