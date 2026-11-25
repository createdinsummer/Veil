/// 跨层传输协议词汇：操作类型与进度阶段的唯一命名定义（macOS 端）。
/// 所属模块：客户端协议词汇表；与 veil-core/src/protocol/{operation,phase}.rs 互为镜像，
/// rawValue 必须与服务端线缆字符串逐字节一致，消费端不得重抄字面量。
///
/// 解码模型（TransferProgress）的 operation/phase 字段保持 String 以容忍未知值；
/// 业务判断统一经由 operationKind/phaseKind 计算属性引用本文件的枚举与判定。

/// 进度槽上的传输操作类型；空闲态在线缆上为空串，解码后 operationKind 为 nil。
enum TransferOperation: String, CaseIterable, Sendable {
    /// 文件导入（同步批量与流式共用）。
    case importFile = "import"
    /// 文件导出（单文件与流式共用）。
    case exportFile = "export"
    /// 导入 .veil 包并登记容器。
    case importPackage = "import_package"
    /// 把容器打包为 .veil 包。
    case exportPackage = "export_package"

    /// 是否为按文件数量展示的普通文件导入 / 导出任务。
    var isFileTransfer: Bool { self == .importFile || self == .exportFile }

    /// 是否为导入方向（含导入容器包），供图标与按钮文案选择。
    var isImportDirection: Bool { self == .importFile || self == .importPackage }

    /// 是否为导出方向（含导出容器包），供图标与按钮文案选择。
    var isExportDirection: Bool { self == .exportFile || self == .exportPackage }
}

/// 一次传输任务的进度阶段；空闲态在线缆上为空串，解码后 phaseKind 为 nil。
/// 「哪些阶段算进行中/可取消/终态」的判定集中在本类型，与服务端 Phase 保持一致；
/// 界面是否展示取消按钮可在其之上叠加更保守的 UI 策略（如任务中心排除 finalizing）。
enum TransferPhase: String, CaseIterable, Sendable {
    /// 准备：任务已开始，正在解析/扫描。
    case preparing
    /// 处理：逐文件加密/解密推进中。
    case processing
    /// 校验：密文认证或一致性核对。
    case verifying
    /// 快照：正在创建数据库一致快照（打包前置）。
    case snapshot
    /// 打包：写入 .veil 包。
    case packing
    /// 解包：展开 .veil 包内容。
    case unpacking
    /// 收尾：最终提交阶段，服务端此后不再接受取消。
    case finalizing
    /// 完成：任务正常结束（终态）。
    case completed
    /// 失败：任务异常结束（终态）。
    case failed
    /// 取消：任务因用户取消而结束（终态）。
    case cancelled

    /// 是否处于进行中（中间阶段）：任务尚未走到终态。
    var isActive: Bool {
        switch self {
        case .preparing, .processing, .verifying, .snapshot, .packing, .unpacking, .finalizing: true
        case .completed, .failed, .cancelled: false
        }
    }

    /// 是否处于服务端可接受取消请求的阶段（最终提交之前）。
    var isCancellable: Bool {
        switch self {
        case .preparing, .processing, .verifying: true
        case .snapshot, .packing, .unpacking, .finalizing, .completed, .failed, .cancelled: false
        }
    }

    /// 是否为终态（完成/失败/取消）：任务已结束，进度不再变化。
    var isTerminal: Bool {
        switch self {
        case .completed, .failed, .cancelled: true
        case .preparing, .processing, .verifying, .snapshot, .packing, .unpacking, .finalizing: false
        }
    }
}

/// 把线缆字符串收敛为类型化词汇；未知值返回 nil，由调用方按容错策略处理。
extension TransferProgress {
    /// 操作类型；空闲（空串）或未知操作为 nil。
    var operationKind: TransferOperation? { TransferOperation(rawValue: operation) }

    /// 进度阶段；空闲（空串）或未知阶段为 nil。
    var phaseKind: TransferPhase? { TransferPhase(rawValue: phase) }
}