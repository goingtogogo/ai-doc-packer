//! GPUI spike (issues #3 and #4): one window, a virtualised list of 10,000 fake rows on the
//! left and an agent panel streaming fake markdown on the right. Default gpui-component styling
//! only; no design work yet.

mod agent_panel;
mod rows;
mod stream;

use std::rc::Rc;
use std::time::Instant;

use gpui_kit::component::{h_flex, list::ListItem, v_flex};
use gpui_kit::{
    App, AppContext as _, Context, Entity, FocusHandle, InteractiveElement as _, IntoElement,
    KeyBinding, ParentElement as _, Render, ScrollStrategy, Styled as _, TaskExt as _,
    UniformListScrollHandle, Window, WindowOptions, div, uniform_list,
};

use agent_panel::AgentPanel;
use rows::{Row, generate_rows, select_next, select_prev};

const ROW_COUNT: usize = 10_000;
/// Key context name: the ↑/↓ bindings only fire while the list has focus.
const LIST_CONTEXT: &str = "FileList";

gpui_kit::actions!(file_list, [SelectNext, SelectPrev]);
gpui_kit::actions!(agent_panel, [FocusAgentInput]);

/// The window's root view: the file list itself, plus the agent panel on the right.
struct FileList {
    // `Rc<[Row]>` so each render hands the list closure a cheap pointer, not a copy of 10k rows.
    rows: Rc<[Row]>,
    selected: Option<usize>,
    scroll: UniformListScrollHandle,
    focus: FocusHandle,
    panel: Entity<AgentPanel>,
    /// When `main` started; taken once to report the time to the first frame.
    started: Option<Instant>,
}

impl FileList {
    fn new(started: Instant, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        // Focus the list straight away, or ↑/↓ would do nothing until the user clicks it.
        focus.focus(window, cx);
        Self {
            rows: generate_rows(ROW_COUNT).into(),
            selected: None,
            scroll: UniformListScrollHandle::new(),
            focus,
            panel: cx.new(|cx| AgentPanel::new(window, cx)),
            started: Some(started),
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
}

impl Render for FileList {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Spike measurement: time from `main` to the first frame being drawn (spec §6 budget 500 ms).
        if let Some(started) = self.started.take() {
            window.on_next_frame(move |_, _| {
                eprintln!("first frame after {} ms", started.elapsed().as_millis());
            });
        }

        let rows = self.rows.clone();
        let selected = self.selected;

        let list = uniform_list("file-list", rows.len(), move |range, _, _| {
            range
                .map(|ix| {
                    let row = &rows[ix];
                    ListItem::new(ix).selected(selected == Some(ix)).child(
                        h_flex()
                            .gap_2()
                            .child(div().w_64().truncate().child(row.name.clone()))
                            .child(div().w_40().truncate().child(row.doc_type))
                            .child(div().w_24().child(row.date.clone()))
                            .child(div().flex_1().truncate().child(row.folder)),
                    )
                })
                .collect()
        })
        .track_scroll(&self.scroll)
        .size_full();

        h_flex()
            .size_full()
            // On the root, so ⌘K reaches it whether the list or the input has focus.
            .on_action(cx.listener(|this, _: &FocusAgentInput, window, cx| {
                this.panel
                    .update(cx, |panel, cx| panel.focus_input(window, cx));
            }))
            .child(
                v_flex()
                    .w_3_5()
                    .h_full()
                    .key_context(LIST_CONTEXT)
                    .track_focus(&self.focus)
                    .on_action(cx.listener(|this, _: &SelectNext, _, cx| {
                        let next = select_next(this.selected, this.rows.len());
                        this.select(next, cx);
                    }))
                    .on_action(cx.listener(|this, _: &SelectPrev, _, cx| {
                        let prev = select_prev(this.selected, this.rows.len());
                        this.select(prev, cx);
                    }))
                    .child(list),
            )
            .child(div().flex_1().h_full().child(self.panel.clone()))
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
                // No context: ⌘K works whatever has focus (spec §6).
                KeyBinding::new("cmd-k", FocusAgentInput, None),
            ]);

            // macOS keeps an app alive with no windows; for a one-window app, quit instead.
            cx.on_window_closed(|cx, _| cx.quit()).detach();

            gpui_kit::open_window(WindowOptions::default(), cx, move |window, cx| {
                cx.new(|cx| FileList::new(started, window, cx))
            })
            .detach_and_log_err(cx);
        });
}
