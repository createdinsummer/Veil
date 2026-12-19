# Veil

Veil 是一个 Work 模型的加密文件工具。CLI 通过 `.veil-link` 定位 Veil，`veil_dir` 保存加密元数据和独立加密的文件内容，打包命令再把 Veil 整理为可传输的单个 `.veil` 文件。

## 文档导航

| 文档 | 适合读者 | 主要范围 |
| --- | --- | --- |
| [CLI 使用说明](crates/veil-cli/README.md) | 命令使用者、运维和脚本维护者 | 参数、工作流、配置、链接、打包解包和 CLI 限制 |
| [核心库说明](crates/veil-core/README.md) | 库维护者、格式维护者 | 存储模型、模块职责、磁盘格式、密钥流程、恢复和并发语义 |
| [本机通信协议 v1](docs/local-protocol.md) | 客户端和服务端开发者 | CLI、macOS 与 iOS 共用的 HTTP + JSON 接口、进度订阅、文件路径和会话生命周期 |
| [后端重构原则](docs/service-refactor.md) · [实施附录](docs/service-refactor-appendix.md) | 后端与客户端维护者 | Core 按能力组织，Service 按 8 类业务划分为 50 个功能文件，附 54 条独立路由索引 |
| [SQLite 存储改造设计](docs/sqlite-storage-design.md) | 后续开发者 | 目标表结构、SQLCipher、文件级并发、双密钥轮值及开发验收清单；已接入新存储及恢复测试 |
| [密码强度测试工具](crates/veil-brute-force/README.md) | 授权测试者、安全评审者 | 支持范围、攻击模式、线程模型、历史记录和安全边界 |
| [录屏转长截图](crates/veil-scrollshot/README.md) | 独立工具使用者、库集成开发者 | 垂直滚动录屏拼接、固定栏识别和回滚去重 |

## 产品定位

Veil 面向需要长期保管、迁移和备份本地文件的用户。它不依赖云端服务，Veil 身份由稳定的 `veil_id` 表示，展示名称和磁盘路径变化不会改变身份。

项目包含以下主要部分：

| 组件 | 职责 |
| --- | --- |
| `veil-core` | 加密、数据库连接、版本比较、执行身份和打包格式等底层能力 |
| `veil-service` | 按功能组织业务流程，例见[文件导入](crates/veil-service/src/file/import.rs)、[删除空间](crates/veil-service/src/space/delete.rs)和[移除登记](crates/veil-service/src/space/delete_record.rs) |
| `veil-protocol` | 独立路由的路径和请求类型、展示数据、错误与进度事件 |
| `veil-http` | 进程内回环服务、鉴权、请求准入、按功能路由和进度订阅 |
| `veil-cli` | 用户命令、密码输入、链接恢复、Veil 打包和解包 |
| `veil-brute-force` | 对自行创建并通过 `veil pack` 生成的 `.veil` 文件进行密码强度测试 |
| `veil-macos` | SwiftUI macOS 客户端，与 iOS 共用本机协议客户端 |

界面设计稿入口为 [`ui/index.html`](ui/index.html)，可直接用浏览器打开。 iOS 界面设计稿入口为 [`ui/ios/index.html`](ui/ios/index.html)，包含手机首页、容器流程及文件预览示例。包含首页、文件浏览、创建与解锁流程、视觉规范，以及明暗外观、窗口尺寸和页面状态切换；交互只使用临时示例数据。设计参数集中在 `ui/tokens.json`，修改参数或 SVG 图标后运行 `node ui/tools/build.mjs`，使用 `--check` 检查生成文件是否同步。

## 工作模型

初始化 Veil 后，会生成两个相互关联但用途不同的对象。

| 对象 | 内容 | 说明 |
| --- | --- | --- |
| `.veil-link` | 容器 ID、展示名称、容器创建时间和链接创建时间 | 只是入口和定位信息，不保存文件内容 |
| Work 目录 `work_root` | 以 `veil_id` 命名的容器目录 | 仅作为存放容器的目录 |
| Veil 目录 `veil_dir` | SQLCipher `veil.db` 和随机命名的 `.enc` 文件 | 真正的数据存储位置 |

默认空间位于各平台应用数据目录的 `Veil/spaces/<space_id>`，本机索引和设置位于 `Veil/app.db`。桌面端与 CLI 使用一致的目录定位策略，移动端注入应用私有目录。空间具有稳定 ID，实际路径由应用数据库登记。容器身份、目录树、内容版本和文件密钥由各容器的 `veil.db` 管理。

`.veil-link` 正文仍使用 JSONC，本机数据库缓存完整结构化正文以恢复缺失链接。未解锁时通过本机登记展示容器；解锁后核验实际身份并刷新缓存。没有缓存时，可以用目录和密码重新登记。

`veil pack` 导出加密数据库一致快照及引用的密文，`veil unpack` 验证密码、身份和文件认证后在新设备独立还原。

## 命令入口

当前 CLI 提供 Veil 创建、文件管理、信息查看、密码修改、交互式 shell、打包解包、配置和链接维护等命令。完整的参数和操作说明集中在 [CLI 文档](crates/veil-cli/README.md)。

| 操作类别 | 命令 |
| --- | --- |
| 创建 | `veil init` |
| 文件管理 | `veil add`、`veil rm`、`veil mv`、`veil ex` |
| 查看 | `veil list`、`veil free`、`veil info`、`veil exists` |
| 会话与维护 | `veil shell`、`veil passwd`、`veil config`、`veil link` |
| 迁移 | `veil pack`、`veil unpack` |
| 帮助 | `veil help` |

命令同时支持位置参数和选项参数。生产环境建议使用交互式密码输入或环境变量，避免把密码直接留在 shell 历史和进程列表中。

## 安全模型

容器数据库使用固定 SQLCipher 4 参数和原生密码派生，整库加密。独立文件使用随机文件数据密钥与分块 ChaCha20-Poly1305。普通改密只修改数据库密码保护；`veil passwd --full` 以两把文件密钥轮换并支持中断恢复。

业务并发采用数据库中的文件级租约，提交同时检查基础版本与持锁凭证。打包格式及一致性边界见 [Core 文档](crates/veil-core/README.md)。

旧 JSONC 配置、旧 `.veil-info` 容器和第 1 版打包文件均不读取，也不自动迁移。

## 构建与测试

开发环境需要 Rust 工具链和 Cargo。构建 CLI 使用 `cargo build --package veil-cli`，发布构建使用 `cargo build --release --package veil-cli`。

命令行打包与安装脚本统一位于 `scripts/cli/`：macOS、Linux 使用 `bash scripts/cli/build-unix.sh`，Windows 使用 `scripts/cli/build-windows.ps1` 或 `scripts/cli/build-windows.bat`；打包产物为 `release/cli/bin/veil`（Windows 为 `veil.exe`）。

运行完整测试使用 `cargo test --workspace --all-targets`；故障恢复测试使用 `cargo test -p veil-service --features fault-injection --test storage_fault_tests`。生成库文档使用 `cargo doc --workspace --no-deps`。

macOS 客户端使用 SwiftUI，位于 `apps/veil-macos`，要求 macOS 14+、Xcode 和 Rust，不依赖 Node.js。在项目根目录运行：

```bash
bash scripts/desktop/build-mac-app.sh
```

默认构建发布版，添加 `--debug` 构建调试版。产物统一放在 `release/desktop/`，仅保留带版本号和架构的 `.dmg` 安装包及 `.dmg.sha256` 校验文件；临时 `Veil.app` 自动清理，调试版安装包带 `_debug` 后缀。打开 DMG，将 Veil 拖入 Applications 即可安装。支持设置 `CARGO_TARGET_DIR` 指定 Rust 编译缓存目录。macOS 统一使用这一个构建脚本。

DMG 使用固定的左右拖动布局，窗口为 640×360，图标为 88 点；首次构建会将固定版本的布局工具安装到客户端的 `.build/dmg-tools`，后续复用，不修改系统 Python。

客户端支持空间管理（新建空间时可选择存储目录）、容器创建与解锁、文件与文件夹导入、新建文件夹、分类与目录浏览、搜索、内置预览、导出、删除及 `.veil` 加密备份导入和导出，使用原生窗口、菜单、文件对话框及文件拖入。独立设置窗口（⌘,）用于调整提示级别、布局、浏览方式、免密时长、导入提交参数与默认空间，并展示本机设备 ID；设置保存于 `app.db` 的 `user_setting` 与 `system_setting` 表，与 CLI 共用。客户端只在内存中保存会话令牌，不缓存解锁密码。免密时长决定新会话可连续空闲的时间，默认 1 小时。前台 HTTP 请求通过认证时续期，令牌保持不变。文件导入、导出和 `.veil` 加密备份导出期间，会话保持有效，任务结束后重新计时。后台轮询和心跳不续期。空闲超时后服务端移除会话，客户端自动锁定。关闭免密后，离开容器即结束会话。

CLI、macOS 和 iOS 均通过[本机通信协议](docs/local-protocol.md)向进程内的 Rust 服务发送 JSON 命令。Swift 通过原生接口启动服务、获取端点和记录诊断，文件内容由 Rust 按路径直接读写。macOS 与 CLI 使用相同的本机数据目录和容器格式；系统休眠、系统用户会话失活（锁屏/切换用户）及应用退出时锁定；显示器睡眠不触发锁定。打开文件预览时把解密结果写入应用临时目录，不受 16 MiB 读取限制；网格缩略图沿用服务层的 16 MiB 内存读取限制，预览所需的临时文件在关闭预览或锁定时清理。原生接口测试使用 `cargo test -p veil-macos-bridge`。

iOS 客户端位于 `apps/veil-ios`，需要 Xcode、XcodeGen 和 Rust 的 iOS 目标。在 Apple Silicon Mac 上运行 `bash scripts/ios/build.sh simulator` 构建模拟器发布版，运行 `bash scripts/ios/build.sh device` 构建未签名的真机发布版；两者都使用发布版 Rust 加解密库。真机安装需在生成的 Xcode 工程中配置签名。客户端使用应用私有目录，支持空间和容器管理、文件导入与导出、新建文件夹、图片和文本预览、加密备份导入与导出；进入后台时锁定容器。

## 关键边界

- CLI 的 `ex` 当前只处理单文件；`add` 支持文件、目录递归导入和目标路径。
- `passwd` 默认只修改密码保护层；`passwd --full` 才会重新加密 Veil 中的全部文件。
- `.veil-link` 仅按容器 ID 查找已登记工作区，“移动容器”创建新 ID 的独立副本，原容器和原链接保持有效，当前会话继续使用源容器。
- 忘记密码后没有恢复通道。

详细限制分别记录在 CLI 和 Core 文档中。

## 项目结构

| 路径 | 说明 |
| --- | --- |
| `crates/veil-core` | 核心能力和存储格式 |
| `crates/veil-service` | 容器业务服务 |
| `crates/veil-cli` | `veil` 命令行程序和集成测试 |
| `crates/veil-brute-force` | 密码强度测试工具 |
| `crates/veil-scrollshot` | 独立的录屏转长截图模块与命令行程序 |
| `crates/veil-protocol` | 公共 JSON 请求、响应和进度事件模型 |
| `crates/veil-http` | 按需启动的本机 HTTP 与 WebSocket 服务 |
| `crates/veil-macos-bridge` | macOS 和 iOS 的 Rust 原生调用接口与内嵌服务生命周期 |
| `apps/veil-macos` | SwiftUI macOS 客户端及两端共用的 Swift 网络客户端 |
| `apps/veil-ios` | SwiftUI iOS 客户端和 XcodeGen 工程定义 |
| `ui` | 可交互 HTML/CSS 设计稿、JSON 设计参数、SVG 素材及页面截图 |

### 测试目录

各 Rust crate 的测试统一放在自己的 `tests/` 中。按功能查找单元测试时，可从 `src/` 下的模块名定位到 `tests/unit/` 下的同名测试。例如，`veil-service/src/session/pool.rs` 对应 [pool_tests.rs](crates/veil-service/tests/unit/session/pool_tests.rs)。

| 目录 | 内容 |
| --- | --- |
| `tests/*.rs` | Cargo 自动发现的测试入口。验证公开接口时直接引用对应的库，共用辅助代码放在 `tests/common/` |
| `tests/unit.rs` 和 `tests/unit/` | 需要访问 crate 内部实现的用例。由 `unit.rs` 引入库源码并按目录声明测试模块，业务源码无需声明测试 |
| `tests/doc/` | CLI 的可编译文档示例，由 `cargo test --doc` 验证 |

在仓库根目录运行 `cargo test -p veil-service` 可执行该 crate 的测试。只验证会话池时可运行 `cargo test -p veil-service --test unit session::pool_tests`。

新增用例优先参考 [veil-http 的路由测试](crates/veil-http/tests/routes.rs)，直接调用公开接口。需要检查内部状态时，在对应的 `tests/unit/` 目录添加用例，并在 [tests/unit.rs](crates/veil-service/tests/unit.rs) 注册模块。采用这一结构的 crate 通过 `[lib]` 下的 `test = false` 跳过空的库测试目标，Cargo 仍会发现 `tests/` 中的入口并执行文档测试。

## 许可证

项目按 Apache License 2.0 发布，具体条款见仓库根目录的 `LICENSE` 文件。
