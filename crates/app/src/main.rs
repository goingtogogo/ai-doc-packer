//! The desktop app (spec §6): one window with the file list on the left and the agent
//! panel on the right. The list shows what core has indexed, as a folder tree; ⌘O adds a folder and indexes
//! it on a background thread. The panel runs a pack through the pipeline (spec §7) and
//! shows the Plan card; ⌘↩ copies its files into a chosen folder and ⌘Z undoes that.
//! The status bar shows the model, fallback use, session cost and last latency.
//! Default gpui-component styling only; no design work yet.

mod agent_panel;
mod apply_flow;
mod folders;
mod indexer;
mod pipeline;
mod rows;
mod settings;
mod tree;

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::component::Disableable as _;
use gpui_kit::component::button::Button;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, h_flex, list::ListItem, v_flex};
use gpui_kit::{
    App, AppContext as _, Context, Div, Entity, FocusHandle, Hsla, InteractiveElement as _,
    IntoElement, KeyBinding, ParentElement as _, PathPromptOptions, Pixels, Render, ScrollStrategy,
    Styled as _, Subscription, Task, TaskExt as _, UniformListScrollHandle, Window, WindowOptions,
    div, px, uniform_list,
};

use agent_panel::{AgentPanel, PanelEvent, RunSettings};
use folders::{AddedFolder, added_message, plan_add, removed_message, without};
use indexer::{IndexJob, IndexOutcome, canonical_folders, read_rows, run_index};
use rows::{Confidence, ListGeneration, Row, filter_rows, select_next, select_prev};
use settings::{Settings, parse_aliases};
use tree::{KeyMove, Line, LineKind, OpenFolders, Tree, key_left, key_right};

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
    Undo,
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
            PanelEvent::RunRequested(pack_id) => match self.run_settings() {
                Ok(settings) => {
                    panel.update(cx, |panel, cx| panel.start(pack_id, settings, cx));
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
            PanelEvent::UndoRequested => self.request_file_op(FileOp::Undo, cx),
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
            FileOp::Undo => panel.undo(db, cx),
        });
    }

    /// What a pack run needs, or why it cannot start yet.
    fn run_settings(&self) -> Result<RunSettings, String> {
        let Some(paths) = &self.paths else {
            return Err("The app data folder is not available; see the status line.".into());
        };
        // One writer at a time: the run re-indexes the same database.
        if self.job.is_some() {
            return Err("Wait for indexing to finish, then pick the pack again.".into());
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

    /// True, with a status line saying why, while a pack run uses the index.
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

    /// ⌘O: ask for one or more folders, then index them with the ones already added.
    fn add_folder(&mut self, cx: &mut Context<Self>) {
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
    fn add_chosen(&mut self, chosen: &[PathBuf], cx: &mut Context<Self>) {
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
    fn remove_folder(&mut self, folder: PathBuf, cx: &mut Context<Self>) {
        if self.job.is_some() || self.panel_busy(cx) {
            return;
        }
        let folders = without(&self.settings.folders, &folder);
        self.start_index(folders, Change::Removed(folder), cx);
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

    fn index_finished(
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

    fn cancel_index(&mut self, cx: &mut Context<Self>) {
        if let Some(job) = &self.job {
            job.request_stop();
            cx.notify();
        }
    }

    fn save_owner(&mut self, cx: &mut Context<Self>) {
        self.settings.owner_name = self.owner_input.read(cx).value().trim().to_string();
        self.settings.owner_aliases = parse_aliases(&self.aliases_input.read(cx).value());
        if self.save_settings() {
            self.status = "Settings saved.".to_string();
        }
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
                self.status = format!("{err:#}");
                false
            }
        }
    }

    /// Column headers over the list. The side padding matches `ListItem`'s, so the
    /// columns line up with `render_line`.
    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_3()
            .py_1()
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                columns_line()
                    .child(name_cell(px(0.0)).child(div().truncate().child("Name")))
                    .child(column(TYPE_WIDTH).child("Type"))
                    .child(column(DATE_WIDTH).child("Date"))
                    .child(column(SIZE_WIDTH).text_right().child("Size")),
            )
    }

    fn render_list(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let dot_colors = DotColors {
            high: theme.success,
            medium: theme.warning,
            low: theme.danger,
            none: theme.muted_foreground,
        };

        // `processor` gives the closure the view, so each line can take clicks.
        uniform_list(
            "file-list",
            self.lines.len(),
            cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                range
                    .map(|ix| this.render_line(ix, dot_colors, cx))
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(&self.scroll)
        .flex_1()
        .w_full()
    }

    /// One line of the list: a folder with its chevron, or a file with its columns.
    fn render_line(&self, ix: usize, dot_colors: DotColors, cx: &mut Context<Self>) -> ListItem {
        let line = self.lines[ix];
        // The indent shows the nesting; one step per level.
        let indent = px(16.0 * line.depth as f32);
        let name_cell = name_cell(indent);
        // A ListItem only takes its content's width unless told otherwise; rows must span the header.
        let item = ListItem::new(ix)
            .w_full()
            .selected(self.selected == Some(ix));
        match line.kind {
            LineKind::Folder { folder, open } => {
                let chevron = if open {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                };
                // A click also gives the list the keyboard, so ←/→ and ↑/↓ work straight away.
                item.on_click(cx.listener(move |this, _, window, cx| {
                    this.focus.focus(window, cx);
                    this.toggle_folder(ix, cx);
                }))
                .child(
                    columns_line().child(
                        name_cell
                            .child(Icon::new(chevron).size_4().flex_shrink_0())
                            .child(
                                div()
                                    .ml_1()
                                    .min_w_0()
                                    .truncate()
                                    .child(self.tree.folder_name(folder).to_string()),
                            ),
                    ),
                )
            }
            LineKind::File(row_ix) => {
                let row = &self.rows[row_ix];
                item.on_click(cx.listener(move |this, _, window, cx| {
                    this.focus.focus(window, cx);
                    this.select(Some(ix), cx);
                }))
                .child(
                    columns_line()
                        .child(
                            name_cell
                                // Same width as a chevron, so names line up with folders.
                                .child(
                                    div()
                                        .size_4()
                                        .flex_shrink_0()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .child(
                                            div()
                                                .size_2()
                                                .rounded_full()
                                                .bg(dot_colors.for_confidence(row.confidence)),
                                        ),
                                )
                                .child(div().ml_1().min_w_0().truncate().child(row.name.clone())),
                        )
                        .child(column(TYPE_WIDTH).child(row.doc_type.clone()))
                        .child(column(DATE_WIDTH).child(row.key_date.clone()))
                        .child(column(SIZE_WIDTH).text_right().child(row.size.clone())),
                )
            }
        }
    }

    /// The line under the list: progress and Cancel while indexing, otherwise counts.
    fn render_status(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let line = h_flex().gap_2().px_2().py_1().text_sm();
        if let Some(job) = &self.job {
            // The run stops before its next file, which can take a moment on a large one.
            if job.stop_requested() {
                return line.child("Cancelling…");
            }
            let (walking, done, total) = job.progress();
            let text = if walking || total == 0 {
                format!("Indexing… looking for documents ({total} found)")
            } else {
                format!("Indexing… {done} of {total} files")
            };
            return line.child(div().flex_1().child(text)).child(
                Button::new("cancel-index")
                    .label("Cancel")
                    .on_click(cx.listener(|this, _, _, cx| this.cancel_index(cx))),
            );
        }

        let count = if self.match_count == self.rows.len() {
            format!("{} files", self.rows.len())
        } else {
            format!("{} of {} files", self.match_count, self.rows.len())
        };
        line.child(div().child(count))
            .child(div().flex_1().truncate().child(self.status.clone()))
            .child(
                div()
                    .text_color(cx.theme().muted_foreground)
                    .child("⌘O add folder · / filter · ⌘↩ apply · ⌘Z undo · ⌘, settings"),
            )
    }

    /// The bottom bar (spec §6): model in use, fallback indicator, session cost and the
    /// last request's latency. Metadata only, never document text or names.
    fn render_model_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let panel = self.panel.read(cx);
        let stats = panel.meter_stats();
        let mut text = pipeline::status_text(&stats);
        if panel.is_replay() {
            text = format!("Replay (nothing sent or spent) · {text}");
        }
        let color = if stats.fallback {
            cx.theme().warning
        } else {
            cx.theme().muted_foreground
        };
        h_flex()
            .w_full()
            .px_2()
            .py_1()
            .text_sm()
            .border_t_1()
            .border_color(cx.theme().border)
            .text_color(color)
            .child(text)
    }

    fn render_settings(&self, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .size_full()
            .p_4()
            .gap_2()
            .child(
                h_flex()
                    .justify_between()
                    .child(div().text_lg().child("Settings"))
                    .child(Button::new("close-settings").label("Done").on_click(
                        cx.listener(|this, _, window, cx| this.close_settings(window, cx)),
                    )),
            )
            .child("Owner name")
            .child(Input::new(&self.owner_input))
            .child("Aliases")
            .child(Input::new(&self.aliases_input))
            .child(
                h_flex().gap_2().child(
                    Button::new("save-settings")
                        .label("Save")
                        .on_click(cx.listener(|this, _, _, cx| this.save_owner(cx))),
                ),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child("The API key is read from macOS Keychain; it is not set here."),
            )
            .child(div().pt_2().child("Folders"))
            .child(self.render_folders(cx))
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child("Esc or ⌘, closes Settings."),
            )
    }

    /// The added folders, each with Remove. Remove is off while a run is going, because
    /// only one run happens at a time.
    fn render_folders(&self, cx: &mut Context<Self>) -> impl IntoElement {
        if self.settings.folders.is_empty() {
            return v_flex()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child("No folders yet. Press ⌘O to add one.");
        }
        let busy = self.job.is_some();
        let mut list = v_flex().gap_1();
        for (ix, folder) in self.settings.folders.iter().enumerate() {
            let shown = rows::short_folder(folder, self.home.as_deref());
            let target = folder.clone();
            list = list.child(
                h_flex()
                    .gap_2()
                    .text_sm()
                    .child(div().flex_1().truncate().child(shown))
                    .child(
                        Button::new(("remove-folder", ix))
                            .label("Remove")
                            .disabled(busy)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.remove_folder(target.clone(), cx)
                            })),
                    ),
            );
        }
        list
    }

    /// Closes Settings and hands the keyboard back to the list.
    fn close_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings_open {
            self.settings_open = false;
            self.focus.focus(window, cx);
            cx.notify();
        }
    }
}

/// A list or header line: full width and one fixed height, cells side by side.
fn columns_line() -> Div {
    h_flex().w_full().h(LINE_HEIGHT).gap_2()
}

/// The name cell takes the width the columns leave. The indent is a spacer that can
/// shrink (padding can't), so a deep line in a narrow window never pushes the columns.
fn name_cell(indent: Pixels) -> Div {
    h_flex()
        .flex_1()
        .min_w_0()
        .overflow_hidden()
        .child(div().w(indent).flex_shrink(1.0))
}

/// A fixed-width column cell: one line, cut with an ellipsis when it doesn't fit.
fn column(width: Pixels) -> Div {
    div().w(width).flex_shrink_0().truncate()
}

/// The confidence dot's colours, taken from the theme once per frame.
#[derive(Clone, Copy)]
struct DotColors {
    high: Hsla,
    medium: Hsla,
    low: Hsla,
    none: Hsla,
}

impl DotColors {
    fn for_confidence(&self, confidence: Confidence) -> Hsla {
        match confidence {
            Confidence::High => self.high,
            Confidence::Medium => self.medium,
            Confidence::Low => self.low,
            Confidence::Unclassified => self.none,
        }
    }
}

impl Render for FileList {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Time from `main` to the first frame being drawn (spec §6 budget 500 ms).
        if let Some(started) = self.started.take() {
            window.on_next_frame(move |_, _| {
                eprintln!("first frame after {} ms", started.elapsed().as_millis());
            });
        }

        let list_body = if self.rows.is_empty() && self.job.is_none() {
            div()
                .flex_1()
                .p_4()
                .text_color(cx.theme().muted_foreground)
                .child("No documents yet. Press ⌘O to add a folder.")
                .into_any_element()
        } else {
            self.render_list(cx).into_any_element()
        };

        let right = if self.settings_open {
            self.render_settings(cx).into_any_element()
        } else {
            self.panel.clone().into_any_element()
        };

        v_flex()
            .size_full()
            // On the root, so these work whether the list or a text box has focus.
            .on_action(cx.listener(|this, _: &FocusAgentInput, window, cx| {
                this.settings_open = false;
                this.panel
                    .update(cx, |panel, cx| panel.focus_input(window, cx));
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &AddFolder, _, cx| this.add_folder(cx)))
            .on_action(cx.listener(|this, _: &ToggleSettings, window, cx| {
                if this.settings_open {
                    this.close_settings(window, cx);
                } else {
                    this.settings_open = true;
                    cx.notify();
                }
            }))
            .on_action(
                cx.listener(|this, _: &CloseSettings, window, cx| this.close_settings(window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &ApplyPlan, _, cx| this.request_file_op(FileOp::Apply, cx)),
            )
            .on_action(
                cx.listener(|this, _: &UndoApply, _, cx| this.request_file_op(FileOp::Undo, cx)),
            )
            .child(
                h_flex()
                    .flex_1()
                    .w_full()
                    .min_h_0()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            // Outside the list's key context, so `/` typed here is just text.
                            .child(div().p_2().child(Input::new(&self.filter)))
                            .child(
                                v_flex()
                                    .flex_1()
                                    .w_full()
                                    .key_context(LIST_CONTEXT)
                                    .track_focus(&self.focus)
                                    .on_action(cx.listener(|this, _: &SelectNext, _, cx| {
                                        let next = select_next(this.selected, this.lines.len());
                                        this.select(next, cx);
                                    }))
                                    .on_action(cx.listener(|this, _: &SelectPrev, _, cx| {
                                        let prev = select_prev(this.selected, this.lines.len());
                                        this.select(prev, cx);
                                    }))
                                    .on_action(cx.listener(|this, _: &OpenFolder, _, cx| {
                                        let step = key_right(&this.lines, this.selected);
                                        this.key_move(step, cx);
                                    }))
                                    .on_action(cx.listener(|this, _: &CloseFolder, _, cx| {
                                        let step = key_left(&this.lines, this.selected);
                                        this.key_move(step, cx);
                                    }))
                                    .on_action(cx.listener(|this, _: &FocusFilter, window, cx| {
                                        this.filter.update(cx, |input, cx| input.focus(window, cx));
                                    }))
                                    .child(self.render_header(cx))
                                    .child(list_body),
                            )
                            .child(self.render_status(cx)),
                    )
                    .child(
                        div()
                            .w(CHAT_WIDTH)
                            .flex_shrink_0()
                            .h_full()
                            .overflow_hidden()
                            .child(right),
                    ),
            )
            .child(self.render_model_bar(cx))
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
