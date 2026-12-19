//! 交互命令在同一个服务实例中使用会话令牌。输入等待期间由服务端独立处理到期。

use super::{Client, add::ConflictPolicy};
use crate::error::{ErrorCode, Result};
use colored::Colorize;
use serde::{Deserialize, de::IgnoredAny};
use std::io::{self, Write};
use veil_protocol::{Direction, params::*};

#[derive(Deserialize)]
struct View {
    name: String,
    files: Vec<File>,
}

#[derive(Deserialize)]
struct File {
    name: String,
    size: u64,
}

/// 密码只用于建立会话，进入命令循环前释放。失效时退出，禁止重放上一条命令。
pub fn run(veil_name: &str, password: Option<String>) -> Result<()> {
    let resolved: super::CliContainer = super::resolve_veil(veil_name)?;
    let display_name = resolved.name().to_owned();
    crate::outln!(
        "{}",
        crate::i18n::t1("shell.opening_named", "name", veil_name).cyan()
    );
    let client = {
        use secrecy::ExposeSecret;
        let password = super::prompt_password(crate::i18n::t("prompt.veil_password"), password)?;
        resolved.open_session(password.expose_secret())?
    };

    // 会话建立成功：输出欢迎标题与命令速览。
    crate::outln!("{}", crate::i18n::t("shell.opened_named").green());
    crate::outln!();
    crate::outln!(
        "{}",
        crate::i18n::t1("shell.title_named", "name", &display_name).bright_cyan()
    );
    crate::outln!("{}", crate::i18n::t("shell.command_hint").bright_black());
    crate::outln!();

    // 每轮读取一行命令，空行直接忽略。
    loop {
        // 输出提示符（不换行），提示用户当前处于 veil 会话。
        crate::out!("{}", "veil> ".bright_green());
        io::stdout().flush()?;

        let mut input = String::new();
        // 输入流关闭（EOF，如管道输入结束）时退出会话。
        if io::stdin().read_line(&mut input)? == 0 {
            break;
        }

        let input = input.trim();
        // 空行不产生任何动作，继续下一轮。
        if input.is_empty() {
            continue;
        }

        // 按空白切分为命令与参数；首个分量是命令名。
        let parts: Vec<&str> = input.split_whitespace().collect();
        let cmd = parts[0];

        let result = match cmd {
            "exit" | "quit" | "q" => {
                crate::outln!("{}", crate::i18n::t("shell.goodbye").bright_black());
                break;
            }
            "help" | "h" | "?" => {
                print_help();
                continue;
            }
            "ls" | "list" => {
                let view: View = client.command(CONTAINER_REFRESH, Empty {})?;
                list_files(&view.files);
                continue;
            }
            "info" => client
                .command::<View>(CONTAINER_REFRESH, Empty {})
                .map(|view| show_info(&view))
                .map_err(|error| ("shell.metadata_failed", error)),
            "add" => {
                let Some(source) = parts.get(1) else {
                    crate::outln!("{}", crate::i18n::t("shell.usage_add").yellow());
                    continue;
                };
                transfer(&client, Direction::Import, source, "")
                    .map_err(|error| ("shell.add_failed", error))
            }
            "rm" | "delete" => {
                let Some(&name) = parts.get(1) else {
                    crate::outln!("{}", crate::i18n::t("shell.usage_rm").yellow());
                    continue;
                };
                client
                    .command::<IgnoredAny>(FILE_DELETE, Delete::Session { name: name.into() })
                    .map(|_| {
                        crate::outln!("{}", crate::i18n::t1("shell.deleted", "path", name).green());
                    })
                    .map_err(|error| ("shell.delete_failed", error))
            }
            "ex" | "extract" => {
                if parts.len() < 3 {
                    crate::outln!("{}", crate::i18n::t("shell.usage_ex").yellow());
                    continue;
                }
                transfer(&client, Direction::Export, parts[1], parts[2])
                    .map_err(|error| ("shell.export_failed", error))
            }
            _ => {
                crate::outln!("{}", crate::i18n::t1("shell.unknown", "cmd", cmd).yellow());
                continue;
            }
        };
        if let Err((label, error)) = result {
            if error.code() == ErrorCode::InvalidSession {
                return Err(error);
            }
            crate::outln!("{}", crate::i18n::t1(label, "error", &error.report()).red());
        }
    }

    Ok(())
}

fn transfer(client: &Client, direction: Direction, source: &str, destination: &str) -> Result<()> {
    let mut policy = ConflictPolicy::Ask;
    let (_, progress) = match direction {
        Direction::Import => client.transfer::<IgnoredAny>(
            FILE_IMPORT_STREAM,
            ImportFiles {
                sources: vec![source.into()],
                directory: String::new(),
            },
            direction,
            &mut policy,
        )?,
        Direction::Export => client.transfer::<IgnoredAny>(
            FILE_EXPORT_STREAM,
            ExportFiles {
                names: vec![source.into()],
                destination: destination.into(),
            },
            direction,
            &mut policy,
        )?,
    };
    if let Some(snapshot) = progress {
        if snapshot.skipped_files > 0 {
            crate::outln!("已跳过 {} 个文件", snapshot.skipped_files);
        }
        if snapshot.completed_files == snapshot.skipped_files && snapshot.total_files > 0 {
            return Ok(());
        }
        if matches!(direction, Direction::Import) && std::path::Path::new(source).is_dir() {
            let count = snapshot
                .completed_files
                .saturating_sub(snapshot.skipped_files);
            crate::outln!(
                "{}",
                crate::i18n::t1("add.files_added", "count", &count.to_string()).green()
            );
            return Ok(());
        }
    }
    let message = match direction {
        Direction::Import => {
            let target = std::path::Path::new(source)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or(source);
            crate::i18n::t1("add.file_added", "path", target)
        }
        Direction::Export => crate::i18n::t1("ex.file_exported", "path", destination),
    };
    crate::outln!("{}", message.green());
    Ok(())
}

/// 输出本交互循环支持的命令速览。
/// 入参：无。
/// 返回值：无，打印本地化帮助。
/// 异常：无Result返回。
/// 注意事项：只是本程序命令表，不执行系统shell，也不检查用户输入。
fn print_help() {
    // 帮助内容与 match 分支保持一一对应，便于用户只记短命令。
    crate::outln!("{}", crate::i18n::t("shell.help_title").bright_cyan());
    crate::outln!(
        "  {}  - {}",
        "ls".bright_white(),
        crate::i18n::t("shell.help_ls")
    );
    crate::outln!(
        "  {}  - {}",
        "info".bright_white(),
        crate::i18n::t("shell.help_info")
    );
    crate::outln!(
        "  {}  - {}",
        "add <file>".bright_white(),
        crate::i18n::t("shell.help_add")
    );
    crate::outln!(
        "  {}  - {}",
        "rm <file>".bright_white(),
        crate::i18n::t("shell.help_rm")
    );
    crate::outln!(
        "  {}  - {}",
        "ex <file> <output>".bright_white(),
        crate::i18n::t("shell.help_ex")
    );
    crate::outln!(
        "  {}  - {}",
        "help".bright_white(),
        crate::i18n::t("shell.help_help")
    );
    crate::outln!(
        "  {}  - {}",
        "exit".bright_white(),
        crate::i18n::t("shell.help_exit")
    );
}

fn list_files(files: &[File]) {
    // 空容器只显示空状态，不打印表头。
    if files.is_empty() {
        crate::outln!("{}", crate::i18n::t("common.empty").bright_black());
        return;
    }

    // 标题复用文件数量消息，再逐项输出原始名称和明文大小。
    crate::outln!(
        "{}",
        format!(
            "{}:",
            crate::i18n::t1("free.file_count", "count", &files.len().to_string()).trim()
        )
        .bright_cyan()
    );
    // 逐条输出文件清单：序号、明文名称与字节大小（复用 i18n 模板）。
    for (i, file) in files.iter().enumerate() {
        crate::outln!(
            "{}",
            crate::i18n::t3(
                "common.file_list_item",
                "index",
                &(i + 1).to_string(),
                "name",
                &file.name,
                "bytes",
                &file.size.to_string()
            )
        );
    }
}

fn show_info(metadata: &View) {
    crate::outln!("{}", crate::i18n::t("info.title").bright_cyan());
    crate::outln!(
        "{}",
        crate::i18n::t1("info.veil_name", "name", &metadata.name)
    );
    crate::outln!(
        "{}",
        crate::i18n::t1(
            "info.content_count",
            "count",
            &metadata.files.len().to_string()
        )
    );

    // 总大小为各文件条目明文大小的求和。
    let total_size: u64 = metadata.files.iter().map(|f| f.size).sum();
    crate::outln!(
        "{}",
        crate::i18n::t2(
            "free.total_size",
            "bytes",
            &total_size.to_string(),
            "mb",
            &format!("{:.2}", total_size as f64 / 1_048_576.0)
        )
    );
}
