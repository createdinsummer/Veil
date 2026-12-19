use crate::execution::process::*;

/// 验证 /proc stat 解析能处理进程名中的空格与括号，并正确取出状态与启动时间。
#[test]
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn linux_stat_handles_spaces_and_parentheses() {
    // 构造字段 3（状态 S）+ 字段 4..21 为 0 + 字段 22（启动时间 98765）
    let mut values = vec!["S".to_owned()];
    values.extend((4..=21).map(|_| "0".to_owned()));
    values.push("98765".to_owned());
    // 进程名带空格和括号：解析必须从最后一个 ')' 之后开始
    let stat = format!("123 (worker (a) b) {}", values.join(" "));
    assert_eq!(parse_linux_stat(&stat), Some(("S", 98765)));
    // 残缺输入：解析失败返回 None（观察者按 Unknown 处理）
    assert!(parse_linux_stat("invalid").is_none());
}
