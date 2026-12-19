# 示例
```no_run
# fn main() -> veil_cli::error::Result<()> {
# use veil_cli::commands::prompt_new_password;
let password = prompt_new_password(Some("mypass".to_string()))?;
let password = prompt_new_password(None)?; // 环境变量或交互式确认
# Ok(())
# }
```
