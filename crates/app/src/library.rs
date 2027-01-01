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
use crate::folders::{AddedFolder, added_messages, plan_add, skipped_messages, without};
use crate::footer::{Cause, Footer, FooterMessage};
use crate::indexer::{
    ClassifyOutcome, ClassifyRun, IndexJob, IndexOutcome, canonical_folders, files_of_added,
    hashes, read_rows, readable_folders, run_classify, run_sync,
};
use crate::rows::{ListGeneration, Row};
use crate::settings::{self, ModelChoice, ModelSetting, Settings};
use crate::user_actions::{
    FileAction, Moved, action_failure, clean_up, count_text, failure, is_busy, new_path,
    run_action, undo, undo_failure,
};

/// Why a chat message can't start: something to wait for or do first, or a real fault.
#[derive(Debug, Clone, PartialEq)]
pub enum NotReady {
    Wait(String),
    Broken(String),
    /// No AI chosen yet: the window shows the choice.
    NeedsAi,
    /// No owner name yet: the chat asks for it in place.
    NeedsOwner,
}

#[cfg(test)]
impl NotReady {
    fn text(&self) -> &str {
        match self {
            NotReady::Wait(text) | NotReady::Broken(text) => text,
            NotReady::NeedsAi | NotReady::NeedsOwner => "",
        }
    }
}

/// How often the progress line redraws while indexing.
const PROGRESS_TICK: Duration = Duration::from_millis(100);

/// How long to wait before reading the list again if another app was using the index.
const READ_AGAIN: Duration = Duration::from_secs(1);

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
    /// Another copy of the app or `docpack` was using the index, so the change on disk is not
    /// in it yet.
    SyncBusy,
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
    footer: Footer,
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
        let mut footer = Footer::default();
        let paths = match app_dir {
            Ok(dir) => Some(Paths {
                settings: settings::settings_path(&dir),
                db: settings::db_path(&dir),
                dir,
            }),
            Err(err) => {
                footer.add(no_data_folder(&err));
                None
            }
        };
        let settings = match &paths {
            Some(paths) => Settings::load(&paths.settings).unwrap_or_else(|err| {
                footer.add(settings_not_read(&err));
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
            footer,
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
                    library.footer.add(message);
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

    pub fn footer(&self) -> &Footer {
        &self.footer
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

    /// The app data folder, the chosen model and whether the first-run notice was accepted: what
    /// the panel needs to build a [`ClassifyRun`]. `None` until the user has chosen a model.
    pub fn classify_settings(&self) -> Option<(PathBuf, ModelChoice, bool)> {
        let paths = self.paths.as_ref()?;
        Some((
            paths.dir.clone(),
            self.settings.chosen_model()?,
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
        let if_failed = action.if_failed();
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
                        if let Some(kept) = outcome.kept {
                            library.footer.add(kept);
                        }
                        library.footer.add(outcome.message);
                    }
                    Err(err) => library.footer.add(action_failure(if_failed, &err)),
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
        let Some(db) = self.db_path() else { return };
        if self.job.is_some() || self.acting {
            return;
        }
        let Some(step) = self.actions.pop() else {
            return;
        };
        let operation_id = step.operation_id;
        self.file_action_starts(cx);
        // Another file with this name must not be taken for the copy later.
        self.dropped.retain(|file| !step.paths.contains(file));
        self.acting = true;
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
                        undo_failure(&err)
                    }
                };
                library.footer.add(message);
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

    pub fn show(&mut self, message: FooterMessage, cx: &mut Context<Self>) {
        self.footer.add(message);
        cx.notify();
    }

    /// Call it when the user starts something new with their files. Not for work that starts by
    /// itself: a problem they may not have seen yet must stay.
    pub fn file_action_starts(&mut self, cx: &mut Context<Self>) {
        self.footer.end(Cause::NotOpened);
        self.footer.start(Cause::FileAction);
        cx.notify();
    }

    /// What the message about `cause` said is over.
    pub fn end_message(&mut self, cause: Cause, cx: &mut Context<Self>) {
        if self.footer.end(cause) {
            cx.notify();
        }
    }

    /// The footer has said so since the start, but maybe under a newer problem.
    pub fn show_no_data_folder(&mut self, cx: &mut Context<Self>) {
        self.footer.show_again(Cause::DataFolder);
        cx.notify();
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
            let is_index_busy = result.as_ref().is_err_and(is_busy);
            // `Err` here means the window was closed; nothing left to update.
            let _ = this.update(cx, |library, cx| match result {
                // An index run finished while this read was slow: its list is newer.
                _ if !library.generation.is_current(tag) => {}
                Ok(rows) => library.set_rows(rows, false, cx),
                Err(err) => library.show(list_not_read(&err), cx),
            });
            if is_index_busy {
                cx.background_executor().timer(READ_AGAIN).await;
                let _ = this.update(cx, |library, cx| {
                    if library.generation.is_current(tag) {
                        library.load_rows(cx);
                    }
                });
            }
        });
    }

    fn set_rows(&mut self, rows: Vec<Row>, keep_scroll: bool, cx: &mut Context<Self>) {
        self.footer.end(Cause::ListRead);
        if rows.iter().all(|row| row.type_id.is_some()) {
            self.footer.end(Cause::Labelling);
        }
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

    /// As if this run were going on, or none. No real one: that would go on to labelling, which
    /// reads the user's API key.
    #[cfg(test)]
    pub fn pretend_job(&mut self, job: Option<IndexJob>, cx: &mut Context<Self>) {
        self.job = job.map(Arc::new);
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
                    let message = no_folder_window(&format!("{err:#}"));
                    let _ = this.update(cx, |library, cx| library.show(message, cx));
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
        if self.paths.is_none() {
            return self.show_no_data_folder(cx);
        }
        self.footer.start(Cause::FolderList);
        let first = self.settings.folders.is_empty();
        // The first step waits for a folder whose files it can read; later the footer counts
        // what can't be read.
        let new = canonical_folders(chosen).and_then(|new| match first {
            true => readable_folders(new),
            false => Ok(new),
        });
        let new = match new {
            Ok(new) => new,
            Err(err) => {
                return self.show(folder_not_added(&err), cx);
            }
        };
        let plan = plan_add(&self.settings.folders, &new);
        if plan.added.is_empty() {
            // Nothing new to index: re-running would change nothing the user can see.
            if let Some(message) = FooterMessage::join(skipped_messages(&plan.skipped)) {
                self.show(message, cx);
            }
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
    pub fn remove_folder(&mut self, folder: PathBuf, cx: &mut Context<Self>) {
        if self.job.is_some() {
            return;
        }
        let folders = without(&self.settings.folders, &folder);
        self.start_index(folders, Change::Removed, cx);
    }

    /// Back from the name step: the folder leaves the list at once, so quitting now can't bring
    /// it back. Its rows leave the index at the next look at the folders.
    pub fn take_back_folders(&mut self, cx: &mut Context<Self>) {
        self.settings.folders.clear();
        self.settings.onboarding = false;
        self.save_settings();
        for cause in [
            Cause::FolderList,
            Cause::FoldersRead,
            Cause::UnreadableItems,
        ] {
            self.footer.end(cause);
        }
        cx.notify();
    }

    /// Re-indexes `folders` (the whole new list) on a background thread. The list is saved
    /// only if the run finishes.
    fn start_index(&mut self, folders: Vec<PathBuf>, change: Change, cx: &mut Context<Self>) {
        let Some(paths) = &self.paths else { return };
        let job = Arc::new(IndexJob::default());
        self.job = Some(job.clone());
        self.footer.start(Cause::FolderList);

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
    /// checked that nothing else uses the index. The footer stays as it is.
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
            Ok((IndexOutcome::Finished { rows, unreadable }, new_files)) => {
                self.footer.end(Cause::FoldersRead);
                self.footer.end(Cause::ListRead);
                if unreadable == 0 {
                    self.footer.end(Cause::UnreadableItems);
                }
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
            Ok((IndexOutcome::Cancelled, _)) => self.footer.add(sync_stopped()),
            // The user started nothing, so there is nothing for them to try again.
            Err(err) if is_busy(&err) => cx.emit(LibraryEvent::SyncBusy),
            Err(err) => self.footer.add(folders_failure(&err)),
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
                self.footer.end(Cause::FoldersRead);
                self.footer.end(Cause::UnreadableItems);
                if unreadable > 0 {
                    self.footer.add(unreadable_message(unreadable));
                }
                let messages = match change {
                    Change::Added { added, skipped } => {
                        let mut messages = added_messages(&added, &rows);
                        messages.extend(skipped_messages(&skipped));
                        messages
                    }
                    // The folder leaving the list says enough; no status line for it.
                    Change::Removed => Vec::new(),
                };
                if let Some(message) = FooterMessage::join(messages) {
                    self.footer.add(message);
                }
                // The first folder: the name is asked next, unless it is known.
                if self.settings.folders.is_empty() && !folders.is_empty() {
                    self.settings.onboarding = self.settings.owner_name.trim().is_empty();
                }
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
                self.footer.add(index_stopped());
            }
            Err(err) => self.footer.add(folder_list_not_changed(&change, &err)),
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
            Err(err) => return self.show(labelling_not_ready(&err), cx),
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
            Ok(ClassifyOutcome::Finished { rows, problem }) => (rows, problem),
            Ok(ClassifyOutcome::Stopped { rows, left }) => (rows, Some(stopped_message(left))),
            Err(err) => return self.show(labelling_failure(&err), cx),
        };
        self.generation.next();
        // Labels add no lines, and a run after a change on disk was not asked for.
        self.set_rows(rows, true, cx);
        if let Some(message) = message {
            self.footer.add(message);
        }
    }

    /// Called after Settings saves a key, just before labelling starts.
    pub fn key_saved(&mut self, cx: &mut Context<Self>) {
        self.footer.end(Cause::Labelling);
        let full = "API key saved in the Keychain";
        self.show(
            FooterMessage::done(Cause::Settings, "API key saved", full),
            cx,
        );
    }

    pub fn cancel_index(&mut self, cx: &mut Context<Self>) {
        if let Some(job) = &self.job {
            job.request_stop();
            cx.notify();
        }
    }

    /// The old model's labelling problem says nothing about the new one, so it goes.
    pub fn save_model(&mut self, model: ModelChoice, cx: &mut Context<Self>) {
        self.footer.end(Cause::Labelling);
        self.settings.model = ModelSetting::Chosen(model);
        self.save_settings();
        cx.notify();
    }

    /// "Agree and send my documents", with a key stored: the yes of the first-run notice and the
    /// hosted model, saved together.
    pub fn agree_to_cloud(&mut self, cx: &mut Context<Self>) {
        self.settings.provider_notice_acknowledged = true;
        self.save_model(ModelChoice::Hosted, cx);
    }

    /// "Not now" in the AI step.
    pub fn choose_later(&mut self, cx: &mut Context<Self>) {
        self.settings.model = ModelSetting::Later;
        self.save_settings();
        cx.notify();
    }

    /// The name step is done. Without a name the chat asks for it later.
    pub fn finish_name_step(&mut self, name: String, cx: &mut Context<Self>) {
        self.settings.owner_name = name;
        self.settings.onboarding = false;
        self.save_settings();
        cx.notify();
    }

    /// Back from the AI step.
    pub fn back_to_name(&mut self, cx: &mut Context<Self>) {
        self.settings.onboarding = true;
        self.save_settings();
        cx.notify();
    }

    /// Used by Settings and by the name prompt in the chat, so both change one setting.
    pub fn save_owner(&mut self, name: String, cx: &mut Context<Self>) {
        self.set_owner(name);
        cx.notify();
    }

    fn set_owner(&mut self, name: String) {
        self.settings.owner_name = name;
        if self.save_settings() {
            let saved = "Settings saved";
            self.footer
                .add(FooterMessage::done(Cause::Settings, saved, saved));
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
            Ok(()) => {
                self.footer.end(Cause::Settings);
                true
            }
            Err(err) => {
                self.footer.add(settings_not_saved(&err));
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
        let Some(model) = self.settings.chosen_model() else {
            return Err(NotReady::NeedsAi);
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
            model,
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

pub const NO_DATA_FOLDER: &str = "The app's data folder can't be opened; restart the app";

fn no_data_folder(err: &anyhow::Error) -> FooterMessage {
    let full = format!("{NO_DATA_FOLDER}. The reason: {err:#}");
    FooterMessage::problem(Cause::DataFolder, NO_DATA_FOLDER, full)
}

/// The added folders could not be compared with the index, or read.
pub fn folders_failure(err: &anyhow::Error) -> FooterMessage {
    let what = "Your folders can't be read";
    failure(Cause::FoldersRead, what, "restart the app", err)
}

fn folder_list_not_changed(change: &Change, err: &anyhow::Error) -> FooterMessage {
    let what = match change {
        Change::Added { .. } => "Folder not added",
        Change::Removed => "Folder not removed",
    };
    let next = "something went wrong; try again";
    failure(Cause::FolderList, what, next, err)
}

fn list_not_read(err: &anyhow::Error) -> FooterMessage {
    if is_busy(err) {
        // It is read again by itself, so the user has nothing to do but wait.
        return FooterMessage::problem(
            Cause::ListRead,
            "The file list updates once another copy of the app is done",
            "Another copy of the app or docpack is using the index. The file list updates by \
             itself once it is done.",
        );
    }
    let what = "The file list can't be read";
    failure(Cause::ListRead, what, "restart the app", err)
}

fn settings_not_read(err: &anyhow::Error) -> FooterMessage {
    FooterMessage::problem(
        Cause::Settings,
        "Your settings can't be read. Point here to see the file.",
        format!(
            "Your settings can't be read, so your folders and your name are missing. Choose your \
             folders again, or correct the file and restart the app. The reason: {err:#}"
        ),
    )
}

fn settings_not_saved(err: &anyhow::Error) -> FooterMessage {
    FooterMessage::problem(
        Cause::Settings,
        "Settings not saved. Point here to see why.",
        format!(
            "Settings not saved, so they will be lost when you quit. Check that the disk is not \
             full, then try again. The reason: {err:#}"
        ),
    )
}

fn no_folder_window(err: &str) -> FooterMessage {
    let short = "The folder window can't be opened; try again";
    let full = format!("The folder window can't be opened. Try again (⌘O). The reason: {err}");
    FooterMessage::problem(Cause::FolderList, short, full)
}

fn folder_not_added(err: &anyhow::Error) -> FooterMessage {
    let next = "check in Finder that it opens";
    failure(Cause::FolderList, "Folder not added", next, err)
}

fn sync_stopped() -> FooterMessage {
    FooterMessage::done(
        Cause::FoldersRead,
        "Stopped; the list may be out of date",
        "You stopped the reading; the list may not match your folders.",
    )
}

fn index_stopped() -> FooterMessage {
    FooterMessage::done(
        Cause::FolderList,
        "Stopped; nothing changed",
        "You stopped the reading; your list of folders is as it was.",
    )
}

fn unreadable_message(count: usize) -> FooterMessage {
    let items = if count == 1 { "item" } else { "items" };
    FooterMessage::problem(
        Cause::UnreadableItems,
        format!("{count} {items} can't be read; check your folders in Finder"),
        format!("{count} {items} in your folders could not be read; check them in Finder"),
    )
}

/// After a cancel or a "Don't send": what is left is labelled on the next message.
fn stopped_message(left: usize) -> FooterMessage {
    let has = if left == 1 { "has" } else { "have" };
    let files = count_text(left);
    FooterMessage::done(
        Cause::Labelling,
        format!("Labelling stopped; {files} {has} no type"),
        format!(
            "Labelling stopped; {files} {has} no type yet. Send a message in the chat to label \
             them."
        ),
    )
}

/// `full` says what to do; the footer points to it.
fn not_labelled(full: String) -> FooterMessage {
    let short = "Files not labelled. Point here to see why.";
    FooterMessage::problem(Cause::Labelling, short, full)
}

/// The chat could not be set up, so labelling can't start.
fn labelling_not_ready(why: &str) -> FooterMessage {
    not_labelled(format!(
        "Files not labelled. Restart the app, then send a message in the chat to try again. The \
         reason: {why}"
    ))
}

/// A failed labelling run. A key problem says what to do; other errors are on hover.
fn labelling_failure(err: &anyhow::Error) -> FooterMessage {
    let Some(short) = key_problem_text(err) else {
        return not_labelled(format!(
            "Files not labelled. Send a message in the chat to try again. The reason: {err:#}"
        ));
    };
    let full = format!(
        "Files not labelled. {short}. Send a message in the chat to try again. The reason: {err:#}"
    );
    FooterMessage::problem(Cause::Labelling, short, full)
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
    use crate::footer::assert_short;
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
            footer: Footer::default(),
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
            let status = library.footer.hover();
            assert!(library.footer.text().contains("hidden file"));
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

    fn ready_settings() -> Settings {
        Settings {
            folders: vec![PathBuf::from("/docs")],
            owner_name: "Alex Example".into(),
            model: ModelSetting::Chosen(ModelChoice::Hosted),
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
        let message = labelling_failure(&err);
        assert_eq!(
            message.short,
            "Couldn't read the API key; check it in Settings"
        );
        assert!(message.full.contains("-25293"));

        let denied = anyhow::Error::new(KeyError::AccessDenied).context("reading the API key");
        let message = labelling_failure(&denied);
        assert!(
            message
                .short
                .starts_with("macOS didn't allow access to the key"),
            "{message:?}"
        );
        assert_short(&message);

        let other = labelling_failure(&anyhow::anyhow!("disk full"));
        assert_eq!(other.short, "Files not labelled. Point here to see why.");
        assert!(other.full.ends_with("The reason: disk full"));
    }

    #[gpui_kit::test]
    fn a_saved_key_clears_the_old_problem_and_a_new_one_shows(cx: &mut gpui_kit::TestAppContext) {
        let library = cx.new(|_| library(ready_settings()));
        library.update(cx, |library, cx| {
            library.show(labelling_failure(&KeyError::Empty.into()), cx);
            library.key_saved(cx);
            assert_eq!(library.footer.text(), "API key saved");
            let wrong_key = anyhow::anyhow!("provider returned 401 Unauthorized");
            library.show(labelling_failure(&wrong_key), cx);
            assert!(library.footer.text().starts_with("Files not labelled"));
            assert!(library.footer.hover().contains("401 Unauthorized"));
        });
    }

    #[gpui_kit::test]
    fn saving_a_name_or_a_key_never_hides_a_file_problem(cx: &mut gpui_kit::TestAppContext) {
        let dir = tempfile::TempDir::new().unwrap();
        let library = cx.new(|cx| Library::new(Ok(dir.path().to_path_buf()), cx));
        library.update(cx, |library, cx| {
            let not_copied = FooterMessage::problem(Cause::FileAction, "Not copied", "a.pdf");
            library.show(not_copied, cx);
            library.show(settings_not_saved(&anyhow::anyhow!("disk full")), cx);
            library.save_owner("Sam Sample".into(), cx);
            assert_eq!(library.footer.text(), "Not copied");
            assert!(!library.footer.hover().contains("disk full"));
            library.key_saved(cx);
            assert_eq!(library.footer.text(), "Not copied");
        });
    }

    #[gpui_kit::test]
    fn labelling_that_worked_says_nothing_and_hides_nothing(cx: &mut gpui_kit::TestAppContext) {
        let library = cx.new(|_| library(ready_settings()));
        let finished = |problem| {
            Ok(ClassifyOutcome::Finished {
                rows: Vec::new(),
                problem,
            })
        };
        library.update(cx, |library, cx| {
            library.classify_finished(finished(None), cx);
            assert_eq!(library.footer.text(), "");

            let copied = FooterMessage::done(Cause::FileAction, "Copied to visa", "Copied a");
            library.show(copied, cx);
            library.classify_finished(finished(None), cx);
            assert_eq!(library.footer.text(), "Copied to visa");

            let failed = FooterMessage::problem(Cause::Labelling, "1 file not labelled", "why");
            library.classify_finished(finished(Some(failed)), cx);
            assert_eq!(library.footer.text(), "1 file not labelled");
        });
    }

    fn index_busy() -> anyhow::Error {
        let code = rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY);
        let busy = rusqlite::Error::SqliteFailure(code, None);
        doc_packer_core::db::DbError::Sqlite(busy).into()
    }

    /// A library over a real folder with `a.pdf` and `b.pdf`, both read and not labelled.
    fn two_files(
        cx: &mut gpui_kit::TestAppContext,
    ) -> (tempfile::TempDir, gpui_kit::Entity<Library>) {
        let dir = tempfile::TempDir::new().unwrap();
        let app_data = dir.path().canonicalize().unwrap();
        let docs = app_data.join("docs");
        std::fs::create_dir(&docs).unwrap();
        for name in ["a.pdf", "b.pdf"] {
            std::fs::write(docs.join(name), name).unwrap();
        }
        let settings = Settings {
            folders: vec![docs],
            ..ready_settings()
        };
        settings.save(&settings::settings_path(&app_data)).unwrap();
        let library = cx.new(|cx| Library::new(Ok(app_data), cx));
        library.update(cx, |library, cx| library.start_sync(cx));
        cx.run_until_parked();
        library.read_with(cx, |library, _| assert_eq!(library.rows.len(), 2));
        (dir, library)
    }

    #[gpui_kit::test]
    fn a_labelling_problem_goes_once_every_file_has_a_label(cx: &mut gpui_kit::TestAppContext) {
        let (dir, library) = two_files(cx);
        let denied = labelling_failure(&KeyError::AccessDenied.into());
        library.update(cx, |library, cx| library.show(denied.clone(), cx));
        // What a chat message does: it labels the files, then the list is read again.
        let db = doc_packer_core::db::IndexDb::open(&settings::db_path(dir.path())).unwrap();
        let files = db.files().unwrap();
        for (file, text) in files.iter().zip([denied.short.as_str(), ""]) {
            db.store_classification(&file.hash, &a_label()).unwrap();
            library.update(cx, |library, cx| library.load_rows(cx));
            cx.run_until_parked();
            library.read_with(cx, |library, _| assert_eq!(library.footer.text(), text));
        }
    }

    fn a_label() -> doc_packer_core::classify::Classification {
        doc_packer_core::classify::Classification {
            fields: doc_packer_core::types::DocumentFields {
                doc_type: doc_packer_core::types::DocType::Passport,
                confidence: 0.9,
                person_name: None,
                issue_date: None,
                expiry_date: None,
                period_start: None,
                period_end: None,
                issuer: None,
                evidence: None,
            },
            fallback_level: 0,
            model: "m".into(),
            prompt_version: None,
            by_hand: false,
        }
    }

    #[gpui_kit::test]
    fn a_folder_problem_goes_once_the_folders_can_be_read(cx: &mut gpui_kit::TestAppContext) {
        let (_dir, library) = two_files(cx);
        library.update(cx, |library, cx| {
            library.sync_finished(Err(anyhow::anyhow!("disk error")), cx);
            assert!(
                library
                    .footer
                    .text()
                    .starts_with("Your folders can't be read")
            );
            library.start_sync(cx);
        });
        cx.run_until_parked();
        library.read_with(cx, |library, _| assert_eq!(library.footer.text(), ""));
    }

    #[gpui_kit::test]
    fn a_folder_change_that_failed_says_so_and_not_that_folders_cannot_be_read(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let (_dir, library) = two_files(cx);
        let added = Change::Added {
            added: Vec::new(),
            skipped: Vec::new(),
        };
        for (change, start) in [
            (added, "Folder not added: "),
            (Change::Removed, "Folder not removed: "),
        ] {
            library.update(cx, |library, cx| {
                library.footer.start(Cause::FolderList);
                let failed = Err(anyhow::anyhow!("raw"));
                library.index_finished(failed, Vec::new(), change, cx);
                library.start_sync(cx);
            });
            cx.run_until_parked();
            library.read_with(cx, |library, _| {
                let shown = library.footer.text();
                assert!(shown.starts_with(start), "{shown}");
            });
        }
    }

    #[gpui_kit::test]
    fn an_index_in_use_elsewhere_is_waited_for(cx: &mut gpui_kit::TestAppContext) {
        let (dir, library) = two_files(cx);
        let syncs_to_repeat = Rc::new(std::cell::Cell::new(0));
        let count = syncs_to_repeat.clone();
        let _events = cx.update(|cx| {
            cx.subscribe(&library, move |_, event, _| {
                if let LibraryEvent::SyncBusy = event {
                    count.set(count.get() + 1);
                }
            })
        });
        let other_app = rusqlite::Connection::open(settings::db_path(dir.path())).unwrap();
        other_app.execute_batch("BEGIN EXCLUSIVE").unwrap();
        library.update(cx, |library, cx| {
            library.start_sync(cx);
            library.load_rows(cx);
        });
        cx.run_until_parked();
        assert_eq!(syncs_to_repeat.get(), 1);
        library.read_with(cx, |library, _| {
            let shown = library.footer.text();
            assert!(shown.starts_with("The file list updates once"), "{shown}");
            assert!(
                !library
                    .footer
                    .hover()
                    .contains("Your folders can't be read")
            );
        });

        other_app.execute_batch("ROLLBACK").unwrap();
        cx.executor().advance_clock(READ_AGAIN);
        cx.run_until_parked();
        library.read_with(cx, |library, _| assert_eq!(library.footer.text(), ""));
    }

    #[gpui_kit::test]
    fn with_no_data_folder_adding_a_folder_says_so(cx: &mut gpui_kit::TestAppContext) {
        let dir = tempfile::TempDir::new().unwrap();
        let library = cx.new(|cx| Library::new(Err(anyhow::anyhow!("no home")), cx));
        library.update(cx, |library, cx| {
            library.add_chosen(&[dir.path().to_path_buf()], cx);
            assert_eq!(library.footer.text(), NO_DATA_FOLDER);
        });
    }

    #[test]
    fn a_problem_says_on_hover_what_to_do_next() {
        let raw = anyhow::anyhow!("raw");
        for (message, next) in [
            (settings_not_saved(&raw), "try again"),
            (settings_not_read(&raw), "Choose your folders again"),
            (labelling_not_ready("raw"), "send a message in the chat"),
            (labelling_failure(&raw), "Send a message in the chat"),
            (folder_not_added(&raw), "check in Finder"),
            (no_folder_window("raw"), "Try again"),
            (list_not_read(&raw), "restart the app"),
            (no_data_folder(&raw), "restart the app"),
            (folders_failure(&raw), "restart the app"),
        ] {
            assert!(message.full.contains(next), "{message:?}");
            assert!(message.full.contains("raw"), "{message:?}");
        }
    }

    #[test]
    fn every_message_here_reads_at_a_glance() {
        let raw = anyhow::anyhow!("a long raw error {}", "x".repeat(200));
        for message in [
            no_data_folder(&raw),
            folders_failure(&raw),
            list_not_read(&raw),
            list_not_read(&index_busy()),
            folder_list_not_changed(&Change::Removed, &raw),
            folder_list_not_changed(&Change::Removed, &index_busy()),
            settings_not_read(&raw),
            settings_not_saved(&raw),
            no_folder_window("raw"),
            folder_not_added(&raw),
            sync_stopped(),
            index_stopped(),
            unreadable_message(1),
            unreadable_message(1234),
            stopped_message(1),
            stopped_message(1234),
            labelling_not_ready("raw"),
            labelling_failure(&raw),
            labelling_failure(&KeyError::Empty.into()),
        ] {
            assert_short(&message);
        }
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

        for model in [ModelSetting::NotChosen, ModelSetting::Later] {
            let no_ai = library(Settings {
                owner_name: String::new(),
                model,
                provider_notice_acknowledged: true,
                ..ready_settings()
            });
            // Before the name, as the name is of no use without an AI.
            assert_eq!(no_ai.run_settings().unwrap_err(), NotReady::NeedsAi);
            assert!(no_ai.classify_settings().is_none());
        }

        let ready = library(ready_settings()).run_settings().unwrap();
        assert_eq!(ready.db_path, PathBuf::from("/data/index.sqlite"));
        assert_eq!(ready.owner.name, "Alex Example");
    }

    /// The runs ask before sending only if this says so.
    #[test]
    fn the_runs_get_the_saved_yes_or_no() {
        for agreed in [true, false] {
            let library = library(Settings {
                provider_notice_acknowledged: agreed,
                ..ready_settings()
            });
            assert_eq!(library.classify_settings().unwrap().2, agreed);
            assert_eq!(library.run_settings().unwrap().notice_acknowledged, agreed);
        }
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
