//! The desktop app (spec §6): one window with the file list on the left and the agent
//! panel on the right. The list shows what core has indexed; ⌘O adds a folder and indexes
//! it on a background thread. Default gpui-component styling only; no design work yet.

mod agent_panel;
mod folders;
mod indexer;
mod rows;
mod settings;
mod stream;

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::component::Disableable as _;
use gpui_kit::component::button::Button;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, h_flex, list::ListItem, v_flex};
use gpui_kit::{
    App, AppContext as _, Context, Entity, FocusHandle, Hsla, InteractiveElement as _, IntoElement,
    KeyBinding, ParentElement as _, PathPromptOptions, Render, ScrollStrategy, Styled as _,
    Subscription, Task, TaskExt as _, UniformListScrollHandle, Window, WindowOptions, div,
    uniform_list,
};

use agent_panel::AgentPanel;
use folders::{AddedFolder, added_message, plan_add, removed_message, without};
use indexer::{IndexJob, IndexOutcome, canonical_folders, read_rows, run_index};
use rows::{Confidence, ListGeneration, Row, filter_rows, select_next, select_prev};
use settings::{Settings, parse_aliases};

/// Key context name: the ↑/↓ and `/` bindings only fire while the list has focus, so
/// typing `/` in a text box still types it.
const LIST_CONTEXT: &str = "FileList";
/// How often the progress line redraws while indexing.
const PROGRESS_TICK: Duration = Duration::from_millis(100);

gpui_kit::actions!(file_list, [SelectNext, SelectPrev, AddFolder, FocusFilter]);
gpui_kit::actions!(app, [ToggleSettings, CloseSettings]);
gpui_kit::actions!(agent_panel, [FocusAgentInput]);

/// Where the app keeps its files. `None` if the data folder could not be made; the list
/// then stays empty and the status line says why.
struct Paths {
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
    /// Indexes into `rows` that pass the filter, in list order.
    visible: Rc<[usize]>,
    /// Index into `visible`.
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
        let subscriptions = vec![cx.subscribe_in(&filter, window, Self::on_filter_event)];

        let mut list = Self {
            paths,
            settings,
            home: dirs::home_dir(),
            rows: Rc::from(Vec::new()),
            visible: Rc::from(Vec::new()),
            selected: None,
            scroll: UniformListScrollHandle::new(),
            focus,
            filter,
            panel: cx.new(|cx| AgentPanel::new(window, cx)),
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
        self.rows = rows.into();
        self.apply_filter(cx);
    }

    fn apply_filter(&mut self, cx: &mut Context<Self>) {
        let query = self.filter.read(cx).value();
        self.visible = filter_rows(&self.rows, &query).into();
        // The old selection points into the old list; start again from the top.
        self.selected = None;
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        cx.notify();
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
            // Enter hands the keyboard back to the list, so ↑/↓ pick from the results.
            InputEvent::PressEnter { .. } => {
                self.focus.focus(window, cx);
                let first = select_next(None, self.visible.len());
                self.select(first, cx);
            }
            _ => {}
        }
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
        if self.job.is_some() {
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
        if self.job.is_some() {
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

    fn render_list(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = self.rows.clone();
        let visible = self.visible.clone();
        let selected = self.selected;
        let theme = cx.theme();
        let dot_colors = DotColors {
            high: theme.success,
            medium: theme.warning,
            low: theme.danger,
            none: theme.muted_foreground,
        };

        uniform_list("file-list", visible.len(), move |range, _, _| {
            range
                .map(|ix| {
                    let row = &rows[visible[ix]];
                    ListItem::new(ix).selected(selected == Some(ix)).child(
                        h_flex()
                            .gap_2()
                            .child(
                                div()
                                    .size_2()
                                    .rounded_full()
                                    .bg(dot_colors.for_confidence(row.confidence)),
                            )
                            .child(div().w_64().truncate().child(row.name.clone()))
                            .child(div().w_32().truncate().child(row.doc_type.clone()))
                            .child(div().w_24().child(row.key_date.clone()))
                            .child(div().flex_1().truncate().child(row.folder.clone())),
                    )
                })
                .collect()
        })
        .track_scroll(&self.scroll)
        .flex_1()
        .w_full()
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

        let count = if self.visible.len() == self.rows.len() {
            format!("{} files", self.rows.len())
        } else {
            format!("{} of {} files", self.visible.len(), self.rows.len())
        };
        line.child(div().child(count))
            .child(div().flex_1().truncate().child(self.status.clone()))
            .child(
                div()
                    .text_color(cx.theme().muted_foreground)
                    .child("⌘O add folder · / filter · ⌘, settings"),
            )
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

        h_flex()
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
            .child(
                v_flex()
                    .w_3_5()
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
                                let next = select_next(this.selected, this.visible.len());
                                this.select(next, cx);
                            }))
                            .on_action(cx.listener(|this, _: &SelectPrev, _, cx| {
                                let prev = select_prev(this.selected, this.visible.len());
                                this.select(prev, cx);
                            }))
                            .on_action(cx.listener(|this, _: &FocusFilter, window, cx| {
                                this.filter.update(cx, |input, cx| input.focus(window, cx));
                            }))
                            .child(list_body),
                    )
                    .child(self.render_status(cx)),
            )
            .child(div().flex_1().h_full().child(right))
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
                KeyBinding::new("/", FocusFilter, Some(LIST_CONTEXT)),
                // No context: these work whatever has focus (spec §6).
                KeyBinding::new("cmd-k", FocusAgentInput, None),
                KeyBinding::new("cmd-o", AddFolder, None),
                KeyBinding::new("cmd-,", ToggleSettings, None),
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
