//! Veil 子命令实现及命令层公共辅助函数。
//!
//! 本模块通过本机 HTTP 协议 查询本机登记，并组合密码输入、链接和提示展示。
//! 所属模块：CLI交互适配；命令实现负责参数、终端提示与结果展示，容器业务委托 `veil-service`。
//! 依赖：服务请求/响应、SecretString、rpassword、终端编码和本地化。目标是统一入口错误与交互规则。
//!
//! 核心清单：`resolve_veil` 把名称/ID/链接/目录解析为容器句柄；`CliContainer`
//! 包装容器操作；`prompt_password`/`prompt_new_password` 提供三级密码输入
//! （参数 → 环境变量 → 交互）；`request` 统一转发服务请求并映射错误。

/// `veil add`：加密导入本地文件或目录（目录递归保留相对结构）。
pub mod add;
/// `veil config`：查看配置或持久化提示级别。
pub mod config;
/// `veil ex`：解密导出文件或文件夹到本地。
pub mod ex;
/// `veil exists`：判断容器内文件或目录是否存在。
pub mod exists;
/// `veil free`：以树状视图展示容器内容与统计。
pub mod free;
/// `veil info`：展示容器身份与内容统计。
pub mod info;
/// `veil init`：创建新容器、veil_dir、配置记录与链接文件。
pub mod init;
/// `veil link`：为容器重建 `.veil-link` 链接文件。
pub mod link;
/// `veil list`：列出文件名称、大小与加密时间。
pub mod list;
/// `veil logs`：导出本地诊断日志。
pub mod logs;
/// `veil mv`：移动或重命名容器内文件。
pub mod mv;
/// `veil pack`：导出 `.veil` 打包文件。
pub mod pack;
/// `veil passwd`：修改容器密码（--full 轮换文件密钥重加密）。
pub mod passwd;
/// `veil rm`：删除容器内文件或目录。
pub mod rm;
/// `veil shell`：交互式命令会话。
pub mod shell;
/// 导入/导出共用的进度显示（内部模块，不对外暴露）。
mod transfer;
/// `veil unpack`：在新设备上还原打包容器。
pub mod unpack;

mod client;
use crate::error::Result;
use client::Client;
pub use client::{CliContainer, resolve_veil};
use veil_protocol::params::*;

/// 发送不依赖准备令牌的独立命令。准备和提交必须由同一 Client 连续发送。
pub(crate) fn request<T: serde::de::DeserializeOwned>(
    route: &'static str,
    params: impl serde::Serialize,
) -> Result<T> {
    Client::new()?.command(route, params)
}

/// 以终端适配编码显示提示，再读取无回显密码。
/// 入参：prompt（&str）为显示提示。
/// 返回值：String为读取到的密码文本，可为空。
/// 异常：stdout写入/刷新或rpassword读取失败返回io::Error。
/// 注意事项：提示字节适配终端编码，密码不做该编码转换；返回普通String尚未受SecretString保护，不在这里验密码或非空。
fn prompt_password_adaptive(prompt: &str) -> std::io::Result<String> {
    use std::io::Write;

    // 提示文字需要适配旧式 Windows 控制台，密码内容本身保持 UTF-8。
    let prompt_bytes = crate::output_encoding::encode_for_display(prompt);
    std::io::stdout().write_all(&prompt_bytes)?;
    std::io::stdout().flush()?;

    // rpassword 从 TTY 直接读取并关闭回显，绕开标准输入缓冲。
    rpassword::read_password()
}

/// 按显式参数、VEIL_PASSWORD、终端的优先级取得已有容器密码。
/// 入参：prompt（&str）为交互提示；password_arg（`Option<String>`）为显式密码，Some优先且允许空串。
/// 返回值：SecretString保存选中来源的文本。
/// 异常：交互I/O失败转CommandError；环境缺失或非Unicode则回退交互，不作为独立错误。
/// 注意事项：不校验非空或密码正确；参数/环境路径跳过TTY，不移除环境变量。SecretString保护所持副本，不清除命令行或环境原来源。
///
/// # 示例
/// ```no_run
/// # fn main() -> veil_cli::error::Result<()> {
/// # use veil_cli::commands::prompt_password;
/// let password = prompt_password("请输入密码: ", Some("mypass".to_string()))?;
/// let password = prompt_password("请输入密码: ", None)?; // 环境变量或交互式
/// # Ok(())
/// # }
/// ```
pub fn prompt_password(
    prompt: &str,
    password_arg: Option<String>,
) -> Result<secrecy::SecretString> {
    // 显式参数优先级最高，适用于调用方已经获得密码的场景。
    if let Some(pwd) = password_arg {
        return Ok(secrecy::SecretString::from(pwd));
    }

    // 环境变量用于脚本和自动化，读取后立即包装为 SecretString。
    if let Ok(password) = std::env::var("VEIL_PASSWORD") {
        return Ok(secrecy::SecretString::from(password));
    }

    // 最后才进入 TTY 读取，rpassword 负责关闭回显。
    let password = prompt_password_adaptive(prompt)?;
    Ok(secrecy::SecretString::from(password))
}

/// 取得新密码并按交互与否执行确认和非空检查。
/// 入参：password_arg（`Option<String>`）为显式新密码；None尝试VEIL_PASSWORD，再进入交互。
/// 返回值：验证后的SecretString。
/// 异常：空密码、确认不一致、I/O/服务校验或协议错误返回CommandError。
/// 注意事项：参数和环境路径跳过二次确认；交互读两次。当前只验证非空，无强度规则。
///
/// # 示例
/// ```no_run
/// # fn main() -> veil_cli::error::Result<()> {
/// # use veil_cli::commands::prompt_new_password;
/// let password = prompt_new_password(Some("mypass".to_string()))?;
/// let password = prompt_new_password(None)?; // 环境变量或交互式确认
/// # Ok(())
/// # }
/// ```
pub fn prompt_new_password(password_arg: Option<String>) -> Result<secrecy::SecretString> {
    prompt_new_password_with_env(password_arg, "VEIL_PASSWORD")
}

/// 从指定环境变量或显式输入取得新密码，交互时要求确认。
/// 入参：password_arg（`Option<String>`）为最高优先级显式文本；env_name（&str）为环境键，改密传VEIL_NEW_PASSWORD。
/// 返回值：非空且在交互时确认相同的SecretString。
/// 异常：空值、两次不一致、终端I/O或服务校验错误传播。
/// 注意事项：环境非Unicode视为不可用并回退TTY；交互确认文本仍是普通String，不因SecretString包装主密码就自动清除所有临时副本。
pub fn prompt_new_password_with_env(
    password_arg: Option<String>,
    env_name: &str,
) -> Result<secrecy::SecretString> {
    // 显式参数跳过确认，调用方已经负责校验来源。
    if let Some(pwd) = password_arg {
        return validate_new_password(secrecy::SecretString::from(pwd));
    }

    // 指定环境变量同样跳过二次输入，便于非交互调用。
    if let Ok(password) = std::env::var(env_name) {
        return validate_new_password(secrecy::SecretString::from(password));
    }

    // 交互模式必须输入两次，不一致时不会向命令层返回任何密码。
    let password = prompt_password_adaptive(crate::i18n::t("prompt.new_password"))?;
    let confirm = prompt_password_adaptive(crate::i18n::t("prompt.confirm_password"))?;

    validate_password_confirmation(password, &confirm)
}

/// 拒绝交互两次新密码不一致，匹配后再做非空校验。
/// 入参：password（String）为首次密码；confirmation（&str）为确认文本。
/// 返回值：匹配且非空时返回SecretString。
/// 异常：不相同为PasswordMismatch；非空服务校验/I/O/协议错误传播。
/// 注意事项：比较为普通字符串相等，不是密码学验证；不清理借用confirmation的存储，由调用方负责。
fn validate_password_confirmation(
    password: String,
    confirmation: &str,
) -> Result<secrecy::SecretString> {
    // 任何不一致都拒绝，绝不让"手滑输错"的密码进入容器。
    if password != confirmation {
        crate::cli_bail!(PasswordMismatch);
    }
    validate_new_password(secrecy::SecretString::from(password))
}

/// 通过公共服务规则拒绝空的新密码。
/// 入参：password（SecretString）为待校验文本，借用expose_secret仅用于本次请求。
/// 返回值：验证通过后返回原SecretString。
/// 异常：空密码或非预期响应、服务错误转CommandError。
/// 注意事项：目前只检查is_empty，空白字符串仍可通过；不验证强度，不尝试解锁旧容器。
fn validate_new_password(password: secrecy::SecretString) -> Result<secrecy::SecretString> {
    use secrecy::ExposeSecret;

    // 当前公共服务只校验非空，不校验密码强度；命令层转发其结果。
    request::<()>(
        CONTAINER_VALIDATE_PASSWORD,
        ValidatePassword {
            password: password.expose_secret().into(),
        },
    )?;
    Ok(password)
}

#[cfg(test)]
mod tests {
    use super::validate_password_confirmation;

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
}
