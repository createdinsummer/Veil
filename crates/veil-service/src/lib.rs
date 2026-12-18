//! Veil 应用服务：统一容器操作、工作区、会话流程与执行状态查询。
//!
//! 本 crate 是 Veil 的业务编排层，位于底层能力 veil-core 之上：桌面端、
//! CLI 与移动端都通过它访问容器业务，不直接操作数据库或密文文件。它把
//! 「本机应用库（app.db）＋加密容器库（veil.db）＋密文文件」三层存储组合
//! 成完整业务链路，职责分为四块：
//!
//! - 存储访问（storage 模块）：本机库的空间登记、用户/系统设置与展示缓存，
//!   以及容器库的目录树、内容版本链、文件密钥与租约表，全部由 service
//!   独占访问，连接与磁盘加密格式由 core 统一提供；
//! - 并发控制（storage::locks）：以数据库租约表实现的文件级读写锁，
//!   写租约的申请/续租/释放/交接通过数据库事务校验持锁凭证；部分 ReadOnly
//!   标记不登记持久租约，也不保证稳定快照。提交写入时同时检查基础
//!   版本与锁凭证，防止过期或已失效的写入覆盖新版本；
//! - 业务编排：容器创建/删除/改密、文件增删改查、导入导出与打包
//!   （space、container、file、package 等模块）；
//! - 执行调度（execution 模块）：把任务分发给本机执行单元，并通过带随机
//!   访问凭证的本机回环端点跨进程查询任务存活状态，供租约回收判定持有者
//!   是否已退出。
//!
//! 对外公开的核心类型：VeilService（会话协议入口）、ContainerOperation 与
//! ContainerOperationResult（容器操作请求/结果）、ExecutionService 与
//! ExecutionEndpoint（执行身份与状态查询）。

// 业务入口按对象查找，子模块直接承接功能及单元测试。
pub mod container;
pub mod diagnostics;
pub mod file;
pub mod link;
pub mod package;
pub mod settings;
pub mod space;
pub mod transfer;

// 会话、执行身份、登记、锁、数据访问及批处理支撑。
mod batch_policy;
pub mod config;
mod deletion_queue;
mod directory_cache;
pub mod execution;
mod export_pipeline;
mod import_pipeline;
pub mod lifecycle;
pub mod session;
pub mod storage;
pub mod veil_ops;
pub mod work;

// 既有 Rust API 和带标签协议的兼容路径。独立 HTTP 路由直接使用上方功能模块。
pub mod commands;
pub mod hints;
pub mod operations;
pub mod protocol;
pub mod spaces;
pub mod workflow;
pub use file::{compare as comparison, import};

// 常用入口类型的便捷再导出；其他操作和存储类型仍可通过公开模块访问，并非只允许使用这几组。
pub use execution::{ExecutionEndpoint, ExecutionServer, ExecutionService};
pub use operations::{ContainerOperation, ContainerOperationResult};
pub use session::{
    ContainerView, FileView, ServiceError, ServiceRequest, ServiceResponse, VeilService,
};

// 这些模块是服务实现依赖的核心能力，不包含界面适配逻辑。
use veil_core::{error, file_ops, fsutil, jsonc, metadata, version};
