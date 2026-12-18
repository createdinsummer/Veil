//! 兼容既有 Rust 句柄、导入计划和打包结果的公开路径。业务入口分别位于 container、file、package。

pub use crate::{
    container::resolve::ContainerHandle,
    file::import::{ImportConflict, ImportDecision, ImportPlan, ImportResult},
    package::pack::{PackPlan, PackResult},
};
pub use veil_protocol::command::TransferResult;
