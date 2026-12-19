# Veil 本机通信协议 v1

Veil 在应用进程内按需启动 Rust 服务。CLI、macOS 与 iOS 均通过 HTTP 发送 JSON 命令。Swift 两端共用 WebSocket 进度订阅，订阅断开后使用 HTTP 查询。CLI 在等待冲突决议期间通过 HTTP 查询进度。导入、导出、打包和预览均使用本机路径，Rust 直接读写文件。启动失败时向调用方报错。客户端错误记录和日志刷新保留进程内调用，通信失败时仍能记录诊断。

## 启动和停止

一个客户端持有一个服务实例。实例之间隔离凭证、会话池、进度及冲突队列，仍共用本机应用数据库与磁盘文件。一个服务实例可同时托管多个容器会话。会话令牌只在签发它的实例内有效。

| 步骤 | Rust | Swift 经 C 接口调用 |
| --- | --- | --- |
| 启动 | `veil_http::Server::start()` | `veil_http_start()`，失败返回空指针 |
| 取得端点 | `server.address()` 和 `server.token()` | `veil_http_endpoint(server)`，成功返回 kind 0 的 JSON，失败返回 kind 1 的错误文本 |
| 归还端点缓冲 | 借用的令牌随实例存活 | 复制后调用一次 `veil_buffer_free(buffer)`，错误缓冲也要归还 |
| 停止 | 释放 Server | 后台线程调用一次 `veil_http_stop(server)`，不要并发读取端点 |

iOS 在创建首个服务前调用一次 `veil_configure_app_data_dir` 设置应用私有目录。原生返回的端点形如 `{"address":"127.0.0.1:49152","token":"<本次启动的凭证>"}`。端口由系统动态分配，凭证来自 32 字节操作系统随机数，编码为 64 个十六进制字符。

只向持有端点的可信客户端提供服务。凭证可用来执行删除、导出等操作，禁止写入日志、地址栏、查询串和持久配置。HTTP 和 WebSocket 握手都必须携带一个 `Authorization: Bearer <token>` 请求头。客户端使用本次启动得到的回环地址，关闭响应缓存，停止后丢弃地址和凭证。该协议仅用于本机，不提供远程访问。

## 容器会话

每次打开、创建或从备份还原容器都会签发新的会话令牌。同一容器可以有多个会话，关闭其中一个不影响其他会话。会话不包含用户信息。

| 请求 | JSON 正文 | 成功时的 data |
| --- | --- | --- |
| POST /v1/session/open | `{"path":"/path/to/container","password":"<口令>"}` | `{"token":"<会话令牌>","container":{...}}` |
| POST /v1/session/create | `{"space":"<空间 ID>","name":"示例","password":"<口令>"}` | 同上 |
| POST /v1/session/unpack | `{"path":"/tmp/x.veil","space":"<空间 ID>","password":"<口令>"}` | 同上 |

以上请求只带端点认证。后续使用该容器的 HTTP 请求和 WebSocket 握手同时发送两个请求头。

```http
Authorization: Bearer <启动服务时取得的端点凭证>
X-Veil-Session: <打开容器时取得的会话令牌>
```

客户端只在内存中保存会话令牌，不缓存解锁密码。令牌不能写入日志、URL 或磁盘。macOS 切换容器时按容器 ID 暂存令牌，切回时携带该令牌向 `/v1/container/refresh` 提交 `{}` 获取最新视图。令牌失效后丢弃它，提示重新解锁。

会话池在签发时读取 `unlock_cache_seconds`，默认 3600 秒。正数表示允许连续空闲的秒数。续期沿用原令牌，只把该令牌在池内的截止时间更新为当前时间加空闲时长。同一容器的其他令牌互不影响。到期后服务端主动移除会话，已失效的令牌不能续期。

只有以下两处会续期。

- 前台 HTTP 请求携带有效会话令牌并通过认证后立即续期，随后才读取正文并分发业务。并发请求以最近一次通过认证的时间为准。普通请求执行完毕时不再续期。
- 文件导入和导出在批次推进、等待任务或冲突裁决时检查续期。导出 `.veil` 加密备份时，取得容器读租约后、扫描文件、写包和收尾时也会检查续期。传输中的检查点每半个空闲窗口最多更新一次截止时间。单次 I/O 或等锁期间，清理线程跳过正在传输的会话。传输结束时重新计算完整的空闲时长，包括失败和取消。手动锁定和改密撤销仍然生效。

后台目录轮询、进度查询、冲突轮询、WebSocket 订阅与心跳都只校验令牌。后台读取目录使用 `/v1/container/poll`，手动刷新和切回容器使用 `/v1/container/refresh`。两个接口的请求正文都是 `{}`。

调整空闲时长对新会话生效。设为 0 时关闭免密重开，macOS 立即撤销暂存令牌，当前容器可以继续使用，离开时客户端须关闭会话。

携带会话令牌向 `/v1/container/lock` 提交 `{}` 可关闭单个会话。macOS 手动锁定时撤销本客户端持有的所有令牌。通过本实例的改密接口成功修改密码后，池内该容器的所有会话都会撤销。会话移除后，服务端停止对应的事件订阅，并请求取消等待交互的传输。已借用会话的任务可能继续执行，最后一个引用释放时清理该会话的密钥。

会话池只登记带令牌的会话。需要已解锁容器的请求缺少会话头时返回 HTTP 409 `NOT_OPEN`。令牌无效、重复、已过期、已撤销或在签发新会话时携带会话头，返回 HTTP 401 `INVALID_SESSION`。客户端丢弃失效令牌，不自动重放写请求。

| 操作 | 需要的凭证 |
| --- | --- |
| 启动后读写空间、设置、最近记录，或签发新会话 | 端点凭证 |
| 刷新、锁定、会话文件操作、导出备份 | 端点凭证和当前会话令牌 |
| `veil shell` 解锁后的文件操作、传输控制和刷新 | 端点凭证和当前会话令牌 |
| CLI 单次命令的定位、准备和提交 | 端点凭证，以及对应操作要求的计划 ID 和口令 |
| 进度、冲突、取消和事件订阅 | 与发起任务的请求使用相同的凭证。还原期间尚未签发会话，使用端点凭证 |

应用及内嵌服务同步更新。令牌只在内存中生效，已有 `app.db`、`veil.db`、密文文件及备份包沿用原格式，无需迁移。

## 调用示例

向 `http://<address>/v1/<分类>/<功能>` 发起 POST。URL 指定动作，正文只包含参数。无参也要提交 `{}`，数组和未知字段返回 `INVALID_REQUEST`。请求体是一个 UTF-8 JSON 对象，大小上限为 1 MiB，包含分块传输的累计正文。请求头和正文各有 10 秒读取期限，业务运行时间另计。以下示例假定已打开容器。

```http
POST /v1/file/import/stream HTTP/1.1
Host: 127.0.0.1:49152
Authorization: Bearer <端点凭证>
X-Veil-Session: <会话令牌>
Content-Type: application/json
Content-Length: 45

{"sources":["/tmp/photo.jpg"],"directory":""}
```

导入成功返回容器视图。调用 `POST /v1/file/export` 时，客户端指定尚不存在的目标文件。

```json
{"name":"photo.jpg","destination":"/tmp/veil-preview-123/photo.jpg"}
```

导出成功时 HTTP 状态为 200。单文件导出的 `unstable` 为 true 表示未取得稳定读取保证，文件已写出，客户端应提示用户可能存在并发更改。

```json
{"status":"ok","data":null,"unstable":false}
```

未打开容器时返回 HTTP 409。调用方根据 `status` 和 `code` 分支，不解析提示文案。

```json
{"status":"error","code":"NOT_OPEN","message":"请先打开容器"}
```

## 独立路由与请求、响应示例

下表省略 `POST /v1/` 前缀。每行是独立示例，右栏为 HTTP 200 响应中的完整 `data` 值。将其放入上面的 `{"status":"ok","data":null,"unstable":false}` 外层，单文件导出及两种预览要按实际读取情况检查 `unstable`。示例用短字符串代替真实 ID、密文名和口令。客户端应原样使用服务返回的标识、计划令牌和路径，禁止将正文写入日志。可选字段、类型与路径常量见[参数定义](../crates/veil-protocol/src/params.rs)。

### 空间

| 路径 | 请求 JSON | 成功响应的 data |
| --- | --- | --- |
| `space/list` | `{}` | `[{"id":"s","name":"照片","path":"/data/s","isDefault":true,"isAvailable":true,"containers":[]}]` |
| `space/create` | `{"name":"旧空间","path":"/data/s0"}` | `[{"id":"s","name":"照片","path":"/data/s","isDefault":true,"isAvailable":true,"containers":[]},{"id":"s0","name":"旧空间","path":"/data/s0","isDefault":false,"isAvailable":true,"containers":[]}]` |
| `space/set_default` | `{"id":"s"}` | `null` |
| `space/delete` | `{"id":"s0"}` | `[{"id":"s","name":"照片","path":"/data/s","isDefault":true,"isAvailable":true,"containers":[]}]` |
| `space/delete_record` | `{"id":"s0"}` | `[{"id":"s","name":"照片","path":"/data/s","isDefault":true,"isAvailable":true,"containers":[]}]` |

`space/delete` 删除可访问的空间目录及其登记。`space/delete_record` 仅适用于已绑定且不可访问的目录，保留磁盘内容。

### 容器

| 路径 | 请求 JSON | 成功响应的 data |
| --- | --- | --- |
| `container/recent` | `{}` | `[{"id":"c","name":"相册","path":"/data/s/c"}]` |
| `container/resolve` | `{"selector":"相册"}` | `null` |
| `container/resolve/prepare` | `{"selector":"相册"}` | `{"id":"h","name":"相册","directory":"/data/s/c","recovered_link":null}` |
| `container/register` | `{"directory":"/data/s/c","password":"<口令>"}` | `null` |
| `container/create/prepare` | `{"target":"相册","link_output":"/tmp/相册.veil-link","work_name":"照片","work_root":null,"dedicated":false,"portable":false}` | `{"id":"p","directory":"/data/s/c","portable_mode":false}` |
| `container/create/commit` | `{"id":"p","password":"<口令>"}` | `{"name":"相册","link_path":"/tmp/相册.veil-link","directory":"/data/s/c"}` |
| `container/lock` | `{}` | `null` |
| `container/refresh` | `{}` | `{"name":"相册","id":"c","path":"/data/s/c","createdAt":"2026-01-01T00:00:00Z","files":[],"directories":[]}` |
| `container/poll` | `{}` | 与 `container/refresh` 相同，后台读取不续期 |
| `container/info` | `{"id":"h","password":"<口令>"}` | `{"metadata":{"veil_id":"c","veil_name":"相册","created_at":"2026-01-01T00:00:00Z","files":[]},"disk_usage":65536,"mime_distribution":{}}` |
| `container/metadata` | `{"id":"h","password":"<口令>"}` | `{"veil_id":"c","veil_name":"相册","created_at":"2026-01-01T00:00:00Z","files":[]}` |
| `container/validate_password` | `{"password":"<口令>"}` | `null` |
| `container/change_password` | `{"new":"<新口令>","full":false,"id":"h","password":"<口令>"}` | `null` |
| `container/delete` | `{"id":"c"}` | `[{"id":"s","name":"照片","path":"/data/s","isDefault":true,"isAvailable":true,"containers":[]}]` |

`resolve` 只检查定位，`resolve/prepare` 返回的 `h` 可在同一实例重复使用。CLI 创建、备份、还原和写链接先 prepare，检查成功后才提示输入口令，最后提交对应的 commit。写链接无须口令。核对令牌和计划类型后即取走计划，提交失败不能重放。

### 文件与目录

| 路径 | 请求 JSON | 成功响应的 data |
| --- | --- | --- |
| `file/list` | `{"id":"h","password":"<口令>"}` | `[{"original_name":"a.jpg","size":30,"encrypted_at":"2026-01-01T00:00:00Z","version":1}]` |
| `file/exists` | `{"path":"a.jpg","id":"h","password":"<口令>"}` | `{"file":"a.jpg"}` |
| `file/create_directory` | `{"directory":"","name":"子目录"}` | `{"name":"相册","id":"c","path":"/data/s/c","createdAt":"2026-01-01T00:00:00Z","files":[],"directories":[{"id":"d","path":"子目录"}]}` |
| `file/import` | `{"sources":["/tmp/a.jpg"],"directory":""}` | `{"name":"相册","id":"c","path":"/data/s/c","createdAt":"2026-01-01T00:00:00Z","files":[{"id":"f","name":"a.jpg","size":30,"version":1,"encryptedAt":"2026-01-01T00:00:00Z","category":"photo","previewMime":"image/jpeg"}],"directories":[]}` |
| `file/import/stream` | `{"sources":["/tmp/a.jpg"],"directory":""}` | `{"name":"相册","id":"c","path":"/data/s/c","createdAt":"2026-01-01T00:00:00Z","files":[{"id":"f","name":"a.jpg","size":30,"version":1,"encryptedAt":"2026-01-01T00:00:00Z","category":"photo","previewMime":"image/jpeg"}],"directories":[]}` |
| `file/import/mapped` | `{"source":"a.jpg","destination":"b.jpg","id":"h","password":"<口令>"}` | `{"total_files":1,"completed_files":1,"skipped_files":0,"target":"b.jpg","encrypted_name":"<锁ID>_<随机ID>.enc"}` |
| `file/export` | `{"name":"a.jpg","destination":"/tmp/a.jpg"}` | `null` |
| `file/export/stream` | `{"names":["a.jpg"],"destination":"/tmp/out"}` | `null` |
| `file/export/mapped` | `{"name":"a.jpg","destination":"/tmp/a.jpg","id":"h","password":"<口令>"}` | `{"total_files":1,"completed_files":1,"skipped_files":0,"target":null,"encrypted_name":null}` |
| `file/preview` | `{"name":"a.jpg","destination":"/tmp/a.jpg"}` | `null` |
| `file/preview/export` | `{"name":"a.jpg","destination":"/tmp/a.jpg"}` | `null` |
| `file/delete` | `{"name":"a.jpg"}` | `{"name":"相册","id":"c","path":"/data/s/c","createdAt":"2026-01-01T00:00:00Z","files":[],"directories":[]}` |
| `file/delete` | `{"id":"h","password":"<口令>","path":"a.jpg"}` | `"file"` |
| `file/move` | `{"from":"a.jpg","to":"b.jpg","id":"h","password":"<口令>"}` | `["file","b.jpg"]` |

`file/delete` 只接受两种互斥对象。会话传 `name`，返回容器视图。已定位容器传 `id`、`password`、`path`，返回 `"file"` 或 `"directory"`。混用字段、漏传字段或多传空值均返回 HTTP 400。图形端导入只指定目录，CLI 的 `destination` 可以是末尾带分隔符的目录或完整新名称。CLI 相对路径按内嵌服务的当前工作目录解析。

### 传输控制

| 路径 | 请求 JSON | 成功响应的 data |
| --- | --- | --- |
| `transfer/progress` | `{}` | `{"operation":"","phase":"","processed_bytes":0,"total_bytes":null,"completed_files":0,"pending_files":0,"skipped_files":0,"total_files":0,"scan_complete":false,"checked_files":0,"waiting_files":0,"current_file":null,"cancel_requested":false,"parallel_workers":0}` |
| `transfer/cancel` | `{}` | `false` |
| `transfer/conflicts` | `{"direction":"import"}` | `{"id":"b","totalFiles":1,"conflicts":[{"target":"a.jpg","sameContent":true,"isDirectory":false,"error":null}]}` |
| `transfer/resolve_conflicts` | `{"direction":"import","id":"b","resolutions":[{"target":"a.jpg","action":"skip"}]}` | `null` |

两个冲突接口必须传 `direction`，可选 `import` 或 `export`。没有待决批次时返回 `null`。每个目标恰好提交一次，停止整批使用取消接口。

### 备份与还原

| 路径 | 请求 JSON | 成功响应的 data |
| --- | --- | --- |
| `package/pack` | `{"destination":"/tmp/x.veil"}` | `null` |
| `package/pack/prepare` | `{"output":"/tmp/x.veil","selector":"相册"}` | `{"id":"p","recovered_link":null}` |
| `package/pack/commit` | `{"id":"p","password":"<口令>"}` | `{"name":"相册","link_path":null,"output":"/tmp/x.veil","file_count":1,"size":98304}` |
| `package/unpack/prepare` | `{"package_path":"/tmp/x.veil","name":"相册","work_name":"照片","link_output":"/tmp/相册.veil-link"}` | `{"id":"p","recovered_link":null}` |
| `package/unpack/commit` | `{"id":"p","password":"<口令>"}` | `{"name":"相册","link_path":"/tmp/相册.veil-link","directory":"/data/s/c","file_count":1}` |

### 容器链接

| 路径 | 请求 JSON | 成功响应的 data |
| --- | --- | --- |
| `link/create/prepare` | `{"target":"相册","output":"/tmp/new.veil-link"}` | `{"id":"p","recovered_link":null}` |
| `link/create/commit` | `{"id":"p"}` | `"/tmp/new.veil-link"` |

### 设置

| 路径 | 请求 JSON | 成功响应的 data |
| --- | --- | --- |
| `settings/get` | `{"key":"layout"}` | `"grid"` |
| `settings/set` | `{"key":"import_commit_count","value":8}` | `null` |
| `settings/system` | `{"key":"default_space_id"}` | `"s"` |
| `settings/summary` | `{}` | `{"spaces":[{"id":"s","name":"照片","path":"/data/s","isDefault":true,"isAvailable":true,"containers":[]}],"default_space_id":"s","container_count":0,"link_count":0}` |
| `settings/path` | `{}` | `"/data/app.db"` |
| `settings/hint_level/get` | `{"override_value":null}` | `"full"` |
| `settings/hint_level/set` | `{"level":"brief"}` | `"brief"` |
| `settings/should_show_hint` | `{"kind":"first_init","override_value":"full"}` | `true` |

会话空闲时长、导入提交间隔和数量分别使用 `unlock_cache_seconds`、`import_commit_interval_seconds`、`import_commit_count`，均传 JSON 整数，范围依次为 0～86400 秒、1～60 秒和 1～100 个文件。

### 诊断

| 路径 | 请求 JSON | 成功响应的 data |
| --- | --- | --- |
| `diagnostics/export_logs` | `{"destination":"/tmp/logs.json"}` | `null` |

## 长任务、冲突与取消

每个会话同时执行一个普通业务请求，各会话的进度和冲突队列独立。第二个普通操作会收到 `BUSY`，进度、取消、冲突查询和冲突决议可通过其他连接并发执行。刷新、锁定、日志导出和临时预览也可以在传输期间执行。客户端应预留至少两条 HTTP 连接，避免等待长任务返回后才去处理其冲突。

1. 发送 `file/import/stream`、`file/export/stream` 或对应的 `mapped` 请求，保留原始调用直至返回最终结果。
2. 并发查询对应方向的 `transfer/conflicts`。返回 null 表示当前没有待决批次。收到批次时保留 `id` 及每项的 `target`。
3. 用同一批次的所有目标提交一次 `transfer/resolve_conflicts`。每项选择 `skip` 或允许的 `overwrite`。继续查询后续批次。
4. 用户取消时发送 `transfer/cancel`。只有可取消阶段的文件导入和导出才会受理。已提交文件不会回滚，打包和解包不接受取消。
5. 原始连接断开不会撤销已提交的操作。不要自动重试写入或删除。无法确认状态时，可停止整个实例并等待返回，再释放文件授权、清理中转文件、重新打开容器核对结果。停止服务会请求协作取消并等待在途业务结束。

```json
{"direction":"import","id":"<批次令牌>","resolutions":[{"target":"photo.jpg","action":"skip"}]}
```

## 进度订阅

通过 `ws://<address>/v1/events` 建立带认证头的 WebSocket。首帧给出当前快照，后续约每 150 毫秒采样一次，仅在变化时发送文本帧。每个实例最多同时接受 4 个订阅。客户端只读取通知，业务指令仍走 HTTP。

以下为事件字段节选。完整的 `data` 与 `transfer/progress` 相同，见 [Snapshot](../crates/veil-core/src/progress.rs)。短任务可能跳过中间状态，断线重连会重新取得当前快照。

```json
{"event":"progress","data":{"operation":"import","phase":"processing","completed_files":3,"total_files":8,"waiting_files":1}}
```

进度里的 `operation` 表示传输类别，包括 `import`、`export`、`import_package` 和 `export_package`。初始空闲状态的操作和阶段均为空字符串。进度字段使用 snake_case，容器视图和冲突批次沿用原生 camelCase 字段。

## 失败处理

| HTTP 状态 | 常用 code | 客户端处理 |
| --- | --- | --- |
| 400 | INVALID_REQUEST、INVALID_INPUT、INVALID_UPGRADE | 检查字段、路径、查询串和握手方式 |
| 401 | INVALID_SESSION | 丢弃失效令牌并重新解锁 |
| 401 | UNAUTHORIZED | 从可信的实例句柄重新取得凭证 |
| 404、405 | NOT_FOUND、METHOD_NOT_ALLOWED | 检查协议版本、路径和方法 |
          | 408、413、415 | REQUEST_TIMEOUT、REQUEST_TOO_LARGE、JSON_REQUIRED | 检查正文读取、路径列表长度和媒体类型 |
| 409 | BUSY、NOT_OPEN、DUPLICATE_IMPORT、IMPORT_CANCELLED | 核对当前操作与会话状态 |
| 422 | COMMIT_UNCERTAIN、IO、IMPORT_FILE_FAILED 等 | 业务未完成，核对文件、权限及已提交结果 |
| 429 | TOO_MANY_SUBSCRIBERS | 复用或关闭已有订阅 |
| 500 | INTERNAL_ERROR、STATE_UNAVAILABLE、UNEXPECTED_RESPONSE | 检查服务状态，必要时重新启动实例 |

收到 `COMMIT_UNCERTAIN` 时先重新读取容器状态，避免重复提交。HTTP 报文解析前的连接错误可能没有 JSON 响应。原生启动接口的空指针和缓冲类型也不使用上述 HTTP 状态码。

## 维护与验证

- [公共模型](../crates/veil-protocol/src/lib.rs) 定义请求大小、响应及事件。[独立路由参数](../crates/veil-protocol/src/params.rs) 定义路径和请求类型，[冲突决议](../crates/veil-protocol/src/request.rs) 定义目标和处理动作。
- [具名处理函数](../crates/veil-http/src/routes/) 直接调用[功能文件](service-refactor-appendix.md)。[会话签发入口](../crates/veil-http/src/api.rs) 负责将解锁结果和令牌一起返回。
- [Swift 客户端](../apps/veil-macos/Sources/VeilMac/Protocol/LocalTransport.swift) 与 [CLI 客户端](../crates/veil-cli/src/commands/client.rs) 使用相同的认证和响应约定。
- [本机监听](../crates/veil-http/src/lib.rs) 和 [原生生命周期接口](../crates/veil-macos-bridge/src/http.rs) 负责启动与停止。
- 执行 `cargo test --locked -p veil-cli -p veil-protocol -p veil-http -p veil-macos-bridge` 验证协议、真实回环通信和原生桥接流程。
