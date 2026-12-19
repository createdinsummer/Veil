use crate::temp::*;
use std::io;
use std::io::Read;

#[test]
/// 验证解密写入的临时明文过程中读取失败时，部分文件会被自动清理。
/// 读取测试流中的明文数据；失败注入用于模拟磁盘 / 输入故障后的清理路径。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn reader_failure_removes_partial_plaintext() {
    /// 失败注入测试输入：布尔字段表示是否已经成功读过一次；先提供四字节明文，之后返回读取错误。
    /// 用于确认临时明文创建后发生输入故障时仍会尝试删除部分文件，不用于生产读取。
    struct FailsAfterData(bool);
    impl Read for FailsAfterData {
        /// 功能：注入“先读到部分明文、随后读取失败”的场景，验证临时文件清理。
        /// 入参：self 保存是否已读取过一次；output 为复制器提供的输出缓冲区。
        /// 返回值：首次写入 data 并返回 4；后续返回注入的 I/O 错误。
        /// 异常：第二次及以后返回 io::Error；output 小于 4 字节会因切片越界 panic。
        /// 注意事项：仅供本测试 io::copy 使用，不能作为通用 Read 实现。
        fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
            if self.0 {
                return Err(io::Error::other("注入读取失败"));
            }
            self.0 = true;
            output[..4].copy_from_slice(b"data");
            Ok(4)
        }
    }
    let matching = || {
        std::fs::read_dir(preferred_temp_dir())
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| {
                path.extension()
                    .is_some_and(|extension| extension == "veilpartialtest")
            })
            .collect::<std::collections::BTreeSet<_>>()
    };
    let before = matching();
    assert!(decrypt_to_temp("private.veilpartialtest", FailsAfterData(false)).is_err());
    assert_eq!(matching(), before);
}
