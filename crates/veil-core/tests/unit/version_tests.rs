use crate::version::*;

/// 功能：把简短数字样本转换成固定形状的合法 UUID v4 列表，便于测试版本链关系。
/// 入参：values: &[u8] 为按历史顺序排列的节点编号，每个数字对应一枚测试版本 UUID。
/// 返回值：`Vec<String>`，按输入顺序生成 UUID，空输入返回空列表，重复数字生成相同 UUID。
/// 异常：只做格式化，不返回业务错误。
/// 注意事项：不读取父子节点，也不生成随机值；重复和空样本用于验证非法链，不能用于生产身份分配。
fn chain(values: &[u8]) -> Vec<String> {
    values
        .iter()
        .map(|value| format!("00000000-0000-4000-8000-{value:012x}"))
        .collect()
}

#[test]
/// 验证版本比较依据链结构和分支关系，而不是简单按版本字符串长度排序。
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn compares_prefixes_and_branches_without_using_length_as_order() {
    assert_eq!(
        compare_version_history(&chain(&[1, 2]), &chain(&[1, 2])).unwrap(),
        VersionRelation::Same
    );
    assert_eq!(
        compare_version_history(&chain(&[1]), &chain(&[1, 2])).unwrap(),
        VersionRelation::IncomingAhead
    );
    assert_eq!(
        compare_version_history(&chain(&[1, 2]), &chain(&[1])).unwrap(),
        VersionRelation::LocalAhead
    );
    assert_eq!(
        compare_version_history(&chain(&[1, 2]), &chain(&[1, 3, 4])).unwrap(),
        VersionRelation::Diverged
    );
    assert_eq!(
        compare_version_history(&chain(&[1, 2]), &chain(&[3])).unwrap(),
        VersionRelation::Unrelated
    );
    assert!(compare_version_history(&[], &chain(&[1])).is_err());
    assert!(compare_version_history(&chain(&[1, 1]), &chain(&[1])).is_err());
    assert!(compare_version_history(&["invalid".into()], &chain(&[1])).is_err());
}
