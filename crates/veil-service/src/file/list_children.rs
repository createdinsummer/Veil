//! 按父路径分页读取容器目录的直接子项，保留已有 Rust 查询接口。
use crate::error::Result as CoreResult;
use crate::storage::container::Node;

use crate::veil_ops::VeilManager;

impl VeilManager {
    /// 按偏移分页列出一个容器目录的直接子节点。
    /// 入参：parent（&str）为内部目录路径，根为空；offset（u32）为跳过节点数；limit（u32）为最多条数；password 为容器密码。
    /// 返回值：`Vec<Node>`，包含文件与子目录，不递归；不足一页仅返回实际条目。
    /// 异常：开库、路径解析/父类型或数据库查询错误传播。
    /// 注意事项：分页调用间没有固定快照，目录变化可能改变页边界；列表不代替后续写入的租约/版本校验。
    pub fn list_children(
        &self,
        parent: &str,
        offset: u32,
        limit: u32,
        password: &str,
    ) -> CoreResult<Vec<Node>> {
        self.open_db(password)?.children(parent, offset, limit)
    }
}
