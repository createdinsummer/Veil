/// 文件作用：macOS 与 iOS 共用的本机 HTTP 客户端。服务由 Rust 在当前进程内启动，
/// 业务只交换 JSON，文件读写由服务按本机路径完成。原生接口只交付端点和管理服务生命周期。
/// 所属模块：客户端协议适配。LocalServer 持有凭证和连接池，ServiceClient 提供业务入口。
/// 依赖能力：Foundation 的临时 URLSession、WebSocket 以及两个平台共用的 C 头文件。
import Foundation
#if os(macOS)
import CVeilBridge
typealias ClientProgress = TransferProgress
#else
typealias ClientProgress = ImportTransferProgress
#endif

/// 只用固定路径拼接本机 URL。参数和凭证永远不会进入 URL。
enum ServiceRoute: String, Sendable {
    case spaceList = "space/list"
    case containerRecent = "container/recent"
    case spaceCreate = "space/create"
    case spaceSetDefault = "space/set_default"
    case spaceDelete = "space/delete"
    case spaceDeleteRecord = "space/delete_record"
    case containerDelete = "container/delete"
    case containerCreate = "session/create"
    case containerOpen = "session/open"
    case containerRefresh = "container/refresh"
    case containerPoll = "container/poll"
    case containerLock = "container/lock"
    case fileCreateDirectory = "file/create_directory"
    case fileDelete = "file/delete"
    case fileImport = "file/import"
    case fileImportStream = "file/import/stream"
    case fileExport = "file/export"
    case fileExportStream = "file/export/stream"
    case filePreview = "file/preview"
    case filePreviewExport = "file/preview/export"
    case packageUnpack = "session/unpack"
    case packagePack = "package/pack"
    case transferProgress = "transfer/progress"
    case transferCancel = "transfer/cancel"
    case transferConflicts = "transfer/conflicts"
    case transferResolveConflicts = "transfer/resolve_conflicts"
    case settingsGet = "settings/get"
    case settingsSet = "settings/set"
    case settingsSystem = "settings/system"
    case diagnosticsExportLogs = "diagnostics/export_logs"

    var issuesSession: Bool {
        self == .containerOpen || self == .containerCreate || self == .packageUnpack
    }

    var usesSession: Bool {
        switch self {
        case .spaceList, .spaceCreate, .spaceSetDefault, .containerRecent,
             .settingsGet, .settingsSet, .settingsSystem, .diagnosticsExportLogs:
            return false
        default:
            return !issuesSession
        }
    }
}

enum ConflictDirection: String, Encodable, Sendable {
    case importing = "import"
    case exporting = "export"
}

/// 请求路径由两个平台共用，编码时只发送当前功能的参数，无参时发送空对象。
struct NativeRequest: Encodable, Sendable {
    private enum CodingKeys: String, CodingKey {
        case direction, id, resolutions, space, name, password, path, names, sources, directory, destination, key, value
    }

    var route: ServiceRoute
    var direction: ConflictDirection? = nil
    /// 通用实体 id：容器/空间/冲突批次等，按具体操作取用。
    var id: String? = nil
    /// 冲突裁决结果列表：提交时必须携带方向和批次 id。
    var resolutions: [ImportResolution]? = nil
    /// 空间 id：创建容器、导入加密备份等操作的作用域。
    var space: String? = nil
    /// 名称字段：创建空间/容器时的显示名，或容器内文件路径。
    var name: String? = nil
    /// 创建/打开/备份密码；仅用于本次认证，请勿记录请求正文。
    var password: String? = nil
    /// 路径字段：解锁容器、导入备份等的本地文件位置。
    var path: String? = nil
    /// 容器内文件路径列表：流式导出时使用。
    var names: [String]? = nil
    /// 源文件路径列表：导入操作使用。
    var sources: [String]? = nil
    /// 目标目录：导入、新建文件夹时使用（"" 表示容器根目录）。
    var directory: String? = nil
    /// 导出目标位置：单文件导出/整容器打包时使用。
    var destination: String? = nil
    /// 设置项键名：settings/get、settings/set、settings/system 使用。
    var key: String? = nil
    /// 设置项值：仅 settings/set 使用。
    var value: PreferenceValue? = nil
}

/// 用户偏好请求值：整数、字符串或对象；经JSON编码和服务规则校验后才可写应用库。
enum PreferenceValue: Encodable, Sendable, Equatable {
    case integer(Int)
    case string(String)
    case map([String: String])

    /// 将用户偏好编码为协议支持的JSON原始值。
    /// 入参：encoder（Encoder）为调用方编码器；self为string或map变体。
    /// 返回值：Void，string编码字符串，map编码字符串键/值对象。
    /// 异常：底层单值容器编码失败向外抛出。
    /// 注意事项：只编码，不直接保存；服务按偏好键再校验类型/范围。map每项为一个偏好子键及文本值。
    func encode(to encoder: Encoder) throws {
        // 用单值容器把各类型都编码成 JSON 原始值（字符串或对象）。
        var container = encoder.singleValueContainer()
        switch self {
        case .integer(let value): try container.encode(value)
        case .string(let value): try container.encode(value)
        case .map(let value): try container.encode(value)
        }
    }
}

/// 仅通过进程内接口取得的本次服务地址与令牌，禁止持久化或输出到诊断日志。
private struct Endpoint: Decodable, Sendable {
    let address: String
    let token: String
}

/// 令牌已撤销时，调用方只清除对应的会话。
private struct InvalidSession: LocalizedError {
    var errorDescription: String? { "容器会话已失效，请重新打开容器" }
}

/// 成功时按调用处指定的类型解码 data，保留单文件导出的稳定性提示。
/// 可选偏好和空冲突批次都允许 data 为 null，不能用 decodeIfPresent 判断业务成功。
private struct Reply<Value: Decodable & Sendable>: Decodable, Sendable {
    let data: Value
    let unstable: Bool
    private enum Keys: CodingKey { case status, data, unstable, code, message }

    /// 校验协议判别字段，失败时只展示服务返回的安全提示。
    /// 入参：decoder 为完整 HTTP 响应；返回值：当前操作的结构化响应。
    /// 异常：业务失败抛出 service，未知状态或字段类型错误拒绝解码。
    /// 注意事项：读取 null 时仍要求 data 键存在，不把失败响应解释成空列表。
    init(data: Value, unstable: Bool) {
        self.data = data
        self.unstable = unstable
    }

    init(from decoder: Decoder) throws {
        let fields = try decoder.container(keyedBy: Keys.self)
        switch try fields.decode(String.self, forKey: .status) {
        case "error":
            if try fields.decode(String.self, forKey: .code) == "INVALID_SESSION" {
                throw InvalidSession()
            }
            throw ClientError.service(try fields.decode(String.self, forKey: .message))
        case "ok":
            data = try fields.decode(Value.self, forKey: .data)
            unstable = try fields.decode(Bool.self, forKey: .unstable)
        default: throw ClientError.invalidResponse
        }
    }
}

/// 仅用于无业务返回值的成功操作，要求对应的 JSON 载荷确实为 null。
private struct Opened<Value: Decodable & Sendable>: Decodable, Sendable {
    let token: String
    let container: Value
}

private struct Empty: Decodable, Sendable {
    /// 检查完成标记；异常：非 null 载荷表明响应类型错误，调用方不得自动重放已执行操作。
    init(from decoder: Decoder) throws {
        guard try decoder.singleValueContainer().decodeNil() else { throw ClientError.invalidResponse }
    }
}

/// WebSocket 只推送进度；任务最终结果从最初发出的 HTTP 调用取得。
private struct NotificationFrame: Decodable {
    let event: String
    let data: ClientProgress
}

/// 一个对象对应一个 Rust 服务实例及其会话池。属性初始化后不变，URLSession 支持并发，裸句柄只在析构时释放。
private final class LocalServer: @unchecked Sendable {
    private let pointer: OpaquePointer
    private let endpoint: Endpoint
    private let session: URLSession

    #if os(iOS)
    /// 进程内只配置一次 iOS 应用目录，多个服务实例各有独立会话。
    private static let configured: Bool = {
        let root = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
            .appendingPathComponent("Veil", isDirectory: true)
        return root.path.withCString { veil_configure_app_data_dir($0) }
    }()
    #endif

    /// 获取端点并准备不持久化的连接池。
    /// 入参：无；返回值：完成初始化的客户端；异常：配置、启动或端点解码失败抛出错误。
    /// 注意事项：原生缓冲只借用到解码结束，失败时也必须关闭已启动的服务。
    init() throws {
        #if os(iOS)
        guard Self.configured else { throw ClientError.message("无法配置应用数据目录") }
        #endif
        guard let handle = veil_http_start() else { throw ClientError.service("无法启动本机服务") }
        do {
            let buffer = veil_http_endpoint(handle)
            defer { veil_buffer_free(buffer) }
            guard buffer.kind == 0, let bytes = buffer.data else { throw ClientError.invalidResponse }
            let value = try JSONDecoder().decode(Endpoint.self, from: Data(bytes: bytes, count: buffer.length))
            guard value.address.hasPrefix("127.0.0.1:"), UInt16(value.address.dropFirst(10)) != nil,
                  value.token.utf8.count == 64 else { throw ClientError.invalidResponse }
            pointer = handle
            endpoint = value
        } catch {
            veil_http_stop(handle)
            throw error
        }
        let config = URLSessionConfiguration.ephemeral
        config.urlCache = nil
        config.httpCookieStorage = nil
        config.urlCredentialStorage = nil
        config.connectionProxyDictionary = [:]
        config.httpMaximumConnectionsPerHost = 12
        // 导入可能长时间等待用户裁决，不能使用普通短请求的空闲超时。
        config.timeoutIntervalForRequest = 86400
        config.timeoutIntervalForResource = 7 * 86400
        session = URLSession(configuration: config)
    }

    /// 最后一次调用释放强引用后关闭连接，等待文件操作退出的工作移到后台线程。
    /// 注意事项：句柄只能释放一次，不能与原生端点读取并发。
    deinit {
        session.invalidateAndCancel()
        let address = UInt(bitPattern: pointer)
        DispatchQueue.global(qos: .utility).async { veil_http_stop(OpaquePointer(bitPattern: address)) }
    }

    /// 构造仅向已绑定回环端点发出的请求。
    /// 入参：route 为空表示订阅；返回值：带 Bearer 头的请求；异常：地址无效时拒绝调用。
    /// 注意事项：口令和令牌不放入 URL，所有命令均走 POST。
    private func request(route: ServiceRoute?, token: String?) throws -> URLRequest {
        let path = route.map { "http://\(endpoint.address)/v1/\($0.rawValue)" }
            ?? "ws://\(endpoint.address)/v1/events"
        guard let url = URL(string: path) else { throw ClientError.invalidResponse }
        var request = URLRequest(url: url)
        request.setValue("Bearer " + endpoint.token, forHTTPHeaderField: "Authorization")
        request.setValue(token, forHTTPHeaderField: "X-Veil-Session")
        return request
    }

    /// 执行一次独立的业务请求，避免阻塞界面或占住 actor 等待冲突决议。
    /// 入参：command 为公共请求，Value 为预期响应类型；返回值：解码后的成功载荷与稳定性标记。
    /// 异常：网络、服务和解码错误原样上抛；不自动重试可能已提交的写操作。
    /// 注意事项：保持端点和文件授权至原始请求返回，清零只覆盖当前编码缓冲。
    func call<Value: Decodable & Sendable>(_ command: NativeRequest, token: String?, as: Value.Type) async throws -> Reply<Value> {
        defer { withExtendedLifetime(self) {} }
        var input = try JSONEncoder().encode(command)
        defer { input.resetBytes(in: 0..<input.count) }
        var call = try request(route: command.route, token: token)
        call.httpMethod = "POST"
        call.setValue("application/json", forHTTPHeaderField: "Content-Type")
        call.httpBody = input
        let (data, response) = try await session.data(for: call)
        let reply = try JSONDecoder().decode(Reply<Value>.self, from: data)
        guard (response as? HTTPURLResponse)?.statusCode == 200 else { throw ClientError.invalidResponse }
        return reply
    }

    /// 会话过期时服务端关闭事件流。断线后用同一令牌查询，区分网络故障与会话失效。
    func subscribe(token: String?, receive: @Sendable (ClientProgress) async -> Void) async throws {
        do {
            let socket = session.webSocketTask(with: try request(route: nil, token: token))
            socket.resume()
            defer { socket.cancel(with: .normalClosure, reason: nil) }
            try await withTaskCancellationHandler {
                while !Task.isCancelled {
                    guard case .string(let text) = try await socket.receive() else { throw ClientError.invalidResponse }
                    let frame = try JSONDecoder().decode(NotificationFrame.self, from: Data(text.utf8))
                    if frame.event == "progress" { await receive(frame.data) }
                }
            } onCancel: { socket.cancel(with: .goingAway, reason: nil) }
        } catch {
            while !Task.isCancelled {
                do {
                    let reply = try await call(NativeRequest(route: .transferProgress), token: token, as: ClientProgress.self)
                    await receive(reply.data)
                } catch is InvalidSession {
                    throw InvalidSession()
                } catch { /* 暂时断线，继续等待服务。 */ }
                try? await Task.sleep(for: .milliseconds(250))
            }
        }
    }
}

/// 两端共用的业务客户端。长请求与查询可以并发，实例之间不共享已解锁容器。
actor ServiceClient {
    private let server = Result { try LocalServer() }

    private var token: String?
    private var suspended: [String: String] = [:]
    private var generation: UInt64 = 0
    private typealias Updates = AsyncStream<ClientProgress>.Continuation
    private var subscriptions: [UUID: Updates] = [:]
    private var reader: Task<Void, Never>?
    private var onSessionEnd: (@MainActor @Sendable () -> Void)?

    deinit { reader?.cancel() }

    private func select(_ next: String?) {
        reader?.cancel()
        reader = nil
        onSessionEnd = nil
        token = next
        updateReader()
    }

    /// 当前界面与传输共用事件流。切换令牌会断开旧订阅，后台进度不会延长会话。
    func observeSessionEnd(_ action: @escaping @MainActor @Sendable () -> Void) async {
        guard token != nil else { await action(); return }
        onSessionEnd = action
        updateReader()
    }

    private func updateReader() {
        guard onSessionEnd != nil || !subscriptions.isEmpty else {
            reader?.cancel()
            reader = nil
            return
        }
        guard reader == nil else { return }
        guard let transport = try? server.get() else {
            for continuation in subscriptions.values { continuation.finish() }
            subscriptions.removeAll()
            return
        }
        reader = Task { [weak self, token] in
            do {
                try await transport.subscribe(token: token) { [weak self] progress in
                    await self?.publish(progress)
                }
            } catch {
                if !Task.isCancelled { await self?.invalidate(token) }
            }
        }
    }

    private func publish(_ progress: ClientProgress) {
        guard !Task.isCancelled else { return }
        for continuation in subscriptions.values { continuation.yield(progress) }
    }

    private func startReader(_ id: UUID, _ continuation: Updates) {
        subscriptions[id] = continuation
        updateReader()
    }

    private func stopReader(_ id: UUID) {
        subscriptions.removeValue(forKey: id)
        updateReader()
    }

    private func invalidate(_ previous: String?) async {
        guard let previous, token == previous else { return }
        let notify = onSessionEnd
        select(nil)
        await notify?()
    }

    private func close(_ value: String) async throws {
        do {
            let transport = try server.get()
            _ = try await Task.detached {
                try await transport.call(NativeRequest(route: .containerLock), token: value, as: Empty.self)
            }.value
        } catch is InvalidSession {
            // 过期、删除和改密均已撤销会话。
        }
    }

    /// 切换时仅按容器 ID 留下令牌，复用前由服务端验证。
    func suspendSession(for id: String) async throws {
        generation &+= 1
        guard let current = token else { return }
        select(nil)
        if let old = suspended.updateValue(current, forKey: id), old != current {
            try await close(old)
        }
    }

    func resumeSession(for id: String, path: String) async throws -> ContainerSnapshot? {
        guard token == nil, let saved = suspended[id] else { return nil }
        generation &+= 1
        let issued = generation
        do {
            let reply = try await server.get().call(NativeRequest(route: .containerRefresh), token: saved, as: ContainerSnapshot.self)
            guard generation == issued, suspended[id] == saved else { throw CancellationError() }
            suspended[id] = nil
            guard reply.data.id == id, reply.data.path == path else {
                try await close(saved)
                return nil
            }
            select(saved)
            return reply.data
        } catch is InvalidSession {
            if suspended[id] == saved { suspended[id] = nil }
            return nil
        }
    }

    /// 手动锁定、关闭免密或删除容器前，释放相关令牌及其持有的容器租约。
    func discardSessions(for ids: [String]? = nil, includeCurrent: Bool = false) async throws {
        var values = (ids ?? Array(suspended.keys)).compactMap { suspended.removeValue(forKey: $0) }
        if includeCurrent {
            generation &+= 1
            if let token { values.append(token) }
            select(nil)
        }
        // 第一次等待前已清空本地令牌。一个关闭请求失败也要尝试撤销其余会话。
        var failure: Error?
        for value in values {
            do { try await close(value) } catch { failure = error }
        }
        if let failure { throw failure }
    }

    /// 发送业务指令，隔离界面 Task 的取消，防止提前撤销仍在使用的文件授权。
    /// 入参：request 为业务命令；type 为 data 的目标类型；返回值：成功响应。
    /// 异常：初始化、传输或业务失败交 AppLog 处理。取消文件传输需显式调用 transfer/cancel。
    private func perform<T: Decodable & Sendable>(_ request: NativeRequest, as type: T.Type) async throws -> Reply<T> {
        let previous = token
        do {
            let transport = try server.get()
            if request.route.issuesSession {
                generation &+= 1
                let issued = generation
                let reply = try await Task.detached {
                    try await transport.call(request, token: nil, as: Opened<T>.self)
                }.value
                let next = reply.data.token
                guard generation == issued else {
                    try? await close(next)
                    throw CancellationError()
                }
                select(next)
                if let previous { try? await close(previous) }
                return Reply(data: reply.data.container, unstable: reply.unstable)
            }
            let selected = request.route.usesSession ? previous : nil
            return try await Task.detached { try await transport.call(request, token: selected, as: type) }.value
        } catch is InvalidSession {
            // 迟到的失败响应不能清除另一次解锁取得的令牌。
            await invalidate(previous)
            throw InvalidSession()
        } catch { throw AppLog.recorded(error) }
    }

    /// 读取指定类型的响应，支持可选设置与暂时没有待决冲突的 null。
    /// 入参：request 和目标类型；返回值：业务数据；异常：响应字段不匹配时抛出解码错误。
    func json<T: Decodable & Sendable>(_ request: NativeRequest, as type: T.Type = T.self) async throws -> T {
        try await perform(request, as: type).data
    }

    /// 执行无返回值操作；失败上抛，需要导出稳定性标记时使用 exportWithStatus。
    func execute(_ request: NativeRequest) async throws {
        if request.route == .containerLock {
            try await discardSessions(for: [], includeCurrent: true)
            return
        }
        _ = try await perform(request, as: Empty.self)
    }

    /// 读取单份进度快照，查询失败返回 nil；空闲时仍有快照。
    func transferProgress() async -> ClientProgress? {
        try? await json(NativeRequest(route: .transferProgress))
    }

    /// 请求协作取消，只有首次受理返回 true，不撤销已提交的文件。
    func cancelTransfer() async -> Bool {
        (try? await json(NativeRequest(route: .transferCancel))) ?? false
    }

    /// 返回可随界面任务取消的订阅，多个订阅共享当前会话的 WebSocket。
    /// 注意事项：使用者结束遍历会取消接收任务；启动失败产生空流，业务调用仍会报告错误。
    nonisolated func progressUpdates() -> AsyncStream<ClientProgress> {
        AsyncStream(bufferingPolicy: .bufferingNewest(1)) { continuation in
            let id = UUID()
            let registration = Task { await self.startReader(id, continuation) }
            continuation.onTermination = { _ in
                Task {
                    await registration.value
                    await self.stopReader(id)
                }
            }
        }
    }

    /// 将单文件导出到尚不存在的本机路径。
    /// 入参：name 为内部路径，destination 为本机路径；preview 临时预览不占用传输槽。返回值：true 提示未取得稳定读取保证。
    /// 异常：解密、目标冲突或传输失败上抛，调用方负责临时副本清理。
    func exportWithStatus(name: String, destination: String, preview: Bool = false) async throws -> Bool {
        try await perform(NativeRequest(route: preview ? .filePreviewExport : .fileExport, name: name, destination: destination), as: Empty.self).unstable
    }
}

extension AppLog {
    /// 让服务在私有临时目录生成日志快照，供两端的系统保存面板使用。
    /// - Parameters: client 为当前实例，复用其认证端点。
    /// - Returns: 从本机文件读取的日志 JSON，HTTP 响应只包含完成状态。
    /// - Throws: 临时目录创建、服务导出或文件读取失败时上抛。
    /// - 注意事项: 无论是否成功都尝试清理本次目录。记录与刷新仍可在网络不可用时使用。
    static func export(using client: ServiceClient) async throws -> Data {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent("veil-logs-" + UUID().uuidString, isDirectory: true)
        var attributes: [FileAttributeKey: Any] = [.posixPermissions: 0o700]
        #if os(iOS)
        attributes[.protectionKey] = FileProtectionType.complete
        #endif
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: false, attributes: attributes)
        defer { AppLog.attempt { try FileManager.default.removeItem(at: directory) } }
        let url = directory.appendingPathComponent("logs.json")
        try await client.execute(NativeRequest(route: .diagnosticsExportLogs, destination: url.path))
        return try Data(contentsOf: url)
    }
}
