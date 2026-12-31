//! The plain-code steps before the agent (spec §7, steps 1–3): re-index the folders,
//! then classify the files that have no stored classification yet.

use std::collections::HashSet;
use std::ops::ControlFlow;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context as _, bail};
use doc_packer_core::classify::{Classifier, ClassifyError, DEFAULT_RETRY_BACKOFF};
use doc_packer_core::db::{DbError, IndexDb, ReindexStep};
use doc_packer_core::extract::{
    CoreGraphicsRenderer, ExtractError, Extractor, SipsConverter, joined_text,
};
use doc_packer_core::index::{IndexedFile, file_name};
use doc_packer_core::pricing::Pricing;
use doc_packer_core::provider::{Provider, ProviderConfig};
use doc_packer_core::telemetry::{Step, TraceContext};

use crate::backend::Backend;
use crate::footer::{Cause, FooterMessage};
use crate::local_model::LocalModel;
use crate::meter::SessionMeter;
use crate::pipeline::{Event, RunInput};
use crate::user_actions::count_text;

/// What classifying needs besides the provider: shared by a chat message and the run that
/// follows adding a folder.
pub struct ClassifySetup {
    /// The app's cache folder, for rendered PDF pages and converted HEIC images.
    pub cache_dir: PathBuf,
    pub config: ProviderConfig,
    /// Set when the user chose the model on this Mac; `config` is for it then.
    pub local_model: Option<LocalModel>,
    /// The status bar's numbers; shared by every run of this app session.
    pub meter: Arc<SessionMeter>,
}

impl ClassifySetup {
    /// Blocks while the Keychain asks or Qwen starts, so call it on a background thread. If
    /// Qwen can't start that is an error, never a reason to send anything to Nebius.
    pub fn provider(
        &self,
        backend: &Backend,
        keychain_service: Option<&str>,
        stop: &AtomicBool,
    ) -> anyhow::Result<Provider> {
        match &self.local_model {
            Some(local) => local.provider(stop),
            None => backend.provider(&self.config, keychain_service),
        }
    }

    /// For a run that ended as cancelled: an error if nobody pressed Stop and the model on
    /// this Mac ended by itself.
    pub fn check_still_running(&self, stop: &AtomicBool) -> anyhow::Result<()> {
        if self.local_model.is_some() && !stop.load(Ordering::Relaxed) {
            bail!("The AI on this Mac stopped. Close some apps to free memory and try again");
        }
        Ok(())
    }
}

/// How the steps before the agent ended.
pub enum Prepared {
    /// Done; with a note for the chat when something new was classified.
    Ready(Option<String>),
    /// The user pressed Stop.
    Stopped,
}

/// Re-indexes (incremental, so unchanged files are not read again) and classifies what
/// is new. Per-file problems are in the note.
pub fn index_and_classify(
    input: &RunInput,
    provider: &Provider,
    pricing: &Pricing,
    db: &mut IndexDb,
    stop: &AtomicBool,
    send: &dyn Fn(Event),
) -> anyhow::Result<Prepared> {
    send(Event::Status("Indexing".to_string()));
    let indexed = db.reindex_with_progress(&input.folders, |_| {
        if stop.load(Ordering::Relaxed) {
            ReindexStep::Stop
        } else {
            ReindexStep::Continue
        }
    });
    match indexed {
        Ok(_) => {}
        Err(DbError::Stopped) => return Ok(Prepared::Stopped),
        Err(err) => return Err(err).context("re-index failed"),
    }
    // Core's classifier always asks the model, so skipping stored ones keeps a second
    // message free.
    let to_classify = input.files.pick(db)?;
    // Usually so: files are classified when their folder is added.
    if to_classify.is_empty() {
        return Ok(Prepared::Ready(None));
    }
    let progress = |done, total| send(Event::Progress { done, total });
    let report = classify_files(
        &input.classify,
        provider,
        pricing,
        db,
        &to_classify,
        stop,
        &progress,
    )?;
    if report.stopped {
        return Ok(Prepared::Stopped);
    }
    Ok(Prepared::Ready(report.summary(to_classify.len())))
}

/// Files of the latest index run with no stored classification, one per content (a copy
/// with the same hash is the same document), in path order.
pub fn unclassified_files(db: &IndexDb) -> anyhow::Result<Vec<IndexedFile>> {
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
pub struct ClassifyReport {
    classified: usize,
    /// Answered by the retry, the secondary model or the heuristic (spec §7: the UI says
    /// when results came from a fallback).
    fallback: usize,
    /// Could not be read or classified; the reasons are core's fixed messages.
    failed: Vec<String>,
    /// Images the user chose not to send.
    images_skipped: usize,
    pub stopped: bool,
}

impl ClassifyReport {
    /// For the footer: `None` if every file got a label. The cost beside it has a dot when a
    /// fallback answered.
    pub fn problem(&self) -> Option<FooterMessage> {
        let count = self.failed.len() + self.images_skipped;
        if count == 0 {
            return None;
        }
        let short = format!("{} not labelled. Point here to see why.", count_text(count));
        let mut full = vec![format!("{} not labelled.", count_text(count))];
        if !self.failed.is_empty() {
            let reasons = self.reasons();
            full.push(format!(
                "Not read: {reasons}. Check that they open in Finder."
            ));
        }
        if self.images_skipped > 0 {
            let images = count_text(self.images_skipped);
            full.push(format!("Not sent, as you chose: {images}."));
        }
        full.push("Send a message in the chat to try again.".to_string());
        Some(FooterMessage::problem(
            Cause::Labelling,
            short,
            full.join("\n"),
        ))
    }

    /// A note for the chat; `None` when nothing was new, so a question stays quiet.
    pub fn summary(&self, total: usize) -> Option<String> {
        if total == 0 {
            return None;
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
            text.push_str(&format!(" Not read: {}.", self.reasons()));
        }
        text.push_str("\n\n");
        Some(text)
    }

    /// "2 × the PDF could not be read". Counted, never by name: the reasons hold no paths.
    fn reasons(&self) -> String {
        let mut counts: Vec<(&str, usize)> = Vec::new();
        for reason in &self.failed {
            match counts.iter_mut().find(|(r, _)| r == reason) {
                Some((_, n)) => *n += 1,
                None => counts.push((reason, 1)),
            }
        }
        let parts: Vec<String> = counts
            .iter()
            .map(|(reason, n)| format!("{n} × {reason}"))
            .collect();
        parts.join(", ")
    }
}

/// Extracts and classifies `files` in order, storing each answer. `progress` gets
/// `(done, total)` before each file and once at the end.
pub fn classify_files(
    setup: &ClassifySetup,
    provider: &Provider,
    pricing: &Pricing,
    db: &mut IndexDb,
    files: &[IndexedFile],
    stop: &AtomicBool,
    progress: &dyn Fn(usize, usize),
) -> anyhow::Result<ClassifyReport> {
    let renderer = CoreGraphicsRenderer {
        cache_dir: setup.cache_dir.clone(),
    };
    let extractor = Extractor {
        provider,
        vision: &setup.config.vision,
        converter: &SipsConverter,
        renderer: Some(&renderer),
        cache_dir: &setup.cache_dir,
        pricing,
    };
    let classifier = Classifier {
        provider,
        primary: &setup.config.classify,
        secondary: &setup.config.secondary,
        pricing,
        retry_backoff: DEFAULT_RETRY_BACKOFF,
    };

    let mut report = ClassifyReport::default();
    for (done, file) in files.iter().enumerate() {
        progress(done, files.len());
        if stop.load(Ordering::Relaxed) {
            report.stopped = true;
            return Ok(report);
        }

        let extract_trace = TraceContext::new_run(Step::Extract);
        let extraction = match extractor.extract(db, file, &extract_trace) {
            Ok(extraction) => extraction,
            Err(ExtractError::Db(err)) => return Err(err).context("cannot read the index"),
            Err(ExtractError::Provider(doc_packer_core::provider::ProviderError::Cancelled {
                ..
            })) => {
                if stop.load(Ordering::Relaxed) {
                    report.stopped = true;
                    return Ok(report);
                }
                setup.check_still_running(stop)?;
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
        let file_name = file_name(&file.path);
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
                    setup.meter.record_fallback();
                }
            }
            Err(ClassifyError::Cancelled) => {
                setup.check_still_running(stop)?;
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
    progress(files.len(), files.len());
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(report.summary(0), None);
        assert_eq!(
            report.summary(5).unwrap(),
            "Classified 3 of 5 new documents. 1 answered by a fallback (retry, second model \
             or keyword rules). Not read: 2 × the PDF could not be read.\n\n"
        );
        let problem = report.problem().unwrap();
        crate::footer::assert_short(&problem);
        assert_eq!(
            problem.short,
            "2 files not labelled. Point here to see why."
        );
        assert!(problem.full.contains("2 × the PDF could not be read"));
        assert!(!problem.full.contains("fallback"), "{problem:?}");
        assert!(
            problem.full.contains("end a message in the chat"),
            "{problem:?}"
        );
    }

    #[test]
    fn labels_that_worked_need_no_message_but_images_left_out_do() {
        let mut report = ClassifyReport {
            classified: 3,
            fallback: 1,
            ..ClassifyReport::default()
        };
        assert_eq!(report.problem(), None);
        report.images_skipped = 1;
        let problem = report.problem().unwrap();
        assert!(problem.short.starts_with("1 file not labelled"));
        assert!(problem.full.contains("Not sent, as you chose: 1 file."));
    }
}
