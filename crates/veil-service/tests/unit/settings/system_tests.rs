use crate::storage::app::AppStore;

/// 功能：验证系统设置视图只放行白名单键（device_id/default_space_id），未知键报错。
/// 入参：无；测试自行构造空间、设置或路径样本。
/// 返回值：无；所有断言通过即场景验证成功。
/// 异常：准备数据或调用失败、断言不符时 panic，使测试失败。
/// 注意事项：用于验证本场景边界，不代表其他设置或路径形状也被接受。
#[test]
fn system_setting_view_only_exposes_whitelisted_keys() {
    let directory = crate::tempdir();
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
