//! The `oreyard` command: a thin layer over `oreyard-core`.

use std::process::ExitCode;

use clap::{Parser, Subcommand};
use oreyard_core::{Oreyard, Server};

/// Create, run and manage Minecraft servers.
#[derive(Parser)]
#[command(name = "oreyard", version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

/// Each variant is one subcommand: `List` becomes `oreyard list`.
#[derive(Subcommand)]
enum Command {
    /// Show all servers
    List,
}

fn main() -> ExitCode {
    let cli = Cli::parse();

    let result = match cli.command {
        Command::List => list(),
    };

    // Every command returns a `Result`. Errors end up here, once, as a message and exit code 1.
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

fn list() -> oreyard_core::Result<()> {
    let oreyard = Oreyard::from_env()?;
    let servers = oreyard.list_servers()?;

    if servers.is_empty() {
        println!("No servers yet. Create one with `oreyard new <name>`.");
        println!("(Servers live in {})", oreyard.servers_dir().display());
    } else {
        print_table(&servers);
    }
    Ok(())
}

/// Prints servers as a table whose columns fit the longest value.
fn print_table(servers: &[Server]) {
    let name_width = column_width("NAME", servers.iter().map(|s| s.name.len()));
    let version_width = column_width("VERSION", servers.iter().map(|s| s.config.version.len()));
    let kind_width = "VANILLA".len();

    println!(
        "{:<name_width$}  {:<kind_width$}  {:<version_width$}  STATUS",
        "NAME", "TYPE", "VERSION"
    );
    for server in servers {
        let status = if server.running { "running" } else { "stopped" };
        println!(
            "{:<name_width$}  {:<kind_width$}  {:<version_width$}  {status}",
            server.name, server.config.kind, server.config.version
        );
    }
}

/// The width of a column: its longest value, but never narrower than its heading.
fn column_width(heading: &str, lengths: impl Iterator<Item = usize>) -> usize {
    lengths.max().unwrap_or(0).max(heading.len())
}
