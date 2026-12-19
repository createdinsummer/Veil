use super::*;
use crate::storage::app::DEFAULT_UNLOCK_CACHE_SECONDS;
use rusqlite::OptionalExtension;
/// 功能：验证导入合并间隔：默认 1 秒；写入 5 持久化；0 与 61 被拒绝。
/// 入参：无；测试自行构造空间、设置或路径样本。
/// 返回值：无；所有断言通过即场景验证成功。
/// 异常：准备数据或调用失败、断言不符时 panic，使测试失败。
/// 注意事项：用于验证本场景边界，不代表其他设置或路径形状也被接受。
#[test]
fn import_commit_interval_is_persistent_and_validated() {
    let directory = tempfile::tempdir().unwrap();
    let store = AppStore::open(directory.path()).unwrap();
    assert_eq!(store.import_commit_interval_seconds().unwrap(), 1);
    store
        .set_user_setting(IMPORT_COMMIT_INTERVAL_SETTING, &serde_json::json!(5))
        .unwrap();
    assert!(
        store
            .set_user_setting(IMPORT_COMMIT_INTERVAL_SETTING, &serde_json::json!(0))
            .is_err()
    );
    assert!(
        store
            .set_user_setting(IMPORT_COMMIT_INTERVAL_SETTING, &serde_json::json!(61))
            .is_err()
    );
    drop(store);
    assert_eq!(
        AppStore::open(directory.path())
            .unwrap()
            .import_commit_interval_seconds()
            .unwrap(),
        5
    );
}

/// 功能：验证导入合并数量：默认 8；边界 1/100 可写；0 与 101 被拒绝。
/// 入参：无；测试自行构造空间、设置或路径样本。
/// 返回值：无；所有断言通过即场景验证成功。
/// 异常：准备数据或调用失败、断言不符时 panic，使测试失败。
/// 注意事项：用于验证本场景边界，不代表其他设置或路径形状也被接受。
#[test]
fn import_commit_count_is_persistent_and_validated() {
    let directory = tempfile::tempdir().unwrap();
    let store = AppStore::open(directory.path()).unwrap();
    assert_eq!(store.import_commit_count().unwrap(), 8);
    for boundary in [1, 100] {
        store
            .set_user_setting(IMPORT_COMMIT_COUNT_SETTING, &serde_json::json!(boundary))
            .unwrap();
        assert_eq!(store.import_commit_count().unwrap(), boundary as usize);
    }
    store
        .set_user_setting(IMPORT_COMMIT_COUNT_SETTING, &serde_json::json!(37))
        .unwrap();
    for invalid in [0, 101] {
        assert!(
            store
                .set_user_setting(IMPORT_COMMIT_COUNT_SETTING, &serde_json::json!(invalid))
                .is_err()
        );
    }
    drop(store);
    assert_eq!(
        AppStore::open(directory.path())
            .unwrap()
            .import_commit_count()
            .unwrap(),
        37
    );
}

/// 功能：验证打开方式登记：未设置默认空对象；合法条目写入后持久化。
/// 入参：无；测试自行构造空间、设置或路径样本。
/// 返回值：无；所有断言通过即场景验证成功。
/// 异常：准备数据或调用失败、断言不符时 panic，使测试失败。
/// 注意事项：用于验证本场景边界，不代表其他设置或路径形状也被接受。
#[test]
fn external_open_defaults_are_persistent_and_default_to_empty() {
    let directory = tempfile::tempdir().unwrap();
    let store = AppStore::open(directory.path()).unwrap();
    assert_eq!(
        store.user_setting(EXTERNAL_OPEN_DEFAULTS_SETTING).unwrap(),
        serde_json::json!({})
    );
    let valid = serde_json::json!({
        "mp4": "com.apple.QuickTimePlayerX",
        "pdf": "com.apple.Preview",
        "7z": "com.7z.7z",
    });
    store
        .set_user_setting(EXTERNAL_OPEN_DEFAULTS_SETTING, &valid)
        .unwrap();
    assert_eq!(
        store.user_setting(EXTERNAL_OPEN_DEFAULTS_SETTING).unwrap(),
        valid
    );
    drop(store);
    assert_eq!(
        AppStore::open(directory.path())
            .unwrap()
            .user_setting(EXTERNAL_OPEN_DEFAULTS_SETTING)
            .unwrap(),
        valid
    );
}

/// 功能：验证打开方式登记：拒绝各种非法条目与超量条目。
/// 入参：无；测试自行构造空间、设置或路径样本。
/// 返回值：无；所有断言通过即场景验证成功。
/// 异常：准备数据或调用失败、断言不符时 panic，使测试失败。
/// 注意事项：用于验证本场景边界，不代表其他设置或路径形状也被接受。
#[test]
fn external_open_defaults_reject_invalid_entries() {
    let directory = tempfile::tempdir().unwrap();
    let store = AppStore::open(directory.path()).unwrap();
    for invalid in [
        serde_json::json!("com.apple.Preview"),
        serde_json::json!(["mp4"]),
        serde_json::json!({"MP4": "com.apple.QuickTimePlayerX"}),
        serde_json::json!({".mp4": "com.apple.QuickTimePlayerX"}),
        serde_json::json!({"mp4": ""}),
        serde_json::json!({"mp4": "QuickTime Player"}),
        serde_json::json!({"mp4": 7}),
        serde_json::json!({"abcdefghijklmnopq": "com.apple.Preview"}),
    ] {
        assert!(
            store
                .set_user_setting(EXTERNAL_OPEN_DEFAULTS_SETTING, &invalid)
                .is_err(),
            "应拒绝无效登记：{invalid}"
        );
    }
    let too_many: serde_json::Map<String, serde_json::Value> = (0..=MAX_EXTERNAL_OPEN_DEFAULTS)
        .map(|index| (format!("e{index}"), serde_json::json!("com.apple.Preview")))
        .collect();
    assert!(
        store
            .set_user_setting(
                EXTERNAL_OPEN_DEFAULTS_SETTING,
                &serde_json::Value::Object(too_many)
            )
            .is_err()
    );
}

/// 功能：验证免密时长：默认 3600 且不写回表；0/900 可写；负数、越界、小数、字符串被拒绝。
/// 入参：无；测试自行构造空间、设置或路径样本。
/// 返回值：无；所有断言通过即场景验证成功。
/// 异常：准备数据或调用失败、断言不符时 panic，使测试失败。
/// 注意事项：用于验证本场景边界，不代表其他设置或路径形状也被接受。
#[test]
fn unlock_cache_setting_defaults_and_validates() {
    let root = tempfile::TempDir::new().unwrap();
    let store = AppStore::open(root.path()).unwrap();
    assert_eq!(
        store.unlock_cache_seconds().unwrap(),
        DEFAULT_UNLOCK_CACHE_SECONDS
    );

    // 未设置时使用默认值，不把默认值写回设置表。
    store
        .conn
        .execute(
            "DELETE FROM user_setting WHERE key=?1",
            [UNLOCK_CACHE_SETTING],
        )
        .unwrap();
    drop(store);
    let store = AppStore::open(root.path()).unwrap();
    assert_eq!(store.unlock_cache_seconds().unwrap(), 3600);
    let stored: Option<String> = store
        .conn
        .query_row(
            "SELECT value_json FROM user_setting WHERE key=?1",
            [UNLOCK_CACHE_SETTING],
            |r| r.get(0),
        )
        .optional()
        .unwrap();
    assert_eq!(stored, None);

    assert!(
        store
            .set_user_setting(UNLOCK_CACHE_SETTING, &serde_json::json!(0))
            .is_ok()
    );
    assert_eq!(store.unlock_cache_seconds().unwrap(), 0);
    assert!(
        store
            .set_user_setting(UNLOCK_CACHE_SETTING, &serde_json::json!(900))
            .is_ok()
    );
    assert_eq!(store.unlock_cache_seconds().unwrap(), 900);
    for invalid_value in [
        serde_json::json!(-1),
        serde_json::json!(MAX_UNLOCK_CACHE_SECONDS + 1),
        serde_json::json!(1.5),
        serde_json::json!("3600"),
    ] {
        assert!(
            store
                .set_user_setting(UNLOCK_CACHE_SETTING, &invalid_value)
                .is_err()
        );
    }
}
