//! `linkctl`: Multi-asset Console / Controller CLI & AI Agent NDJSON REPL for MoraLink.
//!
//! Thin Console-subsystem CLI entrypoint wrapping `astmora_node_core::ctl_cli` (which is also
//! embedded inside the desktop/node binary `astmora-node` / `MoraLink.exe`).

use astmora_node_core::ctl_cli::{
    CtlCommand, CtlOptions, normalize_cli_args, run_ctl_command,
};
use astmora_node_core::ctl_ops::CliExitError;
use astmora_node_core::NodeCoreError;
use astmora_node_core::default_unified_state_dir;
use clap::{CommandFactory, Parser};
use std::path::PathBuf;

#[derive(Parser, Debug)]
#[command(
    name = "linkctl",
    about = "MoraLink unified CLI (`linkctl`) for personal devices (phone/desktop) and ops (SSH/SFTP/MySQL/policy/audit)",
    disable_help_subcommand = true
)]
struct Cli {
    /// Directory storing CLI controller identity and saved server/key profile (defaults to unified MoraLink state dir).
    #[arg(long, global = true)]
    state_dir: Option<PathBuf>,

    /// Server HTTP URL (overrides saved config; env: ASTMORA_SERVER).
    #[arg(long, env = "ASTMORA_SERVER", global = true)]
    server: Option<String>,

    /// Personal access key (overrides saved config; env: ASTMORA_KEY).
    #[arg(long, env = "ASTMORA_KEY", global = true)]
    key: Option<String>,

    /// Pretty-print JSON output.
    #[arg(long, alias = "json", global = true)]
    pretty: bool,

    #[command(subcommand)]
    cmd: CtlCommand,
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "warn".into()),
        )
        .init();

    let raw_args: Vec<String> = std::env::args().collect();
    let normalized = normalize_cli_args(raw_args);
    let cli = Cli::parse_from(normalized);

    if let CtlCommand::Help { target: None } = &cli.cmd {
        let _ = Cli::command().print_help();
        println!();
        return;
    }

    let state_dir = cli.state_dir.unwrap_or_else(default_unified_state_dir);
    if let Err(err) = run_ctl_command(
        CtlOptions {
            state_dir,
            server: cli.server,
            key: cli.key,
            pretty: cli.pretty,
        },
        cli.cmd,
    )
    .await
    {
        if let Some(cli_err) = err.downcast_ref::<CliExitError>() {
            if !cli_err.message.is_empty() {
                eprintln!("{}", cli_err.message);
            }
            std::process::exit(cli_err.code);
        }
        // Issue #84: classify control-plane connection failures and structured 401
        // `invalid_access_key` errors, appending actionable remediation guidance while
        // keeping the original error chain intact for debugging. Connection failures
        // keep the exit code contract: any transport failure exits with `1`.
        if let Some(core_err) = err.downcast_ref::<NodeCoreError>()
            && let Some(hint) = core_err.cli_hint()
        {
            eprintln!("Error: {core_err}");
            eprintln!("{hint}");
            std::process::exit(1);
        }
        eprintln!("Error: {err}");
        std::process::exit(1);
    }
}
