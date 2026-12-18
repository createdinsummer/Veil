//! 容器链接。
pub mod create;
pub(crate) mod model;
pub mod recover;
pub mod resolve;
pub use create::LinkPlan;
pub use model::{LINK_EXTENSION, LinkVeil, VeilLink};
