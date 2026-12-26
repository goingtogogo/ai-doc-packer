//! `docpack classify`: extract and classify every file the latest `docpack index` run found, and
//! report each file's document type and fields. Output contract: `docs/cli.md`.

use std::io::Read;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, bail};
use clap::ValueEnum;
use doc_packer_core::app_dir::APP_DIR_NAME;
use doc_packer_core::classify::{Classification, Classifier, ClassifyError, DEFAULT_RETRY_BACKOFF};
use doc_packer_core::db::IndexDb;
use doc_packer_core::extract::{
    CoreGraphicsRenderer, ExtractError, Extractor, SipsConverter, joined_text,
};
use doc_packer_core::index::{IndexedFile, file_name};
use doc_packer_core::pricing::Pricing;
use doc_packer_core::provider::{
    ApiKey, KeySource, KeychainKeySource, MockProvider, Provider, ProviderConfig,
    RecordingProvider, ReplayProvider,
};
use doc_packer_core::telemetry::{Step, TraceContext};
use serde::Serialize;

use crate::index_cmd::default_db_path;
use crate::path_text;

/// Overrides the Keychain service `--provider live` reads its key from (docs/cli.md).
pub const KEYCHAIN_SERVICE_ENV: &str = "AIDM_KEYCHAIN_SERVICE";

/// Set to `1` for the owner's live probe: each failed model call prints the HTTP status and
/// the server's error text to stderr. Never to logs or traces: the text may quote a document.
pub const SHOW_PROVIDER_ERRORS_ENV: &str = "AIDM_SHOW_PROVIDER_ERRORS";

/// Which model provider answers. Kept in the CLI (not core's `ProviderKind`) because only
/// the CLI decides how a live key is read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ProviderChoice {
    /// Scripted replies from `--mock-script`, no network.
    Mock,
    /// The OpenAI-compatible provider from the config file. Costs money.
    Live,
}

/// Everything `docpack classify` was given on the command line.
pub struct ClassifyArgs {
    pub db: Option<PathBuf>,
    pub config: Option<PathBuf>,
    pub provider: Option<ProviderChoice>,
    pub mock_script: Option<PathBuf>,
    pub key_from_stdin: bool,
    pub record: Option<PathBuf>,
    pub replay: Option<PathBuf>,
    pub json: bool,
}

/// The whole `--json` document. Field names and types are part of the contract.
#[derive(Serialize)]
struct JsonOutput {
    files: Vec<JsonFile>,
    errors: Vec<JsonError>,
    stats: JsonStats,
}

/// One classified file. Spelled out field by field (not core's `DocumentFields`
/// flattened in) so a rename in core cannot silently change the contract.
#[derive(Serialize)]
struct JsonFile {
    path: String,
    hash: String,
    doc_type: String,
    confidence: f64,
    person_name: Option<String>,
    issue_date: Option<String>,
    expiry_date: Option<String>,
    period_start: Option<String>,
    period_end: Option<String>,
    issuer: Option<String>,
    evidence: Option<String>,
    /// `user` when the type was set by hand in the app; `model` otherwise.
    source: &'static str,
    fallback_level: u8,
    model: String,
    prompt_version: Option<String>,
}

/// A file that got no classification, and why. `reason` is a fixed message from core
/// that never holds document text.
#[derive(Serialize)]
struct JsonError {
    path: String,
    reason: String,
}

#[derive(Serialize)]
struct JsonStats {
    classified: usize,
    errors: usize,
    /// How many files were answered at each fallback level: index 0 primary, 1 retry,
    /// 2 secondary, 3 heuristic.
    fallback_levels: [usize; 4],
}

/// The provider for this run. The recording and replay handles are kept too, so their
/// counters can be read after the run.
pub(crate) enum Backend {
    Plain(Provider),
    Record(RecordingProvider, Provider),
    Replay(ReplayProvider, Provider),
}

impl Backend {
    pub(crate) fn provider(&self) -> &Provider {
        match self {
            Backend::Plain(provider) => provider,
            Backend::Record(_, provider) => provider,
            Backend::Replay(_, provider) => provider,
        }
    }
}

pub fn run(args: ClassifyArgs) -> anyhow::Result<()> {
    let db_path = match args.db {
        Some(path) => path,
        None => default_db_path()?,
    };
    // Opening a missing file would create an empty index and report "0 classified",
    // which looks like success. Say what to do instead.
    if !db_path.exists() {
        bail!(
            "no index database at {}; run `docpack index` first",
            db_path.display()
        );
    }
    let mut db = IndexDb::open(&db_path)
        .with_context(|| format!("cannot open index database {}", db_path.display()))?;

    let config_path = match args.config {
        Some(path) => path,
        None => ProviderConfig::path_in(&app_data_dir()?),
    };
    let config = ProviderConfig::load(&config_path)?;
    let pricing = Pricing::bundled()?;
    let cache_dir = app_cache_dir()?;

    let provider_label = provider_label(args.provider, args.replay.is_some());
    let backend = make_backend(
        args.provider,
        args.mock_script.as_deref(),
        args.key_from_stdin,
        args.record,
        args.replay,
        &config,
    )?;

    // Scanned PDF pages are rendered and sent to the vision model. Off macOS the renderer
    // fails each scanned page, and the file is reported as an error.
    let renderer = CoreGraphicsRenderer {
        cache_dir: cache_dir.clone(),
    };
    let extractor = Extractor {
        provider: backend.provider(),
        vision: &config.vision,
        converter: &SipsConverter,
        renderer: Some(&renderer),
        cache_dir: &cache_dir,
        pricing: &pricing,
    };
    let classifier = Classifier {
        provider: backend.provider(),
        primary: &config.classify,
        secondary: &config.secondary,
        pricing: &pricing,
        retry_backoff: DEFAULT_RETRY_BACKOFF,
    };

    // Stale rows are left out: the latest index run did not find them, so their file may
    // be gone or changed.
    let files = db.current_files().context("cannot read the index")?;
    // A live run can take minutes with no output, which looks hung. One line on stderr
    // (stdout stays the one JSON document) says it has started.
    eprintln!("{}", start_line(files.len(), provider_label));
    let mut output = JsonOutput {
        files: Vec::new(),
        errors: Vec::new(),
        stats: JsonStats {
            classified: 0,
            errors: 0,
            fallback_levels: [0; 4],
        },
    };
    for file in &files {
        match classify_one(&extractor, &classifier, &mut db, file)? {
            Ok(classification) => {
                let level = usize::from(classification.fallback_level).min(3);
                output.stats.fallback_levels[level] += 1;
                output.files.push(json_file(file, &classification));
            }
            Err(reason) => {
                // One unreadable file does not stop the run, like `docpack index`.
                eprintln!("warning: {}: {reason}", file.path.display());
                output.errors.push(JsonError {
                    path: path_text(&file.path),
                    reason,
                });
            }
        }
    }
    output.stats.classified = output.files.len();
    output.stats.errors = output.errors.len();

    // Printed before the cassette checks below, so the harness still gets the partial
    // results of a run that then fails.
    if args.json {
        println!("{}", serde_json::to_string_pretty(&output)?);
    } else {
        print_summary(&output);
    }

    finish_backend(&backend)
}

/// Extracts and classifies one file. The outer `Result` is a failure that stops the run
/// (the database, a replay miss); the inner one is a per-file problem to report and skip.
fn classify_one(
    extractor: &Extractor,
    classifier: &Classifier,
    db: &mut IndexDb,
    file: &IndexedFile,
) -> anyhow::Result<Result<Classification, String>> {
    let extract_trace = TraceContext::new_run(Step::Extract);
    let extraction = match extractor.extract(db, file, &extract_trace) {
        Ok(extraction) => extraction,
        Err(ExtractError::Db(error)) => return Err(error.into()),
        // `ExtractError`'s messages never hold a path or document text.
        Err(error) => return Ok(Err(error.to_string())),
    };

    let text = joined_text(&extraction.pages);
    if text.trim().is_empty() {
        // A blank document: sending an empty text would only pay for a guess.
        return Ok(Err("no text to classify".into()));
    }

    // Only the file name is passed, and only the heuristic reads it; it is never sent.
    let file_name = file_name(&file.path);
    let classify_trace = extract_trace.next_step(Step::Classify);
    let classified = classifier.classify(
        db,
        &file.hash,
        &file_name,
        &text,
        &classify_trace,
        // The CLI has no stop button: never cancel.
        &mut |_| ControlFlow::Continue(()),
    );
    match classified {
        Ok(classification) => Ok(Ok(classification)),
        // Reported per file so the run goes on; the miss count then fails the run at the
        // end (`finish_backend`), after the other files are done.
        Err(error @ ClassifyError::ReplayMiss(_)) => Ok(Err(error.to_string())),
        Err(error) => Err(anyhow::Error::new(error).context("classification failed")),
    }
}

/// Which provider answers, for the start line: `mock`, `live` or `replay`.
fn provider_label(provider: Option<ProviderChoice>, replay: bool) -> &'static str {
    match (replay, provider) {
        (true, _) => "replay",
        (false, Some(ProviderChoice::Live)) => "live",
        // `Mock`, or no provider at all, which `make_backend` refuses anyway.
        (false, _) => "mock",
    }
}

/// The one line printed when the run starts. Counts only: never a file name, path or
/// document text (CLAUDE.md "Privacy").
fn start_line(file_count: usize, provider_label: &str) -> String {
    format!("classify: {file_count} files, provider {provider_label}, this may take a few minutes")
}

/// Builds the provider from the flags. clap has already refused the combinations that
/// make no sense (`--replay` with `--record`, `--provider` or `--mock-script`).
pub(crate) fn make_backend(
    provider: Option<ProviderChoice>,
    mock_script: Option<&Path>,
    key_from_stdin: bool,
    record: Option<PathBuf>,
    replay: Option<PathBuf>,
    config: &ProviderConfig,
) -> anyhow::Result<Backend> {
    if let Some(dir) = replay {
        let replay = ReplayProvider::new(dir);
        let provider = Provider::replay(&replay);
        return Ok(Backend::Replay(replay, provider));
    }
    // Checked before anything else, so no Keychain read can ever come first: a script next
    // to `live` is almost surely a mistake that would cost money.
    if provider == Some(ProviderChoice::Live) && mock_script.is_some() {
        bail!("--mock-script only works with --provider mock");
    }
    let inner = match provider {
        Some(ProviderChoice::Mock) => {
            // clap makes `--mock-script` required with `--provider mock`.
            let script = mock_script.context("--provider mock needs --mock-script")?;
            Provider::mock(&MockProvider::from_file(script)?)
        }
        Some(ProviderChoice::Live) => {
            let key = if key_from_stdin {
                key_from(std::io::stdin())?
            } else {
                live_key_source().api_key()?
            };
            if let Some(warning) = key.warning() {
                // Core's warning says how to store a key in Keychain, but this one came from a caller.
                if key_from_stdin {
                    eprintln!("warning: the API key on standard input looks cut off");
                } else {
                    eprintln!("warning: {warning}");
                }
            }
            Provider::live(&config.base_url, &key)
        }
        // clap requires `--provider` unless `--replay` is given.
        None => bail!("pass --provider mock|live or --replay <dir>"),
    };
    let inner = if std::env::var(SHOW_PROVIDER_ERRORS_ENV).as_deref() == Ok("1") {
        inner.with_error_probe(Arc::new(|detail: &str| {
            eprintln!("provider error: {detail}");
        }))
    } else {
        inner
    };
    match record {
        Some(dir) => {
            let recording = RecordingProvider::new(inner, dir);
            let provider = Provider::recording(&recording);
            Ok(Backend::Record(recording, provider))
        }
        None => Ok(Backend::Plain(inner)),
    }
}

/// The key a caller such as the eval runner sends for `--key-from-stdin`.
fn key_from(mut input: impl Read) -> anyhow::Result<ApiKey> {
    let mut text = String::new();
    // Core's own errors are dropped: they talk about Keychain.
    input
        .read_to_string(&mut text)
        .ok()
        .and_then(|_| ApiKey::new(text).ok())
        .context("no usable API key on standard input; with --key-from-stdin, send the key and nothing else")
}

/// The Keychain item `--provider live` reads. Tests point it at an empty service, so a
/// stray live call fails at the key read instead of spending the owner's money.
fn live_key_source() -> KeychainKeySource {
    match std::env::var(KEYCHAIN_SERVICE_ENV) {
        Ok(service) if !service.is_empty() => KeychainKeySource::new(service),
        _ => KeychainKeySource::nebius(),
    }
}

/// A replay miss or unsaved cassette fails the command, so CI notices stale cassettes.
/// Only counts are printed: a cassette's I/O error text isn't ours to vouch for.
pub(crate) fn finish_backend(backend: &Backend) -> anyhow::Result<()> {
    match backend {
        Backend::Plain(_) => Ok(()),
        Backend::Record(recorder, _) => {
            eprintln!(
                "record: {} replies already had a cassette and were not saved again",
                recorder.skipped()
            );
            let failed = recorder.take_write_errors().len();
            if failed > 0 {
                bail!("{failed} cassettes could not be written");
            }
            Ok(())
        }
        Backend::Replay(replayer, _) => {
            let misses = replayer.misses().len();
            if misses > 0 {
                bail!("{misses} model calls had no cassette to replay");
            }
            Ok(())
        }
    }
}

fn print_summary(output: &JsonOutput) {
    for file in &output.files {
        println!(
            "{}: {} ({:.2}, fallback level {})",
            file.path, file.doc_type, file.confidence, file.fallback_level
        );
    }
    println!(
        "Classified {} files, {} errors.",
        output.stats.classified, output.stats.errors
    );
}

fn json_file(file: &IndexedFile, classification: &Classification) -> JsonFile {
    let fields = &classification.fields;
    JsonFile {
        path: path_text(&file.path),
        hash: file.hash.clone(),
        doc_type: fields.doc_type.as_str().to_string(),
        confidence: fields.confidence,
        person_name: fields.person_name.clone(),
        // Dates print as ISO `YYYY-MM-DD`.
        issue_date: fields.issue_date.map(|d| d.to_string()),
        expiry_date: fields.expiry_date.map(|d| d.to_string()),
        period_start: fields.period_start.map(|d| d.to_string()),
        period_end: fields.period_end.map(|d| d.to_string()),
        issuer: fields.issuer.clone(),
        evidence: fields.evidence.clone(),
        source: if classification.by_hand {
            "user"
        } else {
            "model"
        },
        fallback_level: classification.fallback_level,
        model: classification.model.clone(),
        prompt_version: classification.prompt_version.clone(),
    }
}

/// The platform data folder for the app, where `provider.toml` lives.
pub(crate) fn app_data_dir() -> anyhow::Result<PathBuf> {
    let data_dir = dirs::data_dir().context("cannot find the app data folder; pass --config")?;
    Ok(doc_packer_core::app_dir::resolve(&data_dir)?)
}

/// The app's own cache folder (converted HEIC images and rendered PDF pages go here, and
/// are removed after use). Never a user folder.
fn app_cache_dir() -> anyhow::Result<PathBuf> {
    let cache_dir = dirs::cache_dir().context("cannot find the app cache folder")?;
    Ok(cache_dir.join(APP_DIR_NAME))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_line_holds_counts_and_provider_only() {
        assert_eq!(
            start_line(52, "live"),
            "classify: 52 files, provider live, this may take a few minutes"
        );
    }

    #[test]
    fn a_key_from_stdin_loses_its_newline() {
        assert_eq!(
            key_from(&b"made-up-key\n"[..]).unwrap().secret(),
            "made-up-key"
        );
    }

    #[test]
    fn a_bad_key_from_stdin_is_never_quoted() {
        for bad in [&b""[..], b" \n", b"made-up key", b"made-up\xff"] {
            let error = format!("{:?}", key_from(bad).unwrap_err());
            assert!(error.contains("on standard input"), "{error}");
            assert!(!error.contains("made-up"), "{error}");
        }
    }

    #[test]
    fn provider_label_names_replay_first() {
        assert_eq!(provider_label(None, true), "replay");
        assert_eq!(provider_label(Some(ProviderChoice::Live), false), "live");
        assert_eq!(provider_label(Some(ProviderChoice::Mock), false), "mock");
    }
}
