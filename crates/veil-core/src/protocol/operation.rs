//! 传输操作词汇：进度槽操作类型的唯一命名定义。
//! 所属模块：跨层协议词汇表；「哪个请求算哪种传输」的政策分类留在 veil-service，
//! 本文件只定义线缆词汇与操作类型的固有判定。
//!
//! 操作字符串是 Rust 服务层与 Swift/CLI 客户端之间的线缆协议，序列化名称
//! 由派生宏统一生成（snake_case，空闲态为空串），消费端不得重抄字面量。

/// 进度槽上的传输操作类型。
///
/// 业务定位：进度快照 operation 字段的类型化词汇；「哪些操作算传输、哪些
/// 可取消」的判定集中在本类型，各消费者引用方法而不是各自维护字符串集合。
///
/// `pub enum` 声明一个公开枚举。每个变体只有名字，可以用 `Operation::Import` 这样的写法取值。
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
// Serde 在 JSON 编解码时使用小写下划线命名，例如 ImportPackage 对应 "import_package"。
#[serde(rename_all = "snake_case")]
// Strum 为 as_ref() 和转成 &'static str 的实现使用同样的命名规则。
#[strum(serialize_all = "snake_case")]
pub enum Operation {
    /// 空闲：尚未开始任何任务（快照默认值，线缆上为空串，保持历史格式）。
    // 配合 derive(Default)，让 Operation::default() 返回 Operation::Idle。
    #[default]
    // 分别覆盖 Serde 和 Strum 的命名规则，让 Idle 对应空字符串。
    #[serde(rename = "")]
    #[strum(serialize = "")]
    Idle,
    /// 文件导入（同步批量与流式共用）。
    Import,
    /// 文件导出（单文件与流式共用）。
    Export,
    /// 导入 .veil 包并登记容器。
    ImportPackage,
    /// 把容器打包为 .veil 包。
    ExportPackage,
}

impl Operation {
    /// 是否为传输类操作（占用进度槽、失败日志附进度上下文）。
    /// 入参：self（&Operation）为待判定操作。
    /// 返回值：true 表示传输类；空闲返回 false。
    /// 异常：无。
    /// 注意事项：这是「传输操作」词汇层面的唯一定义；请求到操作的映射政策见 veil-service。
    pub fn is_transfer(self) -> bool {
        !matches!(self, Self::Idle)
    }

    /// 该操作类型是否允许中途取消（仅文件导入/导出，打包类不可）。
    /// 入参：self（&Operation）为待判定操作。
    /// 返回值：true 表示类型上可取消；还需阶段可取消才真正受理，见 Progress::request_cancel。
    /// 异常：无。
    /// 注意事项：打包/解包涉及整包提交，中途取消会留下半截产物，故类型上直接拒绝。
    pub fn is_cancellable(self) -> bool {
        matches!(self, Self::Import | Self::Export)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
            assert_eq!(serde_json::to_string(&operation).unwrap(), format!("\"{wire}\""));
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
}
