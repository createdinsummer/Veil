//! 读取文件列表及精简版本数量，隐藏原始版本链与密钥。

use crate::error::Result as CoreResult;
use crate::metadata::FileEntry;
use crate::veil_ops::VeilManager;
use crate::{ServiceError, VeilService};
use veil_protocol::command::FileSummary;

/// 读取当前文件条目的展示信息。
/// 核对实例句柄后在空间和容器共享锁内执行。密码仅在本次操作使用，错误沿用服务分类。
pub fn execute(
    service: &VeilService,
    id: &str,
    password: &str,
) -> Result<Vec<FileSummary>, ServiceError> {
    service.with_container(id, password, |manager| {
        Ok(crate::container::metadata::files(
            &manager.list_files(password)?,
        ))
    })
}

impl VeilManager {
    /// 取得所有文件的扁平展示清单。
    /// 入参：password（&str）为容器密码。
    /// 返回值：`Vec<FileEntry>`，每项一个文件的身份、路径、密文名、大小及版本等信息，无文件为空。
    /// 异常：read_meta 的开库/快照读取/结束事务错误传播。
    /// 注意事项：通过完整元数据快照取文件列表，非分页；不读取或认证全部密文正文。
    pub fn list_files(&self, password: &str) -> CoreResult<Vec<FileEntry>> {
        Ok(self.read_meta(password)?.files.clone())
    }
}
