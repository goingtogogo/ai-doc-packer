//! Drawing the file list: the filter box, the column header and one [`FileLine`] per line.

use gpui_kit::component::input::Input;
use gpui_kit::component::list::ListItem;
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, h_flex, v_flex};
use gpui_kit::{
    App, ClickEvent, Context, Div, Hsla, InteractiveElement as _, IntoElement, ParentElement as _,
    Pixels, Render, RenderOnce, SharedString, Styled as _, Window, div, px, uniform_list,
};

use crate::file_list::FileList;
use crate::keymap::{CloseFolder, FocusFilter, LIST_CONTEXT, OpenFolder, SelectNext, SelectPrev};
use crate::rows::Confidence;
use crate::tree::LineKind;
use crate::ui::ClickHandler;

/// Column widths shared by the header and every line, so the cells sit under their headers.
const TYPE_WIDTH: Pixels = px(128.0);
const DATE_WIDTH: Pixels = px(112.0);
const SIZE_WIDTH: Pixels = px(80.0);
/// One fixed height for every line, so a long name can never make a line taller.
const LINE_HEIGHT: Pixels = px(24.0);

impl Render for FileList {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let empty = self.rows.is_empty() && !self.library.read(cx).is_indexing();
        let body = if empty {
            div()
                .flex_1()
                .p_4()
                .text_color(cx.theme().muted_foreground)
                .child("No documents yet. Press ⌘O to add a folder.")
                .into_any_element()
        } else {
            self.render_list(cx).into_any_element()
        };

        v_flex()
            .flex_1()
            .w_full()
            // Outside the list's key context, so `/` typed here is just text.
            .child(div().p_2().child(Input::new(&self.filter)))
            .child(
                v_flex()
                    .flex_1()
                    .w_full()
                    .key_context(LIST_CONTEXT)
                    .track_focus(&self.focus)
                    .on_action(cx.listener(|this, _: &SelectNext, _, cx| this.select_next(cx)))
                    .on_action(cx.listener(|this, _: &SelectPrev, _, cx| this.select_prev(cx)))
                    .on_action(cx.listener(|this, _: &OpenFolder, _, cx| this.key_move(true, cx)))
                    .on_action(cx.listener(|this, _: &CloseFolder, _, cx| this.key_move(false, cx)))
                    .on_action(cx.listener(|this, _: &FocusFilter, window, cx| {
                        this.filter.update(cx, |input, cx| input.focus(window, cx));
                    }))
                    .child(header(cx))
                    .child(body),
            )
    }
}

impl FileList {
    fn render_list(&self, cx: &mut Context<Self>) -> impl IntoElement {
        // `processor` gives the closure the view, so each line can take clicks.
        uniform_list(
            "file-list",
            self.lines.len(),
            cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                range.map(|ix| this.render_line(ix, cx)).collect::<Vec<_>>()
            }),
        )
        .track_scroll(&self.scroll)
        .flex_1()
        .w_full()
    }

    fn render_line(&self, ix: usize, cx: &mut Context<Self>) -> FileLine {
        let line = self.lines[ix];
        let is_folder = matches!(line.kind, LineKind::Folder { .. });
        let content = match line.kind {
            LineKind::Folder { folder, open } => LineContent::Folder {
                name: self.tree.folder_name(folder).to_string().into(),
                open,
            },
            LineKind::File(row_ix) => {
                let row = &self.rows[row_ix];
                LineContent::File {
                    name: row.name.clone().into(),
                    doc_type: row.doc_type.clone().into(),
                    modified: row.modified.clone().into(),
                    size: row.size.clone().into(),
                    dot: dot_color(row.confidence, cx),
                }
            }
        };
        // A click also gives the list the keyboard, so ←/→ and ↑/↓ work straight away.
        let on_click = cx.listener(move |this, _: &ClickEvent, window, cx| {
            this.focus.focus(window, cx);
            if is_folder {
                this.toggle_folder(ix, cx);
            } else {
                this.select(Some(ix), cx);
            }
        });
        FileLine {
            ix,
            depth: line.depth,
            selected: self.selected == Some(ix),
            content,
            on_click: Box::new(on_click),
        }
    }
}

/// The confidence dot's colour.
fn dot_color(confidence: Confidence, cx: &App) -> Hsla {
    let theme = cx.theme();
    match confidence {
        Confidence::High => theme.success,
        Confidence::Medium => theme.warning,
        Confidence::Low => theme.danger,
        Confidence::Unclassified => theme.muted_foreground,
    }
}

/// Column headers over the list. The side padding matches `ListItem`'s, so the
/// columns line up with each [`FileLine`].
fn header(cx: &App) -> impl IntoElement {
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

enum LineContent {
    Folder {
        name: SharedString,
        open: bool,
    },
    File {
        name: SharedString,
        doc_type: SharedString,
        modified: SharedString,
        size: SharedString,
        dot: Hsla,
    },
}

/// One line of the list: a folder with its chevron, or a file with its columns.
#[derive(IntoElement)]
struct FileLine {
    ix: usize,
    depth: usize,
    selected: bool,
    content: LineContent,
    on_click: ClickHandler,
}

impl RenderOnce for FileLine {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        // The indent shows the nesting; one step per level.
        let name_cell = name_cell(px(16.0 * self.depth as f32));
        let cells = match self.content {
            LineContent::Folder { name, open } => {
                let chevron = if open {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                };
                columns_line().child(
                    name_cell
                        .child(Icon::new(chevron).size_4().flex_shrink_0())
                        .child(div().ml_1().min_w_0().truncate().child(name)),
                )
            }
            LineContent::File {
                name,
                doc_type,
                modified,
                size,
                dot,
            } => columns_line()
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
                                .child(div().size_2().rounded_full().bg(dot)),
                        )
                        .child(div().ml_1().min_w_0().truncate().child(name)),
                )
                .child(column(TYPE_WIDTH).child(doc_type))
                .child(column(DATE_WIDTH).child(modified))
                .child(column(SIZE_WIDTH).text_right().child(size)),
        };
        // A ListItem only takes its content's width unless told otherwise; rows must span the header.
        ListItem::new(self.ix)
            .w_full()
            .selected(self.selected)
            .on_click(self.on_click)
            .child(cells)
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
