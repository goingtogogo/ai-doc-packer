//! `docpack`, the command-line front end to `doc-packer-core`. Every `--json` output is a contract
//! the evals rely on (ADR 0002): change `docs/cli.md` with it.

mod apply_cmd;
mod ask_cmd;
mod classify_cmd;
mod dupes_cmd;
mod index_cmd;
mod pack_cmd;

use std::path::{Path, PathBuf};

use chrono::NaiveDate;
use clap::{Parser, Subcommand};

use apply_cmd::ApplyArgs;
use ask_cmd::AskArgs;
use classify_cmd::{ClassifyArgs, ProviderChoice};
use doc_packer_core::types::DocType;
use pack_cmd::{PackArgs, PackChoice, PlannerArgs};

/// Finds, checks and assembles personal admin document packs.
// `name` is set so `--version` prints "docpack 0.1.0", not the package name "doc-packer-cli".
#[derive(Parser)]
#[command(name = "docpack", version)]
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
    /// Extract and classify every file the latest `docpack index` run found.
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
        /// With `--provider live`: read the API key from standard input, not Keychain.
        #[arg(long, conflicts_with_all = ["replay", "mock_script"])]
        key_from_stdin: bool,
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
    /// Choose files for each requirement of a pack, check them with the rules and save
    /// the result as a plan. The chat agent builds the plan unless `--no-planner` is given.
    Pack {
        /// Pack id: `uk-visa` or `rental`. Or leave it out and pass `--types`.
        #[arg(required_unless_present = "types", conflicts_with = "types")]
        id: Option<String>,
        /// A custom pack: document types, comma-separated (`passport,evisa`), one slot
        /// each with that type's default rules.
        #[arg(long, value_delimiter = ',', value_parser = pack_cmd::parse_doc_type)]
        types: Vec<DocType>,
        /// The date every rule is checked against, `YYYY-MM-DD`. Default: today, or with
        /// `--replay` the date stored in the cassette folder.
        #[arg(long, value_parser = pack_cmd::parse_as_of)]
        as_of: Option<NaiveDate>,
        /// The owner's name, for `name_matches_owner`. May be left out with `--replay`
        /// when the cassette folder stores one.
        #[arg(long, required_unless_present = "replay")]
        owner: Option<String>,
        /// Another spelling of the owner's name. Repeat for more than one.
        #[arg(long = "owner-alias")]
        owner_aliases: Vec<String>,
        /// Folder of pack YAML files; the pack is `<dir>/<id>.yaml`.
        #[arg(long, default_value = "packs")]
        packs_dir: PathBuf,
        /// Index database file. Default: `index.sqlite` in the app data folder.
        #[arg(long)]
        db: Option<PathBuf>,
        /// Pick with the rules only; call no model.
        #[arg(long, conflicts_with_all = ["config", "provider", "mock_script", "key_from_stdin", "record", "replay"])]
        no_planner: bool,
        /// Provider config file. Default: `provider.toml` in the app data folder.
        #[arg(long)]
        config: Option<PathBuf>,
        /// Who answers the planner's model calls, as for `classify`. `live` costs money.
        #[arg(long, value_enum, required_unless_present_any = ["replay", "no_planner"])]
        provider: Option<ProviderChoice>,
        /// JSON file of scripted replies for `--provider mock`.
        #[arg(long, required_if_eq("provider", "mock"))]
        mock_script: Option<PathBuf>,
        /// With `--provider live`: read the API key from standard input, not Keychain.
        #[arg(long, conflicts_with_all = ["replay", "mock_script"])]
        key_from_stdin: bool,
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
    /// Ask the chat agent one question about the indexed documents. Prints the answer
    /// and the documents it used.
    Ask {
        /// The question, e.g. "When does my passport expire?".
        question: String,
        /// JSON file of the conversation so far, oldest first: `[{"user": "", "assistant": ""}]`.
        #[arg(long)]
        history: Option<PathBuf>,
        /// The user's next message, sent after the answer. It can change the plan the answer
        /// proposed. Repeat for a longer conversation.
        #[arg(long)]
        then: Vec<String>,
        /// The date the answer is judged against, `YYYY-MM-DD`. Default: today, or with
        /// `--replay` the date stored in the cassette folder.
        #[arg(long, value_parser = pack_cmd::parse_as_of)]
        as_of: Option<NaiveDate>,
        /// The owner's name, for the rules. May be left out with `--replay` when the
        /// cassette folder stores one.
        #[arg(long, required_unless_present = "replay")]
        owner: Option<String>,
        /// Another spelling of the owner's name. Repeat for more than one.
        #[arg(long = "owner-alias")]
        owner_aliases: Vec<String>,
        /// Folder of pack YAML files, for questions about a pack.
        #[arg(long, default_value = "packs")]
        packs_dir: PathBuf,
        /// Index database file. Default: `index.sqlite` in the app data folder.
        #[arg(long)]
        db: Option<PathBuf>,
        /// Provider config file. Default: `provider.toml` in the app data folder.
        #[arg(long)]
        config: Option<PathBuf>,
        /// Who answers the model calls, as for `classify`. `live` costs money.
        #[arg(long, value_enum, required_unless_present = "replay")]
        provider: Option<ProviderChoice>,
        /// JSON file of scripted replies for `--provider mock`.
        #[arg(long, required_if_eq("provider", "mock"))]
        mock_script: Option<PathBuf>,
        /// With `--provider live`: read the API key from standard input, not Keychain.
        #[arg(long, conflicts_with_all = ["replay", "mock_script"])]
        key_from_stdin: bool,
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
    /// Copy the files of a plan saved by `docpack pack` into a folder, with a README.txt.
    /// Never moves or overwrites a file.
    Apply {
        /// The plan id `docpack pack` printed.
        plan_id: i64,
        /// The folder to copy into. Created if missing.
        #[arg(long)]
        to: PathBuf,
        /// Folder of pack YAML files, for the README's labels.
        #[arg(long, default_value = "packs")]
        packs_dir: PathBuf,
        /// Index database file. Default: `index.sqlite` in the app data folder.
        #[arg(long)]
        db: Option<PathBuf>,
        /// Print the result as JSON (the shape is documented in docs/cli.md).
        #[arg(long)]
        json: bool,
    },
    /// Remove the copies a `docpack apply` made, where they are unchanged.
    Undo {
        /// The operation id `docpack apply` printed.
        operation_id: i64,
        /// Index database file. Default: `index.sqlite` in the app data folder.
        #[arg(long)]
        db: Option<PathBuf>,
        /// Print the result as JSON (the shape is documented in docs/cli.md).
        #[arg(long)]
        json: bool,
    },
    /// List groups of exact and near-duplicate files in the index. Read-only.
    /// Near duplicates need `docpack classify` first; calls no model.
    Dupes {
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
            key_from_stdin,
            record,
            replay,
            json,
        } => classify_cmd::run(ClassifyArgs {
            db,
            config,
            provider,
            mock_script,
            key_from_stdin,
            record,
            replay,
            json,
        }),
        Command::Pack {
            id,
            types,
            as_of,
            owner,
            owner_aliases,
            packs_dir,
            db,
            no_planner,
            config,
            provider,
            mock_script,
            key_from_stdin,
            record,
            replay,
            json,
        } => {
            // The one place the clock is read, at the CLI edge (spec §7.5). Rule code
            // only ever gets this date as an argument; the JSON echoes it.
            let today = chrono::Local::now().date_naive();
            let (as_of, owner) =
                pack_cmd::run_defaults(as_of, owner, owner_aliases, replay.as_deref(), today)?;
            let pack = match id {
                Some(id) => PackChoice::Named(id),
                None => PackChoice::Types(types),
            };
            pack_cmd::run(PackArgs {
                pack,
                as_of,
                packs_dir,
                owner: owner.name,
                owner_aliases: owner.aliases,
                db,
                planner: (!no_planner).then_some(PlannerArgs {
                    config,
                    provider,
                    mock_script,
                    key_from_stdin,
                    record,
                    replay,
                }),
                json,
            })
        }
        Command::Ask {
            question,
            history,
            then,
            as_of,
            owner,
            owner_aliases,
            packs_dir,
            db,
            config,
            provider,
            mock_script,
            key_from_stdin,
            record,
            replay,
            json,
        } => {
            let today = chrono::Local::now().date_naive();
            let (as_of, owner) =
                pack_cmd::run_defaults(as_of, owner, owner_aliases, replay.as_deref(), today)?;
            ask_cmd::run(AskArgs {
                question,
                history,
                then,
                as_of,
                owner,
                packs_dir,
                db,
                provider: PlannerArgs {
                    config,
                    provider,
                    mock_script,
                    key_from_stdin,
                    record,
                    replay,
                },
                json,
            })
        }
        Command::Apply {
            plan_id,
            to,
            packs_dir,
            db,
            json,
        } => apply_cmd::run_apply(ApplyArgs {
            plan_id,
            to,
            packs_dir,
            db,
            json,
        }),
        Command::Undo {
            operation_id,
            db,
            json,
        } => apply_cmd::run_undo(operation_id, db, json),
        Command::Dupes { db, json } => dupes_cmd::run(db, json),
    }
}

/// Paths in the index and the operations log are always valid UTF-8 (stored as text).
pub(crate) fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// The last part of a path from the index, or the whole text if it has none.
pub(crate) fn file_name(path: &str) -> &str {
    Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(path)
}
