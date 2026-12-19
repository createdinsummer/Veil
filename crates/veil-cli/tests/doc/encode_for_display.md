# 示例
```no_run
# use std::io::Write;
# use veil_cli::output_encoding::encode_for_display;
# fn main() -> std::io::Result<()> {
let bytes = encode_for_display("请输入密码: ");
std::io::stdout().write_all(&bytes)?;
# Ok(())
# }
```
