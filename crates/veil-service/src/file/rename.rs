//! 兼容文件重命名，与移动共用父节点、路径冲突与写租约规则。
use crate::error::Result as CoreResult;

use crate::veil_ops::VeilManager;

impl VeilManager {
    /// 将容器内部节点移动或改名，忽略返回类型及实际落点。
    /// 入参：from/to（&str）为内部源/目标路径；password 为容器密码。
    /// 返回值：move_path成功返回Ok(())。
    /// 异常：路径/范围锁/目录结构/唯一约束或数据库错误传播。
    /// 注意事项：实际也支持目录，不额外限定文件；不改变磁盘密文名和内容版本。
    pub fn rename_file(&self, from: &str, to: &str, password: &str) -> CoreResult<()> {
        self.move_path(from, to, password).map(|_| ())
    }
}
