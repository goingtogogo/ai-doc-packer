//! The desktop app (spec §6): the indexed file tree on the left, the agent chat on the
//! right, and a status bar with model, fallback use, cost and latency.

mod agent_panel;
mod apply_flow;
mod backend;
mod chat;
mod classify_step;
mod consent;
mod folder_actions;
mod folders;
mod indexer;
mod meter;
mod pipeline;
mod plan_card;
mod rows;
mod settings;
mod tree;
mod view;

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::{
    App, AppContext as _, Context, Entity, FocusHandle, KeyBinding, Pixels, ScrollStrategy,
    Subscription, Task, TaskExt as _, UniformListScrollHandle, Window, WindowOptions, px,
};

use agent_panel::{AgentPanel, PanelEvent, RunSettings};
use folders::AddedFolder;
use indexer::{IndexJob, read_rows};
use rows::{ListGeneration, Row, filter_rows, select_next};
use settings::Settings;
use tree::{KeyMove, Line, LineKind, OpenFolders, Tree};

/// Key context name: the ↑/↓ and `/` bindings only fire while the list has focus, so
/// typing `/` in a text box still types it.
const LIST_CONTEXT: &str = "FileList";
/// How often the progress line redraws while indexing.
const PROGRESS_TICK: Duration = Duration::from_millis(100);
/// Column widths shared by the header and every line, so the cells sit under their headers.
const TYPE_WIDTH: Pixels = px(128.0);
const DATE_WIDTH: Pixels = px(112.0);
const SIZE_WIDTH: Pixels = px(80.0);
/// The chat panel keeps one width, whatever it shows; the file list takes the rest.
const CHAT_WIDTH: Pixels = px(420.0);
/// One fixed height for every line, so a long name can never make a line taller.
const LINE_HEIGHT: Pixels = px(24.0);

gpui_kit::actions!(
    file_list,
    [
        SelectNext,
        SelectPrev,
        OpenFolder,
        CloseFolder,
        AddFolder,
        FocusFilter
    ]
);
gpui_kit::actions!(app, [ToggleSettings, CloseSettings]);
gpui_kit::actions!(agent_panel, [FocusAgentInput, ApplyPlan, UndoApply]);

/// Where the app keeps its files. `None` if the data folder could not be made; the list
/// then stays empty and the status line says why.
struct Paths {
    /// The app data folder; core's `provider.toml` lives here too.
    dir: PathBuf,
    settings: PathBuf,
    db: PathBuf,
}

/// The window's root view: the file list itself, plus the agent panel on the right.
struct FileList {
    paths: Option<Paths>,
    settings: Settings,
    home: Option<PathBuf>,
    // `Rc` so each render hands the list closure a cheap pointer, not a copy of every row.
    rows: Rc<[Row]>,
    /// The rows arranged under the added folders; rebuilt each time the rows change.
    tree: Rc<Tree>,
    /// Which folders the user opened or shut; kept across list reads for the session.
    open: OpenFolders,
    /// The filter's result, one flag per row; `None` when the filter is empty.
    matches: Option<Vec<bool>>,
    /// How many rows pass the filter, for the status line.
    match_count: usize,
    /// What the list shows: folders and files, flattened so only on-screen lines are drawn.
    lines: Rc<[Line]>,
    /// Index into `lines`.
    selected: Option<usize>,
    scroll: UniformListScrollHandle,
    focus: FocusHandle,
    filter: Entity<InputState>,
    panel: Entity<AgentPanel>,
    settings_open: bool,
    owner_input: Entity<InputState>,
    aliases_input: Entity<InputState>,
    /// The running index, if any. Only one runs at a time.
    job: Option<Arc<IndexJob>>,
    /// The last thing worth telling the user (an error, "cancelled", how many files).
    status: String,
    /// GPUI cancels a task when it is dropped, so running tasks are kept here.
    /// Tags each list read, so a slow start-up read cannot replace a newer list.
    generation: ListGeneration,
    _load: Task<()>,
    _index: Task<()>,
    _ticker: Task<()>,
    _subscriptions: Vec<Subscription>,
    /// When `main` started; taken once to report the time to the first frame.
    started: Option<Instant>,
}

/// Which of the Plan card's file actions was asked for.
enum FileOp {
    Apply,
    /// `None`: this session's last apply (⌘Z). `Some`: an undo the agent proposed.
    Undo(Option<i64>),
}

/// What an index run changes in the folder list, so the status line can say what happened.
enum Change {
    /// `skipped` holds one message per chosen folder that was not added, and why.
    Added {
        added: Vec<AddedFolder>,
        skipped: Vec<String>,
    },
    Removed(PathBuf),
}

impl FileList {
    fn new(started: Instant, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        // Focus the list straight away, or ↑/↓ would do nothing until the user clicks it.
        focus.focus(window, cx);

        let mut status = String::new();
        let paths = match settings::app_dir() {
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

        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter ( / )"));
        let owner_name = settings.owner_name.clone();
        let owner_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Your name as on your documents")
                .default_value(owner_name)
        });
        let aliases = settings.owner_aliases.join(", ");
        let aliases_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Other spellings, separated by commas")
                .default_value(aliases)
        });
        let panel = cx.new(|cx| AgentPanel::new(window, cx));
        let subscriptions = vec![
            cx.subscribe_in(&filter, window, Self::on_filter_event),
            cx.subscribe(&panel, Self::on_panel_event),
            // The status bar shows the panel's meter, so redraw when the panel changes.
            cx.observe(&panel, |_, _, cx| cx.notify()),
        ];

        let mut list = Self {
            paths,
            settings,
            home: dirs::home_dir(),
            rows: Rc::from(Vec::new()),
            tree: Rc::new(Tree::default()),
            open: OpenFolders::default(),
            matches: None,
            match_count: 0,
            lines: Rc::from(Vec::new()),
            selected: None,
            scroll: UniformListScrollHandle::new(),
            focus,
            filter,
            panel,
            settings_open: false,
            owner_input,
            aliases_input,
            job: None,
            status,
            generation: ListGeneration::default(),
            _load: Task::ready(()),
            _index: Task::ready(()),
            _ticker: Task::ready(()),
            _subscriptions: subscriptions,
            started: Some(started),
        };
        list.load_rows(cx);
        list
    }

    /// Reads the list from the index database on a background thread, so start-up does
    /// not wait on the disk.
    fn load_rows(&mut self, cx: &mut Context<Self>) {
        let Some(paths) = &self.paths else { return };
        let db = paths.db.clone();
        let home = self.home.clone();
        let tag = self.generation.next();
        let work = cx.background_spawn(async move { read_rows(&db, home.as_deref()) });
        self._load = cx.spawn(async move |this, cx| {
            let result = work.await;
            // `Err` here means the window was closed; nothing left to update.
            let _ = this.update(cx, |list, cx| match result {
                // An index run finished while this read was slow: its list is newer.
                Ok(_) if !list.generation.is_current(tag) => {}
                Ok(rows) => list.set_rows(rows, cx),
                Err(err) => {
                    list.status = format!("{err:#}");
                    cx.notify();
                }
            });
        });
    }

    fn set_rows(&mut self, rows: Vec<Row>, cx: &mut Context<Self>) {
        self.tree = Rc::new(Tree::build(
            &self.settings.folders,
            &rows,
            self.home.as_deref(),
        ));
        self.rows = rows.into();
        self.apply_filter(cx);
    }

    fn apply_filter(&mut self, cx: &mut Context<Self>) {
        let query = self.filter.read(cx).value();
        let passing = filter_rows(&self.rows, &query);
        self.match_count = passing.len();
        self.matches = if query.trim().is_empty() {
            None
        } else {
            let mut flags = vec![false; self.rows.len()];
            for ix in passing {
                flags[ix] = true;
            }
            Some(flags)
        };
        self.refresh_lines();
        // The old selection points into the old list; start again from the top.
        self.selected = None;
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        cx.notify();
    }

    fn refresh_lines(&mut self) {
        self.lines = self
            .tree
            .flatten(&self.open, self.matches.as_deref())
            .into();
    }

    /// Opens or shuts the folder on line `ix`. While filtering, every folder with a match
    /// is shown open, so there is nothing to toggle.
    fn toggle_folder(&mut self, ix: usize, cx: &mut Context<Self>) {
        if self.matches.is_some() {
            return;
        }
        let Some(LineKind::Folder { folder, open }) = self.lines.get(ix).map(|line| line.kind)
        else {
            return;
        };
        let path = self.tree.folder_path(folder).to_path_buf();
        self.open.set(&path, !open);
        // Lines above `ix` do not change, so the folder keeps its place and its selection.
        self.refresh_lines();
        self.select(Some(ix), cx);
    }

    /// Left or Right on the selected line.
    fn key_move(&mut self, step: KeyMove, cx: &mut Context<Self>) {
        match step {
            KeyMove::Toggle(ix) => self.toggle_folder(ix, cx),
            KeyMove::Select(ix) => self.select(Some(ix), cx),
            KeyMove::Nothing => {}
        }
    }

    fn on_filter_event(
        &mut self,
        _: &Entity<InputState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Change => self.apply_filter(cx),
            // The text box takes ⌘↩ before the window's key binding sees it.
            InputEvent::PressEnter {
                secondary: true, ..
            } => self.request_file_op(FileOp::Apply, cx),
            // Enter hands the keyboard back to the list, so ↑/↓ pick from the results.
            InputEvent::PressEnter { .. } => {
                self.focus.focus(window, cx);
                let first = select_next(None, self.lines.len());
                self.select(first, cx);
            }
            _ => {}
        }
    }

    fn on_panel_event(
        &mut self,
        panel: Entity<AgentPanel>,
        event: &PanelEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            PanelEvent::RunRequested(message) => match self.run_settings() {
                Ok(settings) => {
                    let message = message.clone();
                    panel.update(cx, |panel, cx| panel.start(message, settings, cx));
                }
                Err(message) => panel.update(cx, |panel, cx| panel.show_message(&message, cx)),
            },
            // The run classified files: show their types in the list.
            PanelEvent::RunFinished => self.load_rows(cx),
            // Stored so the first-run notice is shown once per install (spec §11).
            PanelEvent::NoticeAcknowledged => {
                self.settings.provider_notice_acknowledged = true;
                self.save_settings();
                cx.notify();
            }
            PanelEvent::ApplyRequested => self.request_file_op(FileOp::Apply, cx),
            PanelEvent::UndoRequested(operation) => {
                self.request_file_op(FileOp::Undo(*operation), cx)
            }
        }
    }

    /// ⌘↩ and ⌘Z: the panel does the work; this checks the index is free first, since an
    /// index run and an apply both write the same database.
    fn request_file_op(&mut self, op: FileOp, cx: &mut Context<Self>) {
        let Some(paths) = &self.paths else {
            self.status = "The app data folder is not available.".to_string();
            cx.notify();
            return;
        };
        if self.job.is_some() {
            self.status = "Wait for indexing to finish.".to_string();
            cx.notify();
            return;
        }
        let db = paths.db.clone();
        self.panel.update(cx, |panel, cx| match op {
            FileOp::Apply => panel.apply(db, cx),
            FileOp::Undo(operation) => panel.undo(db, operation, cx),
        });
    }

    /// What a chat message needs, or why it cannot start yet.
    fn run_settings(&self) -> Result<RunSettings, String> {
        let Some(paths) = &self.paths else {
            return Err("The app data folder is not available; see the status line.".into());
        };
        // One writer at a time: the run re-indexes the same database.
        if self.job.is_some() {
            return Err("Wait for indexing to finish, then send the message again.".into());
        }
        if self.settings.folders.is_empty() {
            return Err("Add a folder first (⌘O).".into());
        }
        // Every pack checks the name on each document against the owner (spec §7.5).
        if self.settings.owner_name.trim().is_empty() {
            return Err(
                "Set your name in Settings (⌘,) first: every document's name is \
                        checked against it."
                    .into(),
            );
        }
        Ok(RunSettings {
            db_path: paths.db.clone(),
            folders: self.settings.folders.clone(),
            owner: aidm_core::rules::OwnerProfile {
                name: self.settings.owner_name.clone(),
                aliases: self.settings.owner_aliases.clone(),
            },
            app_dir: paths.dir.clone(),
            notice_acknowledged: self.settings.provider_notice_acknowledged,
        })
    }

    /// True, with a status line saying why, while a chat message uses the index.
    fn panel_busy(&mut self, cx: &mut Context<Self>) -> bool {
        if self.panel.read(cx).is_busy() {
            self.status = "Wait for the agent run, Apply or Undo to finish.".to_string();
            cx.notify();
            return true;
        }
        false
    }

    fn select(&mut self, index: Option<usize>, cx: &mut Context<Self>) {
        self.selected = index;
        if let Some(ix) = index {
            // Keeps the selected row on screen; Nearest avoids jumping when it is already visible.
            self.scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
        }
        cx.notify();
    }
}

fn main() {
    let started = Instant::now();

    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx: &mut App| {
            // Must run before any gpui-component element is used.
            gpui_kit::init(cx);

            cx.bind_keys([
                KeyBinding::new("down", SelectNext, Some(LIST_CONTEXT)),
                KeyBinding::new("up", SelectPrev, Some(LIST_CONTEXT)),
                KeyBinding::new("right", OpenFolder, Some(LIST_CONTEXT)),
                KeyBinding::new("left", CloseFolder, Some(LIST_CONTEXT)),
                KeyBinding::new("/", FocusFilter, Some(LIST_CONTEXT)),
                // No context: these work whatever has focus (spec §6).
                KeyBinding::new("cmd-k", FocusAgentInput, None),
                KeyBinding::new("cmd-o", AddFolder, None),
                KeyBinding::new("cmd-,", ToggleSettings, None),
                // A text box keeps ⌘Z for its own undo and turns ⌘↩ into an event the
                // root handles, so typing is never interrupted.
                KeyBinding::new("cmd-enter", ApplyPlan, None),
                KeyBinding::new("cmd-z", UndoApply, None),
                // A text box passes Esc on when it has nothing to cancel, so this works
                // while typing in Settings too. With Settings shut it does nothing.
                KeyBinding::new("escape", CloseSettings, None),
            ]);

            // macOS keeps an app alive with no windows; for a one-window app, quit instead.
            cx.on_window_closed(|cx, _| cx.quit()).detach();

            gpui_kit::open_window(WindowOptions::default(), cx, move |window, cx| {
                cx.new(|cx| FileList::new(started, window, cx))
            })
            .detach_and_log_err(cx);
        });
}
