//! The pipeline behind the agent panel (spec §4 Flow A, §7): index → classify → plan →
//! verify, run on one background thread, ending in the data for the Plan card.
//!
//! Kept free of GPUI types so it can be unit-tested without opening a window. The
//! background thread tells the panel what is happening through a channel of [`Event`]s;
//! the panel drains it on a timer. Everything model-related comes from core: this file
//! only decides the order, what to skip, and what to tell the user.

use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

use aidm_core::classify::{Classifier, ClassifyError, DEFAULT_RETRY_BACKOFF};
use aidm_core::db::{DbError, IndexDb, ReindexStep};
use aidm_core::extract::{CoreGraphicsRenderer, ExtractError, Extractor, Page, SipsConverter};
use aidm_core::index::IndexedFile;
use aidm_core::packs::{Pack, load_pack};
use aidm_core::planner::{PlanError, PlanInput, Planner, load_documents};
use aidm_core::pricing::Pricing;
use aidm_core::provider::{
    ChatRequest, ChatResponse, ContentPart, KeySource, KeychainKeySource, LlmProvider, ModelRole,
    OpenAiProvider, ProviderConfig, ProviderError, ReplayProvider, Usage,
};
use aidm_core::rules::{Outcome, OwnerProfile};
use aidm_core::telemetry::{Step, TraceContext};
use aidm_core::verify::{ItemStatus, VerifiedPlan, verify};
use anyhow::{Context as _, bail};
use chrono::NaiveDate;

/// Set to a cassette folder (for example `evals/cassettes/v1`) to replay recorded model
/// replies instead of calling the live provider: no key, no network, no cost.
pub const REPLAY_ENV: &str = "AIDM_REPLAY_DIR";
/// Replay mode only: the as-of date, `YYYY-MM-DD`. A recorded plan call includes the date
/// it was asked on, so replaying it needs the same date. Ignored in live mode, where the
/// rules always judge against today (spec §7.5).
pub const AS_OF_ENV: &str = "AIDM_AS_OF";
/// Overrides the Keychain service the live key is read from, as in the CLI. Tests set it
/// to a service with no key, so a test that reaches the live branch by mistake fails at
/// the key read instead of spending money.
pub const KEYCHAIN_SERVICE_ENV: &str = "AIDM_KEYCHAIN_SERVICE";
/// Overrides the folder pack YAML files are read from.
pub const PACKS_DIR_ENV: &str = "AIDM_PACKS_DIR";

/// Joins pages into one text for the model. Must stay the CLI's separator: the text is
/// part of every cassette key, so a different one would miss every recorded reply.
const PAGE_SEPARATOR: &str = "\n\n";

/// How often a thread waiting for the user's answer to the image notice checks the stop
/// button.
const CONSENT_POLL: Duration = Duration::from_millis(100);

/// The four steps shown above the panel's text (spec §6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Indexing,
    Classifying,
    Planning,
    Verifying,
}

impl Stage {
    pub const ALL: [Stage; 4] = [
        Stage::Indexing,
        Stage::Classifying,
        Stage::Planning,
        Stage::Verifying,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Stage::Indexing => "Indexing",
            Stage::Classifying => "Classifying",
            Stage::Planning => "Planning",
            Stage::Verifying => "Verifying",
        }
    }
}

/// How a step shows in the indicator row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepMark {
    Done,
    Active,
    Pending,
}

impl StepMark {
    pub fn symbol(self) -> &'static str {
        match self {
            StepMark::Done => "✓",
            StepMark::Active => "●",
            StepMark::Pending => "○",
        }
    }
}

/// Each step's mark when the run is on `current`. Steps before it are done; it is active
/// unless the whole run `finished` with a plan, when every step is done. A run that
/// stopped or failed keeps its last step active, so the row shows where it ended.
pub fn step_marks(current: Stage, finished: bool) -> Vec<(Stage, StepMark)> {
    let at = Stage::ALL.iter().position(|s| *s == current).unwrap_or(0);
    Stage::ALL
        .iter()
        .enumerate()
        .map(|(i, stage)| {
            let mark = if finished || i < at {
                StepMark::Done
            } else if i == at {
                StepMark::Active
            } else {
                StepMark::Pending
            };
            (*stage, mark)
        })
        .collect()
}

/// What the background thread tells the panel, in order.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// A new step started.
    Stage(Stage),
    /// Classifying: `done` of `total` files that needed it.
    Progress { done: usize, total: usize },
    /// Markdown to append to the panel: the planner's streamed text and short notes.
    Text(String),
}

/// Shown in place of the planner's partial text when a plan turn fails or is stopped.
pub const NO_PLAN_NOTE: &str = "*No plan was made.*\n\n";

/// The panel's streamed text, kept so a plan turn that fails or is stopped can take back
/// what the planner had written: half a plan reads like a plan.
#[derive(Debug, Default)]
pub struct Transcript {
    text: String,
    /// Where the planner's text starts, once planning has begun.
    plan_start: Option<usize>,
}

impl Transcript {
    pub fn new(intro: &str) -> Transcript {
        Transcript {
            text: intro.to_string(),
            plan_start: None,
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// Notes where planning starts and appends any text. Returns the text added, if any.
    pub fn apply<'e>(&mut self, event: &'e Event) -> Option<&'e str> {
        match event {
            Event::Stage(Stage::Planning) => {
                self.plan_start = Some(self.text.len());
                None
            }
            Event::Text(text) => {
                self.text.push_str(text);
                Some(text)
            }
            Event::Stage(_) | Event::Progress { .. } => None,
        }
    }

    /// For a run that ended with no plan: cuts the text back to where planning started
    /// and says no plan was made. False (and no change) if planning never started.
    pub fn end_without_plan(&mut self) -> bool {
        let Some(at) = self.plan_start.take() else {
            return false;
        };
        self.text.truncate(at);
        self.text.push_str(NO_PLAN_NOTE);
        true
    }
}

/// How a run ended when it did not fail.
#[derive(Debug, Clone, PartialEq)]
pub enum RunEnd {
    Planned(PlanCard),
    /// The user pressed Stop. Anything classified so far stays stored.
    Stopped,
}

/// The Plan card (spec §7.6): one row per requirement of the pack.
#[derive(Debug, Clone, PartialEq)]
pub struct PlanCard {
    /// The saved plan's id in the local database, for Apply (#85).
    pub plan_id: i64,
    /// For Apply: the pack's labels go into the copied folder's README.txt.
    pub pack_id: String,
    pub pack_name: String,
    pub as_of: NaiveDate,
    pub items: Vec<CardItem>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CardItem {
    pub label: String,
    pub status: ItemStatus,
    /// File names (no folder) of the chosen files.
    pub files: Vec<String>,
    /// The model's reason. `None` when its plan had no item for this requirement.
    pub rationale: Option<String>,
    /// One line per check that did not pass.
    pub warnings: Vec<String>,
}

/// Everything one run needs, gathered on the UI thread before the run starts.
pub struct RunInput {
    pub db_path: PathBuf,
    /// Every folder the user added: core drops index rows outside the folders it is given.
    pub folders: Vec<PathBuf>,
    pub pack: Pack,
    pub owner: OwnerProfile,
    pub as_of: NaiveDate,
    /// The app's cache folder, for rendered PDF pages and converted HEIC images.
    pub cache_dir: PathBuf,
    pub config: ProviderConfig,
    /// The status bar's numbers; shared by every run of this app session.
    pub meter: Arc<SessionMeter>,
}

/// Where model replies come from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Backend {
    /// The provider from `provider.toml`, key from Keychain. Costs money.
    Live,
    /// Recorded replies from this folder. A request with no recording fails.
    Replay(PathBuf),
}

impl Backend {
    /// Replay when `REPLAY_ENV` holds a folder, else live.
    pub fn from_env(replay_dir: Option<&str>) -> Backend {
        match replay_dir.map(str::trim) {
            Some(dir) if !dir.is_empty() => Backend::Replay(PathBuf::from(dir)),
            _ => Backend::Live,
        }
    }

    /// Builds the provider. Live reads the key from Keychain here, so call it on the
    /// background thread: Keychain may show a dialog. `keychain_service` is the value of
    /// `KEYCHAIN_SERVICE_ENV`; unset or blank means the app's own Keychain item.
    pub fn provider(
        &self,
        config: &ProviderConfig,
        keychain_service: Option<&str>,
    ) -> anyhow::Result<Box<dyn LlmProvider>> {
        match self {
            Backend::Replay(dir) => Ok(Box::new(ReplayProvider::new(dir.clone()))),
            Backend::Live => {
                let source = match keychain_service.map(str::trim) {
                    Some(service) if !service.is_empty() => KeychainKeySource::new(service),
                    _ => KeychainKeySource::nebius(),
                };
                let key = source
                    .api_key()
                    .context("no API key; store it in macOS Keychain")?;
                let provider = OpenAiProvider::new(&config.base_url, &key)
                    .context("cannot start the model provider")?;
                Ok(Box::new(provider))
            }
        }
    }
}

/// The as-of date for a run: today, or in replay mode `AS_OF_ENV` when it holds a date.
/// `today` is passed in so the clock is read only at the UI edge.
pub fn run_as_of(backend: &Backend, as_of_env: Option<&str>, today: NaiveDate) -> NaiveDate {
    if !matches!(backend, Backend::Replay(_)) {
        return today;
    }
    as_of_env
        .and_then(|text| NaiveDate::parse_from_str(text.trim(), "%Y-%m-%d").ok())
        .unwrap_or(today)
}

/// The folder pack files are read from: `PACKS_DIR_ENV`, else the repo's `packs/`.
/// Packs are read at run time, so an edited pack takes effect without a rebuild (spec §5).
pub fn packs_dir(env_value: Option<&str>) -> PathBuf {
    match env_value {
        Some(dir) if !dir.trim().is_empty() => PathBuf::from(dir.trim()),
        _ => Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs"),
    }
}

/// Every `*.yaml` pack in `dir`, sorted by id.
pub fn list_packs(dir: &Path) -> anyhow::Result<Vec<Pack>> {
    let entries = std::fs::read_dir(dir)
        .with_context(|| format!("cannot read the packs folder {}", dir.display()))?;
    let mut packs = Vec::new();
    for entry in entries {
        let path = entry?.path();
        if path.extension().is_some_and(|ext| ext == "yaml") {
            let pack = load_pack(&path)
                .with_context(|| format!("pack {} is not valid", path.display()))?;
            packs.push(pack);
        }
    }
    packs.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(packs)
}

/// The pack a typed request names, if exactly one does: "build my UK visa pack" picks
/// `uk-visa`. Matches the words of each pack's id (three letters or more) as whole words,
/// so `uk` never decides and "parental" is not "rental". `None` when no pack or more than
/// one matches.
pub fn pack_for_prompt<'a>(prompt: &str, packs: &'a [Pack]) -> Option<&'a Pack> {
    let prompt = prompt.to_lowercase();
    let words: Vec<&str> = prompt
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect();
    let mut matches = packs.iter().filter(|pack| {
        pack.id
            .split('-')
            .any(|id_word| id_word.len() >= 3 && words.contains(&id_word))
    });
    let first = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    Some(first)
}

/// The user's answer to the first-run notice: document text and images are sent to the
/// provider (spec §7.2, §11). Shared by the panel and the background thread.
#[derive(Debug, Default)]
pub struct Consent {
    state: Mutex<ConsentState>,
    changed: Condvar,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum ConsentState {
    #[default]
    NotAsked,
    /// A model call is held until the user answers.
    Waiting,
    /// Sends may go out. The app stores the answer, so it is asked once per install.
    Allowed,
    /// Nothing sent this run; asked again on the next run.
    Refused,
}

impl Consent {
    /// Already answered "yes": a replay run (nothing is sent) or a stored answer.
    pub fn allowed() -> Consent {
        let consent = Consent::default();
        consent.answer(true);
        consent
    }

    /// True while a model call waits for the user: the panel shows the notice then.
    pub fn is_waiting(&self) -> bool {
        self.state() == ConsentState::Waiting
    }

    /// The user's answer, from the notice's buttons.
    pub fn answer(&self, allow: bool) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        *state = if allow {
            ConsentState::Allowed
        } else {
            ConsentState::Refused
        };
        self.changed.notify_all();
    }

    /// Called when a run starts: a "no" counts for one run only.
    pub fn start_run(&self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if matches!(*state, ConsentState::Refused | ConsentState::Waiting) {
            *state = ConsentState::NotAsked;
        }
    }

    fn state(&self) -> ConsentState {
        *self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Blocks until the user answers or presses Stop. True means send.
    fn wait_for_answer(&self, stop: &AtomicBool) -> bool {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if *state == ConsentState::NotAsked {
            *state = ConsentState::Waiting;
        }
        while *state == ConsentState::Waiting {
            if stop.load(Ordering::Relaxed) {
                return false;
            }
            // A timeout, not a plain wait, so Stop is noticed without an answer.
            state = self
                .changed
                .wait_timeout(state, CONSENT_POLL)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        *state == ConsentState::Allowed
    }
}

/// Wraps the provider so nothing (text or image) leaves the Mac before the user has seen
/// the first-run notice. Each request waits for [`Consent`]; a "no" fails it as
/// cancelled and nothing is sent.
pub struct NoticeGate<'a> {
    pub inner: &'a dyn LlmProvider,
    pub consent: &'a Consent,
    pub stop: &'a AtomicBool,
}

impl LlmProvider for NoticeGate<'_> {
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn send(
        &self,
        request: &ChatRequest,
        on_token: &mut dyn FnMut(&str) -> ControlFlow<()>,
    ) -> Result<ChatResponse, ProviderError> {
        if !self.consent.wait_for_answer(self.stop) {
            return Err(ProviderError::Cancelled {
                usage: Usage::default(),
                latency_ms: 0,
            });
        }
        // `send`, not `chat`: our own `chat` already runs the shared steps on the reply.
        self.inner.send(request, on_token)
    }
}

/// What the status bar shows (spec §6): the model in use, whether a fallback answered,
/// the session's cost and the last request's latency.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MeterStats {
    /// The model of the last request that got a reply.
    pub model: Option<String>,
    pub last_latency_ms: Option<u64>,
    /// The sum of every call whose model has a price.
    pub cost_usd: f64,
    /// Some call's model had no price, so `cost_usd` is too low.
    pub cost_unknown: bool,
    /// A classification this session came from the retry, the secondary model or the
    /// keyword rules.
    pub fallback: bool,
}

/// Counts model calls for the status bar. Lives as long as the app, so the cost is the
/// whole session's. Holds no text, names or paths: only model ids and numbers.
#[derive(Debug, Default)]
pub struct SessionMeter {
    stats: Mutex<MeterStats>,
}

impl SessionMeter {
    pub fn stats(&self) -> MeterStats {
        self.lock().clone()
    }

    /// One call that got a reply. `cost_usd` is `None` when the model has no price.
    pub fn record_call(&self, model: &str, cost_usd: Option<f64>, latency_ms: u64) {
        let mut stats = self.lock();
        stats.model = Some(model.to_string());
        stats.last_latency_ms = Some(latency_ms);
        match cost_usd {
            Some(cost) => stats.cost_usd += cost,
            None => stats.cost_unknown = true,
        }
    }

    pub fn record_fallback(&self) {
        self.lock().fallback = true;
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, MeterStats> {
        // The numbers stay usable even if a thread panicked while holding the lock.
        self.stats.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The status bar's text, e.g. `MiniMax-M3.1-Flash · fallback used · $0.0042 · 830 ms`.
pub fn status_text(stats: &MeterStats) -> String {
    let Some(model) = &stats.model else {
        return "No model calls yet".to_string();
    };
    // The org prefix makes the line long and says nothing new.
    let short = model.rsplit('/').next().unwrap_or(model);
    let mut parts = vec![short.to_string()];
    if stats.fallback {
        parts.push("fallback used".to_string());
    }
    // An unknown price is never shown as free.
    let cost = if stats.cost_unknown {
        format!("≥ ${:.4} (some prices unknown)", stats.cost_usd)
    } else {
        format!("${:.4}", stats.cost_usd)
    };
    parts.push(cost);
    if let Some(ms) = stats.last_latency_ms {
        parts.push(format!("{ms} ms"));
    }
    parts.join(" · ")
}

/// Wraps the provider to record each reply's model, cost and latency in the meter.
struct MeteredProvider<'a> {
    inner: &'a dyn LlmProvider,
    meter: &'a SessionMeter,
    pricing: &'a Pricing,
}

impl LlmProvider for MeteredProvider<'_> {
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn send(
        &self,
        request: &ChatRequest,
        on_token: &mut dyn FnMut(&str) -> ControlFlow<()>,
    ) -> Result<ChatResponse, ProviderError> {
        let result = self.inner.send(request, on_token);
        if let Ok(response) = &result {
            let images = image_count(request);
            let cost = self.pricing.cost_usd(
                &request.model,
                response.usage.input_tokens,
                response.usage.output_tokens,
                images,
            );
            self.meter
                .record_call(&request.model, cost, response.latency_ms);
        }
        result
    }
}

/// Images are priced per image, on top of the tokens.
fn image_count(request: &ChatRequest) -> u32 {
    let count = request
        .messages
        .iter()
        .flat_map(|message| &message.content)
        .filter(|part| matches!(part, ContentPart::Image { .. }))
        .count();
    u32::try_from(count).unwrap_or(u32::MAX)
}

/// Runs the whole pipeline. Blocking: call it on a background thread. `stop` is the Stop
/// button. Per-file problems are reported as text and the run goes on; a failure that
/// leaves nothing to plan with is the error.
pub fn run_pipeline(
    input: &RunInput,
    provider: &dyn LlmProvider,
    consent: &Consent,
    stop: &AtomicBool,
    events: &Sender<Event>,
) -> anyhow::Result<RunEnd> {
    // Re-indexing with no folders would empty the index.
    if input.folders.is_empty() {
        bail!("add a folder first (⌘O)");
    }
    let send = |event: Event| {
        // The panel is gone (window closed): nobody to tell, the run just goes on.
        let _ = events.send(event);
    };
    let pricing = Pricing::bundled().context("cannot read the bundled prices")?;
    // The meter sits inside the gate, so a request the user refused is never counted.
    let metered = MeteredProvider {
        inner: provider,
        meter: &input.meter,
        pricing: &pricing,
    };
    let gate = NoticeGate {
        inner: &metered,
        consent,
        stop,
    };

    // 1. Index: incremental, so unchanged files are not read again.
    send(Event::Stage(Stage::Indexing));
    let mut db = IndexDb::open(&input.db_path)
        .with_context(|| format!("cannot open index database {}", input.db_path.display()))?;
    let indexed = db.reindex_with_progress(&input.folders, |_| {
        if stop.load(Ordering::Relaxed) {
            ReindexStep::Stop
        } else {
            ReindexStep::Continue
        }
    });
    match indexed {
        Ok(_) => {}
        Err(DbError::Stopped) => return Ok(RunEnd::Stopped),
        Err(err) => return Err(err).context("re-index failed"),
    }

    // 2. Classify the files that have no classification yet. Core's classifier always
    // asks the model, so skipping stored ones keeps a second run free.
    send(Event::Stage(Stage::Classifying));
    let to_classify = unclassified_files(&db)?;
    let report = classify_files(input, &gate, &pricing, &mut db, &to_classify, stop, &send)?;
    if report.stopped {
        return Ok(RunEnd::Stopped);
    }
    send(Event::Text(report.summary(to_classify.len())));

    // 3. Plan: the model picks files through core's tools; its text streams to the panel.
    send(Event::Stage(Stage::Planning));
    let documents = load_documents(&db).context("cannot read the classified documents")?;
    if documents.is_empty() {
        bail!("no classified documents to plan with");
    }
    let planner = Planner {
        provider: &gate,
        role: input.config.role(ModelRole::Plan),
        pricing: &pricing,
    };
    let plan_input = PlanInput {
        pack: &input.pack,
        documents: &documents,
        as_of: input.as_of,
        owner: &input.owner,
    };
    let trace = TraceContext::new_run(Step::Plan);
    let mut on_token = |token: &str| {
        if stop.load(Ordering::Relaxed) {
            return ControlFlow::Break(());
        }
        if !token.is_empty() {
            send(Event::Text(token.to_string()));
        }
        ControlFlow::Continue(())
    };
    let plan = match planner.plan(&db, &plan_input, &trace, &mut on_token) {
        Ok(plan) => plan,
        Err(PlanError::Cancelled) => return Ok(RunEnd::Stopped),
        // The message is fixed text from core; the provider's own text (which may quote
        // the request) is only its source and is not shown.
        Err(err) => bail!("no plan: {err}"),
    };

    // 4. Verify: the rules decide every status; the model cannot override them.
    send(Event::Stage(Stage::Verifying));
    let verified = verify(&input.pack, &plan, &documents, input.as_of, &input.owner)
        .context("the plan could not be checked")?;
    let plan_id = db.save_plan(&verified).context("cannot save the plan")?;
    let names = file_names(&db)?;
    Ok(RunEnd::Planned(plan_card(
        &input.pack,
        &verified,
        plan_id,
        &names,
    )))
}

/// Files of the latest index run with no stored classification, one per content (a copy
/// with the same hash is the same document), in path order.
fn unclassified_files(db: &IndexDb) -> anyhow::Result<Vec<IndexedFile>> {
    let mut files = db.current_files().context("cannot read the index")?;
    files.sort_by(|a, b| a.path.cmp(&b.path));
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for file in files {
        if !seen.insert(file.hash.clone()) {
            continue;
        }
        let stored = db
            .classification(&file.hash)
            .context("cannot read a classification")?;
        if stored.is_none() {
            out.push(file);
        }
    }
    Ok(out)
}

/// What the classify step did, for the note after it.
#[derive(Debug, Default)]
struct ClassifyReport {
    classified: usize,
    /// Answered by the retry, the secondary model or the heuristic (spec §7: the UI says
    /// when results came from a fallback).
    fallback: usize,
    /// Could not be read or classified; the reasons are core's fixed messages.
    failed: Vec<String>,
    /// Images the user chose not to send.
    images_skipped: usize,
    stopped: bool,
}

impl ClassifyReport {
    fn summary(&self, total: usize) -> String {
        if total == 0 {
            return "Every document was already classified.\n\n".to_string();
        }
        let mut text = format!("Classified {} of {total} new documents.", self.classified);
        if self.fallback > 0 {
            text.push_str(&format!(
                " {} answered by a fallback (retry, second model or keyword rules).",
                self.fallback
            ));
        }
        if self.images_skipped > 0 {
            text.push_str(&format!(
                " {} images not sent, so not read.",
                self.images_skipped
            ));
        }
        if !self.failed.is_empty() {
            // Counted by reason, never by name: the reasons hold no paths.
            let mut counts: Vec<(String, usize)> = Vec::new();
            for reason in &self.failed {
                match counts.iter_mut().find(|(r, _)| r == reason) {
                    Some((_, n)) => *n += 1,
                    None => counts.push((reason.clone(), 1)),
                }
            }
            let parts: Vec<String> = counts
                .iter()
                .map(|(reason, n)| format!("{n} × {reason}"))
                .collect();
            text.push_str(&format!(" Not read: {}.", parts.join(", ")));
        }
        text.push_str("\n\n");
        text
    }
}

fn classify_files(
    input: &RunInput,
    provider: &dyn LlmProvider,
    pricing: &Pricing,
    db: &mut IndexDb,
    files: &[IndexedFile],
    stop: &AtomicBool,
    send: &dyn Fn(Event),
) -> anyhow::Result<ClassifyReport> {
    let renderer = CoreGraphicsRenderer {
        cache_dir: input.cache_dir.clone(),
    };
    let extractor = Extractor {
        provider,
        vision: &input.config.vision,
        converter: &SipsConverter,
        renderer: Some(&renderer),
        cache_dir: &input.cache_dir,
        pricing,
    };
    let classifier = Classifier {
        provider,
        primary: &input.config.classify,
        secondary: &input.config.secondary,
        pricing,
        retry_backoff: DEFAULT_RETRY_BACKOFF,
    };

    let mut report = ClassifyReport::default();
    for (done, file) in files.iter().enumerate() {
        send(Event::Progress {
            done,
            total: files.len(),
        });
        if stop.load(Ordering::Relaxed) {
            report.stopped = true;
            return Ok(report);
        }

        let extract_trace = TraceContext::new_run(Step::Extract);
        let extraction = match extractor.extract(db, file, &extract_trace) {
            Ok(extraction) => extraction,
            Err(ExtractError::Db(err)) => return Err(err).context("cannot read the index"),
            Err(ExtractError::Provider(ProviderError::Cancelled { .. })) => {
                if stop.load(Ordering::Relaxed) {
                    report.stopped = true;
                    return Ok(report);
                }
                // Only the notice gate cancels without Stop: the user said no to sending.
                report.images_skipped += 1;
                continue;
            }
            // `ExtractError` messages never hold a path or document text.
            Err(err) => {
                report.failed.push(err.to_string());
                continue;
            }
        };

        let text = joined_text(&extraction.pages);
        if text.trim().is_empty() {
            report.failed.push("no text to classify".to_string());
            continue;
        }
        // Only the heuristic reads the file name; it is never sent.
        let file_name = file
            .path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let classify_trace = extract_trace.next_step(Step::Classify);
        let mut on_token = |_: &str| {
            if stop.load(Ordering::Relaxed) {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        };
        match classifier.classify(
            db,
            &file.hash,
            &file_name,
            &text,
            &classify_trace,
            &mut on_token,
        ) {
            Ok(classification) => {
                report.classified += 1;
                if classification.fallback_level > 0 {
                    report.fallback += 1;
                    input.meter.record_fallback();
                }
            }
            Err(ClassifyError::Cancelled) => {
                report.stopped = true;
                return Ok(report);
            }
            // A replay miss is reported per file, like the CLI does, and the run goes on.
            Err(err @ ClassifyError::ReplayMiss(_)) => report.failed.push(err.to_string()),
            Err(ClassifyError::Db(err)) => {
                return Err(err).context("cannot store a classification");
            }
        }
    }
    send(Event::Progress {
        done: files.len(),
        total: files.len(),
    });
    Ok(report)
}

/// The text of every page that has some, in page order: the same text the CLI sends.
fn joined_text(pages: &[Page]) -> String {
    let texts: Vec<&str> = pages
        .iter()
        .filter_map(|page| match page {
            Page::Text(text) => Some(text.as_str()),
            Page::Transcribed { text, .. } => Some(text.as_str()),
            Page::NoTextLayer => None,
        })
        .collect();
    texts.join(PAGE_SEPARATOR)
}

/// Hash → file name (no folder) of the first file in path order with that content.
fn file_names(db: &IndexDb) -> anyhow::Result<HashMap<String, String>> {
    let mut files = db.current_files().context("cannot read the index")?;
    files.sort_by(|a, b| a.path.cmp(&b.path));
    let mut names = HashMap::new();
    for file in files {
        let name = file
            .path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        names.entry(file.hash).or_insert(name);
    }
    Ok(names)
}

/// Turns a verified plan into the card's rows, in the pack's order.
pub fn plan_card(
    pack: &Pack,
    plan: &VerifiedPlan,
    plan_id: i64,
    names: &HashMap<String, String>,
) -> PlanCard {
    let items = plan
        .items
        .iter()
        .map(|item| {
            let label = pack
                .requirements
                .iter()
                .find(|req| req.id == item.requirement_id)
                .map(|req| req.label.clone())
                .unwrap_or_else(|| item.requirement_id.clone());
            let files: Vec<String> = item
                .hashes
                .iter()
                .map(|hash| {
                    names
                        .get(hash)
                        .cloned()
                        .unwrap_or_else(|| "(file no longer indexed)".to_string())
                })
                .collect();
            let warnings = item
                .warnings
                .iter()
                .map(|warning| {
                    // An unknown result means the data was not found: the user decides.
                    let lead = match warning.outcome {
                        Outcome::Unknown => "could not check",
                        _ => "failed",
                    };
                    let file = warning
                        .file
                        .and_then(|n| files.get(n.saturating_sub(1)))
                        .map(|name| format!("{name}: "))
                        .unwrap_or_default();
                    format!("{file}{lead} {}: {}", warning.check, warning.reason)
                })
                .collect();
            CardItem {
                label,
                status: item.status,
                files,
                rationale: item.rationale.clone(),
                warnings,
            }
        })
        .collect();
    PlanCard {
        plan_id,
        pack_id: pack.id.clone(),
        pack_name: pack.name.clone(),
        as_of: plan.as_of,
        items,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aidm_core::packs::parse_pack;
    use aidm_core::provider::{
        CassetteKey, FinishReason, Message, MockProvider, MockStep, ToolCall,
    };
    use std::fs;
    use std::sync::Arc;
    use std::sync::mpsc;
    use tempfile::TempDir;

    /// Synthetic corpus files (spec: repo holds synthetic documents only).
    fn corpus() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/corpus/v1/jordan")
    }

    const PACK_YAML: &str = "
id: test
name: Test pack
requirements:
  - id: passport
    label: Passport
    doc_types: [passport]
    count: 1
    rules: [not_expired, name_matches_owner]
  - id: p60
    label: P60
    doc_types: [p60]
    count: 1
    rules: [name_matches_owner]
";

    fn reply(content: &str) -> MockStep {
        MockStep::Reply(ChatResponse {
            content: content.to_string(),
            tool_calls: Vec::new(),
            usage: Usage::default(),
            finish_reason: FinishReason::Stop,
            latency_ms: 1,
            ttft_ms: None,
        })
    }

    fn propose(content: &str, arguments: &str) -> MockStep {
        MockStep::Reply(ChatResponse {
            content: content.to_string(),
            tool_calls: vec![ToolCall {
                id: "call-1".into(),
                name: "propose_plan".into(),
                arguments: arguments.to_string(),
            }],
            usage: Usage::default(),
            finish_reason: FinishReason::ToolCalls,
            latency_ms: 1,
            ttft_ms: None,
        })
    }

    fn classified(doc_type: &str, expiry: Option<&str>) -> String {
        serde_json::json!({
            "doc_type": doc_type,
            "confidence": 0.95,
            "person_name": "Jordan Fixture",
            "issue_date": null,
            "expiry_date": expiry,
            "period_start": null,
            "period_end": null,
            "issuer": null,
            "evidence": "synthetic"
        })
        .to_string()
    }

    /// A folder with two synthetic text PDFs from the corpus: `a-passport.pdf` and
    /// `b-p60.pdf`, so path order is passport first.
    struct Setup {
        _docs: TempDir,
        _data: TempDir,
        input: RunInput,
    }

    fn setup(as_of: &str) -> Setup {
        let docs = TempDir::new().unwrap();
        fs::copy(
            corpus().join("passport.pdf"),
            docs.path().join("a-passport.pdf"),
        )
        .unwrap();
        fs::copy(
            corpus().join("p60-2025-26.pdf"),
            docs.path().join("b-p60.pdf"),
        )
        .unwrap();
        let data = TempDir::new().unwrap();
        let input = RunInput {
            db_path: data.path().join("index.sqlite"),
            folders: vec![fs::canonicalize(docs.path()).unwrap()],
            pack: parse_pack(PACK_YAML).unwrap(),
            owner: OwnerProfile {
                name: "Jordan Fixture".into(),
                aliases: Vec::new(),
            },
            as_of: as_of.parse().unwrap(),
            cache_dir: data.path().join("cache"),
            config: ProviderConfig::default(),
            meter: Arc::new(SessionMeter::default()),
        };
        Setup {
            _docs: docs,
            _data: data,
            input,
        }
    }

    fn run(input: &RunInput, provider: &dyn LlmProvider) -> (anyhow::Result<RunEnd>, Vec<Event>) {
        let (tx, rx) = mpsc::channel();
        // Answered already: these tests are about the steps, not the notice.
        let result = run_pipeline(
            input,
            provider,
            &Consent::allowed(),
            &AtomicBool::new(false),
            &tx,
        );
        drop(tx);
        (result, rx.into_iter().collect())
    }

    fn stages(events: &[Event]) -> Vec<Stage> {
        events
            .iter()
            .filter_map(|e| match e {
                Event::Stage(stage) => Some(*stage),
                _ => None,
            })
            .collect()
    }

    fn text(events: &[Event]) -> String {
        events
            .iter()
            .filter_map(|e| match e {
                Event::Text(text) => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }

    fn full_script() -> Vec<MockStep> {
        vec![
            reply(&classified("passport", Some("2020-01-01"))),
            reply(&classified("p60", None)),
            propose(
                "Picked the passport and the P60.",
                r#"{"items": [
                    {"requirement_id": "passport", "doc_ids": ["d1"], "rationale": "The only passport."},
                    {"requirement_id": "p60", "doc_ids": ["d2"], "rationale": "The only P60."}
                ]}"#,
            ),
        ]
    }

    #[test]
    fn a_run_goes_through_the_four_steps_and_ends_with_a_plan_card() {
        let setup = setup("2026-12-10");
        let mock = MockProvider::new(full_script());

        let (result, events) = run(&setup.input, &mock);

        assert_eq!(stages(&events), Stage::ALL.to_vec());
        let RunEnd::Planned(card) = result.unwrap() else {
            panic!("expected a plan");
        };
        assert_eq!(card.pack_name, "Test pack");
        assert_eq!(card.items.len(), 2);
        let passport = &card.items[0];
        assert_eq!(passport.label, "Passport");
        assert_eq!(passport.files, vec!["a-passport.pdf"]);
        assert_eq!(passport.rationale.as_deref(), Some("The only passport."));
        // Expired in 2020: the rule makes it a problem whatever the model said.
        assert_eq!(passport.status, ItemStatus::Problem);
        assert!(
            passport.warnings[0].starts_with("a-passport.pdf: failed not_expired"),
            "{:?}",
            passport.warnings
        );
        assert_eq!(card.items[1].status, ItemStatus::Ok);
        // The planner's own text streamed into the panel.
        let shown = text(&events);
        assert!(
            shown.contains("Classified 2 of 2 new documents."),
            "{shown}"
        );
        assert!(
            shown.contains("Picked the passport and the P60."),
            "{shown}"
        );
        // The plan is saved for Apply.
        let db = IndexDb::open(&setup.input.db_path).unwrap();
        assert!(db.saved_plan(card.plan_id).unwrap().is_some());
    }

    #[test]
    fn a_second_run_does_not_classify_again() {
        let setup = setup("2026-12-10");
        let first = MockProvider::new(full_script());
        run(&setup.input, &first).0.unwrap();

        // Only the plan turn is scripted: a classify call would get the mock's 400.
        let second = MockProvider::new(full_script().split_off(2));
        let (result, events) = run(&setup.input, &second);

        assert!(matches!(result.unwrap(), RunEnd::Planned(_)));
        assert_eq!(second.requests().len(), 1);
        assert!(text(&events).contains("already classified"));
    }

    #[test]
    fn a_failed_plan_call_is_an_error_with_no_plan() {
        let setup = setup("2026-12-10");
        let mut script = full_script();
        script.truncate(2);
        script.push(MockStep::Timeout);
        let mock = MockProvider::new(script);

        let (result, events) = run(&setup.input, &mock);

        let err = result.unwrap_err().to_string();
        assert!(
            err.starts_with("no plan: the plan model call failed"),
            "{err}"
        );
        assert!(!stages(&events).contains(&Stage::Verifying));
    }

    #[test]
    fn a_timed_out_plan_turn_takes_back_the_planner_text() {
        let setup = setup("2026-12-10");
        let mut script = full_script();
        script.truncate(2);
        // Turn 1 writes some text and searches; turn 2 times out.
        script.push(MockStep::Reply(ChatResponse {
            content: "Looking for the passport first.".to_string(),
            tool_calls: vec![ToolCall {
                id: "call-1".into(),
                name: "search_index".into(),
                arguments: r#"{"doc_types": ["passport"]}"#.into(),
            }],
            usage: Usage::default(),
            finish_reason: FinishReason::ToolCalls,
            latency_ms: 1,
            ttft_ms: None,
        }));
        script.push(MockStep::Timeout);
        let mock = MockProvider::new(script);

        let (result, events) = run(&setup.input, &mock);
        let mut transcript = Transcript::new("### Test pack\n\n");
        for event in &events {
            transcript.apply(event);
        }
        assert!(transcript.text().contains("Looking for the passport"));

        assert!(result.is_err());
        assert!(transcript.end_without_plan());
        let shown = transcript.text();
        assert!(!shown.contains("Looking for the passport"), "{shown}");
        assert!(
            shown.contains("Classified 2 of 2 new documents."),
            "{shown}"
        );
        assert!(shown.ends_with(NO_PLAN_NOTE), "{shown}");
    }

    #[test]
    fn a_run_that_never_planned_keeps_its_text() {
        let mut transcript = Transcript::new("intro\n\n");
        transcript.apply(&Event::Stage(Stage::Indexing));
        transcript.apply(&Event::Text("note".into()));
        assert!(!transcript.end_without_plan());
        assert_eq!(transcript.text(), "intro\n\nnote");
    }

    #[test]
    fn a_replay_miss_at_planning_says_so() {
        let setup = setup("2026-12-10");
        let cassettes = TempDir::new().unwrap();
        // Classifications already stored, so only the plan call reaches the empty folder.
        run(&setup.input, &MockProvider::new(full_script()))
            .0
            .unwrap();
        let replay = ReplayProvider::new(cassettes.path());

        let (result, _) = run(&setup.input, &replay);

        let err = result.unwrap_err().to_string();
        assert_eq!(err, "no plan: replay has no cassette for a plan call");
    }

    /// Keeps the first request's cassette key, then stops the run.
    struct FirstKey(Mutex<Option<CassetteKey>>);

    impl LlmProvider for FirstKey {
        fn name(&self) -> &str {
            "first-key"
        }

        fn send(
            &self,
            request: &ChatRequest,
            _on_token: &mut dyn FnMut(&str) -> ControlFlow<()>,
        ) -> Result<ChatResponse, ProviderError> {
            *self.0.lock().unwrap() = Some(CassetteKey::for_request(request));
            Err(ProviderError::Cancelled {
                usage: Usage::default(),
                latency_ms: 0,
            })
        }
    }

    /// The app's build turns on serde_json's `preserve_order` (through its UI crates) and
    /// the CLI's does not. The plan request must not depend on that, or the app misses the
    /// plan replies the CLI recorded (issue #105). The first turn holds no documents, so
    /// its key is checked against the committed CLI recordings for Priya's two packs.
    #[test]
    fn the_first_plan_request_has_the_key_the_cli_recorded() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let owner = OwnerProfile {
            name: "Priya Sampleton".into(),
            aliases: Vec::new(),
        };
        // No provider.toml: the app and the CLI both use the defaults.
        let config = ProviderConfig::default();
        let pricing = Pricing::bundled().unwrap();
        let db = IndexDb::open_in_memory().unwrap();
        for pack_id in ["uk-visa", "rental"] {
            let pack = load_pack(&root.join(format!("packs/{pack_id}.yaml"))).unwrap();
            let provider = FirstKey(Mutex::new(None));
            let planner = Planner {
                provider: &provider,
                role: config.role(ModelRole::Plan),
                pricing: &pricing,
            };
            let input = PlanInput {
                pack: &pack,
                documents: &[],
                as_of: "2026-12-10".parse().unwrap(),
                owner: &owner,
            };

            let result = planner.plan(&db, &input, &TraceContext::new_run(Step::Plan), &mut |_| {
                ControlFlow::Continue(())
            });

            assert!(matches!(result, Err(PlanError::Cancelled)));
            let key = provider.0.lock().unwrap().take().unwrap();
            let recorded = root.join("evals/cassettes/v1").join(key.file_name());
            assert!(
                recorded.is_file(),
                "{pack_id}: no CLI recording for this key"
            );
        }
    }

    /// The app's classify requests must match the CLI's byte for byte, or the committed
    /// recordings miss. Text PDFs only: rendered scans and HEIC bytes vary by macOS version.
    #[test]
    fn replay_v1_classifies_corpus_pdfs_then_stops_at_planning() {
        let mut setup = setup("2026-12-10");
        let docs = TempDir::new().unwrap();
        let names = ["passport.pdf", "p60-2025-26.pdf", "payslip-2026-11.pdf"];
        for name in names {
            fs::copy(corpus().join(name), docs.path().join(name)).unwrap();
        }
        setup.input.folders = vec![fs::canonicalize(docs.path()).unwrap()];
        let cassettes = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../evals/cassettes/v1");
        let replay = ReplayProvider::new(cassettes);

        let (result, events) = run(&setup.input, &replay);

        let shown = text(&events);
        assert!(
            shown.contains("Classified 3 of 3 new documents."),
            "{shown}"
        );
        let err = result.unwrap_err().to_string();
        assert_eq!(err, "no plan: replay has no cassette for a plan call");
    }

    #[test]
    fn stop_before_the_run_stops_at_indexing() {
        let setup = setup("2026-12-10");
        let mock = MockProvider::new(Vec::new());
        let (tx, _rx) = mpsc::channel();

        let result = run_pipeline(
            &setup.input,
            &mock,
            &Consent::default(),
            &AtomicBool::new(true),
            &tx,
        );

        assert_eq!(result.unwrap(), RunEnd::Stopped);
        assert!(mock.requests().is_empty());
    }

    #[test]
    fn no_folders_is_an_error_and_leaves_the_index_alone() {
        let mut setup = setup("2026-12-10");
        setup.input.folders.clear();
        let (result, events) = run(&setup.input, &MockProvider::new(Vec::new()));
        assert!(result.unwrap_err().to_string().contains("add a folder"));
        assert!(events.is_empty());
    }

    fn image_request() -> ChatRequest {
        ChatRequest::new(
            "m",
            vec![Message::user_with_image("read", "image/png", "AAAA")],
        )
    }

    fn no_tokens() -> impl FnMut(&str) -> ControlFlow<()> {
        |_| ControlFlow::Continue(())
    }

    fn text_request() -> ChatRequest {
        ChatRequest::new("m", vec![Message::user("hello")])
    }

    #[test]
    fn the_first_text_send_waits_for_the_notice() {
        let mock = Arc::new(MockProvider::new(vec![reply("ok")]));
        let consent = Arc::new(Consent::default());
        let stop = Arc::new(AtomicBool::new(false));
        let worker = {
            let (mock, consent, stop) = (mock.clone(), consent.clone(), stop.clone());
            std::thread::spawn(move || {
                let gate = NoticeGate {
                    inner: mock.as_ref(),
                    consent: &consent,
                    stop: &stop,
                };
                gate.chat(&text_request(), &mut no_tokens())
            })
        };
        while !consent.is_waiting() {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(mock.requests().is_empty());

        consent.answer(true);

        assert!(worker.join().unwrap().is_ok());
        assert_eq!(mock.requests().len(), 1);
    }

    #[test]
    fn an_answered_notice_lets_requests_through_without_asking() {
        let mock = MockProvider::new(vec![reply("ok")]);
        let consent = Consent::allowed();
        let stop = AtomicBool::new(false);
        let gate = NoticeGate {
            inner: &mock,
            consent: &consent,
            stop: &stop,
        };
        assert!(gate.chat(&text_request(), &mut no_tokens()).is_ok());
        assert!(!consent.is_waiting());
    }

    #[test]
    fn an_image_waits_for_the_notice_before_it_is_sent() {
        let mock = Arc::new(MockProvider::new(vec![reply("text"), reply("more")]));
        let consent = Arc::new(Consent::default());
        let stop = Arc::new(AtomicBool::new(false));

        let worker = {
            let (mock, consent, stop) = (mock.clone(), consent.clone(), stop.clone());
            std::thread::spawn(move || {
                let gate = NoticeGate {
                    inner: mock.as_ref(),
                    consent: &consent,
                    stop: &stop,
                };
                gate.chat(&image_request(), &mut no_tokens())
            })
        };
        // The notice is up and nothing has gone to the provider yet.
        while !consent.is_waiting() {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(mock.requests().is_empty());

        consent.answer(true);
        assert!(worker.join().unwrap().is_ok());
        assert_eq!(mock.requests().len(), 1);

        // Allowed once means allowed for the session: no second notice.
        let gate = NoticeGate {
            inner: mock.as_ref(),
            consent: &consent,
            stop: &stop,
        };
        assert!(gate.chat(&image_request(), &mut no_tokens()).is_ok());
    }

    #[test]
    fn a_refused_image_is_never_sent_and_is_asked_again_next_run() {
        let mock = MockProvider::new(vec![reply("never")]);
        let consent = Consent::default();
        let stop = AtomicBool::new(false);
        consent.start_run();
        // The user said no to an earlier notice in this run.
        consent.answer(false);
        let gate = NoticeGate {
            inner: &mock,
            consent: &consent,
            stop: &stop,
        };

        let result = gate.chat(&image_request(), &mut no_tokens());

        assert!(matches!(result, Err(ProviderError::Cancelled { .. })));
        assert!(mock.requests().is_empty());
        consent.start_run();
        assert_eq!(consent.state(), ConsentState::NotAsked);
    }

    #[test]
    fn stop_ends_the_wait_for_the_notice() {
        let mock = MockProvider::new(vec![reply("never")]);
        let consent = Consent::default();
        let stop = AtomicBool::new(true);
        let gate = NoticeGate {
            inner: &mock,
            consent: &consent,
            stop: &stop,
        };

        let result = gate.chat(&image_request(), &mut no_tokens());

        assert!(matches!(result, Err(ProviderError::Cancelled { .. })));
        assert!(mock.requests().is_empty());
    }

    #[test]
    fn a_refused_image_file_is_counted_not_failed() {
        let mut setup = setup("2026-12-10");
        let images = TempDir::new().unwrap();
        fs::copy(
            corpus().join("passport-photo.jpg"),
            images.path().join("photo.jpg"),
        )
        .unwrap();
        setup.input.folders = vec![fs::canonicalize(images.path()).unwrap()];
        let mock = MockProvider::new(Vec::new());
        let consent = Consent::default();
        consent.answer(false);
        let (tx, rx) = mpsc::channel();

        let result = run_pipeline(&setup.input, &mock, &consent, &AtomicBool::new(false), &tx);
        drop(tx);
        let events: Vec<Event> = rx.into_iter().collect();

        // Nothing classified, so nothing to plan with.
        assert!(result.unwrap_err().to_string().contains("no classified"));
        assert!(mock.requests().is_empty());
        assert!(
            text(&events).contains("1 images not sent"),
            "{}",
            text(&events)
        );
    }

    #[test]
    fn replay_env_picks_replay_and_blank_means_live() {
        assert_eq!(
            Backend::from_env(Some("evals/cassettes/v1")),
            Backend::Replay(PathBuf::from("evals/cassettes/v1"))
        );
        assert_eq!(Backend::from_env(Some("  ")), Backend::Live);
        assert_eq!(Backend::from_env(None), Backend::Live);
    }

    /// A Keychain service that holds no key, as in the CLI's tests.
    const NO_KEY_SERVICE: &str = "aidm-test-no-such-key";

    #[test]
    fn live_with_an_empty_keychain_service_is_an_error() {
        // `KEYCHAIN_SERVICE_ENV` exists for this: a test that reaches the live branch
        // fails at the key read instead of spending money with the owner's real key.
        let result = Backend::Live.provider(&ProviderConfig::default(), Some(NO_KEY_SERVICE));
        let err = result.err().expect("no key, so no provider");
        assert!(err.to_string().contains("no API key"), "{err:#}");
    }

    #[test]
    fn as_of_override_only_applies_to_replay() {
        let today: NaiveDate = "2026-12-10".parse().unwrap();
        let replay = Backend::Replay(PathBuf::from("x"));
        assert_eq!(
            run_as_of(&replay, Some("2026-12-01"), today).to_string(),
            "2026-12-01"
        );
        assert_eq!(run_as_of(&replay, Some("bad"), today), today);
        assert_eq!(run_as_of(&Backend::Live, Some("2026-12-01"), today), today);
    }

    #[test]
    fn the_shipped_packs_are_listed() {
        let packs = list_packs(&packs_dir(None)).unwrap();
        let ids: Vec<&str> = packs.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, vec!["rental", "uk-visa"]);
    }

    #[test]
    fn a_typed_request_picks_the_one_pack_it_names() {
        let packs = list_packs(&packs_dir(None)).unwrap();
        let pick = |prompt| pack_for_prompt(prompt, &packs).map(|p| p.id.as_str());
        assert_eq!(pick("Build my UK visa pack"), Some("uk-visa"));
        assert_eq!(pick("rental pack please"), Some("rental"));
        assert_eq!(pick("when does my passport expire?"), None);
        assert_eq!(pick("visa or rental?"), None);
        // Whole words only: these hold "rental" and "visa" inside another word.
        assert_eq!(pick("parental leave letter"), None);
        assert_eq!(pick("is it advisable?"), None);
    }

    #[test]
    fn step_marks_show_where_the_run_is() {
        let marks = |current, finished| -> Vec<StepMark> {
            step_marks(current, finished)
                .into_iter()
                .map(|(_, mark)| mark)
                .collect()
        };
        use StepMark::*;
        assert_eq!(
            marks(Stage::Classifying, false),
            vec![Done, Active, Pending, Pending]
        );
        assert_eq!(marks(Stage::Indexing, false)[0], Active);
        assert_eq!(marks(Stage::Verifying, true), vec![Done; 4]);
    }

    #[test]
    fn summary_counts_reasons_without_names() {
        let report = ClassifyReport {
            classified: 3,
            fallback: 1,
            failed: vec![
                "the PDF could not be read".into(),
                "the PDF could not be read".into(),
            ],
            images_skipped: 0,
            stopped: false,
        };
        assert_eq!(
            report.summary(5),
            "Classified 3 of 5 new documents. 1 answered by a fallback (retry, second model \
             or keyword rules). Not read: 2 × the PDF could not be read.\n\n"
        );
    }

    #[test]
    fn the_meter_sums_cost_and_keeps_the_last_model_and_latency() {
        let pricing = Pricing::from_toml(
            "[models.\"org/priced\"]\nprompt = 0.001\ncompletion = 0.002\nimage = 0.5\n",
        )
        .unwrap();
        let meter = SessionMeter::default();
        let answer = |latency_ms| {
            MockStep::Reply(ChatResponse {
                content: "ok".into(),
                tool_calls: Vec::new(),
                usage: Usage {
                    input_tokens: 10,
                    output_tokens: 5,
                    estimated: false,
                },
                finish_reason: FinishReason::Stop,
                latency_ms,
                ttft_ms: None,
            })
        };
        let mock = MockProvider::new(vec![answer(120), answer(80)]);
        let metered = MeteredProvider {
            inner: &mock,
            meter: &meter,
            pricing: &pricing,
        };
        metered
            .chat(
                &ChatRequest::new("org/priced", vec![Message::user("hi")]),
                &mut no_tokens(),
            )
            .unwrap();
        let image = ChatRequest::new(
            "org/priced",
            vec![Message::user_with_image("Read this.", "image/png", "AAAA")],
        );
        metered.chat(&image, &mut no_tokens()).unwrap();

        let stats = meter.stats();
        assert_eq!(stats.model.as_deref(), Some("org/priced"));
        assert_eq!(stats.last_latency_ms, Some(80));
        // Twice 10 × 0.001 + 5 × 0.002, plus one image at 0.5.
        assert!((stats.cost_usd - 0.54).abs() < 1e-9, "{}", stats.cost_usd);
        assert!(!stats.cost_unknown);
        assert_eq!(status_text(&stats), "priced · $0.5400 · 80 ms");
    }

    #[test]
    fn an_unpriced_model_is_never_shown_as_free() {
        let meter = SessionMeter::default();
        meter.record_call("org/unknown", None, 300);
        meter.record_fallback();
        assert_eq!(
            status_text(&meter.stats()),
            "unknown · fallback used · ≥ $0.0000 (some prices unknown) · 300 ms"
        );
        assert_eq!(status_text(&MeterStats::default()), "No model calls yet");
    }

    #[test]
    fn a_run_fills_the_meter() {
        let setup = setup("2026-12-10");
        let mock = MockProvider::new(full_script());
        let (result, _) = run(&setup.input, &mock);
        assert!(result.is_ok());
        let stats = setup.input.meter.stats();
        // The default classify model; the mock answers every role.
        assert!(stats.model.is_some());
        assert_eq!(stats.last_latency_ms, Some(1));
        assert!(!stats.fallback);
    }
}
