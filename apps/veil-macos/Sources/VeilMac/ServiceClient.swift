/// 文件作用：声明 macOS 的冲突、进度与错误视图，并提供受限大小的文件缩略图读取。
/// 所属模块：客户端业务适配。HTTP 请求、响应和进度订阅由 Protocol/LocalTransport.swift 统一处理。
/// 依赖能力：Foundation、ImageIO、UniformTypeIdentifiers 和本机服务的路径导出操作。
import Foundation
import ImageIO
import UniformTypeIdentifiers

/// 一条导入/导出冲突：目标位置已存在同名条目，需要用户决定覆盖还是跳过。
/// 来自 transfer/conflicts，按方向读取当前展示批次；相关任务等待选择时，其他无冲突文件仍可能继续处理。
struct ImportConflict: Decodable, Identifiable, Sendable {
    /// 冲突目标路径：导入为容器内部路径，导出为外部位置，同时作本批列表标识。
    let target: String
    /// 本次服务比较是否认为内容相同；瞬时提示，不保证确认后目标不变或覆盖绝无损失。
    let sameContent: Bool
    /// 冲突的另一方是否为文件夹（文件与文件夹重名属于类型冲突）。
    let isDirectory: Bool
    /// 服务端无法判定冲突详情时的说明文字。
    let error: String?
    /// 是否允许「覆盖」：文件夹类型冲突或有判定错误时只能跳过。
    var canOverwrite: Bool { !isDirectory && error == nil }
    /// 列表唯一标识，直接用目标路径。
    var id: String { target }
    /// 展示给用户的冲突说明文字。
    var detail: String {
        if let error { return "无法确定：\(error)" }
        return isDirectory ? "文件与文件夹类型冲突，只能跳过" : (sameContent ? "内容相同" : "内容不同")
    }
}

/// 一次冲突批次：需要客户端裁决的目标集合；不代表整条传输流水线暂停。
/// 客户端展示裁决页，回传每条的覆盖/跳过决定后传输继续。
struct ImportInspection: Decodable, Identifiable, Sendable {
    /// 批次 id，回传裁决结果时用于定位本次传输。
    let id: String
    /// 整个传输当前发现的文件总数，扫描中可增长；不等于本批冲突条数。
    let totalFiles: Int
    /// 本批次需要用户裁决的冲突列表。
    let conflicts: [ImportConflict]
}

extension ImportInspection {
    /// 把整批冲突按统一用户动作转换为逐项目决议。
    /// 入参：action（ImportAction）为overwrite或skip。
    /// 返回值：[ImportResolution]，与conflicts输入顺序一一对应；不可覆盖项强制skip。
    /// 异常：不抛错。
    /// 注意事项：每轮一项冲突，只根据本次canOverwrite提示决策，服务提交仍需检查batch token/目标状态；不改变原冲突列表。
    func resolutions(for action: ImportAction) -> [ImportResolution] {
        conflicts.map { conflict in
            ImportResolution(
                target: conflict.target,
                action: action == .overwrite && conflict.canOverwrite ? .overwrite : .skip)
        }
    }
}

/// 用户对单个冲突的处理方式：覆盖目标或跳过该文件。
enum ImportAction: String, Encodable, Sendable { case overwrite, skip }
/// 单个冲突的裁决结果：目标路径 + 处理方式。
struct ImportResolution: Encodable, Sendable {
    /// poll返回的冲突目标原文，导入内部路径/导出外部路径，回传时须精确匹配。
    let target: String
    /// 用户选择：覆盖或跳过。
    let action: ImportAction
}

/// 一次同名文件复核的结果；`stickyAction` 非空表示后续批次不再询问，直接沿用该动作。
/// 入参含义：resolutions 是本批每条冲突的裁决；stickyAction 是「全部跳过/覆盖，不再询问」。
/// 补充：resolutions 为 nil 表示用户中止了本次传输。
struct ImportReviewOutcome: Sendable {
    /// 本批每条目标的决定；nil为用户中止，空数组仅表示没有项目而非中止。
    var resolutions: [ImportResolution]?
    /// 后续批次统一动作；nil继续逐批询问，不可覆盖项仍由resolutions转换成skip。
    var stickyAction: ImportAction?
}

/// 客户端自定义错误：本地环境错误与服务端业务错误统一转成可展示文案。
enum ClientError: LocalizedError {
    /// 服务端返回的业务错误（HTTP 响应中的 message）。
    case service(String)
    /// 本地环境/校验错误（直接展示文案）。
    case local(String)
    /// 内容类型不支持（例如无法生成缩略图）。
    case unsupportedContent(String)
    /// 服务返回了无法解析的响应。
    case invalidResponse

    /// 把错误转成用户可见的本地化文案。
    var errorDescription: String? {
        switch self {
        case .service(let message), .local(let message), .unsupportedContent(let message): message
        case .invalidResponse: "服务响应无效，请重试。"
        }
    }
}

/// 传输进度快照：服务端周期性发布的导入/导出/打包进度，界面用它渲染进度条与文案。
struct TransferProgress: Decodable, Sendable {
    /// 当前传输方向的线缆字符串；类型化词汇见 TransferOperation（operationKind）。
    let operation: String
    /// 传输阶段的线缆字符串；类型化词汇见 TransferPhase（phaseKind）。
    let phase: String
    /// 已处理的字节数（打包类任务按字节计进度）。
    let processedBytes: UInt64
    /// 总字节数；扫描未完成或未知时为 nil。
    let totalBytes: UInt64?
    /// 已处理完成数，包含实际提交/发布成功和跳过。
    let completedFiles: UInt64
    /// 已加密、等待提交入库的文件数（仅导入）。
    let pendingFiles: UInt64
    /// 已跳过文件数（重名冲突按用户选择跳过）。
    let skippedFiles: UInt64
    /// 文件总数（扫描未完成时还会持续增长）。
    let totalFiles: UInt64
    /// 文件遍历是否已经完成。
    let scanComplete: Bool
    /// 正在等待用户裁决的文件数。
    let waitingFiles: UInt64
    /// 已经过核对阶段的文件数，与完成/跳过计数不是同一含义。
    let checkedFiles: UInt64
    /// 最近发布到共享进度的当前文件路径；并行时不代表所有工作线程各自的文件。
    let currentFile: String?
    /// 用户是否已请求取消。
    let cancelRequested: Bool
    /// 并行加密/解密的工作线程数。
    let parallelWorkers: UInt64

    /// JSON 字段名映射：服务端用 snake_case，Swift 属性用驼峰。
    enum CodingKeys: String, CodingKey {
        case operation, phase
        case scanComplete = "scan_complete"
        case waitingFiles = "waiting_files"
        case checkedFiles = "checked_files"
        case processedBytes = "processed_bytes"
        case totalBytes = "total_bytes"
        case completedFiles = "completed_files"
        case skippedFiles = "skipped_files"
        case pendingFiles = "pending_files"
        case totalFiles = "total_files"
        case currentFile = "current_file"
        case cancelRequested = "cancel_requested"
        case parallelWorkers = "parallel_workers"
    }
}

extension ServiceClient {
    /// 通过受保护的本机临时路径读取预览，限制进入内存的明文大小。
    /// 入参：name 为容器内部逻辑路径；返回值：完整明文 Data。
    /// 异常：服务、授权、空间不足或文件超过 16 MiB 时抛出错误。
    /// 注意事项：每次创建独立目录并在结束时清理，进程中断留下的目录由启动清理逻辑处理。
    func preview(name: String) async throws -> Data {
        try TemporaryFiles.ensureDirectory()
        let folder = TemporaryFiles.directory.appendingPathComponent(UUID().uuidString, isDirectory: true)
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: false, attributes: [.posixPermissions: 0o700])
        defer { AppLog.attempt { try FileManager.default.removeItem(at: folder) } }
        let url = folder.appendingPathComponent("preview")
        try await execute(NativeRequest(route: .filePreview, name: name, destination: url.path))
        return try Data(contentsOf: url)
    }

    /// 在内存解密受限大小图片并编码不超过320像素最长边的PNG缩略图。
    /// 入参：name为内部图片文件路径。
    /// 返回值：Data为首帧/首图索引0的PNG字节。
    /// 异常：服务预览错误、ImageIO解码/缩放失败或PNG编码失败抛ClientError并记录。
    /// 注意事项：先读取整份明文，受16MiB限制；ImageIO同步处理在actor执行域，不保证独立后台线程。临时副本在读取后清理，Data/图像内存不自动全部零化，预览稳定性被丢弃。
    func thumbnail(name: String) async throws -> Data {
        do {
            // 先取整份解密字节（服务层 16 MiB 限制内），再在内存中生成小尺寸缩略图。
            let bytes = try await preview(name: name)
            guard
                let source = CGImageSourceCreateWithData(
                    bytes as CFData, [kCGImageSourceShouldCache: false] as CFDictionary),
                let image = CGImageSourceCreateThumbnailAtIndex(
                    source, 0,
                    [
                        kCGImageSourceCreateThumbnailFromImageAlways: true,
                        kCGImageSourceCreateThumbnailWithTransform: true,
                        kCGImageSourceThumbnailMaxPixelSize: 320,
                        kCGImageSourceShouldCacheImmediately: true,
                    ] as CFDictionary)
            else { throw ClientError.unsupportedContent("无法生成图片缩略图") }
            let output = NSMutableData()
            guard
                let destination = CGImageDestinationCreateWithData(
                    output, UTType.png.identifier as CFString, 1, nil)
            else {
                throw ClientError.invalidResponse
            }
            // 把缩小后的图片编码成 PNG 写入内存缓冲区。
            CGImageDestinationAddImage(destination, image, nil)
            guard CGImageDestinationFinalize(destination) else { throw ClientError.invalidResponse }
            return output as Data

        } catch {
            throw AppLog.recorded(error)
        }
    }
}
