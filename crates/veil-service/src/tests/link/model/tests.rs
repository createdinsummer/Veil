use super::*;

#[test]
/// 验证链接缓存只保存稳定容器身份信息，并在 JSONC 更新时保留用户注释。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn link_contains_only_identity_and_preserves_comments() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("photos.veil-link");
    let mut link = VeilLink::new("veil-1234", "photos", "2020-01-02T03:04:05Z");
    link.save(&path).unwrap();
    let content = fs::read_to_string(&path).unwrap().replace(
        "\"veil_name\": \"photos\",",
        "/* 展示名称 */ \"veil_name\": \"photos\", // 名称说明",
    );
    fs::write(&path, content).unwrap();
    link.veil.veil_name = "new-photos".into();
    link.save(&path).unwrap();
    let content = fs::read_to_string(&path).unwrap();
    assert!(content.contains("/* 展示名称 */"));
    assert!(content.contains("// 名称说明"));
    let loaded = VeilLink::load(&path).unwrap();
    assert_eq!(loaded.veil.veil_name, "new-photos");
    assert_eq!(loaded.veil.created_at, "2020-01-02T03:04:05Z");
    let document = serde_json::to_value(loaded).unwrap();
    assert_eq!(document.as_object().unwrap().len(), 3);
    assert_eq!(document["veil"].as_object().unwrap().len(), 3);
}

#[test]
/// 验证身份字段无效时不写入或覆盖已有链接文件。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn invalid_identity_is_never_saved() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("invalid.veil-link");
    for id in ["", "../outside", "a/b", "a\\b", "."] {
        assert!(
            VeilLink::new(id, "photos", "2020-01-02T03:04:05Z")
                .save(&path)
                .is_err()
        );
        assert!(!path.exists());
    }
}
