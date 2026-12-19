//! Argon2id 参数常量的单元测试。

use crate::kdf::*;

/// 验证标准 Argon2id 参数保持预期常量。
#[test]
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn argon2_params_constants() {
    let standard = Argon2Params::STANDARD;
    assert_eq!(standard.memory_kb, 256 * 1024);
    assert_eq!(standard.iterations, 3);
    assert_eq!(standard.parallelism, 4);
}
