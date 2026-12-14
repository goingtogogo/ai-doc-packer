//! Drawing the file list: the column header and one [`FileLine`] per line.

use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::list::ListItem;
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenu};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, Sizable as _, h_flex, v_flex};
use gpui_kit::{
    AnyElement, App, AppContext as _, ClickEvent, Context, Div, Entity, FontWeight, Hsla,
    InteractiveElement as _, IntoElement, ParentElement as _, Pixels, Render, RenderOnce,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window, div, px, uniform_list,
};

use crate::file_kind::FileKind;
use crate::file_list::FileList;
use crate::file_list::edit::DraggedFiles;
use crate::keymap::{
    AddToChat, CancelRename, CloseFolder, ClosePreview, CloseSettings, CopyFiles, CopyPath,
    CutFiles, FocusFilter, GrowDown, GrowUp, LIST_CONTEXT, OpenFolder, PasteFiles, Preview,
    RENAMING_CONTEXT, RenameFile, RevealInFinder, SelectAll, SelectNext, SelectPrev, ShowPreview,
};
use crate::quick_look::{RowClick, on_row_click};
use crate::rows::{Confidence, TagGroup, UNCLASSIFIED};
use crate::theme::color;
use crate::theme::tokens;
use crate::tree::{Guides, LineKind};
use crate::ui::ClickHandler;
use gpui_kit::assets::IconName as AssetIcon;

/// What a line does when files are dropped on it.
type DropHandler = Box<dyn Fn(&DraggedFiles, &mut Window, &mut App)>;
/// Builds the right-click menu of a line.
type MenuBuilder = Box<dyn Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu>;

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

        let context = if self.renaming.is_some() {
            RENAMING_CONTEXT
        } else {
            LIST_CONTEXT
        };
        v_flex()
            .flex_1()
            .w_full()
            .key_context(context)
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &SelectNext, _, cx| this.select_next(cx)))
            .on_action(cx.listener(|this, _: &SelectPrev, _, cx| this.select_prev(cx)))
            .on_action(cx.listener(|this, _: &OpenFolder, _, cx| this.key_move(true, cx)))
            .on_action(cx.listener(|this, _: &CloseFolder, _, cx| this.key_move(false, cx)))
            .on_action(cx.listener(|this, _: &GrowDown, _, cx| this.grow_selection(true, cx)))
            .on_action(cx.listener(|this, _: &GrowUp, _, cx| this.grow_selection(false, cx)))
            .on_action(cx.listener(|this, _: &SelectAll, _, cx| this.select_all(cx)))
            // Esc is the window's key too: pass it on so it still shuts Settings.
            .on_action(cx.listener(|this, _: &CloseSettings, _, cx| {
                this.collapse_selection(cx);
                cx.propagate();
            }))
            .on_action(cx.listener(|this, _: &Preview, _, _| this.toggle_preview()))
            .on_action(cx.listener(|this, _: &ShowPreview, _, _| this.show_preview()))
            .on_action(cx.listener(|this, _: &ClosePreview, _, cx| this.close_preview(cx)))
            .on_action(cx.listener(|this, _: &CopyFiles, _, cx| this.copy_selection(false, cx)))
            .on_action(cx.listener(|this, _: &CutFiles, _, cx| this.copy_selection(true, cx)))
            .on_action(cx.listener(|this, _: &PasteFiles, _, cx| this.paste(cx)))
            .on_action(
                cx.listener(|this, _: &RenameFile, window, cx| this.start_rename(window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &CancelRename, window, cx| this.cancel_rename(window, cx)),
            )
            .on_action(cx.listener(|this, _: &AddToChat, _, cx| this.add_to_chat(cx)))
            .on_action(cx.listener(|this, _: &RevealInFinder, _, _| this.reveal_selection()))
            .on_action(cx.listener(|this, _: &CopyPath, _, cx| this.copy_paths(cx)))
            .on_action(cx.listener(|this, _: &FocusFilter, window, cx| {
                this.filter.update(cx, |input, cx| input.focus(window, cx));
            }))
            .child(header(cx))
            .child(body)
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
        // A small inset, so the rounded highlight of a selected line doesn't touch the edges.
        .px_1()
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
                let editor = self
                    .renaming
                    .as_ref()
                    .filter(|renaming| renaming.path == row.path)
                    .map(|renaming| renaming.input.clone());
                LineContent::File {
                    name: row.name.clone().into(),
                    editor,
                    kind: FileKind::of(&row.path),
                    tag_group: row.tag_group,
                    doc_type: row.doc_type.clone().into(),
                    modified: row.modified.clone().into(),
                    size: row.size.clone().into(),
                    dot: dot_color(row.confidence, cx),
                }
            }
        };
        let editing = matches!(
            &content,
            LineContent::File {
                editor: Some(_),
                ..
            }
        );
        // A click also gives the list the keyboard, so ←/→ and ↑/↓ work straight away.
        let on_click = cx.listener(move |this, event: &ClickEvent, window, cx| {
            // A click inside the name being edited is for the text box.
            if editing {
                return;
            }
            this.focus.focus(window, cx);
            let modifiers = event.modifiers();
            // A plain second click on a file previews it; anything else is a normal click.
            let plain = !modifiers.shift && !modifiers.platform;
            match on_row_click(is_folder, event.click_count()) {
                RowClick::Preview if plain => this.preview_line(ix, cx),
                _ => this.click_line(ix, modifiers.shift, modifiers.platform, cx),
            }
        });
        let on_drop =
            cx.listener(move |this, dragged: &DraggedFiles, _, cx| this.drop_on(ix, dragged, cx));
        // The menu is built after the press, so it sees the selection the press made.
        let list = cx.weak_entity();
        let menu: MenuBuilder = Box::new(move |menu, _, cx| match list.upgrade() {
            Some(list) => list.update(cx, |list, cx| list.context_menu(ix, menu, cx)),
            None => menu,
        });
        FileLine {
            ix,
            depth: line.depth,
            guides: self.guides[ix].clone(),
            selected: self.selection.contains(ix),
            content,
            on_click: Box::new(on_click),
            drag: if editing { None } else { self.drag_payload(ix) },
            on_drop: Box::new(on_drop),
            menu,
        }
    }
}

/// The confidence dot's colour: only for a low-confidence type, so a dot stays rare
/// enough to mean "check this one".
fn dot_color(confidence: Confidence, cx: &App) -> Option<Hsla> {
    match confidence {
        Confidence::Low => Some(cx.theme().warning),
        Confidence::High | Confidence::Medium | Confidence::Unclassified => None,
    }
}

/// The icon and its colour for a kind of file, like Finder's: red PDFs, green
/// spreadsheets. Anything else keeps the plain grey file.
fn file_icon(kind: FileKind, grey: Hsla) -> (AssetIcon, Hsla) {
    let colors = &tokens().colors;
    match kind {
        FileKind::Pdf => (AssetIcon::FileText, color(&colors.icon_pdf)),
        FileKind::Image => (AssetIcon::FileImage, color(&colors.icon_image)),
        FileKind::Spreadsheet => (AssetIcon::FileSpreadsheet, color(&colors.icon_spreadsheet)),
        FileKind::Document => (AssetIcon::FileText, color(&colors.icon_document)),
        FileKind::Archive => (AssetIcon::FileArchive, color(&colors.icon_archive)),
        FileKind::Other => (AssetIcon::File, grey),
    }
}

/// Column headers over the list. The side padding is `ListItem`'s plus the list's inset,
/// so the columns line up with each [`FileLine`].
fn header(cx: &App) -> impl IntoElement {
    div()
        .px_4()
        .py_2()
        .border_b_1()
        .border_color(cx.theme().border)
        .text_sm()
        .font_weight(FontWeight(tokens().font.heading_weight))
        .text_color(cx.theme().muted_foreground)
        .child(
            columns_line()
                .child(name_cell(px(0.0)).child(div().truncate().child("Name")))
                .child(column(px(tokens().layout.type_width)).child("Type"))
                .child(column(px(tokens().layout.date_width)).child("Last modified"))
                .child(
                    column(px(tokens().layout.size_width))
                        .text_right()
                        .child("Size"),
                ),
        )
}

enum LineContent {
    Folder {
        name: SharedString,
        open: bool,
    },
    File {
        name: SharedString,
        /// The text box, while this file's name is being edited.
        editor: Option<Entity<InputState>>,
        kind: FileKind,
        tag_group: TagGroup,
        doc_type: SharedString,
        modified: SharedString,
        size: SharedString,
        dot: Option<Hsla>,
    },
}

/// One line of the list: a folder with its chevron, or a file with its columns.
#[derive(IntoElement)]
struct FileLine {
    ix: usize,
    depth: usize,
    guides: Guides,
    selected: bool,
    content: LineContent,
    on_click: ClickHandler,
    /// What dragging this line carries; `None` for a folder.
    drag: Option<DraggedFiles>,
    on_drop: DropHandler,
    menu: MenuBuilder,
}

impl RenderOnce for FileLine {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let icon_grey = color(&tokens().colors.icon);
        let is_file = matches!(self.content, LineContent::File { .. });
        let name_cell = name_cell(px(tokens().layout.indent) * self.depth as f32)
            .children(guide_lines(&self.guides, self.depth, is_file, cx));
        let cells = match self.content {
            LineContent::Folder { name, open } => {
                let chevron = if open {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                };
                columns_line().child(
                    name_cell
                        .child(
                            Icon::new(chevron)
                                .size_4()
                                .flex_shrink_0()
                                .text_color(icon_grey),
                        )
                        .child(
                            Icon::new(if open {
                                IconName::FolderOpen
                            } else {
                                IconName::Folder
                            })
                            .size_4()
                            .flex_shrink_0()
                            .ml_1()
                            .text_color(icon_grey),
                        )
                        .child(line_name(self.ix, name)),
                )
            }
            LineContent::File {
                name,
                editor,
                kind,
                tag_group,
                doc_type,
                modified,
                size,
                dot,
            } => columns_line()
                .child(
                    name_cell
                        // A chevron's width of space, so file icons sit under folder icons.
                        .child(div().size_4().flex_shrink_0())
                        .child({
                            let (icon, color) = file_icon(kind, icon_grey);
                            Icon::new(icon)
                                .size_4()
                                .flex_shrink_0()
                                .ml_1()
                                .text_color(color)
                        })
                        .child(match editor {
                            // The list's text size and full line height, so the name keeps its size
                            // on Enter. `ml_1` plus the box's padding lines the text up with names.
                            // No focus ring: the row clips it into a sliver at the rounded left edge.
                            Some(editor) => div()
                                .ml_1()
                                .flex_1()
                                .min_w_0()
                                .h(px(tokens().layout.line_height))
                                .child(
                                    Input::new(&editor)
                                        .xsmall()
                                        .text_base()
                                        .size_full()
                                        .focus_bordered(false),
                                )
                                .into_any_element(),
                            None => line_name(self.ix, name).into_any_element(),
                        }),
                )
                // A row, so the tag takes its text's width, not the column's.
                .child(
                    h_flex()
                        .w(px(tokens().layout.type_width))
                        .flex_shrink_0()
                        .child(type_tag(doc_type, dot, tag_colors(tag_group), cx)),
                )
                .child(
                    column(px(tokens().layout.date_width))
                        .text_sm()
                        .text_color(muted)
                        .child(modified),
                )
                .child(
                    column(px(tokens().layout.size_width))
                        .text_right()
                        .text_sm()
                        .text_color(muted)
                        .child(size),
                ),
        };
        // A ListItem only takes its content's width unless told otherwise; rows must span the header.
        let on_drop = self.on_drop;
        let mut item = ListItem::new(self.ix)
            .w_full()
            .rounded(cx.theme().radius)
            .selected(self.selected)
            .on_click(self.on_click)
            .drag_over::<DraggedFiles>(|style, _, _, cx| style.bg(cx.theme().drop_target))
            .on_drop(move |dragged: &DraggedFiles, window, cx| on_drop(dragged, window, cx));
        if let Some(drag) = self.drag {
            item = item.on_drag(drag, |drag, _, _, cx| cx.new(|_| drag.label()));
        }
        let menu = self.menu;
        item.child(cells)
            .context_menu(move |popup, window, cx| menu(popup, window, cx))
    }
}

/// A tag's fill, border and text colours.
struct TagColors {
    fill: Hsla,
    border: Hsla,
    text: Hsla,
}

fn tag_colors(group: TagGroup) -> TagColors {
    let c = &tokens().colors;
    let (fill, border, text) = match group {
        TagGroup::Identity => (
            &c.tag_identity_fill,
            &c.tag_identity_border,
            &c.tag_identity_text,
        ),
        TagGroup::Money => (&c.tag_money_fill, &c.tag_money_border, &c.tag_money_text),
        TagGroup::Home => (&c.tag_home_fill, &c.tag_home_border, &c.tag_home_text),
        TagGroup::Receipt => (
            &c.tag_receipt_fill,
            &c.tag_receipt_border,
            &c.tag_receipt_text,
        ),
        TagGroup::Other => (&c.tag_other_fill, &c.tag_other_border, &c.tag_other_text),
    };
    TagColors {
        fill: color(fill),
        border: color(border),
        text: color(text),
    }
}

/// The detected type as a small coloured label (its group's colours), with a dot after it
/// when the classifier was unsure. An unclassified file shows a plain dash.
fn type_tag(doc_type: SharedString, dot: Option<Hsla>, colors: TagColors, cx: &App) -> AnyElement {
    let theme = cx.theme();
    if doc_type.as_ref() == UNCLASSIFIED {
        return div()
            .text_color(theme.muted_foreground)
            .child(doc_type)
            .into_any_element();
    }
    h_flex()
        .min_w_0()
        .gap_1p5()
        .px_2()
        .rounded(theme.radius)
        .border_1()
        .border_color(colors.border)
        .bg(colors.fill)
        .text_sm()
        .font_weight(FontWeight(tokens().font.heading_weight))
        .text_color(colors.text)
        .child(div().min_w_0().truncate().child(doc_type))
        .children(dot.map(|color| div().size_1p5().flex_shrink_0().rounded_full().bg(color)))
        .into_any_element()
}

/// Thin lines from a folder down to its children, turning into each child with a rounded
/// corner. They sit under the parent's chevron and stop where the child's icon starts.
fn guide_lines(guides: &Guides, depth: usize, is_file: bool, cx: &App) -> Vec<Div> {
    if depth == 0 {
        return Vec::new();
    }
    let layout = &tokens().layout;
    let line = color(&tokens().colors.tree_line);
    // The chevron is one rem wide; a level's line runs down its middle.
    let chevron = tokens().font.base;
    let column_x = |level: usize| layout.indent * level as f32 + chevron / 2.0;
    let vertical = |x: f32| {
        div()
            .absolute()
            .top_0()
            .left(px(x))
            .h_full()
            .w(px(1.0))
            .bg(line)
    };
    let mut out: Vec<Div> = guides
        .through
        .iter()
        .enumerate()
        .filter(|(_, passes)| **passes)
        .map(|(level, _)| vertical(column_x(level)))
        .collect();
    let own = column_x(depth - 1);
    if !guides.last {
        out.push(vertical(own));
    }
    // A file has an empty chevron-wide space before its icon; the turn crosses it.
    let child_x = layout.indent * depth as f32 + if is_file { chevron } else { 0.0 };
    out.push(
        div()
            .absolute()
            .top_0()
            .left(px(own))
            .h(px(layout.line_height / 2.0 + 0.5))
            .w(px((child_x - own - 2.0).max(4.0)))
            .border_l_1()
            .border_b_1()
            .border_color(line)
            .rounded_bl(cx.theme().radius),
    );
    out
}

/// The name, cut with "…" when the line is too narrow; hovering shows it whole.
fn line_name(ix: usize, name: SharedString) -> impl IntoElement {
    let full = name.clone();
    div()
        .id(("line-name", ix))
        .ml_2()
        .min_w_0()
        .truncate()
        .tooltip(move |window, cx| Tooltip::new(full.clone()).build(window, cx))
        .child(name)
}

/// A list or header line: full width and one fixed height, cells side by side.
fn columns_line() -> Div {
    h_flex().w_full().h(px(tokens().layout.line_height)).gap_2()
}

/// The name cell takes the width the columns leave. The indent never shrinks, so a long
/// name can't pull its line left; the name is cut instead, and the cell clips the rest.
fn name_cell(indent: Pixels) -> Div {
    h_flex()
        .relative()
        .h_full()
        .flex_1()
        .min_w_0()
        .overflow_hidden()
        .child(div().w(indent).flex_shrink_0())
}

/// A fixed-width column cell: one line, cut with an ellipsis when it doesn't fit.
fn column(width: Pixels) -> Div {
    div().w(width).flex_shrink_0().truncate()
}
