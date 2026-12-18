/// 文件作用：定义 iOS 客户端冲突决议、错误和进度模型，管理应用私有目录清理。
/// 所属模块：移动端业务适配。两个平台共用 LocalTransport.swift 的 JSON 请求与 WebSocket 订阅。
/// 依赖能力：Foundation 和应用内嵌的本机服务。
import Foundation

struct ImportConflict: Decodable, Identifiable, Sendable {
    /// 冲突目标路径：导入为容器内部路径，导出为外部位置，同时作本批列表标识。
    let target: String
    /// 本次服务比较是否认为内容相同；瞬时提示，不保证确认后目标不变或覆盖绝无损失。
    let sameContent: Bool
    /// 冲突的另一方是否为文件夹（文件与文件夹重名属于类型冲突）。
    let isDirectory: Bool
    /// 服务端无法判定冲突详情时的说明文字。
    let error: String?
    /// 是否允许“覆盖”：文件夹类型冲突或有判定错误时只能跳过。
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
/// 客户端展示裁决页，回传每条的覆盖 / 跳过决定后传输继续。
struct ImportInspection: Decodable, Identifiable, Sendable {
    /// 批次 id，回传裁决结果时用于定位本次传输。
    let id: String
    /// 整个传输当前发现的文件总数，扫描中可增长；不等于本批冲突条数。
    let totalFiles: Int
    /// 本批次需要用户裁决的冲突列表。
    let conflicts: [ImportConflict]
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

/// 客户端自定义错误：本地环境错误与服务端业务错误统一转成可展示文案。
enum ClientError: LocalizedError {
    /// 本地校验 / 环境错误（直接展示文案）。
    case message(String)
    /// 服务端返回的业务错误（HTTP 响应中的 message）。
    case service(String)
    /// 文件类型不支持（例如无法解码的文本预览）。
    case unsupportedContent(String)
    /// 服务返回了无法解析的响应。
    case invalidResponse
    /// 把错误转成用户可见的本地化文案。
    var errorDescription: String? {
        switch self {
        case .message(let text), .service(let text), .unsupportedContent(let text): return text
        case .invalidResponse: return "服务响应无效"
        }
    }
}

/// 传输进度快照：服务端周期性发布的导入 / 导出进度，界面用它渲染进度条与文案。
struct ImportTransferProgress: Decodable, Sendable {
    /// 当前传输方向的线缆字符串；类型化词汇见 TransferOperation（operationKind）。
    let operation: String
    /// 传输阶段的线缆字符串；类型化词汇见 TransferPhase（phaseKind），用于区分用户取消与真实失败。
    let phase: String
    /// 已处理完成数，包含实际提交/发布成功和跳过。
    let completed_files: UInt64
    /// 已跳过文件数（重名冲突按用户选择跳过）。
    let skipped_files: UInt64
    /// 文件总数（扫描未完成时还会持续增长）。
    let total_files: UInt64
    /// 文件遍历是否已经完成。
    let scan_complete: Bool
    /// 正在等待用户裁决的文件数。
    let waiting_files: UInt64
    /// 已经过核对阶段的文件数，与完成/跳过计数不是同一含义。
    let checked_files: UInt64
}

extension ServiceClient {
    /// 先请求清主会话，再删除调用方应用私有根及缓存内容。
    /// 入参：无，读取FileManager应用Support/Caches/临时目录。
    /// 返回值：Void，全部删除完成后返回。
    /// 异常：lock服务失败或任一目录枚举/删除错误抛出并记录；之前已删部分不恢复。
    /// 注意事项：await锁定期间actor可重入，不能证明其他请求已结束或所有密码副本销毁；调用方需保证清理期间无并发业务。仅用于清理本机数据入口。
    func clearLocalData() async throws {
        do {
            try await execute(NativeRequest(route: .containerLock))
            // 依次清理 Application Support、Caches 与临时目录里的 Veil 数据。
            let files = FileManager.default
            let support = files.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
            let caches = files.urls(for: .cachesDirectory, in: .userDomainMask)[0]
            try clearVeilLocalData(support: support, caches: caches, temporary: files.temporaryDirectory)

        } catch {
            throw AppLog.recorded(error)
        }
    }
}

/// 删除指定Support下Veil根，并清空给定Caches/临时目录的所有直接子项。
/// 入参：support/caches/temporary（URL）须由调用方保证是本应用私有目录。
/// 返回值：Void，保留缓存/临时目录本身，递归移除其每条子项。
/// 异常：任何枚举/删除失败抛Foundation错误，先前删除不回滚。
/// 注意事项：不校验沙盒边界、不只筛Veil命名缓存；传错URL会删除相应目录内容。不是安全擦除，不触及列表外的导出文件。
func clearVeilLocalData(support: URL, caches: URL, temporary: URL) throws {
    let files = FileManager.default
    // Veil 数据根目录整体删除：其中包含 app.db 与 spaces/ 下的所有空间与容器。
    let vaultData = support.appendingPathComponent("Veil", isDirectory: true)
    if files.fileExists(atPath: vaultData.path) { try files.removeItem(at: vaultData) }
    // Caches 与临时目录按条目逐个清空（保留目录本身）。
    for directory in [caches, temporary] where files.fileExists(atPath: directory.path) {
        for item in try files.contentsOfDirectory(at: directory, includingPropertiesForKeys: nil) {
            try files.removeItem(at: item)
        }
    }
}
