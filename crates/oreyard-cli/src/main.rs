//! The `oreyard` command: a thin layer over `oreyard-core`.

use clap::{Parser, Subcommand};
use oreyard_core::{Server, list_servers};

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

fn main() {
    let cli = Cli::parse();

    match cli.command {
        Command::List => print_list(&list_servers()),
    }
}

/// Prints servers as a table whose columns fit the longest value.
fn print_list(servers: &[Server]) {
    if servers.is_empty() {
        println!("No servers yet. Create one with `oreyard new <name>`.");
        return;
    }

    let name_width = column_width("NAME", servers.iter().map(|s| s.name.len()));
    let version_width = column_width("VERSION", servers.iter().map(|s| s.version.len()));
    let kind_width = "VANILLA".len();

    println!("{:<name_width$}  {:<kind_width$}  {:<version_width$}  STATUS", "NAME", "TYPE", "VERSION");
    for server in servers {
        let status = if server.running { "running" } else { "stopped" };
        println!(
            "{:<name_width$}  {:<kind_width$}  {:<version_width$}  {status}",
            server.name, server.kind, server.version
        );
    }
}

/// The width of a column: its longest value, but never narrower than its heading.
fn column_width(heading: &str, lengths: impl Iterator<Item = usize>) -> usize {
    lengths.max().unwrap_or(0).max(heading.len())
}
