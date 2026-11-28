//! Unified CLI entrypoint for `hwctl`.

use std::process::ExitCode;

use clap::Parser;
use hwctl::app::{command_name, AppContext};
use hwctl::cli::{Cli, Commands};
use hwctl::format::{render_error, render_outcome};
use hwctl::mcp::run_stdio_server;
use hwctl_core::envelope::HwError;

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    let json_flag = cli.json;
    let cmd_label = command_name(&cli.command);

    let mut ctx = match AppContext::load(cli.config) {
        Ok(ctx) => ctx,
        Err(err) => return emit_error(cmd_label, &err, json_flag),
    };

    let json_mode = json_flag || ctx.config.defaults.json.unwrap_or(false);

    if matches!(cli.command, Commands::Mcp) {
        return match run_stdio_server(&mut ctx).await {
            Ok(()) => ExitCode::SUCCESS,
            Err(io_err) => {
                let err = HwError::from(io_err);
                emit_error("mcp", &err, json_mode)
            }
        };
    }

    match ctx.execute(cli.command).await {
        Ok(outcome) => {
            println!("{}", render_outcome(&outcome, json_mode));
            ExitCode::SUCCESS
        }
        Err(err) => emit_error(cmd_label, &err, json_mode),
    }
}

fn emit_error(command: &str, err: &HwError, json_mode: bool) -> ExitCode {
    let rendered = render_error(command, err, json_mode);
    if json_mode {
        println!("{rendered}");
    } else {
        eprintln!("{rendered}");
    }
    let code = u8::try_from(err.exit_code()).unwrap_or(1);
    ExitCode::from(code)
}
