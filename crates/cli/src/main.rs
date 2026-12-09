//! `aidm`: the command-line front end to `aidm-core`.
//!
//! The `--json` output of every subcommand is a contract the eval harness relies on
//! (ADR 0002). It is documented in `docs/cli.md`; change both together.

mod index_cmd;

use std::path::PathBuf;

use clap::{Parser, Subcommand};

/// Finds, checks and assembles personal admin document packs.
// `name` is set so `--version` prints "aidm 0.1.0", not the package name "aidm-cli".
#[derive(Parser)]
#[command(name = "aidm", version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Index the supported documents under one or more folders.
    Index {
        /// Folders to index. The index is made to mirror exactly these folders.
        #[arg(required = true)]
        dirs: Vec<PathBuf>,
        /// Index database file. Default: `index.sqlite` in the app data folder.
        #[arg(long)]
        db: Option<PathBuf>,
        /// Print the result as JSON (the shape is documented in docs/cli.md).
        #[arg(long)]
        json: bool,
    },
}

fn main() -> anyhow::Result<()> {
    // clap prints help/version and exits by itself, and exits with code 2 on bad usage
    // (such as an unknown subcommand).
    let cli = Cli::parse();
    match cli.command {
        Command::Index { dirs, db, json } => index_cmd::run(&dirs, db, json),
    }
}
