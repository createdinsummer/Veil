//! 进度阶段词汇：任务生命周期各阶段的唯一命名定义。
//! 所属模块：跨层协议词汇表；进度机制见 crate::progress，本文件只定义词汇与固有判定。
//!
//! 阶段字符串是 Rust 服务层与 Swift/CLI 客户端之间的线缆协议，序列化名称
//! 由派生宏统一生成（snake_case，空闲态为空串），消费端不得重抄字面量。

/// 一次传输任务的进度阶段。
///
/// 业务定位：进度快照 phase 字段的类型化词汇；「哪些阶段算进行中/可取消/
/// 终态」的判定集中在本类型，各消费者引用方法而不是各自维护字符串集合。
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Default,
    serde::Serialize,
    serde::Deserialize,
    strum::AsRefStr,
    strum::IntoStaticStr,
)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum Phase {
    /// 空闲：尚未开始任何任务（快照默认值，线缆上为空串，保持历史格式）。
    #[default]
    #[serde(rename = "")]
    #[strum(serialize = "")]
    Idle,
    /// 准备：任务已开始，正在解析/扫描。
    Preparing,
    /// 处理：逐文件加密/解密推进中。
    Processing,
    /// 校验：密文认证或一致性核对。
    Verifying,
    /// 快照：正在创建数据库一致快照（打包前置）。
    Snapshot,
    /// 打包：写入 .veil 包。
    Packing,
    /// 解包：展开 .veil 包内容。
    Unpacking,
    /// 收尾：最终提交阶段，此后不再接受取消。
    Finalizing,
    /// 完成：任务正常结束（终态）。
    Completed,
    /// 失败：任务异常结束（终态）。
    Failed,
    /// 取消：任务因用户取消而结束（终态）。
    Cancelled,
}

impl Phase {
    /// 是否处于进行中（中间阶段）：任务尚未走到终态。
    /// 入参：self（&Phase）为待判定阶段。
    /// 返回值：true 表示任务仍在推进；空闲与终态返回 false。
    /// 异常：无。
    /// 注意事项：这是「进行中」的唯一定义；作用域异常收尾、进度槽占用判断等都应引用本方法。
    pub fn is_active(self) -> bool {
        matches!(
            self,
            Self::Preparing
                | Self::Processing
                | Self::Verifying
                | Self::Snapshot
                | Self::Packing
                | Self::Unpacking
                | Self::Finalizing
        )
    }

    /// 是否处于可接受取消请求的阶段（最终提交之前）。
    /// 入参：self（&Phase）为待判定阶段。
    /// 返回值：true 表示仍可安全中止；进入 Finalizing 后不再接受，避免提交半途被取消。
    /// 异常：无。
    /// 注意事项：阶段可取消不代表操作类型可取消，完整策略见 Progress::request_cancel。
    pub fn is_cancellable(self) -> bool {
        matches!(self, Self::Preparing | Self::Processing | Self::Verifying)
    }

    /// 是否为终态（完成/失败/取消）：任务已结束，进度不再变化。
    /// 入参：self（&Phase）为待判定阶段。
    /// 返回值：true 表示任务已结束。
    /// 异常：无。
    /// 注意事项：空闲不是终态；终态判断供 CLI 换行收尾等展示策略使用。
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
            assert_eq!(serde_json::to_string(&phase).unwrap(), format!("\"{wire}\""));
            assert_eq!(serde_json::from_str::<Phase>(&format!("\"{wire}\"")).unwrap(), phase);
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
}