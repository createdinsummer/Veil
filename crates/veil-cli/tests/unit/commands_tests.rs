use crate::commands::validate_password_confirmation;

/// 验证两次交互密码不一致时稳定返回密码错误。
#[test]
/// 入参：无；由 Rust 测试运行器调用，场景数据在测试体内准备。
/// 返回值：无，断言通过表示不一致被拒绝且一致输入保留原文。
/// 异常：准备和断言失败通过panic使测试失败。
/// 注意事项：一致输入会调用非空服务校验；测试不验证终端无回显行为。
fn mismatched_password_confirmation_is_rejected() {
    use secrecy::ExposeSecret;

    let error = validate_password_confirmation("first".to_string(), "second").unwrap_err();
    assert_eq!(error.code(), crate::error::ErrorCode::PasswordMismatch);

    let password = validate_password_confirmation("same".to_string(), "same").unwrap();
    assert_eq!(password.expose_secret(), "same");
}
