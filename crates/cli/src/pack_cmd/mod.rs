//! `docpack pack <id>` (or `--types a,b`): the agent picks and verify re-checks every rule, or
//! with `--no-planner` (or if the agent fails) the rules-only picker. Saved as a plan.

mod json;
mod model_plan;

use std::ops::ControlFlow;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use chrono::NaiveDate;
use doc_packer_core::agent::{Agent, AgentError, Context as AgentContext, PackRun};
use doc_packer_core::db::IndexDb;
use doc_packer_core::packs::{Pack, Packs};
use doc_packer_core::picker::{classified_files, pick, rules_plan};
use doc_packer_core::planner::load_documents;
use doc_packer_core::pricing::Pricing;
use doc_packer_core::provider::cassette::DEFAULTS_FILE_NAME;
use doc_packer_core::provider::{ModelRole, ProviderConfig, ReplayDefaults};
use doc_packer_core::rules::OwnerProfile;
use doc_packer_core::telemetry::{Step, TraceContext};
use doc_packer_core::types::DocType;
use doc_packer_core::verify::{ItemStatus, verify};

use crate::classify_cmd::{ProviderChoice, app_data_dir, finish_backend, make_backend};
use crate::index_cmd::default_db_path;

use json::{
    JsonOutput, JsonPack, JsonStats, JsonWarning, WARN_PLANNER_FAILED, WARN_PLANNER_SKIPPED,
    json_requirement, print_summary,
};
use model_plan::from_plan;

/// Everything `docpack pack` was given on the command line.
pub struct PackArgs {
    pub pack: PackChoice,
    /// Already resolved: `main` puts today's date here when `--as-of` is left out.
    pub as_of: NaiveDate,
    pub packs_dir: PathBuf,
    pub owner: String,
    pub owner_aliases: Vec<String>,
    pub db: Option<PathBuf>,
    /// `None` with `--no-planner`: rules only, no model.
    pub planner: Option<PlannerArgs>,
    pub json: bool,
}

/// A named pack, or a custom one from document types (spec §5).
pub enum PackChoice {
    Named(String),
    Types(Vec<DocType>),
}

/// Parses one `--types` entry.
pub fn parse_doc_type(text: &str) -> Result<DocType, String> {
    DocType::from_name(text.trim()).ok_or_else(|| {
        let names: Vec<&str> = DocType::ALL.iter().map(|t| t.as_str()).collect();
        format!("`{text}` is not a document type ({})", names.join(", "))
    })
}

/// The provider flags, as for `docpack classify`.
pub struct PlannerArgs {
    pub config: Option<PathBuf>,
    pub provider: Option<ProviderChoice>,
    pub mock_script: Option<PathBuf>,
    pub key_from_stdin: bool,
    pub record: Option<PathBuf>,
    pub replay: Option<PathBuf>,
}

pub fn run(args: PackArgs) -> anyhow::Result<()> {
    let packs = Packs::open(&args.packs_dir)?;
    let pack = match &args.pack {
        PackChoice::Named(id) => packs.named(id)?,
        PackChoice::Types(types) => packs.custom(types)?,
    };
    let mut db = open_index(args.db, "run `docpack index` and `docpack classify` first")?;

    let (offered, unclassified_files) = classified_files(&db).context("cannot read the index")?;
    if offered.is_empty() {
        eprintln!("warning: no classified files; run `docpack classify` first");
    }
    let owner = OwnerProfile {
        name: args.owner,
        aliases: args.owner_aliases,
    };

    // The planner's verified plan, or `None` for the rules-only picker.
    let mut warnings = Vec::new();
    let mut verified = None;
    let mut backend = None;
    if let Some(planner_args) = args.planner {
        let documents = load_documents(&db).context("cannot read the index")?;
        if documents.is_empty() {
            // Nothing to choose from: a model call would only cost money.
            warnings.push(JsonWarning {
                code: WARN_PLANNER_SKIPPED,
                message: "no classified files, so the agent was not run".to_string(),
            });
        } else {
            let config = load_config(planner_args.config)?;
            let run_backend = make_backend(
                planner_args.provider,
                planner_args.mock_script.as_deref(),
                planner_args.key_from_stdin,
                planner_args.record,
                planner_args.replay,
                &config,
            )?;
            let pricing = Pricing::bundled()?;
            let agent = Agent {
                provider: run_backend.provider(),
                role: config.role(ModelRole::Plan),
                classify: config.role(ModelRole::Classify),
                secondary: &config.secondary,
                pricing: &pricing,
            };
            let context = AgentContext {
                packs: Some(&packs),
                as_of: args.as_of,
                owner: &owner,
            };
            match run_agent(&agent, &db, &context, &pack, documents)? {
                Ok(run) => {
                    if let Some(undo) = run.undo {
                        // Only the user may undo: the proposal is shown, never done.
                        eprintln!(
                            "note: the agent proposed undoing apply {0}; run `docpack undo {0}` to do it",
                            undo.operation_id
                        );
                    }
                    // The model proposes; verify re-runs every rule and sets the status.
                    let checked = verify(&pack, &run.plan, &run.documents, args.as_of, &owner)
                        .context("cannot verify the plan")?;
                    verified = Some(checked);
                }
                Err(message) => warnings.push(JsonWarning {
                    code: WARN_PLANNER_FAILED,
                    message,
                }),
            }
            backend = Some(run_backend);
        }
    }

    let mut picks = Vec::new();
    for (index, req) in pack.requirements.iter().enumerate() {
        let picked = match &verified {
            Some(plan) => from_plan(req, &plan.items[index], &offered, args.as_of, &owner)?,
            None => pick(req, &offered, args.as_of, &owner),
        };
        picks.push(picked);
    }
    let planned_by = if verified.is_some() { "model" } else { "rules" };

    // The rules-only result is saved too, so `docpack apply` works the same after it.
    let saved = match verified {
        Some(plan) => plan,
        None => rules_plan(&pack, &picks, args.as_of),
    };
    let plan_id = db.save_plan(&saved).context("cannot save the plan")?;

    let mut output = JsonOutput {
        pack: JsonPack {
            id: pack.id.clone(),
            name: pack.name.clone(),
        },
        as_of: args.as_of.to_string(),
        complete: true,
        requirements: Vec::new(),
        stats: JsonStats {
            ok: 0,
            problem: 0,
            missing: 0,
            unclassified_files,
        },
        plan_id,
        planned_by,
        warnings,
    };
    for (req, picked) in pack.requirements.iter().zip(picks) {
        match picked.status {
            ItemStatus::Ok => output.stats.ok += 1,
            ItemStatus::Problem => output.stats.problem += 1,
            ItemStatus::Missing => output.stats.missing += 1,
            // Only a pack made in the chat holds exact files, so never here.
            ItemStatus::NotChecked => {}
        }
        output.requirements.push(json_requirement(req, picked));
    }
    output.complete = output.stats.problem == 0 && output.stats.missing == 0;

    for warning in &output.warnings {
        eprintln!("warning: {}", warning.message);
    }
    // The rule outcomes are the answer, not an error: exit 0 even when the pack is not
    // complete.
    if args.json {
        println!("{}", serde_json::to_string_pretty(&output)?);
    } else {
        print_summary(&output);
    }
    // As in `docpack classify`: the result is printed first, then the cassettes are checked.
    match &backend {
        Some(backend) => finish_backend(backend),
        None => Ok(()),
    }
}

/// Opens the index database, which must exist: opening a missing file would create an
/// empty index and report every slot missing. `hint` says what to run first.
pub(crate) fn open_index(db: Option<PathBuf>, hint: &str) -> anyhow::Result<IndexDb> {
    let db_path = match db {
        Some(path) => path,
        None => default_db_path()?,
    };
    if !db_path.exists() {
        bail!("no index database at {}; {hint}", db_path.display());
    }
    IndexDb::open(&db_path)
        .with_context(|| format!("cannot open index database {}", db_path.display()))
}

/// Runs the agent on the pack. `Ok(Err(message))` is a failed run: the caller falls back
/// to the rules-only picker with `message` as the warning. `Err` stops the command.
fn run_agent(
    agent: &Agent,
    db: &IndexDb,
    context: &AgentContext,
    pack: &Pack,
    documents: Vec<doc_packer_core::planner::PlanDoc>,
) -> anyhow::Result<Result<PackRun, String>> {
    let trace = TraceContext::new_run(Step::Agent);
    // The CLI has no stop button: never cancel.
    let result = agent.build_pack_from(db, context, pack, documents, &trace, &mut |_| {
        ControlFlow::Continue(())
    });
    // Only an error's own message is shown, never its source: the provider's HTTP text
    // may quote the request.
    match result {
        Ok(run) => Ok(Ok(run)),
        // Spec §7: a cancel or a replay miss ends the run with its own error, and no
        // fallback, not even the rules-only picker. A stale cassette must fail CI.
        Err(error @ (AgentError::Cancelled | AgentError::ReplayMiss(_))) => bail!("{error}"),
        Err(AgentError::Db(error)) => Err(anyhow::Error::new(error).context("the agent failed")),
        // No `_ =>` arm on purpose: a new agent error must be sorted by hand.
        Err(
            error @ (AgentError::Provider { .. }
            | AgentError::CutOff
            | AgentError::TurnLimit
            | AgentError::NoPlan
            | AgentError::Loop(_)),
        ) => Ok(Err(format!(
            "the agent gave no plan ({error}), so the files were picked by the rules only"
        ))),
    }
}

pub(crate) fn load_config(path: Option<PathBuf>) -> anyhow::Result<ProviderConfig> {
    let path = match path {
        Some(path) => path,
        None => ProviderConfig::path_in(&app_data_dir()?),
    };
    Ok(ProviderConfig::load(&path)?)
}
/// The run's date and owner: the flags when given, else with `--replay` the defaults stored
/// in the cassette folder (spec §10), else today for the date. An explicit flag always wins.
pub fn run_defaults(
    as_of: Option<NaiveDate>,
    owner: Option<String>,
    owner_aliases: Vec<String>,
    replay: Option<&Path>,
    today: NaiveDate,
) -> anyhow::Result<(NaiveDate, OwnerProfile)> {
    let defaults = match replay {
        Some(dir) => ReplayDefaults::load(dir)?,
        None => None,
    };
    let as_of = as_of
        .or(defaults.as_ref().map(|defaults| defaults.as_of))
        .unwrap_or(today);
    let owner = match (owner, defaults) {
        (Some(name), _) => OwnerProfile {
            name,
            aliases: owner_aliases,
        },
        (None, Some(defaults)) => defaults.owner,
        // clap requires `--owner` unless `--replay` is given.
        (None, None) => bail!(
            "pass --owner; the cassette folder stores no default owner ({DEFAULTS_FILE_NAME})"
        ),
    };
    Ok((as_of, owner))
}

/// Parses `--as-of`. A bad date is bad usage (exit 2), reported by clap.
pub fn parse_as_of(text: &str) -> Result<NaiveDate, String> {
    NaiveDate::parse_from_str(text, "%Y-%m-%d")
        .map_err(|_| format!("`{text}` is not a date in the form YYYY-MM-DD"))
}

/// Loads `<packs_dir>/<id>.yaml`, with the default rules of its types on top (spec §5).
pub(crate) fn find_pack(packs_dir: &Path, id: &str) -> anyhow::Result<Pack> {
    Ok(Packs::open(packs_dir)?.named(id)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(text: &str) -> NaiveDate {
        parse_as_of(text).unwrap()
    }

    #[test]
    fn without_replay_the_date_defaults_to_today() {
        let (as_of, owner) =
            run_defaults(None, Some("A".into()), Vec::new(), None, day("2026-12-10")).unwrap();
        assert_eq!(as_of, day("2026-12-10"));
        assert_eq!(owner.name, "A");
    }

    #[test]
    fn replay_defaults_fill_only_what_the_flags_leave_out() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(DEFAULTS_FILE_NAME),
            "as_of = \"2026-05-01\"\n[owner]\nname = \"Alex Example\"\n",
        )
        .unwrap();
        let today = day("2026-12-10");
        let (as_of, owner) = run_defaults(None, None, Vec::new(), Some(dir.path()), today).unwrap();
        assert_eq!(
            (as_of, owner.name.as_str()),
            (day("2026-05-01"), "Alex Example")
        );
        let given = Some(day("2026-06-01"));
        let (as_of, owner) = run_defaults(
            given,
            Some("Sam".into()),
            vec!["S".into()],
            Some(dir.path()),
            today,
        )
        .unwrap();
        assert_eq!((as_of, owner.name.as_str()), (day("2026-06-01"), "Sam"));
        assert_eq!(owner.aliases, vec!["S".to_string()]);
    }

    fn packs_dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs")
    }

    #[test]
    fn the_shipped_packs_load_by_id() {
        for id in ["uk-visa", "rental"] {
            assert_eq!(find_pack(&packs_dir(), id).unwrap().id, id);
        }
    }

    #[test]
    fn a_pack_id_outside_a_z_0_9_dash_is_refused() {
        for id in ["../packs/uk-visa", "UK-visa", "uk_visa", ""] {
            let error = find_pack(&packs_dir(), id).unwrap_err().to_string();
            assert!(
                error.contains("may only hold a-z, 0-9 and `-`"),
                "{id}: {error}"
            );
        }
    }

    #[test]
    fn as_of_needs_an_iso_date() {
        assert_eq!(
            parse_as_of("2026-12-10"),
            Ok(NaiveDate::from_ymd_opt(2026, 12, 10).unwrap())
        );
        assert!(parse_as_of("2026-02-30").is_err());
        assert!(parse_as_of("10/12/2026").is_err());
    }
}
