//! TurboEdit binary entry point.
//!
//! Two modes (see `turboedit --help`):
//!
//!  - `turboedit serve …` — run as an MCP server (default).
//!  - `turboedit <subcommand> …` — call any tool directly.

use std::process::ExitCode;

use clap::Parser;
use turboedit_server::cli::Cli;

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    turboedit_server::cli::run(cli).await
}
