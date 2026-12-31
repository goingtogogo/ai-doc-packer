//! `docpack ask "<question>"` (spec §4 Flow B). Changes no files: an undo the model proposes
//! is only printed. Output contract: `docs/cli.md`.

use std::collections::HashMap;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};

use anyhow::Context;
use chrono::NaiveDate;
use doc_packer_core::agent::{Agent, Answer, Chat, ChatTurn, Context as AgentContext};
use doc_packer_core::packs::Packs;
use doc_packer_core::picker::preferred_file_paths;
use doc_packer_core::pricing::Pricing;
use doc_packer_core::provider::ModelRole;
use doc_packer_core::rules::OwnerProfile;
use doc_packer_core::telemetry::{Step, TraceContext};
use serde::{Deserialize, Serialize};

use crate::classify_cmd::{finish_backend, make_backend};
use crate::pack_cmd::{PlannerArgs, load_config, open_index};

/// Everything `docpack ask` was given on the command line.
pub struct AskArgs {
    pub question: String,
    pub history: Option<PathBuf>,
    pub then: Vec<String>,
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
    /// The answer to the last message.
    #[serde(flatten)]
    last: JsonAnswer,
    /// The answers before it, oldest first, when `--then` was given.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    earlier: Vec<JsonAnswer>,
}

#[derive(Serialize)]
struct JsonAnswer {
    answer: String,
    /// The documents the answer cites, in the order it names them.
    documents: Vec<JsonDocument>,
    /// Model turns the answer took, 1 to 10; more when a wrong date was sent back.
    turns: usize,
    /// The files of a pack the model proposed, by path. Nothing is copied.
    pack: Option<JsonPack>,
    /// An undo the model proposed, not done: the user runs `docpack undo <operation_id>`.
    undo: Option<JsonUndo>,
}

#[derive(Serialize)]
struct JsonPack {
    pack_id: String,
    files: Vec<String>,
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

/// One earlier exchange in the `--history` file.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct JsonTurn {
    user: String,
    assistant: String,
}

fn load_history(path: &Path) -> anyhow::Result<Vec<ChatTurn>> {
    let text = std::fs::read_to_string(path).context("cannot read the --history file")?;
    let turns: Vec<JsonTurn> =
        serde_json::from_str(&text).context("the --history file is not a list of turns")?;
    Ok(turns
        .into_iter()
        .map(|turn| ChatTurn {
            user: turn.user,
            assistant: turn.assistant,
        })
        .collect())
}

pub fn run(args: AskArgs) -> anyhow::Result<()> {
    let mut history = match &args.history {
        Some(path) => load_history(path)?,
        None => Vec::new(),
    };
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
    let files = db.current_files().context("cannot read the index")?;
    let path_by_hash = preferred_file_paths(&files);
    let mut plan = None;
    let mut answers = Vec::new();
    for message in std::iter::once(&args.question).chain(&args.then) {
        let trace = TraceContext::new_run(Step::Agent);
        let chat = Chat {
            history: &history,
            plan: plan.as_ref(),
        };
        // No fallback: a question has no rules-only answer. Only the error's own message is
        // shown; the provider's HTTP text may quote the request.
        let answer = agent
            .ask_about_plan(&db, &context, &chat, message, &trace, &mut |_| {
                ControlFlow::Continue(())
            })
            .map_err(|error| anyhow::anyhow!("{error}"))?;
        answers.push(json_answer(&answer, &path_by_hash));
        history.push(ChatTurn {
            user: message.clone(),
            assistant: answer.text,
        });
        plan = answer.proposal.or(plan);
    }
    let last = answers.pop().context("no message was given")?;
    let output = JsonOutput {
        as_of: args.as_of.to_string(),
        last,
        earlier: answers,
    };
    if args.json {
        println!("{}", serde_json::to_string_pretty(&output)?);
    } else {
        println!("{}", output.last.answer);
        for doc in &output.last.documents {
            println!("  [{}] {}", doc.id, doc.path);
        }
        if let Some(undo) = &output.last.undo {
            println!("To undo, run `docpack undo {}`.", undo.operation_id);
        }
    }
    finish_backend(&backend)
}

fn json_answer(answer: &Answer, path_by_hash: &HashMap<String, String>) -> JsonAnswer {
    JsonAnswer {
        answer: answer.text.clone(),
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
        pack: answer.proposal.as_ref().map(|proposed| JsonPack {
            pack_id: proposed.pack.id.clone(),
            files: proposed
                .plan
                .items
                .iter()
                .flat_map(|item| &item.hashes)
                .filter_map(|hash| path_by_hash.get(hash).cloned())
                .collect(),
        }),
        undo: answer.undo.map(|undo| JsonUndo {
            operation_id: undo.operation_id,
            files: undo.files,
        }),
    }
}
