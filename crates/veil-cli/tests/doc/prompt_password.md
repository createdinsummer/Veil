# 示例
```no_run
# fn main() -> veil_cli::error::Result<()> {
# use veil_cli::commands::prompt_password;
let password = prompt_password("请输入密码: ", Some("mypass".to_string()))?;
let password = prompt_password("请输入密码: ", None)?; // 环境变量或交互式
# Ok(())
# }
```
