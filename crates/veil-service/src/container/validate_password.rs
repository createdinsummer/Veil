//! 拒绝空口令。二次输入由终端确认，本次校验不打开容器。

use crate::{ServiceError, VeilService};

/// 只检查候选口令是否为空，失败时返回终端可识别的 PasswordEmpty。
pub fn execute(service: &VeilService, password: &str) -> Result<(), ServiceError> {
    service.run("ValidateNewPassword", || {
        veil_core::logging::remember_sensitive(password);
        validate(password)
    })
}

fn validate(password: &str) -> Result<(), ServiceError> {
    if password.is_empty() {
        return Err(crate::workflow::WorkflowError::PasswordEmpty.into());
    }
    Ok(())
}
