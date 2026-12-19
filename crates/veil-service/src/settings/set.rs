//! 按键校验 JSON 值并写入 app.db。免密与提交间隔使用秒，提交数量使用文件数。

use crate::storage::app::AppStore;
use crate::{ServiceError, VeilService};
use crate::{
    error::Result,
    storage::{
        app::{
            EXTERNAL_OPEN_DEFAULTS_SETTING, IMPORT_COMMIT_COUNT_SETTING,
            IMPORT_COMMIT_INTERVAL_SETTING, MAX_BUNDLE_ID_LENGTH, MAX_EXTENSION_LENGTH,
            MAX_EXTERNAL_OPEN_DEFAULTS, MAX_IMPORT_COMMIT_COUNT,
            MAX_IMPORT_COMMIT_INTERVAL_SECONDS, MAX_UNLOCK_CACHE_SECONDS, UNLOCK_CACHE_SETTING,
        },
        invalid,
    },
};

/// 校验通过后才更新指定键。单位和上限由下方的 validate_setting 统一校验。
pub fn execute(
    service: &VeilService,
    key: &str,
    value: &serde_json::Value,
) -> std::result::Result<(), ServiceError> {
    service.run("SetUserSetting", || {
        Ok(AppStore::global()?.set_user_setting(key, value)?)
    })
}

impl AppStore {
    /// 功能：校验用户偏好后保存或覆盖相同设置键的值和更新时间。
    /// 入参：self: &AppStore；key: &str 为已知键；value: &serde_json::Value 为该键允许的枚举、整数或应用映射。
    /// 返回值：校验、JSON 序列化及单条 upsert 成功后 Ok(())。
    /// 异常：未知键、值不合法、序列化或 SQL 失败传播 VeilError。
    /// 注意事项：写入不自动通知或重建已加载的界面/监听策略；调用方应显式重读，不能把保存成功当作所有任务已切换。
    pub fn set_user_setting(&self, key: &str, value: &serde_json::Value) -> Result<()> {
        // 保存前共用读取侧同一校验，避免把未知键、非法枚举或越界整数写成下一次无法解释的偏好。
        validate_setting(key, value)?;

        self.write_preference(key, value)
    }
}

/// 功能：集中限定本机可保存的偏好键及对应类型/范围，防止读写两侧解释不一致。
/// 入参：key: &str 为设置名；value: &Value 为候选 JSON 值。
/// 返回值：合法时 Ok(())；枚举键须取精确小写值，免密为 0～86400 整数，提交间隔 1～60，数量 1～100。
/// 异常：未知键、类型/范围不符或打开应用映射超过 200 项、扩展名/应用标识不合法时返回 InvalidFormat。
/// 注意事项：只验证内存候选，不写库；external_open_defaults 每项是“小写无点扩展名→bundle ID 字符串”，不验证应用真的安装。
pub(super) fn validate_setting(key: &str, value: &serde_json::Value) -> Result<()> {
    // 导入合并数量：必须是 1..=100 的整数。
    if key == IMPORT_COMMIT_COUNT_SETTING {
        if !value
            .as_u64()
            .is_some_and(|count| (1..=MAX_IMPORT_COMMIT_COUNT).contains(&count))
        {
            return Err(invalid("导入提交数量必须是 1 至 100 的整数"));
        }
        return Ok(());
    }
    // 导入合并间隔：必须是 1..=60 的整数秒。
    if key == IMPORT_COMMIT_INTERVAL_SETTING {
        if !value
            .as_u64()
            .is_some_and(|seconds| (1..=MAX_IMPORT_COMMIT_INTERVAL_SECONDS).contains(&seconds))
        {
            return Err(invalid("导入提交间隔必须是 1 至 60 的整数秒"));
        }
        return Ok(());
    }
    // 免密时长：0..=86400 秒（0 表示关闭）。
    if key == UNLOCK_CACHE_SETTING {
        if !value
            .as_u64()
            .is_some_and(|seconds| seconds <= MAX_UNLOCK_CACHE_SECONDS)
        {
            return Err(invalid("免密时长必须是 0 至 24 小时的整数秒"));
        }
        return Ok(());
    }
    // 打开方式登记：对象格式、条数上限，且每个扩展名/应用标识都要合法。
    if key == EXTERNAL_OPEN_DEFAULTS_SETTING {
        let entries = value
            .as_object()
            .ok_or_else(|| invalid("打开方式必须按扩展名登记"))?;
        if entries.len() > MAX_EXTERNAL_OPEN_DEFAULTS {
            return Err(invalid("打开方式条目过多"));
        }
        // 每项是一种扩展名及其默认应用标识；逐项验证键和值，防止合法对象外壳包住不可解释的条目。
        for (extension, bundle_id) in entries {
            if !valid_extension(extension) {
                return Err(invalid(
                    "扩展名只能包含小写字母和数字，长度 1 至 16，不含点号",
                ));
            }
            let bundle_id = bundle_id
                .as_str()
                .ok_or_else(|| invalid("应用标识必须是字符串"))?;
            if !valid_bundle_id(bundle_id) {
                return Err(invalid("应用标识格式无效"));
            }
        }
        return Ok(());
    }
    // 枚举型设置：白名单取值。
    let allowed: &[&str] = match key {
        "hint_level" => &["full", "brief", "off"],
        "layout" => &["grid", "list"],
        "view_mode" => &["type", "path"],
        _ => return Err(invalid("未知用户设置")),
    };
    if !value.as_str().is_some_and(|s| allowed.contains(&s)) {
        return Err(invalid("用户设置值无效"));
    }
    Ok(())
}

/// 功能：确认默认打开方式映射的键采用统一无点小写扩展名格式。
/// 入参：extension: &str 为待登记扩展名。
/// 返回值：1～16 字节且全为 ASCII 小写字母/数字时 true，其他 false。
/// 异常：只检查字符串，不返回错误。
/// 注意事项：不会转小写或去掉点，不确认此扩展名是否对应已支持媒体格式。
fn valid_extension(extension: &str) -> bool {
    (1..=MAX_EXTENSION_LENGTH).contains(&extension.len())
        && extension
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
}

/// 功能：限定默认打开应用标识的文本形状，拒绝非预期字符和过长值。
/// 入参：bundle_id: &str，为候选应用标识。
/// 返回值：1～255 字节、至少含一个点，且所有字节为 ASCII 字母数字/点/连字符/下划线时 true。
/// 异常：不访问系统或文件，不返回错误。
/// 注意事项：不是平台 bundle 标识完整语法验证，连续点、首尾点也未在此额外排除；不确认应用是否存在。
fn valid_bundle_id(bundle_id: &str) -> bool {
    (1..=MAX_BUNDLE_ID_LENGTH).contains(&bundle_id.len())
        && bundle_id.contains('.')
        && bundle_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
}

#[cfg(test)]
#[path = "../../tests/unit/settings/set_tests.rs"]
mod tests;
