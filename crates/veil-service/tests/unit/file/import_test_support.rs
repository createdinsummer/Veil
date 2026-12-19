//! 导入模块的测试专用辅助实现。

use crate::file::import::*;
use crate::storage::locks::LeaseGuard;
use crate::veil_ops::VeilManager;
use veil_core::error::Result as CoreResult;

impl QueuedImport {
    /// 为提交防御测试故意破坏首份待提交文件的密钥身份。
    /// 入参：self（&mut QueuedImport）为测试创建的非空队列项。
    /// 返回值：返回首个目标路径 String，供断言定位。
    /// 异常：空 pending 时索引 panic。
    /// 注意事项：仅 cfg(test) 可用；只改测试内存材料，不直接改数据库密钥。
    pub(crate) fn invalidate_key(&mut self) -> String {
        self.pending[0].key.key_id = "invalid".into();
        self.pending[0].spec.target.clone()
    }
}

impl VeilManager {
    /// 为测试复用常规添加路径，跳过覆盖后的旧密文回收。
    /// 入参：files 为待添加请求切片；password 为容器密码。
    /// 返回值：返回与请求对应的密文名列表。
    /// 异常：与 add_files_inner 相同的业务/数据库/I/O错误传播。
    /// 注意事项：仅 cfg(test)；false 仅跳过替换后回收，不禁用 CancelledFiles 清理，不能依名称推断取消后文件一定保留。
    pub(crate) fn add_files_without_cleanup(
        &self,
        files: &[AddFileSpec],
        password: &str,
    ) -> CoreResult<Vec<String>> {
        self.add_files_inner(files, password, false, None, None, None, None)
    }

    /// 为测试复用已锁目录的添加路径。
    /// 入参：files 为请求切片；password 为容器密码；guard 为目录租约；directory（&LockedDirectory）绑定路径与节点身份。
    /// 返回值：成功返回密文名列表。
    /// 异常：范围/凭证/版本、加密/数据库/I/O错误传播。
    /// 注意事项：仅 cfg(test)；传入 cleanup=false 跳过旧密文回收，正常清理守卫仍生效。
    pub(crate) fn add_files_in_directory(
        &self,
        files: &[AddFileSpec],
        password: &str,
        guard: &LeaseGuard,
        directory: &LockedDirectory,
    ) -> CoreResult<Vec<String>> {
        self.add_files_inner(
            files,
            password,
            false,
            Some((guard, directory)),
            None,
            None,
            None,
        )
    }
}
