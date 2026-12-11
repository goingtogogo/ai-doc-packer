//! Adding and removing folders, indexing them, and saving settings.

use std::path::PathBuf;
use std::sync::Arc;

use gpui_kit::{AppContext as _, Context, PathPromptOptions};

use crate::folders::{added_message, plan_add, removed_message, without};
use crate::indexer::{IndexJob, IndexOutcome, canonical_folders, run_index};
use crate::settings::parse_aliases;
use crate::{Change, FileList, PROGRESS_TICK};

impl FileList {
    /// ⌘O: ask for one or more folders, then index them with the ones already added.
    pub(super) fn add_folder(&mut self, cx: &mut Context<Self>) {
        if self.job.is_some() || self.panel_busy(cx) {
            return;
        }
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: true,
            prompt: Some("Add folder".into()),
        });
        cx.spawn(async move |this, cx| {
            match chosen.await {
                Ok(Ok(Some(chosen))) => {
                    let _ = this.update(cx, |list, cx| list.add_chosen(&chosen, cx));
                }
                Ok(Err(err)) => {
                    let _ = this.update(cx, |list, cx| {
                        list.status = format!("Cannot open the folder dialog: {err:#}");
                        cx.notify();
                    });
                }
                // The user closed the dialog without choosing.
                _ => {}
            }
        })
        .detach();
    }

    /// Adds the chosen folders, or says why none were added. Never silent.
    pub(super) fn add_chosen(&mut self, chosen: &[PathBuf], cx: &mut Context<Self>) {
        let new = match canonical_folders(chosen) {
            Ok(new) => new,
            Err(err) => {
                self.status = format!("{err:#}");
                cx.notify();
                return;
            }
        };
        let plan = plan_add(&self.settings.folders, &new);
        if plan.added.is_empty() {
            // Nothing new to index: re-running would change nothing the user can see.
            self.status = plan.skipped.join(" · ");
            cx.notify();
            return;
        }
        let change = Change::Added {
            added: plan.added,
            skipped: plan.skipped,
        };
        self.start_index(plan.folders, change, cx);
    }

    /// Takes a folder off the list and re-indexes without it. Core only drops its rows
    /// from the index; the files on disk are never touched.
    pub(super) fn remove_folder(&mut self, folder: PathBuf, cx: &mut Context<Self>) {
        if self.job.is_some() || self.panel_busy(cx) {
            return;
        }
        let folders = without(&self.settings.folders, &folder);
        self.start_index(folders, Change::Removed(folder), cx);
    }

    /// Re-indexes `folders` (the whole new list) on a background thread. The list is saved
    /// only if the run finishes.
    pub(super) fn start_index(
        &mut self,
        folders: Vec<PathBuf>,
        change: Change,
        cx: &mut Context<Self>,
    ) {
        let Some(paths) = &self.paths else { return };
        let job = Arc::new(IndexJob::default());
        self.job = Some(job.clone());
        self.status.clear();

        let db = paths.db.clone();
        let home = self.home.clone();
        let run_folders = folders.clone();
        let work =
            cx.background_spawn(async move { run_index(&db, &run_folders, &job, home.as_deref()) });
        self._index = cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |list, cx| {
                list.index_finished(result, folders, change, cx)
            });
        });
        // Redraws the progress line while the run lasts; the job holds the numbers.
        self._ticker = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(PROGRESS_TICK).await;
                let running = this.update(cx, |list, cx| {
                    cx.notify();
                    list.job.is_some()
                });
                if !matches!(running, Ok(true)) {
                    break;
                }
            }
        });
        cx.notify();
    }

    pub(super) fn index_finished(
        &mut self,
        result: anyhow::Result<IndexOutcome>,
        folders: Vec<PathBuf>,
        change: Change,
        cx: &mut Context<Self>,
    ) {
        self.job = None;
        match result {
            Ok(IndexOutcome::Finished { rows, unreadable }) => {
                let mut messages = match change {
                    Change::Added { added, skipped } => {
                        let mut messages = added_message(&added, &rows);
                        messages.extend(skipped);
                        messages
                    }
                    Change::Removed(folder) => vec![removed_message(&folder)],
                };
                if unreadable > 0 {
                    messages.push(format!("{unreadable} paths could not be read"));
                }
                self.status = messages.join(" · ");
                self.settings.folders = folders;
                self.save_settings();
                // Makes any read still in flight stale.
                self.generation.next();
                self.set_rows(rows, cx);
            }
            Ok(IndexOutcome::Cancelled) => {
                self.status = "Indexing cancelled; nothing changed.".to_string();
            }
            Err(err) => self.status = format!("{err:#}"),
        }
        cx.notify();
    }

    pub(super) fn cancel_index(&mut self, cx: &mut Context<Self>) {
        if let Some(job) = &self.job {
            job.request_stop();
            cx.notify();
        }
    }

    pub(super) fn save_owner(&mut self, cx: &mut Context<Self>) {
        self.settings.owner_name = self.owner_input.read(cx).value().trim().to_string();
        self.settings.owner_aliases = parse_aliases(&self.aliases_input.read(cx).value());
        if self.save_settings() {
            self.status = "Settings saved.".to_string();
        }
        cx.notify();
    }

    /// Writes the settings file. On failure, says so in the status line and returns false.
    pub(super) fn save_settings(&mut self) -> bool {
        let Some(paths) = &self.paths else {
            return false;
        };
        match self.settings.save(&paths.settings) {
            Ok(()) => true,
            Err(err) => {
                self.status = format!("{err:#}");
                false
            }
        }
    }
}
