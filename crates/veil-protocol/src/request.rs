//! 传输冲突的决议参数。
use serde::{Deserialize, Serialize};

/// 会话层导入/导出冲突的用户决策动作：跳过或覆盖（中止通过整体取消表达）。
/// 序列化为小写蛇形（"skip"/"overwrite"），与客户端 JSON 协议一致。
#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionImportAction {
    /// 跳过该目标文件（保留原文件）。
    Skip,
    /// 覆盖目标文件（提交时仍会校验版本）。
    Overwrite,
}

/// 一条冲突的最终决议：目标路径 + 动作。客户端把整批决议一次性提交回来。
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionImportResolution {
    /// 冲突批次中的目标路径。
    pub target: String,
    /// 用户对该目标的决定。
    pub action: SessionImportAction,
}
