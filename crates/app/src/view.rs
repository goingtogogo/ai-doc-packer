//! Drawing the file list window: header, rows, status bar, settings and folders.

use gpui_kit::component::button::Button;
use gpui_kit::component::input::Input;
use gpui_kit::component::list::ListItem;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, IconName, h_flex, v_flex};
use gpui_kit::{
    Context, Div, Hsla, InteractiveElement as _, IntoElement, ParentElement as _, Pixels, Render,
    Styled as _, Window, div, px, uniform_list,
};

use crate::rows::{Confidence, select_next, select_prev};
use crate::tree::{LineKind, key_left, key_right};
use crate::{
    AddFolder, ApplyPlan, CHAT_WIDTH, CloseFolder, CloseSettings, DATE_WIDTH, FileList, FileOp,
    FocusAgentInput, FocusFilter, LINE_HEIGHT, LIST_CONTEXT, OpenFolder, SIZE_WIDTH, SelectNext,
    SelectPrev, TYPE_WIDTH, ToggleSettings, UndoApply,
};

impl FileList {
    /// Column headers over the list. The side padding matches `ListItem`'s, so the
    /// columns line up with `render_line`.
    pub(super) fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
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
                    .child(column(DATE_WIDTH).child("Last modified"))
                    .child(column(SIZE_WIDTH).text_right().child("Size")),
            )
    }

    pub(super) fn render_list(&self, cx: &mut Context<Self>) -> impl IntoElement {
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
    pub(super) fn render_line(
        &self,
        ix: usize,
        dot_colors: DotColors,
        cx: &mut Context<Self>,
    ) -> ListItem {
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
                        .child(column(DATE_WIDTH).child(row.modified.clone()))
                        .child(column(SIZE_WIDTH).text_right().child(row.size.clone())),
                )
            }
        }
    }

    /// The line under the list: progress and Cancel while indexing, otherwise counts.
    pub(super) fn render_status(&self, cx: &mut Context<Self>) -> impl IntoElement {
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
    pub(super) fn render_model_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let panel = self.panel.read(cx);
        let stats = panel.meter_stats();
        let mut text = crate::meter::status_text(&stats);
        if panel.is_offline() {
            text = format!("Offline (nothing sent or spent) · {text}");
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

    pub(super) fn render_settings(&self, cx: &mut Context<Self>) -> impl IntoElement {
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
    pub(super) fn render_folders(&self, cx: &mut Context<Self>) -> impl IntoElement {
        if self.settings.folders.is_empty() {
            return v_flex()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child("No folders yet. Press ⌘O to add one.");
        }
        let busy = self.job.is_some();
        let mut list = v_flex().gap_1();
        for (ix, folder) in self.settings.folders.iter().enumerate() {
            let shown = crate::rows::short_folder(folder, self.home.as_deref());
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
    pub(super) fn close_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings_open {
            self.settings_open = false;
            self.focus.focus(window, cx);
            cx.notify();
        }
    }
}

/// A list or header line: full width and one fixed height, cells side by side.
pub(super) fn columns_line() -> Div {
    h_flex().w_full().h(LINE_HEIGHT).gap_2()
}

/// The name cell takes the width the columns leave. The indent is a spacer that can
/// shrink (padding can't), so a deep line in a narrow window never pushes the columns.
pub(super) fn name_cell(indent: Pixels) -> Div {
    h_flex()
        .flex_1()
        .min_w_0()
        .overflow_hidden()
        .child(div().w(indent).flex_shrink(1.0))
}

/// A fixed-width column cell: one line, cut with an ellipsis when it doesn't fit.
pub(super) fn column(width: Pixels) -> Div {
    div().w(width).flex_shrink_0().truncate()
}

/// The confidence dot's colours, taken from the theme once per frame.
#[derive(Clone, Copy)]
pub(super) struct DotColors {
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
            .on_action(cx.listener(|this, _: &UndoApply, _, cx| {
                this.request_file_op(FileOp::Undo(None), cx)
            }))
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
