//! `aidm`: the command-line front end to `aidm-core`.
//!
//! The `--json` output of every subcommand is a contract the eval harness relies on
//! (ADR 0002). It is documented in `docs/cli.md`; change both together.

mod classify_cmd;
mod index_cmd;
mod pack_cmd;

use std::path::PathBuf;

use chrono::NaiveDate;
use clap::{Parser, Subcommand};

use classify_cmd::{ClassifyArgs, ProviderChoice};
use pack_cmd::PackArgs;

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
    /// Extract and classify every file the latest `aidm index` run found.
    Classify {
        /// Index database file. Default: `index.sqlite` in the app data folder.
        #[arg(long)]
        db: Option<PathBuf>,
        /// Provider config file. Default: `provider.toml` in the app data folder.
        #[arg(long)]
        config: Option<PathBuf>,
        /// Who answers the model calls. `live` costs money; tests use `mock` or `--replay`.
        // Required (no default) so a forgotten flag can never start paid calls.
        #[arg(long, value_enum, required_unless_present = "replay")]
        provider: Option<ProviderChoice>,
        /// JSON file of scripted replies for `--provider mock`.
        #[arg(long, required_if_eq("provider", "mock"))]
        mock_script: Option<PathBuf>,
        /// Save every model reply as a cassette in this folder.
        #[arg(long, conflicts_with = "replay")]
        record: Option<PathBuf>,
        /// Serve model replies from the cassettes in this folder; no network.
        #[arg(long, conflicts_with_all = ["provider", "mock_script"])]
        replay: Option<PathBuf>,
        /// Print the result as JSON (the shape is documented in docs/cli.md).
        #[arg(long)]
        json: bool,
    },
    /// Pick files for each requirement of a pack and check them with the rules.
    /// Reads the classifications stored by `aidm classify`; calls no model.
    Pack {
        /// Pack id: `uk-visa` or `rental`.
        id: String,
        /// The date every rule is checked against, `YYYY-MM-DD`. Default: today.
        #[arg(long, value_parser = pack_cmd::parse_as_of)]
        as_of: Option<NaiveDate>,
        /// The owner's name, for `name_matches_owner`.
        #[arg(long)]
        owner: String,
        /// Another spelling of the owner's name. Repeat for more than one.
        #[arg(long = "owner-alias")]
        owner_aliases: Vec<String>,
        /// Folder of pack YAML files; the pack is `<dir>/<id>.yaml`.
        #[arg(long, default_value = "packs")]
        packs_dir: PathBuf,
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
        Command::Classify {
            db,
            config,
            provider,
            mock_script,
            record,
            replay,
            json,
        } => classify_cmd::run(ClassifyArgs {
            db,
            config,
            provider,
            mock_script,
            record,
            replay,
            json,
        }),
        Command::Pack {
            id,
            as_of,
            owner,
            owner_aliases,
            packs_dir,
            db,
            json,
        } => pack_cmd::run(PackArgs {
            pack_id: id,
            // The one place the clock is read, at the CLI edge (spec §7.5). Rule code
            // only ever gets this date as an argument; the JSON echoes it.
            as_of: as_of.unwrap_or_else(|| chrono::Local::now().date_naive()),
            packs_dir,
            owner,
            owner_aliases,
            db,
            json,
        }),
    }
}
