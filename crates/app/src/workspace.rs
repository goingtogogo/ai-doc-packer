//! The window's root view: the file list on the left, the chat (or Settings) on the right.
//! The index and the agent write one database, so the checks spanning both live here.

use std::time::Instant;

use gpui_kit::{AppContext as _, Context, Entity, Subscription, Window};

use crate::agent_panel::{AgentPanel, PanelEvent};
use crate::file_list::FileList;
use crate::library::{Library, LibraryEvent};
use crate::settings_view::{SettingsEvent, SettingsView};

mod view;

/// Which of the Plan card's file actions was asked for.
enum FileOp {
    Apply,
    /// `None`: this session's last apply (⌘Z). `Some`: an undo the agent proposed.
    Undo(Option<i64>),
}

pub struct Workspace {
    library: Entity<Library>,
    file_list: Entity<FileList>,
    panel: Entity<AgentPanel>,
    settings: Entity<SettingsView>,
    settings_open: bool,
    /// When `main` started; taken once to report the time to the first frame.
    started: Option<Instant>,
    _subscriptions: Vec<Subscription>,
}

impl Workspace {
    pub fn new(started: Instant, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let library = cx.new(Library::new);
        let file_list = cx.new(|cx| FileList::new(library.clone(), window, cx));
        let panel = cx.new(|cx| AgentPanel::new(window, cx));
        let settings = cx.new(|cx| SettingsView::new(library.clone(), window, cx));
        let subscriptions = vec![
            cx.subscribe(&panel, Self::on_panel_event),
            cx.subscribe(&library, Self::on_library_event),
            cx.subscribe_in(&settings, window, Self::on_settings_event),
            // The status lines show the library, the list's counts and the panel's meter.
            cx.observe_in(&library, window, |workspace, _, window, cx| {
                // A folder's classify run may be waiting for the panel's first-run notice,
                // which Settings would hide.
                workspace
                    .panel
                    .update(cx, |panel, cx| panel.redraw_notice(cx));
                if workspace.panel.read(cx).notice_waiting() {
                    workspace.close_settings(window, cx);
                }
                cx.notify()
            }),
            cx.observe(&file_list, |_, _, cx| cx.notify()),
            cx.observe(&panel, |_, _, cx| cx.notify()),
        ];
        Self {
            library,
            file_list,
            panel,
            settings,
            settings_open: false,
            started: Some(started),
            _subscriptions: subscriptions,
        }
    }

    fn on_panel_event(
        &mut self,
        panel: Entity<AgentPanel>,
        event: &PanelEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            PanelEvent::RunRequested(message) => match self.library.read(cx).run_settings() {
                Ok(settings) => {
                    let message = message.clone();
                    panel.update(cx, |panel, cx| panel.start(message, settings, cx));
                }
                Err(message) => panel.update(cx, |panel, cx| panel.show_message(&message, cx)),
            },
            // The run classified files: show their types in the list.
            PanelEvent::RunFinished => self.library.update(cx, |library, cx| library.load_rows(cx)),
            PanelEvent::NoticeAcknowledged => self
                .library
                .update(cx, |library, cx| library.acknowledge_notice(cx)),
            // Nothing may be sent, so a folder's classify run stops too.
            PanelEvent::NoticeRefused => self
                .library
                .update(cx, |library, cx| library.cancel_index(cx)),
            PanelEvent::ApplyRequested => self.request_file_op(FileOp::Apply, cx),
            PanelEvent::UndoRequested(operation) => {
                self.request_file_op(FileOp::Undo(*operation), cx)
            }
        }
    }

    /// After indexing, the new files are classified straight away, so a chat message
    /// never waits for them (spec §7, steps 1–3).
    fn on_library_event(
        &mut self,
        library: Entity<Library>,
        event: &LibraryEvent,
        cx: &mut Context<Self>,
    ) {
        let LibraryEvent::Indexed = event else { return };
        let Some((app_dir, acknowledged)) = library.read(cx).classify_settings() else {
            return;
        };
        let run = self
            .panel
            .update(cx, |panel, _| panel.classify_run(&app_dir, acknowledged));
        library.update(cx, |library, cx| library.start_classify(run, cx));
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
                if self.library.read(cx).is_indexing() || self.panel_busy(cx) {
                    return;
                }
                let folder = folder.clone();
                self.library
                    .update(cx, |library, cx| library.remove_folder(folder, cx));
            }
            SettingsEvent::Close => self.close_settings(window, cx),
        }
    }

    /// ⌘O. The folder dialog opens only when no agent run uses the index.
    fn add_folder(&mut self, cx: &mut Context<Self>) {
        if self.library.read(cx).is_indexing() || self.panel_busy(cx) {
            return;
        }
        self.library
            .update(cx, |library, cx| library.add_folder(cx));
    }

    /// ⌘↩ and ⌘Z: the panel does the work; this checks the index is free first, since an
    /// index run and an apply both write the same database.
    fn request_file_op(&mut self, op: FileOp, cx: &mut Context<Self>) {
        let Some(db) = self.library.read(cx).db_path() else {
            return self.set_status("The app data folder is not available.", cx);
        };
        if self.library.read(cx).is_indexing() {
            return self.set_status("Wait for indexing to finish.", cx);
        }
        self.panel.update(cx, |panel, cx| match op {
            FileOp::Apply => panel.apply(db, cx),
            FileOp::Undo(operation) => panel.undo(db, operation, cx),
        });
    }

    /// True, with a status line saying why, while a chat message uses the index.
    fn panel_busy(&mut self, cx: &mut Context<Self>) -> bool {
        if self.panel.read(cx).is_busy() {
            self.set_status("Wait for the agent run, Apply or Undo to finish.", cx);
            return true;
        }
        false
    }

    fn set_status(&mut self, text: &str, cx: &mut Context<Self>) {
        self.library
            .update(cx, |library, cx| library.set_status(text, cx));
    }

    fn toggle_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings_open {
            self.close_settings(window, cx);
        } else {
            self.settings_open = true;
            cx.notify();
        }
    }

    /// Closes Settings and hands the keyboard back to the list.
    fn close_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings_open {
            self.settings_open = false;
            self.file_list.update(cx, |list, cx| list.focus(window, cx));
            cx.notify();
        }
    }

    fn focus_agent_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.settings_open = false;
        self.panel
            .update(cx, |panel, cx| panel.focus_input(window, cx));
        cx.notify();
    }
}
