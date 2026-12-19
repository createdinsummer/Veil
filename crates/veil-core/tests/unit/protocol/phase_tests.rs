use crate::protocol::*;

#[test]
/// 验证阶段的线缆字符串与历史格式逐字节一致（含空闲空串），客户端解码不受类型化影响。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：断言失败 panic 使测试失败，不作为生产错误返回。
/// 注意事项：本测试是线上格式的回归锁；修改序列化名称必须先评估各端消费者。
fn wire_strings_match_legacy_format() {
    let cases = [
        (Phase::Idle, ""),
        (Phase::Preparing, "preparing"),
        (Phase::Processing, "processing"),
        (Phase::Verifying, "verifying"),
        (Phase::Snapshot, "snapshot"),
        (Phase::Packing, "packing"),
        (Phase::Unpacking, "unpacking"),
        (Phase::Finalizing, "finalizing"),
        (Phase::Completed, "completed"),
        (Phase::Failed, "failed"),
        (Phase::Cancelled, "cancelled"),
    ];
    for (phase, wire) in cases {
        assert_eq!(<&'static str>::from(phase), wire);
        assert_eq!(
            serde_json::to_string(&phase).unwrap(),
            format!("\"{wire}\"")
        );
        assert_eq!(
            serde_json::from_str::<Phase>(&format!("\"{wire}\"")).unwrap(),
            phase
        );
    }
}

#[test]
/// 验证进行中/可取消/终态三组判定互不重叠且覆盖全部阶段。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：断言失败 panic 使测试失败，不作为生产错误返回。
/// 注意事项：可取消是进行中的真子集；终态与进行中互斥；空闲两者都不是。
fn phase_predicates_partition_lifecycle() {
    let all = [
        Phase::Idle,
        Phase::Preparing,
        Phase::Processing,
        Phase::Verifying,
        Phase::Snapshot,
        Phase::Packing,
        Phase::Unpacking,
        Phase::Finalizing,
        Phase::Completed,
        Phase::Failed,
        Phase::Cancelled,
    ];
    for phase in all {
        assert!(phase.is_active() || phase.is_terminal() || phase == Phase::Idle);
        assert!(!(phase.is_active() && phase.is_terminal()));
        assert!(!phase.is_cancellable() || phase.is_active());
    }
    assert!(!Phase::Idle.is_active());
    assert!(Phase::Finalizing.is_active());
    assert!(!Phase::Finalizing.is_cancellable());
}
