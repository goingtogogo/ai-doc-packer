//! `docpack ask "<question>"` (spec §4 Flow B). Changes no files: an undo the model proposes
//! is only printed. Output contract: `docs/cli.md`.

use std::ops::ControlFlow;
use std::path::PathBuf;

use anyhow::Context;
use chrono::NaiveDate;
use doc_packer_core::agent::{Agent, Context as AgentContext};
use doc_packer_core::packs::Packs;
use doc_packer_core::picker::preferred_file_paths;
use doc_packer_core::pricing::Pricing;
use doc_packer_core::provider::ModelRole;
use doc_packer_core::rules::OwnerProfile;
use doc_packer_core::telemetry::{Step, TraceContext};
use serde::Serialize;

use crate::classify_cmd::{finish_backend, make_backend};
use crate::pack_cmd::{PlannerArgs, load_config, open_index};

/// Everything `docpack ask` was given on the command line.
pub struct AskArgs {
    pub question: String,
    pub as_of: NaiveDate,
    pub owner: OwnerProfile,
    pub packs_dir: PathBuf,
    pub db: Option<PathBuf>,
    pub provider: PlannerArgs,
    pub json: bool,
}

/// The whole `--json` document. Field names and types are part of the contract.
#[derive(Serialize)]
struct JsonOutput {
    as_of: String,
    answer: String,
    /// The documents the answer cites, in the order it names them.
    documents: Vec<JsonDocument>,
    /// Model turns the answer took, 1 to 10.
    turns: usize,
    /// An undo the model proposed, not done: the user runs `docpack undo <operation_id>`.
    undo: Option<JsonUndo>,
}

#[derive(Serialize)]
struct JsonUndo {
    operation_id: i64,
    /// Copies the apply made that are not yet undone.
    files: usize,
}

#[derive(Serialize)]
struct JsonDocument {
    /// The id the answer uses, e.g. `d3`. Only stable within one run.
    id: String,
    hash: String,
    path: String,
    doc_type: String,
}

pub fn run(args: AskArgs) -> anyhow::Result<()> {
    let db = open_index(args.db, "run `docpack index` and `docpack classify` first")?;
    let packs = Packs::open(&args.packs_dir)?;
    let config = load_config(args.provider.config)?;
    let backend = make_backend(
        args.provider.provider,
        args.provider.mock_script.as_deref(),
        args.provider.key_from_stdin,
        args.provider.record,
        args.provider.replay,
        &config,
    )?;
    let pricing = Pricing::bundled()?;
    let agent = Agent {
        provider: backend.provider(),
        role: config.role(ModelRole::Plan),
        classify: config.role(ModelRole::Classify),
        secondary: &config.secondary,
        pricing: &pricing,
    };
    let context = AgentContext {
        packs: Some(&packs),
        as_of: args.as_of,
        owner: &args.owner,
    };
    let trace = TraceContext::new_run(Step::Agent);
    // No fallback: a question has no rules-only answer. Only the error's own message is
    // shown; the provider's HTTP text may quote the request.
    let answer = agent
        .ask(&db, &context, &[], &args.question, &trace, &mut |_| {
            ControlFlow::Continue(())
        })
        .map_err(|error| anyhow::anyhow!("{error}"))?;

    let files = db.current_files().context("cannot read the index")?;
    let path_by_hash = preferred_file_paths(&files);
    let output = JsonOutput {
        as_of: args.as_of.to_string(),
        answer: answer.text,
        documents: answer
            .cited
            .iter()
            .map(|doc| JsonDocument {
                id: doc.id.clone(),
                hash: doc.hash.clone(),
                path: path_by_hash.get(&doc.hash).cloned().unwrap_or_default(),
                doc_type: doc.fields.doc_type.as_str().to_string(),
            })
            .collect(),
        turns: answer.turns,
        undo: answer.undo.map(|undo| JsonUndo {
            operation_id: undo.operation_id,
            files: undo.files,
        }),
    };
    if args.json {
        println!("{}", serde_json::to_string_pretty(&output)?);
    } else {
        println!("{}", output.answer);
        for doc in &output.documents {
            println!("  [{}] {}", doc.id, doc.path);
        }
        if let Some(undo) = &output.undo {
            println!("To undo, run `docpack undo {}`.", undo.operation_id);
        }
    }
    finish_backend(&backend)
}
