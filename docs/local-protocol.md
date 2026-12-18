# Veil 本机通信协议 v1

Veil 在应用进程内按需启动 Rust 服务。CLI、macOS 与 iOS 均通过 HTTP 发送 JSON 命令。Swift 两端共用 WebSocket 进度订阅，订阅断开后使用 HTTP 查询。CLI 在等待冲突决议期间通过 HTTP 查询进度。导入、导出、打包和预览均使用本机路径，Rust 直接读写文件。启动失败时向调用方报错，不切换到旧的业务桥接接口。客户端错误记录和日志刷新保留进程内调用，通信失败时仍能记录诊断。

## 启动和停止

一个客户端持有一个服务实例。实例之间隔离凭证、当前解锁的容器、进度及冲突队列，仍共用本机应用数据库与磁盘文件。一个服务实例可同时托管多个容器会话。会话令牌只在签发它的实例内有效。

| 步骤 | Rust | Swift 经 C 接口调用 |
| --- | --- | --- |
| 启动 | `veil_http::Server::start()` | `veil_http_start()`，失败返回空指针 |
| 取得端点 | `server.address()` 和 `server.token()` | `veil_http_endpoint(server)`，成功返回 kind 0 的 JSON，失败返回 kind 1 的错误文本 |
| 归还端点缓冲 | 借用的令牌随实例存活 | 复制后调用一次 `veil_buffer_free(buffer)`，错误缓冲也要归还 |
| 停止 | 释放 Server | 后台线程调用一次 `veil_http_stop(server)`，不要并发读取端点 |

iOS 在创建首个服务前调用一次 `veil_configure_app_data_dir` 设置应用私有目录。原生返回的端点形如 `{"address":"127.0.0.1:49152","token":"<本次启动的凭证>"}`。端口由系统动态分配，凭证来自 32 字节操作系统随机数，编码为 64 个十六进制字符。

只向持有端点的可信客户端提供服务。凭证可用来执行删除、导出等操作，禁止写入日志、地址栏、查询串和持久配置。HTTP 和 WebSocket 握手都必须携带一个 `Authorization: Bearer <token>` 请求头。客户端使用本次启动得到的回环地址，关闭响应缓存，停止后丢弃地址和凭证。该协议仅用于本机，不提供远程访问。

## 容器会话

每次打开或者创建都独立认证。同一容器可以有多个会话，关闭其中一个不影响其他会话。会话不包含用户信息。

| 请求 | JSON 正文 | 成功时的 data |
| --- | --- | --- |
| POST /v1/session/open | `{"path":"/path/to/container","password":"<口令>"}` | `{"token":"<会话令牌>","container":{...}}` |
| POST /v1/session/create | `{"space":"<空间 ID>","name":"示例","password":"<口令>"}` | 同上 |

以上请求只带端点认证。后续使用该容器的 HTTP 请求和 WebSocket 握手同时发送两个请求头。

```http
Authorization: Bearer <启动服务时取得的端点凭证>
X-Veil-Session: <打开容器时取得的会话令牌>
```

客户端在内存中保存会话令牌，切换会话后重新订阅进度。令牌不能写入日志、URL 或磁盘。携带该令牌向 `/v1/container/lock` 提交 `{}` 可关闭会话。已经取得快照的工作可能继续，等待交互的传输会收到取消请求。通过本实例的改密接口成功修改密码后，池内该容器的会话全部撤销。客户端必须重新解锁。

旧版 `container/open` 和 `container/create` 仍使用独立的兼容会话。省略会话头会访问兼容入口，提供无效或重复的会话头则返回 401，不会回退。会话令牌不能替代命令计划令牌或端点凭证。

## 调用示例

向 `http://<address>/v1/<分类>/<功能>` 发起 POST。URL 指定动作，正文只包含参数。无参也要提交 `{}`，数组和未知字段返回 `INVALID_REQUEST`。请求体是一个 UTF-8 JSON 对象，大小上限为 1 MiB，包含分块传输的累计正文。请求头和正文各有 10 秒读取期限，业务运行时间另计。以下示例假定已打开容器。

```http
POST /v1/file/import/stream HTTP/1.1
Host: 127.0.0.1:49152
Authorization: Bearer <token>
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
| `container/create` | `{"space":"s","name":"相册","password":"<口令>"}` | `{"name":"相册","id":"c","path":"/data/s/c","createdAt":"2026-01-01T00:00:00Z","files":[],"directories":[]}` |
| `container/create/prepare` | `{"target":"相册","link_output":"/tmp/相册.veil-link","work_name":"照片","work_root":null,"dedicated":false,"portable":false}` | `{"id":"p","directory":"/data/s/c","portable_mode":false}` |
| `container/create/commit` | `{"id":"p","password":"<口令>"}` | `{"name":"相册","link_path":"/tmp/相册.veil-link","directory":"/data/s/c"}` |
| `container/open` | `{"path":"/data/s/c","password":"<口令>"}` | `{"name":"相册","id":"c","path":"/data/s/c","createdAt":"2026-01-01T00:00:00Z","files":[],"directories":[]}` |
| `container/lock` | `{}` | `null` |
| `container/refresh` | `{}` | `{"name":"相册","id":"c","path":"/data/s/c","createdAt":"2026-01-01T00:00:00Z","files":[],"directories":[]}` |
| `container/info` | `{"id":"h","password":"<口令>"}` | `{"metadata":{"veil_id":"c","veil_name":"相册","created_at":"2026-01-01T00:00:00Z","files":[]},"disk_usage":65536,"mime_distribution":{}}` |
| `container/metadata` | `{"id":"h","password":"<口令>"}` | `{"veil_id":"c","veil_name":"相册","created_at":"2026-01-01T00:00:00Z","files":[]}` |
| `container/validate_password` | `{"password":"<口令>"}` | `null` |
| `container/change_password` | `{"new":"<新口令>","full":false,"id":"h","password":"<口令>"}` | `null` |
| `container/delete` | `{"id":"c"}` | `[{"id":"s","name":"照片","path":"/data/s","isDefault":true,"isAvailable":true,"containers":[]}]` |

`resolve` 只检查定位，`resolve/prepare` 返回的 `h` 可在同一实例重复使用。创建、备份、还原和写链接先 prepare，检查成功后才提示输入口令，最后提交对应的 commit。写链接无须口令。核对令牌和计划类型后即取走计划，提交失败不能重放。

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
| `package/unpack` | `{"path":"/tmp/x.veil","space":"s","password":"<口令>"}` | `{"name":"相册","id":"c","path":"/data/s/c","createdAt":"2026-01-01T00:00:00Z","files":[],"directories":[]}` |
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

原免密时长、导入提交间隔和数量分别使用 `unlock_cache_seconds`、`import_commit_interval_seconds`、`import_commit_count`，均传 JSON 整数，范围依次为 0～86400 秒、1～60 秒和 1～100 个文件。

### 诊断

| 路径 | 请求 JSON | 成功响应的 data |
| --- | --- | --- |
| `diagnostics/export_logs` | `{"destination":"/tmp/logs.json"}` | `null` |

## 兼容入口 POST /v1/call

现有 CLI 和两个 Swift 客户端使用上方独立路由。兼容入口仍接受下表的原始标签，与新路由共用凭证、会话、计划、许可和冲突队列。写入失败或断线后不得自动更换接口重发。

`operation` 必填。下表列出各操作的其余字段。字符串列表用 `[]` 表示，可选字段用 `?` 标记。无参命令只传 `operation`，未知字段和未知操作均拒绝。路径指向 Rust 所在设备，图形端传本机绝对路径，CLI 仍可使用相对路径。容器内的 `name`、`names`、`directory` 使用逻辑路径，空目录字符串表示容器根目录。

| operation | 其余字段 | 成功时的 data |
| --- | --- | --- |
| `command` | command，见下节 | 对应动作的展示数据 |
| `export_logs` | destination | null，排他创建日志文件 |
| `list_spaces` | 无 | 空间列表 |
| `list_recents` | 无 | 最近容器列表 |
| `create_space` | name, path? | 空间列表 |
| `delete_space` | id | 删除空间及内容后的列表 |
| `delete_space_record` | id | 仅移除失效登记后的列表 |
| `delete_container` | id | 删除容器后的空间列表 |
| `create_container` | space, name, password | 容器视图 |
| `open_container` | path, password | 容器视图 |
| `refresh` | 无 | 容器视图 |
| `lock` | 无 | null |
| `create_directory` | directory, name | 容器视图 |
| `remove_path` | name | 容器视图 |
| `import_files`、`stream_import_files` | sources[], directory | 容器视图 |
| `preview_to_path` | name, destination | null，受类型及 16 MiB 上限约束 |
| `export_preview` | name, destination | null，临时文件不占前台传输进度槽 |
| `export_file` | name, destination | null，另看外层 unstable |
| `stream_export_files` | names[], destination | null |
| `import_package` | path, space, password | 已还原并打开的容器视图 |
| `export_package` | destination | null |
| `poll_import_conflicts`、`poll_export_conflicts` | 无 | 冲突批次或 null |
| `resolve_import_conflicts`、`resolve_export_conflicts` | id, resolutions[] | null |
| `transfer_progress` | 无 | 完整进度快照 |
| `cancel_transfer` | 无 | 布尔值，是否首次接受取消 |
| `get_preference`、`get_system_setting` | key | 设置值，保留 JSON 原始类型 |
| `set_preference` | key, value | null |
| `set_default_space` | id | null |
| `set_unlock_cache`、`set_import_commit_interval` | seconds，非负整数 | null |
| `set_import_commit_count` | count，正整数 | null |

预览沿用 iOS 已有的文件流程。客户端创建受保护的独立临时目录，调用 `export_preview` 或限量的 `preview_to_path`，成功后使用已经指定的路径，预览结束或锁定时清理明文。原生内存预览 `preview_file` 在 HTTP 上返回 `PATH_REQUIRED`。相册导入应先将选中内容暂存到应用目录。外部文件授权和临时文件必须保留至业务确实结束。

### 兼容命令定位与两阶段提交

旧客户端使用 `POST /v1/call`。需要选择器或准备阶段的业务使用 `operation=command`，内层 `action` 和 `task.kind` 的完整字段见[命令模型](../crates/veil-protocol/src/command.rs)。CLI 和内嵌服务共享当前工作目录，命令行的相对路径按该目录解释。

```json
{"operation":"command","command":{"action":"prepare_container","selector":"example.veil-link"}}
```

定位成功后使用返回的 `data.id` 操作该容器。这个令牌可以在同一实例的交互终端里复用，不能代替容器密码。文件列表和信息只返回展示字段，数据密钥与版本链留在服务内部。

```json
{"operation":"command","command":{"action":"operate","id":"<定位令牌>","password":"<本次口令>","task":{"kind":"import","source":"/tmp/photo.jpg","destination":"album/cover.jpg"}}}
```

| action | 用途与返回值 |
| --- | --- |
| `prepare_container` | 解析选择器，返回 id、容器名、目录与恢复链接 |
| `operate` | 使用定位令牌执行 info、metadata、list、path_kind、move、remove、change_password、import 或 export |
| `prepare_create`、`prepare_pack`、`prepare_unpack`、`prepare_link` | 在提示口令前检查选项并返回 id 和展示字段 |
| `commit` | 消费准备令牌，提交创建、打包、解包或链接计划。只有写出链接不需要 password |
| `resolve_container`、`register_container`、`validate_password` | 检查登记、验证容器并登记、校验新口令，成功为 null |
| `config_summary`、`config_path` | 配置展示摘要、应用数据库路径 |
| `effective_hint_level`、`should_show_hint`、`set_hint_level` | 读取生效级别、判断并登记提示、保存级别 |

每个会话保留一份定位结果或计划。新的准备成功后旧令牌失效。提交时先取走计划，失败后需核对磁盘状态并重新准备。命令中与路径有关的错误可能带有可选的 `path` 字段，仅供终端本地化展示。不要记录请求体或响应原文。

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
| 400 | INVALID_REQUEST、INVALID_INPUT、PATH_REQUIRED、INVALID_UPGRADE | 检查字段、路径、查询串和握手方式 |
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

- [公共模型](../crates/veil-protocol/src/lib.rs) 定义请求大小、响应及事件。[独立路由参数](../crates/veil-protocol/src/params.rs) 定义路径和请求类型，[旧请求枚举](../crates/veil-protocol/src/request.rs) 定义兼容操作字段。
- [具名处理函数](../crates/veil-http/src/routes/) 直接调用[功能文件](service-refactor-appendix.md)。[旧协议适配](../crates/veil-service/src/protocol.rs) 保留带标签的调用，原生 C 接口继续保留原来的缓冲类型。
- [Swift 客户端](../apps/veil-macos/Sources/VeilMac/Protocol/LocalTransport.swift) 与 [CLI 客户端](../crates/veil-cli/src/commands/client.rs) 使用相同的认证和响应约定。
- [本机监听](../crates/veil-http/src/lib.rs) 和 [原生生命周期接口](../crates/veil-macos-bridge/src/http.rs) 负责启动与停止。
- 执行 `cargo test --locked -p veil-cli -p veil-protocol -p veil-http -p veil-macos-bridge` 验证协议、真实回环通信和原有桥接流程。
