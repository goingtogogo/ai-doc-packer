//! The user's library: settings, the indexed rows and the running index job. A plain
//! entity with no view; the file list, Settings and the status line read it.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use doc_packer_core::index::IndexedFile;
use gpui_kit::{AppContext as _, Context, EventEmitter, PathPromptOptions, Task};

use crate::agent_panel::RunSettings;
use crate::backend::key_problem_text;
use crate::folders::{AddedFolder, added_message, plan_add, without};
use crate::indexer::{
    ClassifyOutcome, ClassifyRun, IndexJob, IndexOutcome, canonical_folders, files_of_added,
    hashes, read_rows, run_classify, run_sync,
};
use crate::rows::{ListGeneration, Row};
use crate::settings::{self, Settings};
use crate::user_actions::{FileAction, Moved, clean_up, error_text, new_path, run_action, undo};

/// Why a chat message can't start: something to wait for or do first, or a real fault.
#[derive(Debug, Clone, PartialEq)]
pub enum NotReady {
    Wait(String),
    Broken(String),
    /// No owner name yet: the chat asks for it in place.
    NeedsOwner,
}

#[cfg(test)]
impl NotReady {
    fn text(&self) -> &str {
        match self {
            NotReady::Wait(text) | NotReady::Broken(text) => text,
            NotReady::NeedsOwner => "",
        }
    }
}

/// How often the progress line redraws while indexing.
const PROGRESS_TICK: Duration = Duration::from_millis(100);

/// Where the app keeps its files. `None` if the data folder could not be made; the list
/// then stays empty and the status line says why.
struct Paths {
    /// The app data folder; core's `provider.toml` lives here too.
    dir: PathBuf,
    settings: PathBuf,
    db: PathBuf,
}

/// What an index run changes in the folder list, so the status line can say what happened.
enum Change {
    /// `skipped` holds one message per chosen folder that was not added, and why.
    Added {
        added: Vec<AddedFolder>,
        skipped: Vec<String>,
    },
    Removed,
}

pub enum LibraryEvent {
    /// The rows were replaced. Not on every notify: the progress tick notifies ten times
    /// a second, and the file list must not rebuild its tree that often.
    RowsChanged {
        /// The user did not ask for this change, so the list must not scroll away.
        keep_scroll: bool,
        /// The files the user moved or renamed since the last one.
        moved: Vec<Moved>,
        /// Copies of files dropped from Finder that are in the rows for the first time.
        dropped: Vec<PathBuf>,
    },
    /// An index run finished: the root starts classifying what is new (spec §7, steps 1–3).
    /// `agreed` are the hashes of the files in the folders the user just added.
    Indexed { agreed: HashSet<String> },
    /// The index caught up with a change on disk; `new_files` are the hashes to label.
    Synced { new_files: HashSet<String> },
    /// "Save a filled copy" ended. If nothing was saved, the status says why.
    FilledCopySaved { saved: bool },
}

pub struct Library {
    paths: Option<Paths>,
    settings: Settings,
    home: Option<PathBuf>,
    // `Rc` so the file list shares the rows instead of copying them.
    rows: Rc<[Row]>,
    /// The running index or classify run, if any. Only one runs at a time.
    job: Option<Arc<IndexJob>>,
    /// The last thing worth telling the user (an error, "cancelled", how many files).
    status: String,
    /// The hover text when `status` is a short form, such as the Keychain's full error.
    status_detail: Option<String>,
    /// The status says what a file action did, so the next labelling run must not clear it.
    keep_status: bool,
    /// What is being copied, while it is.
    copying: Option<String>,
    /// Tags each list read, so a slow start-up read cannot replace a newer list.
    generation: ListGeneration,
    /// The user's moves, renames and copies this session, newest last, for ⌘Z.
    actions: Vec<UndoStep>,
    /// The user's moves and renames since the last `RowsChanged`.
    moved: Vec<Moved>,
    /// Copies of files dropped from Finder that the index has not found yet.
    dropped: Vec<PathBuf>,
    /// A move, rename, copy or its undo is running; only one at a time.
    acting: bool,
    /// The add-folder dialog is open; its answer starts an index run.
    choosing: bool,
    // GPUI cancels a task when it is dropped, so running tasks are kept here.
    _load: Task<()>,
    _index: Task<()>,
    _ticker: Task<()>,
    _action: Task<()>,
}

impl EventEmitter<LibraryEvent> for Library {}

impl Library {
    /// `app_dir` holds the settings and the index.
    pub fn new(app_dir: anyhow::Result<PathBuf>, cx: &mut Context<Self>) -> Self {
        let mut status = String::new();
        let paths = match app_dir {
            Ok(dir) => Some(Paths {
                settings: settings::settings_path(&dir),
                db: settings::db_path(&dir),
                dir,
            }),
            Err(err) => {
                status = format!("{err:#}");
                None
            }
        };
        let settings = match &paths {
            Some(paths) => Settings::load(&paths.settings).unwrap_or_else(|err| {
                status = format!("{err:#}");
                Settings::default()
            }),
            None => Settings::default(),
        };
        let mut library = Self {
            paths,
            settings,
            home: dirs::home_dir(),
            rows: Rc::from(Vec::new()),
            job: None,
            status,
            status_detail: None,
            keep_status: false,
            copying: None,
            generation: ListGeneration::default(),
            actions: Vec::new(),
            moved: Vec::new(),
            dropped: Vec::new(),
            acting: false,
            choosing: false,
            _load: Task::ready(()),
            _index: Task::ready(()),
            _ticker: Task::ready(()),
            _action: Task::ready(()),
        };
        library.clean_up_and_load(cx);
        library
    }

    /// At start: removes what a copy left if the app quit half-way, then reads the list. One
    /// after the other, since the first to open the database may have to update it.
    fn clean_up_and_load(&mut self, cx: &mut Context<Self>) {
        let Some(paths) = &self.paths else { return };
        let db = paths.db.clone();
        let roots = self.settings.folders.clone();
        let work = cx.background_spawn(async move { clean_up(&db, &roots) });
        self._load = cx.spawn(async move |this, cx| {
            // A failure is not shown: the leftover is hidden, and the next start tries again.
            let kept = work.await.unwrap_or_default();
            let _ = this.update(cx, |library, cx| {
                if let Some(message) = kept {
                    library.show_result(message, true);
                }
                library.load_rows(cx);
            });
        });
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    pub fn rows(&self) -> Rc<[Row]> {
        self.rows.clone()
    }

    pub fn home(&self) -> Option<&Path> {
        self.home.as_deref()
    }

    pub fn status(&self) -> &str {
        &self.status
    }

    pub fn status_detail(&self) -> Option<&str> {
        self.status_detail.as_deref()
    }

    pub fn copying(&self) -> Option<&str> {
        self.copying.as_deref()
    }

    pub fn job(&self) -> Option<&IndexJob> {
        self.job.as_deref()
    }

    /// A run the footer shows; a short one after a change on disk stays silent.
    pub fn shows_progress(&self) -> bool {
        self.job().is_some_and(IndexJob::shows_progress)
    }

    /// The app's own data and cache folders, which are never worth watching.
    pub fn own_dirs(&self) -> Vec<PathBuf> {
        let data = self.paths.as_ref().map(|paths| paths.dir.clone());
        let cache = dirs::cache_dir().map(|dir| dir.join(doc_packer_core::app_dir::APP_DIR_NAME));
        data.into_iter().chain(cache).collect()
    }

    /// Indexing or classifying: either writes the index database.
    pub fn is_indexing(&self) -> bool {
        self.job.is_some()
    }

    /// The app data folder and whether the first-run notice was accepted: what the panel
    /// needs to build a [`ClassifyRun`].
    pub fn classify_settings(&self) -> Option<(PathBuf, bool)> {
        let paths = self.paths.as_ref()?;
        Some((
            paths.dir.clone(),
            self.settings.provider_notice_acknowledged,
        ))
    }

    /// A move, rename or copy (or its undo) is writing the index database.
    pub fn is_acting(&self) -> bool {
        self.acting
    }

    /// Anything here that uses the index database, or is about to.
    pub fn is_busy(&self) -> bool {
        self.job.is_some() || self.acting || self.choosing
    }

    /// The newest move, rename or copy of this session that ⌘Z can still undo.
    pub fn last_action(&self) -> Option<i64> {
        self.actions.last().map(|step| step.operation_id)
    }

    /// Moves, renames or copies files the user picked in the list, on a background
    /// thread. The root has checked that nothing else uses the index.
    pub fn run_file_action(&mut self, action: FileAction, cx: &mut Context<Self>) {
        let Some(paths) = &self.paths else { return };
        if self.job.is_some() || self.acting {
            return;
        }
        self.acting = true;
        self.copying = action.copying_text();
        let is_drop = matches!(action, FileAction::CopyDropped { .. });
        let is_filled_copy = matches!(action, FileAction::SaveFilled { .. });
        let db = paths.db.clone();
        let roots = self.settings.folders.clone();
        let work = cx.background_spawn(async move { run_action(&db, &roots, &action) });
        self._action = cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |library, cx| {
                library.acting = false;
                library.copying = None;
                let saved = matches!(&result, Ok(done) if done.operation_id.is_some());
                match result {
                    Ok(outcome) => {
                        if is_drop {
                            library.dropped.extend(outcome.paths.iter().cloned());
                        }
                        if let Some(operation_id) = outcome.operation_id {
                            library.actions.push(UndoStep {
                                operation_id,
                                paths: outcome.paths,
                            });
                        }
                        library.moved.extend(outcome.moved);
                        library.show_result(outcome.message, is_drop);
                    }
                    Err(err) => library.replace_status(error_text(&err)),
                }
                if is_filled_copy {
                    cx.emit(LibraryEvent::FilledCopySaved { saved });
                }
                // The index already has the new paths; show them.
                library.load_rows(cx);
                cx.notify();
            });
        });
        cx.notify();
    }

    /// ⌘Z after a move, rename or copy: undoes the newest one, where the files are unchanged.
    pub fn undo_last_action(&mut self, cx: &mut Context<Self>) {
        let Some(paths) = &self.paths else { return };
        if self.job.is_some() || self.acting {
            return;
        }
        let Some(step) = self.actions.pop() else {
            return;
        };
        let operation_id = step.operation_id;
        // Another file with this name must not be taken for the copy later.
        self.dropped.retain(|file| !step.paths.contains(file));
        self.acting = true;
        let db = paths.db.clone();
        let roots = self.settings.folders.clone();
        let work = cx.background_spawn(async move { undo(&db, &roots, operation_id) });
        self._action = cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |library, cx| {
                library.acting = false;
                let message = match result {
                    Ok(outcome) => {
                        library.moved.extend(outcome.moved);
                        // Like Apply: a file the OS refused can be tried again with ⌘Z.
                        if outcome.retry_possible {
                            library.actions.push(step);
                        }
                        outcome.message
                    }
                    Err(err) => {
                        library.actions.push(step);
                        format!("Undo failed: {}", error_text(&err))
                    }
                };
                library.replace_status(message);
                library.load_rows(cx);
                cx.notify();
            });
        });
        cx.notify();
    }

    /// Copies of dropped files that the index has not found yet.
    pub fn dropped(&self) -> &[PathBuf] {
        &self.dropped
    }

    /// These were deleted before the index found them.
    pub fn forget_dropped(&mut self, gone: &[PathBuf]) {
        self.dropped.retain(|file| !gone.contains(file));
    }

    /// Where a file from the list is, also right after a move, before the list shows it.
    pub fn path_now(&self, path: PathBuf) -> PathBuf {
        new_path(path, &self.moved)
    }

    pub fn db_path(&self) -> Option<PathBuf> {
        self.paths.as_ref().map(|paths| paths.db.clone())
    }

    pub fn set_status(&mut self, text: &str, cx: &mut Context<Self>) {
        self.replace_status(text.to_string());
        cx.notify();
    }

    /// A new status drops the old one's hover text.
    fn replace_status(&mut self, text: String) {
        self.status = text;
        self.status_detail = None;
        self.keep_status = false;
    }

    /// Several drops can run one after another, so each result goes before the last one.
    fn show_result(&mut self, message: String, is_drop: bool) {
        let text = if is_drop && !self.status.is_empty() {
            format!("{message} · {}", self.status)
        } else {
            message
        };
        self.replace_status(text);
        self.keep_status = true;
    }

    /// Labelling adds its result to the status, so old text goes first. What a file action
    /// did, and which files it left out, stays for one run.
    pub fn clear_old_status(&mut self) {
        if !std::mem::take(&mut self.keep_status) {
            self.replace_status(String::new());
        }
    }

    /// Reads the list from the index database on a background thread, so start-up does
    /// not wait on the disk.
    pub fn load_rows(&mut self, cx: &mut Context<Self>) {
        let Some(paths) = &self.paths else { return };
        let db = paths.db.clone();
        let home = self.home.clone();
        let tag = self.generation.next();
        let work = cx.background_spawn(async move { read_rows(&db, home.as_deref()) });
        self._load = cx.spawn(async move |this, cx| {
            let result = work.await;
            // `Err` here means the window was closed; nothing left to update.
            let _ = this.update(cx, |library, cx| match result {
                // An index run finished while this read was slow: its list is newer.
                Ok(_) if !library.generation.is_current(tag) => {}
                Ok(rows) => library.set_rows(rows, false, cx),
                Err(err) => library.set_status(&format!("{err:#}"), cx),
            });
        });
    }

    fn set_rows(&mut self, rows: Vec<Row>, keep_scroll: bool, cx: &mut Context<Self>) {
        self.rows = rows.into();
        let moved = std::mem::take(&mut self.moved);
        let (dropped, not_found_yet) = split_found(std::mem::take(&mut self.dropped), &self.rows);
        self.dropped = not_found_yet;
        cx.emit(LibraryEvent::RowsChanged {
            keep_scroll,
            moved,
            dropped,
        });
        cx.notify();
    }

    /// ⌘O: asks for one or more folders, then indexes them with the ones already added.
    /// The caller has checked that nothing else uses the index.
    pub fn add_folder(&mut self, cx: &mut Context<Self>) {
        if self.job.is_some() || self.choosing {
            return;
        }
        self.choosing = true;
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: true,
            prompt: Some("Add folder".into()),
        });
        cx.spawn(async move |this, cx| {
            let answer = chosen.await;
            match answer {
                Ok(Ok(Some(chosen))) => {
                    let _ = this.update(cx, |library, cx| library.add_chosen(&chosen, cx));
                }
                Ok(Err(err)) => {
                    let message = format!("Cannot open the folder dialog: {err:#}");
                    let _ = this.update(cx, |library, cx| library.set_status(&message, cx));
                }
                // The user closed the dialog without choosing.
                _ => {}
            }
            // Last, so a drop that waited for the dialog also waits for the index run it started.
            let _ = this.update(cx, |library, cx| {
                library.choosing = false;
                cx.notify();
            });
        })
        .detach();
    }

    /// Adds the chosen folders, or says why none were added. Never silent.
    pub fn add_chosen(&mut self, chosen: &[PathBuf], cx: &mut Context<Self>) {
        let new = match canonical_folders(chosen) {
            Ok(new) => new,
            Err(err) => return self.set_status(&format!("{err:#}"), cx),
        };
        let plan = plan_add(&self.settings.folders, &new);
        if plan.added.is_empty() {
            // Nothing new to index: re-running would change nothing the user can see.
            return self.set_status(&plan.skipped.join(" · "), cx);
        }
        let change = Change::Added {
            added: plan.added,
            skipped: plan.skipped,
        };
        self.start_index(plan.folders, change, cx);
    }

    /// Takes a folder off the list and re-indexes without it. Core only drops its rows
    /// from the index; the files on disk are never touched.
    pub fn remove_folder(&mut self, folder: PathBuf, cx: &mut Context<Self>) {
        if self.job.is_some() {
            return;
        }
        let folders = without(&self.settings.folders, &folder);
        self.start_index(folders, Change::Removed, cx);
    }

    /// Re-indexes `folders` (the whole new list) on a background thread. The list is saved
    /// only if the run finishes.
    fn start_index(&mut self, folders: Vec<PathBuf>, change: Change, cx: &mut Context<Self>) {
        let Some(paths) = &self.paths else { return };
        let job = Arc::new(IndexJob::default());
        self.job = Some(job.clone());
        self.status.clear();

        let db = paths.db.clone();
        let home = self.home.clone();
        let run_folders = folders.clone();
        let work =
            cx.background_spawn(async move { run_sync(&db, &run_folders, &job, home.as_deref()) });
        self._index = cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |library, cx| {
                library.index_finished(result, folders, change, cx)
            });
        });
        self.start_ticker(cx);
    }

    /// Brings the index in line with the folders after a change on disk. The caller has
    /// checked that nothing else uses the index. The status line stays as it is.
    pub fn start_sync(&mut self, cx: &mut Context<Self>) {
        let Some(paths) = &self.paths else { return };
        let job = Arc::new(IndexJob::quiet());
        self.job = Some(job.clone());

        let db = paths.db.clone();
        let home = self.home.clone();
        let folders = self.settings.folders.clone();
        let work =
            cx.background_spawn(async move { run_sync(&db, &folders, &job, home.as_deref()) });
        self._index = cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |library, cx| library.sync_finished(result, cx));
        });
        self.start_ticker(cx);
    }

    fn sync_finished(
        &mut self,
        result: anyhow::Result<(IndexOutcome, Vec<IndexedFile>)>,
        cx: &mut Context<Self>,
    ) {
        self.job = None;
        match result {
            // Files that can't be read are not reported: one still being copied often can't.
            Ok((IndexOutcome::Finished { rows, .. }, new_files)) => {
                self.generation.next();
                if *self.rows != *rows {
                    self.set_rows(rows, true, cx);
                }
                // Files are not copied during a run, so what it did not find is gone.
                self.dropped.clear();
                cx.emit(LibraryEvent::Synced {
                    new_files: hashes(&new_files),
                });
            }
            Ok((IndexOutcome::Cancelled, _)) => self.replace_status(
                "Indexing cancelled; the list may not match your folders.".to_string(),
            ),
            Err(err) => self.replace_status(format!("{err:#}")),
        }
        cx.notify();
    }

    /// Redraws the progress line while a run lasts; the job holds the numbers.
    fn start_ticker(&mut self, cx: &mut Context<Self>) {
        self._ticker = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(PROGRESS_TICK).await;
                let running = this.update(cx, |library, cx| {
                    cx.notify();
                    library.job.is_some()
                });
                if !matches!(running, Ok(true)) {
                    break;
                }
            }
        });
        cx.notify();
    }

    fn index_finished(
        &mut self,
        result: anyhow::Result<(IndexOutcome, Vec<IndexedFile>)>,
        folders: Vec<PathBuf>,
        change: Change,
        cx: &mut Context<Self>,
    ) {
        self.job = None;
        match result {
            Ok((IndexOutcome::Finished { rows, unreadable }, new_files)) => {
                let added = match &change {
                    Change::Added { added, .. } => {
                        added.iter().map(|item| item.folder.clone()).collect()
                    }
                    Change::Removed => Vec::new(),
                };
                let agreed = files_of_added(new_files, &added, &self.settings.folders);
                let mut messages = match change {
                    Change::Added { added, skipped } => {
                        let mut messages = added_message(&added, &rows);
                        messages.extend(skipped);
                        messages
                    }
                    // The folder leaving the list says enough; no status line for it.
                    Change::Removed => Vec::new(),
                };
                if unreadable > 0 {
                    messages.push(format!("{unreadable} paths could not be read"));
                }
                self.replace_status(messages.join(" · "));
                // Before `set_rows`: the file list builds its tree from these folders.
                self.settings.folders = folders;
                // ⌘Z must never reach into a folder that was just taken off the list.
                keep_steps_inside(&mut self.actions, &self.settings.folders);
                self.save_settings();
                // Makes any read still in flight stale.
                self.generation.next();
                self.set_rows(rows, false, cx);
                self.dropped.clear();
                cx.emit(LibraryEvent::Indexed {
                    agreed: hashes(&agreed),
                });
            }
            Ok((IndexOutcome::Cancelled, _)) => {
                self.replace_status("Indexing cancelled; nothing changed.".to_string());
            }
            Err(err) => self.replace_status(format!("{err:#}")),
        }
        cx.notify();
    }

    /// Classifies the indexed files that have no label yet, on a background thread. `run`
    /// is `Err` when the panel cannot classify; the status line then says why.
    pub fn start_classify(&mut self, run: Result<ClassifyRun, String>, cx: &mut Context<Self>) {
        let Some(paths) = &self.paths else { return };
        if self.job.is_some() {
            return;
        }
        let run = match run {
            Ok(run) => run,
            Err(err) => return self.add_status(&format!("Not classified: {err}"), cx),
        };
        let job = Arc::new(IndexJob::classifying());
        self.job = Some(job.clone());

        let db = paths.db.clone();
        let home = self.home.clone();
        let work =
            cx.background_spawn(async move { run_classify(&db, &run, &job, home.as_deref()) });
        self._index = cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |library, cx| library.classify_finished(result, cx));
        });
        self.start_ticker(cx);
        cx.notify();
    }

    fn classify_finished(
        &mut self,
        result: anyhow::Result<ClassifyOutcome>,
        cx: &mut Context<Self>,
    ) {
        self.job = None;
        let (rows, message) = match result {
            Ok(ClassifyOutcome::Finished { rows, note }) => (rows, note),
            Ok(ClassifyOutcome::Stopped { rows, left }) => (rows, Some(stopped_message(left))),
            Err(err) => {
                let (text, detail) = classify_error_status(&err);
                self.add_status(&text, cx);
                if detail.is_some() {
                    self.status_detail = detail;
                }
                return;
            }
        };
        if let Some(message) = message {
            self.add_status(&message, cx);
        }
        self.generation.next();
        // Labels add no lines, and a run after a change on disk was not asked for.
        self.set_rows(rows, true, cx);
    }

    /// Keeps what the index run said, so both show.
    fn add_status(&mut self, text: &str, cx: &mut Context<Self>) {
        self.append_status(text);
        cx.notify();
    }

    /// "API key saved" only holds the footer until the classify run it starts reports, so
    /// that run's result (a 401 from a wrong key, say) shows first rather than on hover.
    fn append_status(&mut self, text: &str) {
        if self.status == KEY_SAVED_STATUS {
            self.status.clear();
        }
        if !self.status.is_empty() {
            self.status.push_str(" · ");
        }
        self.status.push_str(text);
    }

    /// Called after Settings saves a key, just before classifying starts.
    pub fn key_saved(&mut self, cx: &mut Context<Self>) {
        self.set_status(KEY_SAVED_STATUS, cx);
    }

    pub fn cancel_index(&mut self, cx: &mut Context<Self>) {
        if let Some(job) = &self.job {
            job.request_stop();
            cx.notify();
        }
    }

    /// Used by Settings and by the name prompt in the chat, so both change one setting.
    pub fn save_owner(&mut self, name: String, cx: &mut Context<Self>) {
        self.set_owner(name);
        cx.notify();
    }

    fn set_owner(&mut self, name: String) {
        self.settings.owner_name = name;
        if self.save_settings() {
            self.replace_status("Settings saved.".to_string());
        }
    }

    /// Stored so the first-run notice is shown once per install (spec §11).
    pub fn acknowledge_notice(&mut self, cx: &mut Context<Self>) {
        self.settings.provider_notice_acknowledged = true;
        self.save_settings();
        cx.notify();
    }

    /// Keeps the background sliders' values, in percent, for the next start.
    pub fn save_background(&mut self, colour: u8, grain: u8, cx: &mut Context<Self>) {
        self.settings.background_colour = Some(colour);
        self.settings.background_grain = Some(grain);
        self.save_settings();
        cx.notify();
    }

    /// Writes the settings file. On failure, says so in the status line and returns false.
    fn save_settings(&mut self) -> bool {
        let Some(paths) = &self.paths else {
            return false;
        };
        match self.settings.save(&paths.settings) {
            Ok(()) => true,
            Err(err) => {
                self.replace_status(format!("{err:#}"));
                false
            }
        }
    }

    /// What a chat message needs, or why it cannot start yet.
    pub fn run_settings(&self) -> Result<RunSettings, NotReady> {
        let Some(paths) = &self.paths else {
            return Err(NotReady::Broken(
                "The app data folder is not available; see the status line.".into(),
            ));
        };
        // One writer at a time: the run re-indexes the same database.
        if let Some(job) = &self.job {
            let step = if job.classifying {
                "tagging your files"
            } else {
                "reading your folders"
            };
            return Err(NotReady::Wait(format!(
                "Still {step}. Please send it again in a moment."
            )));
        }
        if self.acting {
            return Err(NotReady::Wait(
                "A move or copy is still running. Please send it again in a moment.".into(),
            ));
        }
        if self.settings.folders.is_empty() {
            return Err(NotReady::Wait("Please add a folder first (⌘O).".into()));
        }
        // Every pack checks the name on each document against the owner (spec §7.5).
        if self.settings.owner_name.trim().is_empty() {
            return Err(NotReady::NeedsOwner);
        }
        Ok(RunSettings {
            db_path: paths.db.clone(),
            folders: self.settings.folders.clone(),
            owner: doc_packer_core::rules::OwnerProfile {
                name: self.settings.owner_name.clone(),
                aliases: Vec::new(),
            },
            app_dir: paths.dir.clone(),
            notice_acknowledged: self.settings.provider_notice_acknowledged,
        })
    }
}

/// One ⌘Z step: a move, rename or copy, and every path it touched.
struct UndoStep {
    operation_id: i64,
    paths: Vec<PathBuf>,
}

/// Drops the steps that touch a path outside `folders`.
fn keep_steps_inside(steps: &mut Vec<UndoStep>, folders: &[PathBuf]) {
    steps.retain(|step| {
        step.paths
            .iter()
            .all(|path| folders.iter().any(|folder| path.starts_with(folder)))
    });
}

/// After a cancel or a "Don't send": what is left is labelled on the next message.
fn stopped_message(left: usize) -> String {
    format!(
        "Classifying stopped; {left} files not labelled yet. They are labelled when you send a message."
    )
}

const KEY_SAVED_STATUS: &str = "API key saved";

/// The footer text for a failed classify run, and its hover text. A key problem gets a
/// short plain line; the Keychain's raw error only shows on hover.
fn classify_error_status(err: &anyhow::Error) -> (String, Option<String>) {
    let full = format!("Not classified: {err:#}");
    match key_problem_text(err) {
        Some(short) => (short.to_string(), Some(full)),
        None => (full, None),
    }
}

/// The files that are in the rows, and the others.
pub fn split_found(files: Vec<PathBuf>, rows: &[Row]) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let paths: HashSet<&Path> = rows.iter().map(|row| row.path.as_path()).collect();
    files
        .into_iter()
        .partition(|file| paths.contains(file.as_path()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use doc_packer_core::provider::KeyError;

    fn library(settings: Settings) -> Library {
        Library {
            paths: Some(Paths {
                dir: PathBuf::from("/data"),
                settings: PathBuf::from("/data/app.toml"),
                db: PathBuf::from("/data/index.sqlite"),
            }),
            settings,
            home: None,
            rows: Rc::from(Vec::new()),
            job: None,
            status: String::new(),
            status_detail: None,
            keep_status: false,
            copying: None,
            generation: ListGeneration::default(),
            actions: Vec::new(),
            moved: Vec::new(),
            dropped: Vec::new(),
            acting: false,
            choosing: false,
            _load: Task::ready(()),
            _index: Task::ready(()),
            _ticker: Task::ready(()),
            _action: Task::ready(()),
        }
    }

    #[gpui_kit::test]
    fn the_next_start_removes_a_cut_off_copy_or_says_where_the_last_one_is(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let dir = tempfile::TempDir::new().unwrap();
        let app_data = dir.path().canonicalize().unwrap();
        let docs = app_data.join("docs");
        std::fs::create_dir(&docs).unwrap();
        let cut_off = docs.join(".doc-packer-1.part");
        std::fs::write(&cut_off, b"half of a pass").unwrap();
        let original = app_data.join("passport.pdf");
        std::fs::write(&original, b"half of a passport").unwrap();
        let last_one = docs.join(".doc-packer-2.part");
        std::fs::write(&last_one, b"the whole lease").unwrap();
        let settings = Settings {
            folders: vec![docs],
            ..Settings::default()
        };
        settings.save(&settings::settings_path(&app_data)).unwrap();
        // The log a copy leaves when the app quits half-way.
        let db = settings::db_path(&app_data);
        doc_packer_core::db::IndexDb::open(&db).unwrap();
        let log = rusqlite::Connection::open(&db).unwrap();
        log.execute(
            "INSERT INTO operations (id, kind, target_dir, created_at) VALUES (1, 'copy', '', 0)",
            [],
        )
        .unwrap();
        let gone = app_data.join("lease.pdf");
        for (from, to) in [(&original, &cut_off), (&gone, &last_one)] {
            log.execute(
                "INSERT INTO file_actions (operation_id, from_path, to_path, hash, dev, ino, state)
                 VALUES (1, ?1, ?2, '', 0, 0, 'copying')",
                [from.to_str().unwrap(), to.to_str().unwrap()],
            )
            .unwrap();
        }

        let library = cx.new(|cx| Library::new(Ok(app_data), cx));
        cx.run_until_parked();
        assert!(!cut_off.exists());
        assert!(last_one.exists());
        library.read_with(cx, |library, _| {
            let status = &library.status;
            assert!(status.contains("What was copied of lease.pdf"), "{status}");
            assert!(status.contains(last_one.to_str().unwrap()), "{status}");
            assert!(!status.contains("passport"), "{status}");
        });
    }

    #[gpui_kit::test]
    fn undo_keeps_its_step_until_the_original_can_be_read(cx: &mut gpui_kit::TestAppContext) {
        use std::fs::{self, Permissions};
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::TempDir::new().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let (docs, app_data) = (base.join("docs"), base.join("app-data"));
        fs::create_dir(&docs).unwrap();
        fs::create_dir(&app_data).unwrap();
        let letter = base.join("letter.pdf");
        fs::write(&letter, b"letter").unwrap();
        let settings = Settings {
            folders: vec![docs.clone()],
            ..Settings::default()
        };
        settings.save(&settings::settings_path(&app_data)).unwrap();

        let library = cx.new(|cx| Library::new(Ok(app_data), cx));
        cx.run_until_parked();
        let action = FileAction::CopyDropped {
            files: vec![letter.clone()],
            target: docs.clone(),
        };
        library.update(cx, |library, cx| library.run_file_action(action, cx));
        cx.run_until_parked();
        let step = library.read_with(cx, |library, _| library.last_action());
        assert!(step.is_some());

        fs::set_permissions(&letter, Permissions::from_mode(0o000)).unwrap();
        library.update(cx, |library, cx| library.undo_last_action(cx));
        cx.run_until_parked();
        library.read_with(cx, |library, _| assert_eq!(library.last_action(), step));
        assert!(docs.join("letter.pdf").exists());

        // The way out the message names: with the copy gone, the step ends.
        fs::remove_file(docs.join("letter.pdf")).unwrap();
        library.update(cx, |library, cx| library.undo_last_action(cx));
        cx.run_until_parked();
        library.read_with(cx, |library, _| assert_eq!(library.last_action(), None));
    }

    #[test]
    fn a_result_stays_for_one_labelling_run_and_the_newest_drop_comes_first() {
        let mut library = library(ready_settings());
        library.show_result("Copied a".into(), true);
        library.show_result("Copied b".into(), true);
        assert_eq!(library.status, "Copied b · Copied a");

        library.show_result("Moved c".into(), false);
        library.clear_old_status();
        assert_eq!(library.status, "Moved c");
        library.clear_old_status();
        assert_eq!(library.status, "");
    }

    fn ready_settings() -> Settings {
        Settings {
            folders: vec![PathBuf::from("/docs")],
            owner_name: "Alex Example".into(),
            ..Settings::default()
        }
    }

    #[test]
    fn removing_a_folder_forgets_the_undo_steps_that_touch_it() {
        let step = |id: i64, paths: &[&str]| UndoStep {
            operation_id: id,
            paths: paths.iter().map(PathBuf::from).collect(),
        };
        let mut steps = vec![
            step(1, &["/old/a.pdf", "/docs/a.pdf"]),
            step(2, &["/docs/b.pdf", "/docs/visa/b.pdf"]),
        ];
        keep_steps_inside(&mut steps, &[PathBuf::from("/docs")]);
        let left: Vec<i64> = steps.iter().map(|step| step.operation_id).collect();
        assert_eq!(left, vec![2]);
    }

    #[test]
    fn key_problems_show_plain_words_not_the_raw_error() {
        let err = anyhow::Error::new(KeyError::Keychain {
            code: -25293,
            message: "The user name or passphrase you entered is not correct.".into(),
        })
        .context("reading the API key");
        let (text, detail) = classify_error_status(&err);
        assert_eq!(text, "Couldn't read the API key; check it in Settings");
        assert!(detail.unwrap().contains("-25293"));

        let denied = anyhow::Error::new(KeyError::AccessDenied).context("reading the API key");
        let (text, _) = classify_error_status(&denied);
        assert!(
            text.starts_with("macOS didn't allow access to the key"),
            "{text}"
        );
        assert!(!text.contains(". "), "the footer would cut it: {text}");
    }

    #[test]
    fn after_a_key_save_the_classify_result_shows_first() {
        let mut library = library(ready_settings());
        library.replace_status(KEY_SAVED_STATUS.to_string());
        let err = anyhow::anyhow!("provider returned 401 Unauthorized");
        let (text, _) = classify_error_status(&err);
        library.append_status(&text);
        assert_eq!(
            library.status(),
            "Not classified: provider returned 401 Unauthorized"
        );

        // Any other status is kept, so both show.
        library.replace_status("Added 3 files".to_string());
        library.append_status("Classified 3 of 3 new documents.");
        assert_eq!(
            library.status(),
            "Added 3 files · Classified 3 of 3 new documents."
        );
    }

    #[test]
    fn other_classify_errors_show_whole() {
        let (text, detail) = classify_error_status(&anyhow::anyhow!("disk full"));
        assert_eq!(text, "Not classified: disk full");
        assert_eq!(detail, None);
    }

    #[test]
    fn a_new_status_drops_the_old_hover_text() {
        let mut library = library(ready_settings());
        library.status_detail = Some("Keychain error".into());
        library.replace_status("Settings saved.".into());
        assert_eq!(library.status_detail(), None);
    }

    #[test]
    fn a_message_needs_a_folder_and_an_owner() {
        let no_folder = library(Settings {
            folders: Vec::new(),
            ..ready_settings()
        });
        assert!(
            no_folder
                .run_settings()
                .unwrap_err()
                .text()
                .contains("add a folder")
        );

        let no_owner = library(Settings {
            owner_name: "  ".into(),
            ..ready_settings()
        });
        assert_eq!(no_owner.run_settings().unwrap_err(), NotReady::NeedsOwner);

        let ready = library(ready_settings()).run_settings().unwrap();
        assert_eq!(ready.db_path, PathBuf::from("/data/index.sqlite"));
        assert_eq!(ready.owner.name, "Alex Example");
    }

    #[test]
    fn a_name_saved_from_the_chat_lets_the_run_start() {
        let mut library = library(Settings {
            owner_name: String::new(),
            ..ready_settings()
        });
        assert_eq!(library.run_settings().unwrap_err(), NotReady::NeedsOwner);

        library.set_owner("Sam Sample".into());
        assert_eq!(library.run_settings().unwrap().owner.name, "Sam Sample");
    }

    #[test]
    fn a_message_waits_for_indexing_or_classifying_and_needs_the_data_folder() {
        let mut indexing = library(ready_settings());
        indexing.job = Some(Arc::new(IndexJob::default()));
        assert!(
            indexing
                .run_settings()
                .unwrap_err()
                .text()
                .contains("Still reading your folders")
        );

        let mut classifying = library(ready_settings());
        classifying.job = Some(Arc::new(IndexJob::classifying()));
        assert!(
            classifying
                .run_settings()
                .unwrap_err()
                .text()
                .contains("Still tagging your files")
        );

        let mut no_paths = library(ready_settings());
        no_paths.paths = None;
        assert!(matches!(
            no_paths.run_settings(),
            Err(NotReady::Broken(text)) if text.contains("data folder")
        ));
    }
}
