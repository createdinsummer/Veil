use crate::protocol::*;

#[test]
/// 验证操作的线缆字符串与历史格式逐字节一致（含空闲空串），客户端解码不受类型化影响。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：断言失败 panic 使测试失败，不作为生产错误返回。
/// 注意事项：本测试是线上格式的回归锁；修改序列化名称必须先评估各端消费者。
fn wire_strings_match_legacy_format() {
    let cases = [
        (Operation::Idle, ""),
        (Operation::Import, "import"),
        (Operation::Export, "export"),
        (Operation::ImportPackage, "import_package"),
        (Operation::ExportPackage, "export_package"),
    ];
    for (operation, wire) in cases {
        assert_eq!(<&'static str>::from(operation), wire);
        assert_eq!(
            serde_json::to_string(&operation).unwrap(),
            format!("\"{wire}\"")
        );
        assert_eq!(
            serde_json::from_str::<Operation>(&format!("\"{wire}\"")).unwrap(),
            operation
        );
    }
}

#[test]
/// 验证传输与取消判定：空闲不算传输，只有文件导入/导出在类型上可取消。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：断言失败 panic 使测试失败，不作为生产错误返回。
/// 注意事项：可取消必为传输类；打包类是传输但不可取消。
fn operation_predicates_match_cancel_policy() {
    assert!(!Operation::Idle.is_transfer());
    assert!(!Operation::Idle.is_cancellable());
    for operation in [
        Operation::Import,
        Operation::Export,
        Operation::ImportPackage,
        Operation::ExportPackage,
    ] {
        assert!(operation.is_transfer());
        assert!(!operation.is_cancellable() || operation.is_transfer());
    }
    assert!(Operation::Import.is_cancellable());
    assert!(Operation::Export.is_cancellable());
    assert!(!Operation::ImportPackage.is_cancellable());
    assert!(!Operation::ExportPackage.is_cancellable());
}
