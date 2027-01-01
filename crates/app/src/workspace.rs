//! The window's root view: the file list, then the preview and the chat (or Settings) when open.
//! The index and the agent write one database, so the checks spanning both live here.

use std::path::{Path, PathBuf};
use std::time::Instant;

use async_channel::Sender;
use gpui_kit::{AppContext as _, Context, Entity, Subscription, Task, Window};
use notify::RecommendedWatcher;

use crate::agent_panel::file_ops::PlanOutput;
use crate::agent_panel::{AgentPanel, PanelEvent};
use crate::file_list::{FileList, FileListEvent};
use crate::follow::Follower;
use crate::footer::{Cause, FooterMessage};
use crate::indexer::FilesToLabel;
use crate::keymap::{OpenInQuickLook, is_key_repeat};
use crate::library::{Library, LibraryEvent, NotReady};
use crate::pipeline::Message;
use crate::preview::{Preview, PreviewEvent};
use crate::settings::ModelChoice;
use crate::settings_view::{SettingsEvent, SettingsView};
use crate::theme::{Appearance, tokens};
use crate::user_actions::{FileAction, WaitingDrops};
use crate::watch;

mod columns;
mod disk;
mod labelling_bar;
mod onboarding;
mod unsaved_form;
mod view;
mod window_size;

use columns::{Columns, Mode};
use onboarding::Onboarding;
use unsaved_form::{Leave, Unsaved};
use window_size::Widened;

/// The user moved, renamed or deleted it after the answer.
const FILE_GONE: &str = "This file was moved, renamed or deleted; ask again in the chat";

/// Which of the Plan card's file actions was asked for.
enum FileOp {
    Save(PlanOutput),
    /// `None`: this session's last apply or export (⌘Z). `Some`: an undo the agent proposed.
    Undo(Option<i64>),
}

pub struct Workspace {
    library: Entity<Library>,
    file_list: Entity<FileList>,
    preview: Entity<Preview>,
    /// The width the user gave the preview column; kept while it is closed, until they quit.
    preview_width: f32,
    /// Set while the third column keeps the window wider than it was.
    widened: Option<Widened>,
    panel: Entity<AgentPanel>,
    /// Stays as it is while Settings has the chat's place.
    chat_open: bool,
    /// A run ended, and the chat has not been on screen since.
    answer_unseen: bool,
    settings: Entity<SettingsView>,
    settings_open: bool,
    onboarding: Onboarding,
    /// When `main` started; taken once to report the time to the first frame.
    started: Option<Instant>,
    follower: Follower,
    waiting_drops: WaitingDrops,
    unsaved: Unsaved,
    /// Wakes the follower; the watcher holds a copy.
    changed: Sender<()>,
    /// `None` until the first one is up, and with no folders added.
    watcher: Option<RecommendedWatcher>,
    // GPUI cancels a task when it is dropped, so running tasks are kept here.
    _follow: Task<()>,
    _watch: Task<()>,
    _check: Task<()>,
    _window_settles: Task<()>,
    _subscriptions: Vec<Subscription>,
}

fn files_busy() -> FooterMessage {
    FooterMessage::busy(
        "Busy with your files; try again in a moment",
        "The app is reading or labelling your files. Try again when it's done.",
    )
}

fn copy_busy() -> FooterMessage {
    FooterMessage::busy(
        "Still copying; try again in a moment",
        "The app is still copying files. Try again when it's done.",
    )
}

fn action_busy() -> FooterMessage {
    FooterMessage::busy(
        "Busy with your files; try again in a moment",
        "The app is still working on your last change to a file. Try again when it's done.",
    )
}

fn chat_busy() -> FooterMessage {
    FooterMessage::busy(
        "The chat is busy; try again when it's done",
        "The chat is still working on your message, or on Apply, Export or Undo. Try again when it's done.",
    )
}

impl Workspace {
    pub fn new(
        started: Instant,
        library: Entity<Library>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let panel = cx.new(|cx| AgentPanel::new(window, cx));
        Self::with_panel(started, library, panel, window, cx)
    }

    fn with_panel(
        started: Instant,
        library: Entity<Library>,
        panel: Entity<AgentPanel>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let saved = library.read(cx).settings();
        let first_step = saved.onboarding_step();
        let saved_name = saved.owner_name.clone();
        let appearance = cx
            .global::<Appearance>()
            .with_saved(saved.background_colour, saved.background_grain);
        cx.set_global(appearance);
        let file_list = cx.new(|cx| FileList::new(library.clone(), window, cx));
        let preview = cx.new(|cx| Preview::new(window, cx));
        let settings = cx.new(|cx| SettingsView::new(library.clone(), window, cx));
        let subscriptions = vec![
            cx.subscribe_in(&panel, window, Self::on_panel_event),
            cx.subscribe_in(&library, window, Self::on_library_event),
            cx.subscribe_in(&file_list, window, Self::on_file_list_event),
            cx.subscribe_in(&settings, window, Self::on_settings_event),
            cx.subscribe_in(&preview, window, Self::on_preview_event),
            // The status lines show the library, the list's counts and the panel's meter.
            cx.observe_in(&library, window, |workspace, _, window, cx| {
                // A folder's classify run may be waiting for the panel's first-run notice.
                workspace
                    .panel
                    .update(cx, |panel, cx| panel.redraw_notice(cx));
                workspace.follow_onboarding(window, cx);
                workspace.label_after_onboarding(cx);
                workspace.uncover_notice(window, cx);
                workspace.check_waiting_drops(window, cx);
                workspace.end_busy(cx);
                cx.notify()
            }),
            cx.observe_in(&file_list, window, |workspace, _, window, cx| {
                workspace.follow_list(window, cx);
                cx.notify()
            }),
            cx.observe_in(&panel, window, |workspace, _, window, cx| {
                workspace.uncover_notice(window, cx);
                workspace.check_waiting_drops(window, cx);
                workspace.end_busy(cx);
                cx.notify()
            }),
            cx.observe_window_bounds(window, |workspace, _, cx| workspace.window_changed(cx)),
            // What had the keyboard is gone, such as the bar's button when a photo comes next.
            // With nothing focused no key would work.
            cx.on_focus_lost(window, |workspace, window, cx| {
                workspace.focus_main(window, cx)
            }),
            cx.observe_window_activation(window, |workspace, window, cx| {
                if window.is_window_active() {
                    workspace.watch_folders(cx);
                }
            }),
        ];
        let onboarding = Onboarding::new(first_step, saved_name, window, cx);
        let (changed, on_change) = watch::signal();
        // Closed at start, unless it has to say why no message can run.
        let chat_open = panel.read(cx).has_setup_error();
        let mut workspace = Self {
            library,
            file_list,
            preview,
            preview_width: tokens().layout.preview_width,
            widened: None,
            panel,
            chat_open,
            answer_unseen: false,
            settings,
            settings_open: false,
            onboarding,
            started: Some(started),
            follower: Follower::default(),
            waiting_drops: WaitingDrops::default(),
            unsaved: Unsaved::default(),
            changed,
            watcher: None,
            _follow: Self::follow_disk(on_change, cx),
            _watch: Task::ready(()),
            _check: Task::ready(()),
            _window_settles: Task::ready(()),
            _subscriptions: subscriptions,
        };
        // With nothing focused the menu bar finds no handler and greys every item out.
        workspace.focus_main(window, cx);
        workspace.watch_folders(cx);
        Self::guard_unsaved_form(window, cx);
        workspace
    }

    fn on_panel_event(
        &mut self,
        panel: &Entity<AgentPanel>,
        event: &PanelEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            PanelEvent::RunRequested(message) => {
                self.request_run(panel, message.clone(), window, cx)
            }
            PanelEvent::OwnerNamed(name) => {
                let name = name.clone();
                self.library
                    .update(cx, |library, cx| library.save_owner(name, cx));
            }
            // The run classified files: show their types in the list.
            PanelEvent::RunFinished => {
                self.answer_unseen = true;
                self.library.update(cx, |library, cx| library.load_rows(cx));
                // It may have indexed new files that need a yes first: let the footer ask.
                let _ = self.changed.try_send(());
            }
            PanelEvent::NoticeAcknowledged => self
                .library
                .update(cx, |library, cx| library.acknowledge_notice(cx)),
            // Nothing may be sent, so a folder's classify run stops too.
            PanelEvent::NoticeRefused => self
                .library
                .update(cx, |library, cx| library.cancel_index(cx)),
            PanelEvent::ApplyRequested => {
                self.request_file_op(FileOp::Save(PlanOutput::Copies), cx)
            }
            PanelEvent::ExportRequested => {
                self.request_file_op(FileOp::Save(PlanOutput::OnePdf), cx)
            }
            PanelEvent::UndoRequested(operation) => {
                self.request_file_op(FileOp::Undo(*operation), cx)
            }
            PanelEvent::OpenFile(path) => self.open_from_chat(path, window, cx),
            PanelEvent::NeedsUser => self.chat_needs_user(window, cx),
        }
    }

    /// Starts `message` if the settings allow it; otherwise the chat says what is missing.
    fn request_run(
        &mut self,
        panel: &Entity<AgentPanel>,
        message: Message,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self.library.read(cx).run_settings() {
            Ok(settings) => {
                self.end_message(Cause::NotOpened, cx);
                let files = self.follower.within_limit();
                self.follower.ask_declined_again();
                panel.update(cx, |panel, cx| {
                    panel.start(message, settings, files, window, cx)
                })
            }
            Err(NotReady::Wait(text)) => panel.update(cx, |panel, cx| panel.show_notice(&text, cx)),
            Err(NotReady::Broken(text)) => {
                panel.update(cx, |panel, cx| panel.show_message(&text, cx))
            }
            // What they typed stays in the message box.
            Err(NotReady::NeedsAi) => self.choose_ai(window, cx),
            Err(NotReady::NeedsOwner) => panel.update(cx, |panel, cx| panel.ask_owner(message, cx)),
        }
    }

    /// After indexing, the new files are classified straight away, so a chat message
    /// never waits for them (spec §7, steps 1–3).
    fn on_library_event(
        &mut self,
        library: &Entity<Library>,
        event: &LibraryEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            LibraryEvent::Indexed { agreed } => {
                self.follower.agree(agreed.clone());
                self.classify_within_limit(library, cx);
                self.watch_folders(cx);
            }
            LibraryEvent::Synced { new_files } => self
                .follower
                .add_new_files(new_files.clone(), Instant::now()),
            LibraryEvent::SyncBusy => {
                let _ = self.changed.try_send(());
            }
            LibraryEvent::RowsChanged { moved, .. } => {
                let rows = library.read(cx).rows();
                self.preview
                    .update(cx, |preview, _| preview.files_moved(moved));
                self.stay_if_only_the_disk_changed(cx);
                self.preview.update(cx, |preview, cx| {
                    preview.keep_only(&rows);
                    preview.look_again(cx);
                });
            }
            LibraryEvent::FilledCopySaved { saved } => self.filled_copy_saved(*saved, window, cx),
        }
    }

    /// After a folder is added or removed and after a key is saved in Settings: labels what
    /// has no label yet, but not the new files the user has not said yes to.
    fn classify_within_limit(&mut self, library: &Entity<Library>, cx: &mut Context<Self>) {
        let files = self.follower.within_limit();
        self.classify_unlabelled(library, files, cx);
    }

    fn classify_unlabelled(
        &mut self,
        library: &Entity<Library>,
        files: FilesToLabel,
        cx: &mut Context<Self>,
    ) {
        // It would ask before sending, in the chat, which does not show yet.
        if self.onboarding_step(cx).is_some() {
            return;
        }
        let Some((app_dir, model, acknowledged)) = library.read(cx).classify_settings() else {
            return;
        };
        let run = self.panel.update(cx, |panel, _| {
            panel.classify_run(&app_dir, model, acknowledged, files)
        });
        library.update(cx, |library, cx| library.start_classify(run, cx));
    }

    /// A move, copy or rename the user asked for in the list (ADR 0009). Like Apply, it
    /// waits until nothing else writes the index.
    fn on_file_list_event(
        &mut self,
        _: &Entity<FileList>,
        event: &FileListEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let action = match event {
            FileListEvent::Act(action) => action,
            FileListEvent::AddToChat(files) => return self.add_to_chat(files, window, cx),
            FileListEvent::OpenPreview => return self.open_preview(window, cx),
        };
        if matches!(action, FileAction::CopyDropped { .. }) {
            // One that still runs or waits may fail, or just did: that must show too.
            if self.waiting_drops.is_empty() && !self.library.read(cx).is_acting() {
                self.file_action_starts(cx);
            }
            self.waiting_drops.add(action.clone());
            return self.run_next_drop(cx);
        }
        if self.index_busy(cx) {
            return;
        }
        self.file_action_starts(cx);
        let action = action.clone();
        self.library
            .update(cx, |library, cx| library.run_file_action(action, cx));
    }

    /// The columns' widths in the window as it is now.
    fn columns(&self, window: &Window, cx: &Context<Self>) -> Columns {
        let preview = self.preview.read(cx);
        let mode = if preview.is_expanded() {
            Mode::Expanded
        } else if preview.is_open() {
            Mode::Open
        } else {
            Mode::Closed
        };
        self.columns_as(mode, window)
    }

    fn columns_as(&self, mode: Mode, window: &Window) -> Columns {
        let width = f32::from(window.viewport_size().width);
        Columns::fit(
            width,
            mode,
            self.side_open(),
            self.preview_width,
            &tokens().layout,
        )
    }

    /// The right column shows: the chat, or Settings in its place.
    fn side_open(&self) -> bool {
        self.chat_open || self.settings_open
    }

    /// The chat is on screen, not behind Settings, an expanded preview or the onboarding.
    fn chat_shows(&self, cx: &Context<Self>) -> bool {
        self.chat_open
            && !self.settings_open
            && !self.preview.read(cx).is_expanded()
            && self.onboarding_step(cx).is_none()
    }

    fn has_unseen_answer(&self, cx: &Context<Self>) -> bool {
        self.answer_unseen && !self.chat_shows(cx) && self.panel.read(cx).has_answer()
    }

    /// Brings the chat on screen, whatever hides it.
    fn open_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.chat_shows(cx) {
            return;
        }
        self.leave_expanded(window, cx);
        // The keyboard stays where it is; if Settings had it, the list gets it.
        self.settings_open = false;
        self.chat_open = true;
        self.fit_window_to_columns(cx);
        cx.notify();
    }

    /// The chat opens by itself. Not while the user types in Settings, which would go with the
    /// text box: the chat then shows when Settings closes. Nor during the onboarding.
    fn chat_needs_user(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let types_in_settings = self.settings_open && self.settings.read(cx).is_typing(window, cx);
        if types_in_settings || self.onboarding_step(cx).is_some() {
            self.chat_open = true;
        } else {
            self.open_chat(window, cx);
        }
    }

    /// The top bar's chat button. Closing only hides the chat: what was said and a run stay.
    fn toggle_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.chat_shows(cx) {
            return self.focus_agent_input(window, cx);
        }
        // A run waits for the answer to the first-run notice, so that stays on screen.
        if self.panel.read(cx).notice_waiting() {
            return;
        }
        self.chat_open = false;
        self.fit_window_to_columns(cx);
        cx.notify();
    }

    /// The library or the chat changed, so the index may be free for a waiting drop. Deferred:
    /// a finished index run starts labelling first, and both write the index.
    fn check_waiting_drops(&self, window: &Window, cx: &mut Context<Self>) {
        if !self.waiting_drops.is_empty() {
            cx.defer_in(window, |workspace, _, cx| workspace.run_next_drop(cx));
        }
    }

    fn end_busy(&mut self, cx: &mut Context<Self>) {
        if !self.index_in_use(cx) {
            self.end_message(Cause::Busy, cx);
        }
    }

    fn run_next_drop(&mut self, cx: &mut Context<Self>) {
        let busy = self.index_in_use(cx);
        if let Some(action) = self.waiting_drops.next(busy) {
            self.library
                .update(cx, |library, cx| library.run_file_action(action, cx));
        }
        cx.notify();
    }

    fn open_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // A double-click while the column is open: it already follows the list, unless it stayed
        // on a form without asking, as after a drop.
        if self.preview.read(cx).is_open() {
            self.ask_again();
            return self.follow_list(window, cx);
        }
        let list = self.file_list.clone();
        let width = self.columns_as(Mode::Open, window).preview;
        self.preview.update(cx, |preview, cx| {
            preview.open(&list, width.unwrap_or_default(), window.scale_factor(), cx)
        });
        self.fit_window_to_columns(cx);
        cx.notify();
    }

    /// "Open" in the chat does what a double-click in the list does.
    fn open_from_chat(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        let shown = self
            .file_list
            .update(cx, |list, cx| list.show_file(path, window, cx));
        if !shown {
            let message = FooterMessage::problem(Cause::NotOpened, FILE_GONE, FILE_GONE);
            return self.show(message, cx);
        }
        self.ask_again();
        self.end_message(Cause::NotOpened, cx);
        self.file_list.update(cx, |list, cx| list.focus(window, cx));
        self.open_preview(window, cx);
    }

    /// ⤢: the document fills the window, or goes back to its column.
    fn toggle_expanded(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.leave_expanded(window, cx) {
            // The list and the chat are hidden now, so the keys are for the document.
            self.preview.update(cx, |preview, cx| {
                preview.set_expanded(true, cx);
                preview.focus(window, cx);
            });
            cx.notify();
        }
    }

    /// ↑/↓ outside the list: the preview follows the list's selection.
    fn select_file(&mut self, down: bool, cx: &mut Context<Self>) {
        self.file_list
            .update(cx, |list, cx| list.select_file_beside(down, cx));
    }

    /// True if the document filled the window until now. The list gets the keyboard, as a
    /// button in the preview may have had it, but not from a text box in the document.
    fn leave_expanded(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let expanded = self.preview.read(cx).is_expanded();
        if expanded {
            self.preview
                .update(cx, |preview, cx| preview.set_expanded(false, cx));
            if !self.preview.read(cx).is_typing(window, cx) {
                self.file_list.update(cx, |list, cx| list.focus(window, cx));
            }
            cx.notify();
        }
        expanded
    }

    /// The first-run notice waits for an answer in the chat.
    fn uncover_notice(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.panel.read(cx).notice_waiting() {
            self.chat_needs_user(window, cx);
        }
    }

    /// The keyboard stays where it is, as the user may be typing in the chat; only the
    /// preview's own goes back to the list.
    fn close_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_unsaved_form(cx) {
            return self.ask_about_form(Leave::Close, window, cx);
        }
        if self.preview.read(cx).has_keyboard(window, cx) {
            self.file_list.update(cx, |list, cx| list.focus(window, cx));
        }
        self.preview.update(cx, |preview, cx| preview.close(cx));
        self.fit_window_to_columns(cx);
        cx.notify();
    }

    /// Space. Holding it down counts once, or the window would jump between two widths.
    fn toggle_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if is_key_repeat() {
            return;
        }
        if self.preview.read(cx).is_open() {
            self.close_preview(window, cx);
        } else {
            self.open_preview(window, cx);
        }
    }

    /// Esc in the list or the preview: leaves a form's text box, closes the search box, then goes
    /// back from the whole window, then closes the column.
    /// With the column closed the key goes on, so it still shuts Settings.
    fn escape_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let closed_a_box = self.preview.update(cx, |preview, cx| {
            preview.close_box(window, cx) || preview.close_search(window, cx)
        });
        if closed_a_box || self.leave_expanded(window, cx) {
            return;
        }
        if self.preview.read(cx).is_open() {
            self.close_preview(window, cx);
        } else {
            cx.propagate();
        }
    }

    fn on_preview_event(
        &mut self,
        _: &Entity<Preview>,
        event: &PreviewEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            PreviewEvent::ToggleExpanded => self.toggle_expanded(window, cx),
            PreviewEvent::Close => self.close_preview(window, cx),
            PreviewEvent::OpenInQuickLook(path) => window.preview_file(path, &OpenInQuickLook),
            PreviewEvent::SaveFilled => self.save_filled_copy(None, window, cx),
        }
    }

    /// ⌘Z: undoes the newest of this session's last Apply and last move, rename or copy.
    /// Operation ids only grow, so the larger id is the newer one.
    fn undo(&mut self, cx: &mut Context<Self>) {
        let action = self.library.read(cx).last_action();
        let apply = self.panel.read(cx).last_apply();
        if newest_is_action(action, apply) {
            if self.index_busy(cx) {
                return;
            }
            self.library
                .update(cx, |library, cx| library.undo_last_action(cx));
        } else {
            self.request_file_op(FileOp::Undo(None), cx);
        }
    }

    /// True, with a status line saying why, while something else writes the index.
    fn index_busy(&mut self, cx: &mut Context<Self>) -> bool {
        self.library_busy(cx) || self.panel_busy(cx)
    }

    /// True, with a status line saying why, while the list's files are read or changed.
    fn library_busy(&mut self, cx: &mut Context<Self>) -> bool {
        let library = self.library.read(cx);
        let message = if library.is_indexing() {
            files_busy()
        } else if library.copying().is_some() {
            copy_busy()
        } else if library.is_acting() {
            action_busy()
        } else {
            return false;
        };
        self.show(message, cx);
        true
    }

    fn on_settings_event(
        &mut self,
        _: &Entity<SettingsView>,
        event: &SettingsEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            SettingsEvent::RemoveFolder(folder) => {
                if self.index_busy(cx) {
                    return;
                }
                let folder = folder.clone();
                self.library
                    .update(cx, |library, cx| library.remove_folder(folder, cx));
            }
            SettingsEvent::Close => self.close_settings(window, cx),
            SettingsEvent::ModelChosen(model) => self.choose_model(*model, cx),
            SettingsEvent::KeySaved => {
                // Drops the stale "No API key" line; the run's own result replaces this.
                self.library.update(cx, |library, cx| library.key_saved(cx));
                let library = self.library.clone();
                self.classify_within_limit(&library, cx);
            }
        }
    }

    /// Refused while anything runs, so no run changes its model half-way.
    fn choose_model(&mut self, model: ModelChoice, cx: &mut Context<Self>) {
        let before = self.library.read(cx).settings().chosen_model();
        if before == Some(model) || self.index_busy(cx) {
            return;
        }
        self.library
            .update(cx, |library, cx| library.save_model(model, cx));
        self.panel
            .update(cx, |panel, cx| panel.model_changed(model, cx));
        // Nothing leaves the Mac, so what has no label yet can get one now. The hosted model
        // waits for the user's next step.
        let label_now = model == ModelChoice::ThisMac;
        if before.is_none() {
            self.agree_to_every_file(label_now, cx);
        } else if !label_now {
            // The labelling may still wait for a look at the folders, for Qwen.
            self.onboarding.label_next = false;
        } else {
            let library = self.library.clone();
            self.classify_within_limit(&library, cx);
        }
    }

    /// ⌘O. The folder dialog opens only when no agent run uses the index.
    fn add_folder(&mut self, cx: &mut Context<Self>) {
        if self.index_busy(cx) {
            return;
        }
        self.library
            .update(cx, |library, cx| library.add_folder(cx));
    }

    /// ⌘↩ and ⌘Z: the panel does the work; this checks the index is free first, since an
    /// index run and an apply both write the same database.
    fn request_file_op(&mut self, op: FileOp, cx: &mut Context<Self>) {
        let Some(db) = self.library.read(cx).db_path() else {
            return self
                .library
                .update(cx, |library, cx| library.show_no_data_folder(cx));
        };
        if self.library_busy(cx) {
            return;
        }
        self.panel.update(cx, |panel, cx| match op {
            FileOp::Save(output) => panel.save_plan(output, db, cx),
            FileOp::Undo(operation) => panel.undo(db, operation, cx),
        });
    }

    /// True, with a status line saying why, while a chat message uses the index.
    fn panel_busy(&mut self, cx: &mut Context<Self>) -> bool {
        if self.panel.read(cx).is_busy() {
            self.show(chat_busy(), cx);
            return true;
        }
        false
    }

    fn show(&mut self, message: FooterMessage, cx: &mut Context<Self>) {
        self.library
            .update(cx, |library, cx| library.show(message, cx));
    }

    fn file_action_starts(&mut self, cx: &mut Context<Self>) {
        self.library
            .update(cx, |library, cx| library.file_action_starts(cx));
    }

    fn end_message(&mut self, cause: Cause, cx: &mut Context<Self>) {
        self.library
            .update(cx, |library, cx| library.end_message(cause, cx));
    }

    fn toggle_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Settings needs the chat's place. If it was open behind the document, it shows again.
        let was_expanded = self.leave_expanded(window, cx);
        if self.settings_open && !was_expanded {
            self.close_settings(window, cx);
        } else {
            self.settings_open = true;
            // The name may have been saved from the chat since Settings was made.
            // The key may have been stored or removed with `security` since.
            self.settings.update(cx, |settings, cx| {
                settings.reload_owner(window, cx);
                settings.check_key(cx);
            });
            self.fit_window_to_columns(cx);
            cx.notify();
        }
    }

    /// Closes Settings and hands the keyboard back to the list.
    fn close_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings_open {
            self.settings_open = false;
            self.file_list.update(cx, |list, cx| list.focus(window, cx));
            self.fit_window_to_columns(cx);
            cx.notify();
        }
    }

    /// Each file as its path inside its added folder, so two files with one name differ.
    fn add_to_chat(&mut self, files: &[PathBuf], window: &mut Window, cx: &mut Context<Self>) {
        let roots = &self.library.read(cx).settings().folders;
        let names: Vec<String> = files.iter().map(|file| chat_name(file, roots)).collect();
        self.open_chat(window, cx);
        self.panel
            .update(cx, |panel, cx| panel.add_files_to_input(&names, window, cx));
    }

    fn focus_agent_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_chat(window, cx);
        self.panel
            .update(cx, |panel, cx| panel.focus_input(window, cx));
    }
}

/// `file` relative to the added folder holding it (the deepest, if folders nest); just
/// the name if none does.
fn chat_name(file: &Path, roots: &[PathBuf]) -> String {
    let inside = roots
        .iter()
        .filter_map(|root| file.strip_prefix(root).ok())
        .min_by_key(|rest| rest.components().count());
    inside
        .or_else(|| file.file_name().map(Path::new))
        .map(|rest| rest.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Whether ⌘Z should undo the list's last action rather than the last Apply.
fn newest_is_action(action: Option<i64>, apply: Option<i64>) -> bool {
    match (action, apply) {
        (Some(action), Some(apply)) => action > apply,
        (Some(_), None) => true,
        (None, _) => false,
    }
}

#[cfg(test)]
mod drop_tests;
#[cfg(test)]
mod window_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chat_file_is_named_by_its_path_inside_its_added_folder() {
        let roots = [PathBuf::from("/docs"), PathBuf::from("/docs/jordan/visa")];
        assert_eq!(
            chat_name(Path::new("/docs/jordan/passport.pdf"), &roots),
            "jordan/passport.pdf"
        );
        assert_eq!(
            chat_name(Path::new("/docs/jordan/visa/evisa.pdf"), &roots),
            "evisa.pdf"
        );
        assert_eq!(
            chat_name(Path::new("/elsewhere/lease.pdf"), &roots),
            "lease.pdf"
        );
    }

    #[test]
    fn cmd_z_undoes_whichever_came_last() {
        assert!(newest_is_action(Some(5), Some(4)));
        assert!(!newest_is_action(Some(3), Some(4)));
        assert!(newest_is_action(Some(1), None));
        assert!(!newest_is_action(None, Some(4)));
        assert!(!newest_is_action(None, None));
    }
}
