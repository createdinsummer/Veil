    use super::*;
    use serde_json::json;

    /// 注释和尾逗号可被读取，字符串内部的注释符号不受影响。
    #[test]
    /// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
    /// 返回值：无；正常执行至末尾表示本场景通过。
    /// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
    /// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
    fn parses_comments_and_trailing_commas() {
        let value: Value = from_str(
            r#"// 文档说明
            {
                /* 地址中的 // 是字符串内容 */
                "url": "https://example.com/a/*b*/",
                "values": [1, 2,],
            }"#,
        )
        .unwrap();
        assert_eq!(value["url"], "https://example.com/a/*b*/");
        assert_eq!(value["values"], json!([1, 2]));
    }

    /// JSON5 扩展与损坏输入不会因解析器的宽松默认值而被接受。
    #[test]
    /// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
    /// 返回值：无；正常执行至末尾表示本场景通过。
    /// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
    /// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
    fn rejects_non_jsonc_syntax() {
        for content in [
            "{unquoted: 1}",
            "{\"key\": 'single'}",
            "{\"value\": 0x10}",
            "{\"value\": +1}",
            "{\"value\": .5}",
            "{\"a\": 1 \"b\": 2}",
            "{\"value\": 1} {}",
            "/* 未闭合注释",
        ] {
            assert!(from_str::<Value>(content).is_err(), "错误接受: {content}");
        }
    }

    /// 深层字段修改及数组追加保留注释，大整数不会丢失精度。
    #[test]
    /// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
    /// 返回值：无；正常执行至末尾表示本场景通过。
    /// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
    /// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
    fn updates_preserve_comments_and_integer_precision() {
        let previous = r#"// 配置说明
{
  "user_settings": {
    // 提示说明
    "hint_level": "full", /* 行尾说明 */
  },
  "links": [
    // 第一个链接
    {"path": "one", "size": 1},
  ],
}
"#;
        let expected = json!({
            "user_settings": {"hint_level": "off"},
            "links": [{"path": "one", "size": u64::MAX}, {"path": "two", "size": 2}],
        });
        let updated = update(previous, &expected).unwrap();
        for comment in [
            "// 配置说明",
            "// 提示说明",
            "/* 行尾说明 */",
            "// 第一个链接",
        ] {
            assert!(updated.contains(comment));
        }
        assert_eq!(from_str::<Value>(&updated).unwrap(), expected);
        assert_eq!(update(&updated, &expected).unwrap(), updated);
    }

    /// 删除字段和数组元素后仍能解析，保留字段的注释不受影响。
    #[test]
    /// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
    /// 返回值：无；正常执行至末尾表示本场景通过。
    /// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
    /// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
    fn removes_obsolete_values_without_corrupting_document() {
        let previous = r#"{
  // 保留字段
  "keep": [1, /* 多余元素 */ 2, 3,],
  "remove": {"old": true},
}"#;
        let expected = json!({"keep": [false], "new": null});
        let updated = update(previous, &expected).unwrap();
        assert!(updated.contains("// 保留字段"));
        assert_eq!(from_str::<Value>(&updated).unwrap(), expected);
    }

    /// 保存失败时不会覆盖损坏的原文件，也不会静默重置为默认配置。
    #[test]
    /// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
    /// 返回值：无；正常执行至末尾表示本场景通过。
    /// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
    /// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
    fn save_leaves_invalid_file_untouched() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("config.jsonc");
        let original = "{\"user_settings\": ";
        fs::write(&path, original).unwrap();
        assert!(save(&path, &json!({"user_settings": {}})).is_err());
        assert_eq!(fs::read_to_string(path).unwrap(), original);
    }
