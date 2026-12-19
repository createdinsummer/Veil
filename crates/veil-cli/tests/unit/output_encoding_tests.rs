//! 显示编码检测和转换的单元测试。

use crate::output_encoding::*;

/// 验证当前平台能返回受支持的显示编码。
#[test]
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn test_encoding_detection() {
    let encoding = get_display_encoding();
    crate::outln!("当前显示编码: {:?}", encoding);
    #[cfg(target_os = "windows")]
    assert!(matches!(
        encoding,
        DisplayEncoding::Utf8
            | DisplayEncoding::Gbk
            | DisplayEncoding::Gb2312
            | DisplayEncoding::Unknown(_)
    ));
    #[cfg(not(target_os = "windows"))]
    assert_eq!(encoding, DisplayEncoding::Utf8);
}

/// 验证编码入口能够产生非空输出。
#[test]
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无；正常执行至末尾表示本场景通过。
/// 异常：测试准备、业务调用或断言中的 panic 会使测试失败，不作为生产错误返回。
/// 注意事项：本方法仅验证注释所述场景；涉及的环境和资源按测试体中的方式初始化与清理。
fn test_utf8_conversion() {
    let test_str = "测试中文";
    let bytes = encode_for_display(test_str);
    assert!(!bytes.is_empty());
}
