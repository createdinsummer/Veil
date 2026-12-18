# Veil Service 重构实施附录

[设计原则](service-refactor.md)说明如何划分功能。下表从业务功能直接链接到 Service 实现，也可按旧操作名或新 URL 查找对应文件。

**实施状态**　已从 `bb086de` 迁移 8 类、50 个功能文件。CLI、macOS 和 iOS 已接入 [54 条独立 POST 路由](local-protocol.md)。保留旧的 `POST /v1/call` 和原有 `GET /v1/events`。平台验证范围及基线故障见第 6 节。

## 1. 模块职责

| 模块 | 负责 | 边界 |
| --- | --- | --- |
| `veil-core` | 加解密、密钥派生、数据库连接、文件读写、锁、队列、进度等技术能力 | 不决定重名策略、容器登记规则、业务步骤顺序或客户端交互 |
| `veil-service` | 业务校验、会话与权限前提、流程编排、事务边界、冲突决议、恢复与结果 | 使用普通 Rust 类型，功能可直接测试，不需要启动 HTTP 或引入 Axum |
| `veil-http` | 回环监听、独立路由、认证、JSON 编解码、请求限制、并发准入、错误映射和进度推送 | 每条路由有明确处理函数。按类型接收参数并调用对应功能，不查询数据库、不编排业务 |
| `veil-protocol` | 客户端与服务端共用的公开请求、返回视图、错误和事件格式 | 只定义通信约定。不能依赖服务端实现、持有会话或公开含密钥的内部对象 |
| CLI、macOS、iOS | 界面、终端交互、系统授权、临时目录生命周期、调用接口和展示结果 | 复用同一套业务规则。用户选择文件后传本机可访问的路径 |
| `veil-macos-bridge` | Apple 客户端配置目录、启停服务、取得端点、记录和刷新日志 | 保留已有兼容符号，当前应用不再通过旧业务接口调用新功能 |

业务调用方向为 **HTTP → Service → Core**。公共协议模型供多个模块引用。Service 内的 `storage/` 负责解释 Veil 的表、登记与业务数据，Core 负责数据库连接等通用能力。

本轮不改磁盘格式、数据库结构、加密参数、锁语义、文件授权策略或界面交互。原有独立工具和进程存活查询协议保持原状。

## 2. 功能文件、兼容入口和独立路由

同一功能的不同阶段或不同参数形式共用一个实现文件。URL 和请求类型定义在 [params.rs](../crates/veil-protocol/src/params.rs)，具名处理函数和分类注册见 [HTTP 路由](../crates/veil-http/src/routes/mod.rs)。

表中第一列相对 `crates/veil-service/src/`。第三列省略 `POST /v1/` 前缀。例如 `space/create` 对应 `POST /v1/space/create`，直接定位到 `space/create.rs`。

第二列小写名称为旧版 JSON 操作。带 `action.` 的是 `command.action`，带 `task.` 的是 `command.action=operate` 下的 `task.kind`。大写开头的名称或 Rust 函数名用于定位现有内部能力。**内部**表示此次不新增对外接口。

### 2.1 空间

| 功能文件 | 兼容入口 | 独立路由 | 职责 |
| --- | --- | --- | --- |
| [`space/list.rs`](../crates/veil-service/src/space/list.rs) | `list_spaces` | `space/list` | 列出空间、可用性和容器视图 |
| [`space/create.rs`](../crates/veil-service/src/space/create.rs) | `create_space` | `space/create` | 创建空间，可绑定本机目录 |
| [`space/rename.rs`](../crates/veil-service/src/space/rename.rs) | `RenameSpace` | 内部 | 改展示名称，保留空间身份 |
| [`space/set_default.rs`](../crates/veil-service/src/space/set_default.rs) | `set_default_space` | `space/set_default` | 更新默认空间 |
| [`space/delete.rs`](../crates/veil-service/src/space/delete.rs) | `delete_space` | `space/delete` | 校验目录和使用状态，删除空间及磁盘内容 |
| [`space/delete_record.rs`](../crates/veil-service/src/space/delete_record.rs) | `delete_space_record` | `space/delete_record` | 只移除不可用空间的登记和关联缓存，保留磁盘内容 |

### 2.2 容器

| 功能文件 | 兼容入口 | 独立路由 | 职责 |
| --- | --- | --- | --- |
| [`container/recent.rs`](../crates/veil-service/src/container/recent.rs) | `list_recents` | `container/recent` | 读取最近访问记录 |
| [`container/resolve.rs`](../crates/veil-service/src/container/resolve.rs) | `action.resolve_container`、`action.prepare_container` | `container/resolve`、`container/resolve/prepare` | 按名称、标识、目录或链接定位，区分检查登记与取得可复用句柄 |
| [`container/register.rs`](../crates/veil-service/src/container/register.rs) | `action.register_container` | `container/register` | 验证口令后登记目录 |
| [`container/unregister.rs`](../crates/veil-service/src/container/unregister.rs) | `UnregisterContainer` | 内部 | 解除本机登记，保留数据 |
| [`container/create.rs`](../crates/veil-service/src/container/create.rs) | `create_container`、`CreateContainer`、`CreateInSpace`、`action.prepare_create`、`action.commit` | `container/create` 及其 `prepare`、`commit` 子路径 | 保留指定空间创建并打开、CLI 准备后提交两种流程 |
| [`container/open.rs`](../crates/veil-service/src/container/open.rs) | `open_container` | `container/open` | 解锁、建立会话并返回视图 |
| [`container/lock.rs`](../crates/veil-service/src/container/lock.rs) | `lock` | `container/lock` | 释放当前会话和相关资源 |
| [`container/refresh.rs`](../crates/veil-service/src/container/refresh.rs) | `refresh` | `container/refresh` | 刷新当前视图 |
| [`container/info.rs`](../crates/veil-service/src/container/info.rs) | `task.info` | `container/info` | 汇总身份、文件、占用和类型分布 |
| [`container/disk_usage.rs`](../crates/veil-service/src/container/disk_usage.rs) | `DiskUsage` | 内部 | 计算磁盘占用 |
| [`container/metadata.rs`](../crates/veil-service/src/container/metadata.rs) | `task.metadata`、`ReadMetadataSnapshot` | `container/metadata` | 对外仅提供展示摘要，原始快照留在服务内部 |
| [`container/rename.rs`](../crates/veil-service/src/container/rename.rs) | `rename_container` | 内部 | 修改容器名称 |
| [`container/copy.rs`](../crates/veil-service/src/container/copy.rs) | `MoveContainer` | 内部 | 跨空间创建新身份的独立副本，保留源容器 |
| [`container/validate_password.rs`](../crates/veil-service/src/container/validate_password.rs) | `action.validate_password` | `container/validate_password` | 校验新口令，保留现有规则 |
| [`container/change_password.rs`](../crates/veil-service/src/container/change_password.rs) | `task.change_password` | `container/change_password` | 普通改密和完整密钥轮换，保留中断恢复 |
| [`container/delete.rs`](../crates/veil-service/src/container/delete.rs) | `delete_container` | `container/delete` | 校验使用状态，清理登记、缓存和容器目录 |

### 2.3 文件和目录

| 功能文件 | 兼容入口 | 独立路由 | 职责 |
| --- | --- | --- | --- |
| [`file/list.rs`](../crates/veil-service/src/file/list.rs) | `task.list` | `file/list` | 返回文件摘要 |
| [`file/list_children.rs`](../crates/veil-service/src/file/list_children.rs) | `ListChildren` | 内部 | 分页读取直接子项 |
| [`file/exists.rs`](../crates/veil-service/src/file/exists.rs) | `task.path_kind` | `file/exists` | 区分文件、目录和缺失，保留规范化路径 |
| [`file/create_directory.rs`](../crates/veil-service/src/file/create_directory.rs) | `create_directory`、`CreateDirectory` | `file/create_directory` | 校验父目录和名称，创建目录 |
| [`file/import.rs`](../crates/veil-service/src/file/import.rs) | `import_files`、`stream_import_files`、`task.import`、`CollectImport`、`PrepareImport`、`CommitImport` | `file/import`、`file/import/stream`、`file/import/mapped` | 普通、流式、指定目标导入，保留各自的路径和冲突语义 |
| [`file/export.rs`](../crates/veil-service/src/file/export.rs) | `export_file`、`stream_export_files`、`task.export` | `file/export`、`file/export/stream`、`file/export/mapped` | 精确目标、批量导出及 CLI 输出位置，保留覆盖规则 |
| [`file/preview.rs`](../crates/veil-service/src/file/preview.rs) | `preview_to_path`、`export_preview`、`preview_file` | `file/preview`、`file/preview/export` | 限量预览与外部打开分开处理。内存预览仅供兼容接口使用 |
| [`file/delete.rs`](../crates/veil-service/src/file/delete.rs) | `remove_path`、`task.remove` | `file/delete` | 逻辑删除、提交后回收密文，区分文件与子树 |
| [`file/move.rs`](../crates/veil-service/src/file/move.rs) | `task.move` | `file/move` | 校验目标，移动或重命名，返回实际路径 |
| [`file/rename.rs`](../crates/veil-service/src/file/rename.rs) | `rename_file` | 内部 | 保留已有重命名入口，与移动共享路径规则 |
| [`file/compare.rs`](../crates/veil-service/src/file/compare.rs) | `compare_files`、`check_file_conflict` | 内部 | 版本、内容与目标冲突判断 |

### 2.4 传输控制

| 功能文件 | 兼容入口 | 独立路由 | 职责 |
| --- | --- | --- | --- |
| [`transfer/progress.rs`](../crates/veil-service/src/transfer/progress.rs) | `transfer_progress` | `transfer/progress` | 读取当前实例的传输快照 |
| [`transfer/cancel.rs`](../crates/veil-service/src/transfer/cancel.rs) | `cancel_transfer` | `transfer/cancel` | 请求协作取消，返回是否首次受理 |
| [`transfer/conflicts.rs`](../crates/veil-service/src/transfer/conflicts.rs) | `poll_import_conflicts`、`poll_export_conflicts` | `transfer/conflicts` | 按方向读取待决批次 |
| [`transfer/resolve_conflicts.rs`](../crates/veil-service/src/transfer/resolve_conflicts.rs) | `resolve_import_conflicts`、`resolve_export_conflicts` | `transfer/resolve_conflicts` | 按方向、令牌和目标核对整批决议 |

### 2.5 备份与还原

| 功能文件 | 兼容入口 | 独立路由 | 职责 |
| --- | --- | --- | --- |
| [`package/pack.rs`](../crates/veil-service/src/package/pack.rs) | `export_package`、`action.prepare_pack`、`action.commit`、`PreparePack` | `package/pack` 及其 `prepare`、`commit` 子路径 | 检查输出、生成一致备份并返回统计 |
| [`package/unpack.rs`](../crates/veil-service/src/package/unpack.rs) | `import_package`、`action.prepare_unpack`、`action.commit` | `package/unpack` 及其 `prepare`、`commit` 子路径 | 验证、还原、登记，保留图形端打开行为 |

### 2.6 容器链接

| 功能文件 | 兼容入口 | 独立路由 | 职责 |
| --- | --- | --- | --- |
| [`link/create.rs`](../crates/veil-service/src/link/create.rs) | `action.prepare_link`、`action.commit` | `link/create/prepare`、`link/create/commit` | 准备并写出链接，不覆盖已有文件 |
| [`link/resolve.rs`](../crates/veil-service/src/link/resolve.rs) | `resolve_link_target`、`resolve_link_veil_dir` | 内部 | 校验链接并查找已登记的容器 |
| [`link/recover.rs`](../crates/veil-service/src/link/recover.rs) | 容器定位中的链接恢复逻辑 | 内部 | 按现有缓存与身份规则恢复缺失链接 |

### 2.7 设置

| 功能文件 | 兼容入口 | 独立路由 | 职责 |
| --- | --- | --- | --- |
| [`settings/get.rs`](../crates/veil-service/src/settings/get.rs) | `get_preference` | `settings/get` | 读取用户设置，保留 JSON 原始类型 |
| [`settings/set.rs`](../crates/veil-service/src/settings/set.rs) | `set_preference`、`set_unlock_cache`、`set_import_commit_interval`、`set_import_commit_count` | `settings/set` | 保存用户设置，按键校验类型、范围和单位 |
| [`settings/system.rs`](../crates/veil-service/src/settings/system.rs) | `get_system_setting` | `settings/system` | 读取允许展示的系统设置 |
| [`settings/summary.rs`](../crates/veil-service/src/settings/summary.rs) | `action.config_summary` | `settings/summary` | 空间及登记摘要 |
| [`settings/path.rs`](../crates/veil-service/src/settings/path.rs) | `action.config_path` | `settings/path` | 返回应用配置路径 |
| [`settings/hint_level.rs`](../crates/veil-service/src/settings/hint_level.rs) | `action.effective_hint_level`、`action.set_hint_level` | `settings/hint_level/get`、`settings/hint_level/set` | 读取生效级别或保存偏好 |
| [`settings/should_show_hint.rs`](../crates/veil-service/src/settings/should_show_hint.rs) | `action.should_show_hint` | `settings/should_show_hint` | 判断提示资格，按原规则登记已展示状态 |

### 2.8 诊断

| 功能文件 | 兼容入口 | 独立路由 | 职责 |
| --- | --- | --- | --- |
| [`diagnostics/export_logs.rs`](../crates/veil-service/src/diagnostics/export_logs.rs) | `export_logs` | `diagnostics/export_logs` | 向新文件写出日志，禁止覆盖 |

现有 `command`（`Request::Command`）和 `action.operate`（`Command::Operate`）只是分发入口。它们和 Rust 侧的 `OperateContainer`、`OperatePrepared` 一样，按具体动作归入上表，不设同名新路由。进程存活检查 `CheckExecution` 留在 `execution/`，文件类型识别 `GuessMime` 复用 Core。队列、目录缓存、后台回收和锁管理属于支撑能力，不单独开放网络路由。

### 2.9 旧代码定位

下表仅用于对照 `bb086de`。当前的旧协议转换见 [protocol.rs](../crates/veil-service/src/protocol.rs) 和 [protocol/command.rs](../crates/veil-service/src/protocol/command.rs)。Rust 枚举适配在 [session/legacy.rs](../crates/veil-service/src/session/legacy.rs)，共享执行上下文在 [session/runtime.rs](../crates/veil-service/src/session/runtime.rs)，实例内计划与句柄在 [session/command.rs](../crates/veil-service/src/session/command.rs)。

| 要改的行为 | 迁移前优先查看的位置（相对 `crates/veil-service/src/`） |
| --- | --- |
| 入口参数、返回类型、并发约束 | `protocol.rs::execute`、`session/command.rs`、`session.rs::execute_inner` 和 `execute_registered`。网络准入另见 `veil-http/src/api.rs` |
| 空间与容器登记、复制、删除 | `spaces.rs`、`config.rs`、`storage/app.rs`，先核对会话在何时释放 |
| 容器定位、创建、备份、链接 | `commands.rs`、`workflow.rs`、`package.rs`、`link.rs`，先区分准备与提交 |
| 文件操作、改密 | `operations.rs` 中查操作名称，`veil_ops.rs` 中查 `VeilManager` 的对应方法 |
| 导入导出、取消和冲突 | `session.rs`、`command_transfer.rs`、`import_pipeline.rs`、`export_pipeline.rs`、`transfer_conflicts.rs` |
| 设置、提示、日志导出 | `session.rs::execute_registered`、`hints.rs`、`protocol.rs::export_logs` |

## 3. 模块迁移与通信接入

### 3.1 Rust 模块迁移

- `link`、`package`、`session` 已迁到同名目录的 `mod.rs`。原有 Rust 调用路径通过重导出和薄适配保留，新增功能可直接调用对应文件中的具名函数。
- `session/` 维护会话状态与资源生命周期，`storage/` 维护业务数据访问，`execution/` 维护执行身份和存活查询。文件导入、导出各自决定管线调用时机、路径映射和提交语义。管线保留扫描、并行处理和调度。
- `transfer/queue.rs` 只维护有界队列和容量。批次发放归 `conflicts.rs`，令牌、目标和决议完整性检查归 `resolve_conflicts.rs`。旧调用和新路由共享同一实例的任务登记。

### 3.2 HTTP 只做通信

每个独立路由有具名处理函数。按分类注册，顶层路由只组合分类和公共中间件。小型处理函数可以和同类路由注册放在一起，避免为一行转发再引入一层。功能主体始终只有一个 Service 文件。

以最近访问为例，入口到查询的调用关系如下。

```text
POST /v1/container/recent   请求体 {}
    → veil-http/src/routes/container.rs   recent 处理函数
    → veil-service/src/container/recent.rs   execute
    → storage/app.rs   读取 recent_div，按 updated_at 降序、record_key 升序取前 6 条
```

网络层负责提取认证状态、解码和返回统一响应。查询表名、条数、排序语义和展示字段由 Service 决定。阻塞的数据库与文件操作继续在阻塞任务池中执行。单独测试 `recent::execute` 时不创建 HTTP 服务。

新路由直接调用具名业务入口，禁止重新构造 `Request → ServiceRequest → ContainerOperation` 整条分发链。公共函数可以负责认证、执行环境或错误转换，不接受业务名称再做一次全局分发。

## 4. 迁移期间必须保持的行为

| 范围 | 约束与检查点 |
| --- | --- |
| 客户端兼容 | 先让旧入口调用已抽出的同一功能，再接入独立路由。新路由用 URL 指定动作，JSON 只带参数，无参传 `{}`。旧 `/v1/call` 仍接受原有标签。不得在写请求失败后自动改用旧接口重发 |
| 参数与结果 | 沿用 `status/data/unstable` 和错误 `code/message`、可选 `path`。保持字段名、类型、空值、未知字段校验、HTTP 状态和 CLI 本地化参数一致 |
| 会话和计划 | 实例间隔离。定位句柄允许本实例复用，单次计划提交前取走。提交核验令牌与计划类型，新准备成功后旧令牌失效。保持 CLI 先准备、再询问口令、最后提交的顺序 |
| 并发 | 新旧路由共享同一实例、普通操作许可、进度及冲突队列。普通请求争用时返回 `BUSY`。进度、取消、冲突查询与决议、刷新、锁定、日志导出和临时预览继续允许并发。许可随实际工作释放 |
| 冲突与取消 | 冲突请求明确 `direction` 为 `import` 或 `export`。校验批次、目标和完整决议，保留跳过、覆盖、整批中止和后续统一选择。取消不会撤回已提交文件。停服时等待在途工作退出 |
| 文件与预览 | 网络只传路径、参数、元数据和结果。保留 CLI 相对路径、目标重命名和图形端目录选择差异。受限预览保留类型检查与 16 MiB 上限，外部打开保留原读取语义。禁止覆盖临时目标，保留 `unstable`，不占用前台进度 |
| 安全与日志 | 仅监听回环地址，保留每实例凭证、HTTP 和 WebSocket 鉴权、1 MiB 请求上限及现有超时、订阅限制。口令、凭证和原始元数据不得写回或记入日志。保留脱敏上下文和失败去重 |
| 持久化 | 保留锁顺序、版本检查、独立复制、事务提交、异步回收与故障恢复。出现 `COMMIT_UNCERTAIN` 时先核对状态。iOS 外部授权和临时副本保持到实际工作结束 |
| 进度与平台 | 保留 `GET /v1/events` 的 WebSocket 握手及通知格式。Swift 两端共用网络客户端，断线后通过 HTTP 查询进度。CLI 继续使用 HTTP 进度和冲突控制 |

不同入口的参数和结果不强行合并。旧 CLI 的 `id`、`password` 与任务参数在新路径上保留，去掉仅用于路由的 `operation`、`action`、`task.kind`。同一路径同时接受会话和已定位容器时，先写清两种输入的互斥条件、返回视图和错误测试，拒绝歧义组合。每个新接口启用前，在[协议文档](local-protocol.md)写出实际请求与响应示例。

## 5. 迁移记录和兼容范围

- [x] **0　建立基线。** 核对 [Request](../crates/veil-protocol/src/request.rs)、[Command 与 ContainerTask](../crates/veil-protocol/src/command.rs)、[ServiceRequest](../crates/veil-service/src/session/legacy.rs) 和 [ContainerOperation](../crates/veil-service/src/operations.rs) 与第 2 节的对应关系。
- [x] **1　最近访问。** 校验空列表、同时间排序和前六条截取。
- [x] **2　空间读写。** 校验名称、重复目录、无效路径和重新打开后的登记。创建和列表共享空间快照查询。
- [x] **通信接入。** [回环测试](../crates/veil-http/tests/routes.rs)核对新旧入口的返回、鉴权、错误、共享状态和忙状态。写操作使用隔离目录。
- [x] **3　常规功能。** 已迁移设置、诊断、空间、容器和文件浏览。删除、仅移除登记、复制和改密分别验证副作用。
- [x] **4　两阶段操作。** 已迁移容器定位、创建、链接和打包还原。验证令牌跨实例、替换、错用、重放和提交失败，保留 CLI 准备、询问和提交顺序。
- [x] **5　传输。** 验证批量冲突、取消后重试、同名决议、并行预览、锁定、断开连接和等待决议时停服。超过请求体上限的文件按本机路径传入。
- [x] **6　收尾。** 三个客户端已改用独立路由。保留兼容接口及回归用例，同步更新 README、协议示例和本索引。

**兼容入口移除条件**　旧 JSON 操作及 `/v1/call` 需等仍受支持的外部调用方完成迁移，再按协议版本处理。Rust 枚举与重导出需确认下游已迁移并安排公开 API 变更。Apple 旧业务符号需确认已发布客户端和桥接库不再依赖其 ABI。启停、端点、日志、配置目录及事件订阅仍在使用。新客户端不会在写入失败后切换接口重发。

若某批出现回归，先切回已验证的入口并回退该批代码。涉及文件写入时先核对磁盘与数据库状态，代码回退不能撤销已提交的用户数据。

## 6. 验收与测试

后续新增或修改功能时按以下清单复核。

- [ ] 从功能名或 URL 可以定位 Service 文件。入口读得出正常流程、关键分支、锁和写入边界。
- [ ] 修改一条专属业务规则只涉及该功能及其测试。新增功能无需给多个全局枚举和 `match` 同时加分支。
- [ ] 入口可脱离 HTTP 测试。旧入口和新路由共用业务实现，成功、失败、取消及恢复行为有对应断言。
- [ ] 已核对 CLI、macOS、iOS 的实际调用方。未向网络开放仅供内部使用的能力。
- [ ] 文件与函数注释和现有代码保持同等详细程度。新旧接口差异、验证命令与遗留问题已记录。

从仓库根目录执行下列检查。日常先运行本功能测试，涉及平台和传输的批次再扩大覆盖范围。

```bash
# 全工作区编译检查、完整 Service 测试与客户端、协议回环测试
cargo check --locked --workspace --all-targets
cargo test --locked -p veil-service
cargo test --locked -p veil-protocol -p veil-http -p veil-cli -p veil-macos-bridge

# 跨平台业务流程、锁、并发、删除及故障恢复
cargo test --locked -p veil-service --test desktop_workflow_tests --test mobile_workflow_tests
cargo test --locked -p veil-service --test concurrency_tests --test locking_api_tests --test deletion_workflow_tests
cargo test --locked -p veil-service --features fault-injection --test storage_fault_tests
cargo test --locked -p veil-service --test veil_ops_tests

# macOS 使用独立应用数据目录。先生成测试所需的 Rust 桥接库
cargo build --locked -p veil-macos-bridge
VEIL_APP_DATA_DIR="$(mktemp -d)" VEIL_NATIVE_TESTS=1 swift test --package-path apps/veil-macos --disable-sandbox

# iOS 在具备 Apple SDK、Rust 目标及 XcodeGen 的机器上构建
bash scripts/ios/build.sh simulator
bash scripts/ios/build.sh device
```

### 本轮验证记录

起始提交为 `bb086de`，工作区已有 README 导航修改和两份重构文档。验证环境为 macOS 27.2 arm64、Rust 与 Cargo 1.97.1。重构前的 60 个 Service 单元测试通过。`veil_ops_tests` 中的 `test_add_file_destination_replaces_existing` 和 `test_change_password_full_reencrypts_ciphertext` 均复现旧密文未及时回收的问题。

同步覆盖和完整轮换现在只在确认提交后复核本次替换的旧密文。仍有引用、租约有效、名称无效或数据库繁忙时保留文件，回收失败留待后续清理。原有两个断言均未修改，20 个 `veil_ops_tests` 用例已全部通过。

| 验证范围 | 本轮结果 |
| --- | --- |
| 工作区与格式 | 全目标编译检查、变更 Rust 文件的 rustfmt 和 `git diff --check` 通过。Clippy 正常完成，仍有未使用方法和代码风格警告 |
| Service | 148 项通过，包含 71 个单元测试。另行启用故障注入，12 项通过 |
| CLI、协议、HTTP、macOS 桥接 | 93 项通过，包括新旧入口交叉调用、鉴权、断线、忙状态和计划令牌检查 |
| 协议示例 | 54 条路由与注册项一致，55 份请求示例按实际参数类型反序列化通过。两种删除请求共用一条路由。另核对 21 份命令及冲突响应的编码和解码 |
| macOS | 启用原生桥接，使用隔离应用目录，38 项 Swift 测试通过 |
| iOS | 模拟器和真机目标均通过无签名构建。当前环境未安装模拟器运行时，未在模拟器或真机上运行应用 |

进一步核对 [本机通信协议](local-protocol.md)、[SQLite 存储设计](sqlite-storage-design.md) 和 [测试场景](test-scenarios.md)。
