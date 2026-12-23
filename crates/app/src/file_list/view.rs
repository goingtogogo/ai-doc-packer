//! Drawing the file list: the column header and one [`FileLine`] per line.

use std::path::Path;
use std::rc::Rc;

use doc_packer_core::types::DocType;

use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::list::ListItem;
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, Sizable as _, h_flex, v_flex};
use gpui_kit::{
    AnyElement, App, AppContext as _, ClickEvent, Context, Div, Entity, FontWeight, Hsla,
    InteractiveElement as _, IntoElement, ParentElement as _, Pixels, Render, RenderOnce,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window, div, px, uniform_list,
};

use crate::file_kind::FileKind;
use crate::file_list::edit::DraggedFiles;
use crate::file_list::type_menu::{TagPick, TagTrigger, type_menu};
use crate::file_list::{FileList, FileListEvent, ListView};
use crate::keymap::{
    AddFolder, AddToChat, CancelRename, CloseFolder, ClosePreview, CloseSettings, CopyFiles,
    CopyPath, CutFiles, FocusFilter, GrowDown, GrowUp, LIST_CONTEXT, OpenFolder, PasteFiles,
    Preview, RENAMING_CONTEXT, RenameFile, RevealInFinder, SelectAll, SelectNext, SelectPrev,
    ShowPreview,
};
use crate::quick_look::{RowClick, on_row_click};
use crate::rows::{Confidence, TagGroup, UNCLASSIFIED, type_heading};
use crate::theme::color;
use crate::theme::tokens;
use crate::tree::{Guides, LineKind};
use crate::ui::{ClickHandler, dark_button, hint};
use crate::user_actions::FileAction;
use gpui_kit::assets::IconName as AssetIcon;

/// What a line does when files are dropped on it.
type DropHandler = Box<dyn Fn(&DraggedFiles, &mut Window, &mut App)>;
/// Builds the right-click menu of a line.
type MenuBuilder = Box<dyn Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu>;

impl Render for FileList {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let empty = self.rows.is_empty() && !self.library.read(cx).is_indexing();
        let body = if empty {
            let folders = self.library.read(cx).settings().folders.len();
            if folders == 0 {
                first_run(cx).into_any_element()
            } else {
                empty_card(&NOTHING_FOUND, cx).into_any_element()
            }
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
        // An inset, so the rounded highlight of a selected line keeps clear of the card's edges.
        .px(px(tokens().layout.card_padding_x))
        .py(px(tokens().layout.card_padding_y))
    }

    fn render_line(&self, ix: usize, cx: &mut Context<Self>) -> FileLine {
        let line = self.lines[ix];
        let is_heading = line.kind.is_open().is_some();
        let content = match line.kind {
            LineKind::Folder { folder, open } => LineContent::Folder {
                name: self.tree.folder_name(folder).to_string().into(),
                open,
            },
            LineKind::Type {
                doc_type, count, ..
            } => LineContent::Type {
                name: type_heading(doc_type).into(),
                tag_group: doc_type.map_or(TagGroup::Other, TagGroup::of),
                count: count.to_string().into(),
            },
            LineKind::File(row_ix) => {
                let row = &self.rows[row_ix];
                let editor = self
                    .renaming
                    .as_ref()
                    .filter(|renaming| renaming.path == row.path)
                    .map(|renaming| renaming.input.clone());
                let pick = row.type_id.map(|current| {
                    let file = row.path.clone();
                    let on_pick = cx.listener(move |_, doc_type: &DocType, _, cx| {
                        cx.emit(FileListEvent::Act(FileAction::SetType {
                            file: file.clone(),
                            doc_type: *doc_type,
                        }));
                    });
                    TagPick {
                        file: row.path.clone(),
                        current,
                        on_pick: Rc::new(on_pick),
                    }
                });
                // By type, the folder is not on screen, so hovering the name shows it.
                let full_name = match self.view {
                    ListView::Folders => row.name.clone(),
                    ListView::Types => format!("{}/{}", row.folder, row.name),
                };
                LineContent::File {
                    name: row.name.clone().into(),
                    full_name: full_name.into(),
                    editor,
                    kind: FileKind::of(&row.path),
                    tag_group: row.tag_group,
                    doc_type: row.doc_type.clone().into(),
                    modified: row.modified.clone().into(),
                    size: row.size.clone().into(),
                    dot: dot_color(row.confidence, cx),
                    pick,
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
            match on_row_click(is_heading, event.click_count()) {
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
        Confidence::High | Confidence::Medium | Confidence::ByHand | Confidence::Unclassified => {
            None
        }
    }
}

/// What the empty file card says, in its middle, over an Add folder button.
struct EmptyText {
    title: &'static str,
    text: &'static str,
}

/// No folder yet: what the app does, and one button to start.
const FIRST_RUN: EmptyText = EmptyText {
    title: "Start with a folder",
    text: "Choose the folder where you keep your documents. We'll recognise and tag each \
           file, so you can ask about them or put together the pack you need.",
};

/// Folders are added but hold nothing the app reads.
const NOTHING_FOUND: EmptyText = EmptyText {
    title: "No documents found",
    text: "Your folders have no PDFs or photos yet. Add another folder, or put your \
           documents into one you've added.",
};

fn empty_card(words: &EmptyText, cx: &App) -> impl IntoElement {
    v_flex()
        .flex_1()
        .items_center()
        .justify_center()
        .p_8()
        .child(empty_message(words, cx))
}

/// The icon, the words and the Add folder button, stacked and centred.
fn empty_message(words: &EmptyText, cx: &App) -> Div {
    v_flex()
        .items_center()
        .gap_3()
        .child(
            Icon::new(AssetIcon::FolderSearch)
                .size_10()
                .text_color(color(&tokens().colors.accent)),
        )
        // Title and text close together, as one block, set a little apart from the icon.
        .child(
            v_flex()
                .mt_2()
                .items_center()
                .gap_1()
                .child(
                    div()
                        .text_lg()
                        .font_weight(FontWeight(tokens().font.heading_weight))
                        .child(words.title),
                )
                .child(
                    div()
                        .max_w_96()
                        .text_center()
                        .text_color(cx.theme().muted_foreground)
                        .child(words.text),
                ),
        )
        // The button and its shortcut together: they are the same action.
        .child(
            v_flex()
                .mt_2()
                .items_center()
                .gap_1()
                .child(
                    dark_button("add-folder", cx)
                        .icon(AssetIcon::FolderPlus)
                        .label("Add folder")
                        .on_click(|_, window, cx| window.dispatch_action(Box::new(AddFolder), cx)),
                )
                .child(hint("or press ⌘O", cx)),
        )
}

/// No folder yet: a faded preview of what the list will look like, with a white card on
/// top that says what the app does and holds the Add folder button.
fn first_run(cx: &App) -> impl IntoElement {
    let layout = &tokens().layout;
    let mut ghost = v_flex()
        .absolute()
        .inset_0()
        .overflow_hidden()
        .px(px(layout.card_padding_x))
        .py(px(layout.card_padding_y))
        .opacity(0.45)
        .child(div().px_3().child(ghost_folder()));
    let last = GHOST_FILES.len() - 1;
    for (ix, file) in GHOST_FILES.iter().enumerate() {
        ghost = ghost.child(div().px_3().child(ghost_file(file, ix == last, cx)));
    }
    let card = empty_message(&FIRST_RUN, cx)
        .max_w(px(480.0))
        .p_12()
        .bg(color(&tokens().colors.background))
        .border_1()
        .border_color(cx.theme().border)
        .rounded(px(16.0))
        .shadow_lg();
    div().flex_1().relative().child(ghost).child(
        v_flex()
            .absolute()
            .inset_0()
            .items_center()
            .justify_center()
            .p_8()
            .child(card),
    )
}

/// A made-up file for the first-run preview: name, type, group, date, size.
type GhostFile = (
    &'static str,
    &'static str,
    TagGroup,
    &'static str,
    &'static str,
);

const GHOST_FILES: [GhostFile; 12] = [
    (
        "passport.pdf",
        "passport",
        TagGroup::Identity,
        "Mar 4, 2026",
        "1.2 MB",
    ),
    (
        "driving-licence.jpg",
        "driving licence",
        TagGroup::Identity,
        "Jan 18, 2026",
        "840 KB",
    ),
    (
        "payslip-2026-09.pdf",
        "payslip",
        TagGroup::Money,
        "Sep 30, 2026",
        "96 KB",
    ),
    (
        "payslip-2026-10.pdf",
        "payslip",
        TagGroup::Money,
        "Oct 31, 2026",
        "97 KB",
    ),
    (
        "payslip-2026-11.pdf",
        "payslip",
        TagGroup::Money,
        "Nov 30, 2026",
        "95 KB",
    ),
    (
        "bank-statement-nov.pdf",
        "bank statement",
        TagGroup::Money,
        "Dec 2, 2026",
        "310 KB",
    ),
    (
        "p60-2025-26.pdf",
        "p60",
        TagGroup::Money,
        "May 20, 2026",
        "64 KB",
    ),
    (
        "employment-letter.pdf",
        "employment letter",
        TagGroup::Money,
        "Aug 12, 2026",
        "120 KB",
    ),
    (
        "tenancy-agreement.pdf",
        "tenancy agreement",
        TagGroup::Home,
        "Jun 1, 2026",
        "2.4 MB",
    ),
    (
        "council-tax-2026.pdf",
        "council tax bill",
        TagGroup::Home,
        "Apr 3, 2026",
        "180 KB",
    ),
    (
        "utility-bill-photo.jpg",
        "utility bill",
        TagGroup::Home,
        "Nov 14, 2026",
        "1.9 MB",
    ),
    (
        "receipt-laptop.jpg",
        "receipt",
        TagGroup::Receipt,
        "Feb 9, 2026",
        "650 KB",
    ),
];

fn ghost_folder() -> Div {
    row_line().child(
        name_cell(px(0.0))
            .child(
                Icon::new(IconName::FolderOpen)
                    .size_4()
                    .flex_shrink_0()
                    .text_color(color(&tokens().colors.icon)),
            )
            .child(div().ml_2().child("Documents")),
    )
}

fn ghost_file(file: &GhostFile, last: bool, cx: &App) -> Div {
    let (name, doc_type, group, modified, size) = *file;
    let layout = &tokens().layout;
    let muted = cx.theme().muted_foreground;
    let guides = Guides {
        through: Vec::new(),
        last,
    };
    row_line()
        .child(
            name_cell(px(layout.indent))
                .children(guide_lines(&guides, 1))
                .child(
                    Icon::new(FileKind::of(Path::new(name)).icon())
                        .size_4()
                        .flex_shrink_0()
                        .text_color(color(&tokens().colors.icon)),
                )
                .child(div().ml_2().min_w_0().truncate().child(name)),
        )
        .child(
            h_flex()
                .w(px(layout.type_width))
                .flex_shrink_0()
                .child(type_tag(doc_type.into(), group, None, None, cx)),
        )
        .child(
            column(px(layout.date_width))
                .text_sm()
                .text_color(muted)
                .child(modified),
        )
        .child(
            column(px(layout.size_width))
                .text_right()
                .text_sm()
                .text_color(muted)
                .child(size),
        )
}

/// Column headers over the list. The side padding is `ListItem`'s (12 px) plus the card's,
/// so the columns line up with each [`FileLine`].
fn header(cx: &App) -> impl IntoElement {
    div()
        .px(px(12.0 + tokens().layout.card_padding_x))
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
    /// A document type and how many files it has.
    Type {
        name: SharedString,
        tag_group: TagGroup,
        count: SharedString,
    },
    File {
        name: SharedString,
        /// What hovering the name shows.
        full_name: SharedString,
        /// The text box, while this file's name is being edited.
        editor: Option<Entity<InputState>>,
        kind: FileKind,
        tag_group: TagGroup,
        doc_type: SharedString,
        modified: SharedString,
        size: SharedString,
        dot: Option<Hsla>,
        /// Opens the type menu from the tag; `None` while the file has no type yet.
        pick: Option<TagPick>,
    },
}

/// One line of the list: a folder, a type, or a file with its columns.
#[derive(IntoElement)]
struct FileLine {
    ix: usize,
    depth: usize,
    guides: Guides,
    selected: bool,
    content: LineContent,
    on_click: ClickHandler,
    /// What dragging this line carries; `None` for a folder or a type.
    drag: Option<DraggedFiles>,
    on_drop: DropHandler,
    menu: MenuBuilder,
}

impl RenderOnce for FileLine {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let icon_grey = color(&tokens().colors.icon);
        let name_cell = name_cell(px(tokens().layout.indent) * self.depth as f32)
            .children(guide_lines(&self.guides, self.depth));
        let cells = match self.content {
            LineContent::Folder { name, open } => {
                // No chevron: the open or closed folder says which it is.
                row_line().child(
                    name_cell
                        .child(
                            Icon::new(if open {
                                IconName::FolderOpen
                            } else {
                                IconName::Folder
                            })
                            .size_4()
                            .flex_shrink_0()
                            .text_color(icon_grey),
                        )
                        .child(line_name(self.ix, name.clone(), name)),
                )
            }
            LineContent::Type {
                name,
                tag_group,
                count,
            } => row_line().child(
                name_cell
                    .child(group_icon(tag_group).size_4())
                    .child(line_name(self.ix, name.clone(), name))
                    .child(
                        div()
                            .ml_2()
                            .flex_shrink_0()
                            .text_sm()
                            .text_color(muted)
                            .child(count),
                    ),
            ),
            LineContent::File {
                name,
                full_name,
                editor,
                kind,
                tag_group,
                doc_type,
                modified,
                size,
                dot,
                pick,
            } => row_line()
                .child(
                    name_cell
                        .child(
                            Icon::new(kind.icon())
                                .size_4()
                                .flex_shrink_0()
                                .text_color(icon_grey),
                        )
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
                            None => line_name(self.ix, name, full_name).into_any_element(),
                        }),
                )
                // A row, so the tag takes its text's width, not the column's.
                .child(
                    h_flex()
                        .w(px(tokens().layout.type_width))
                        .flex_shrink_0()
                        .child(type_tag(doc_type, tag_group, dot, pick, cx)),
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
        // The row's padding is in `row_line`, so guide lines can run its full height.
        let mut item = ListItem::new(self.ix)
            .w_full()
            .py_0()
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

/// The tiny icon that says which group a tag is in, in that group's colour.
fn group_icon(group: TagGroup) -> Icon {
    let c = &tokens().colors;
    let (icon, hex) = match group {
        TagGroup::Identity => (AssetIcon::IdCard, &c.tag_icon_identity),
        TagGroup::Money => (AssetIcon::Banknote, &c.tag_icon_money),
        TagGroup::Home => (AssetIcon::House, &c.tag_icon_home),
        TagGroup::Receipt => (AssetIcon::Receipt, &c.tag_icon_receipt),
        TagGroup::Other => (AssetIcon::Tag, &c.tag_icon_other),
    };
    Icon::new(icon)
        .size(px(tokens().layout.tag_icon_size))
        .flex_shrink_0()
        .text_color(color(hex))
}

/// The type as a quiet grey pill (group icon, name, a dot when unsure), or a dash when
/// unclassified. With `pick`, a click lists the types to choose from.
fn type_tag(
    doc_type: SharedString,
    group: TagGroup,
    unsure: Option<Hsla>,
    pick: Option<TagPick>,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    if doc_type.as_ref() == UNCLASSIFIED {
        return div()
            .text_color(theme.muted_foreground)
            .child(doc_type)
            .into_any_element();
    }
    let c = &tokens().colors;
    let dot = |color: Hsla| div().size_1p5().flex_shrink_0().rounded_full().bg(color);
    let pill = h_flex()
        .min_w_0()
        .gap_1p5()
        .px_2()
        .rounded(theme.radius)
        .border_1()
        .border_color(color(&c.tag_border))
        .bg(color(&c.tag_fill))
        .text_sm()
        .text_color(color(&c.tag_text))
        .child(group_icon(group))
        .child(div().min_w_0().truncate().child(doc_type))
        .children(unsure.map(dot));
    match pick {
        Some(pick) => TagTrigger::new(pill.id(pick.element_id()))
            .dropdown_menu(move |menu, _, _| type_menu(menu, &pick))
            .into_any_element(),
        None => pill.into_any_element(),
    }
}

/// Thin lines from a folder down to its children, as in the owner's reference: each runs
/// down from the folder's icon and turns into a child with a rounded corner.
fn guide_lines(guides: &Guides, depth: usize) -> Vec<Div> {
    if depth == 0 {
        return Vec::new();
    }
    let layout = &tokens().layout;
    let line = color(&tokens().colors.tree_line);
    let column_x = |level: usize| layout.indent * level as f32 + layout.tree_line_x;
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
    let child_icon = layout.indent * depth as f32;
    out.push(
        div()
            .absolute()
            .top_0()
            .left(px(own))
            .h(px(layout.row_height / 2.0 + 0.5))
            .w(px(child_icon - layout.tree_turn_gap - own))
            .border_l_1()
            .border_b_1()
            .border_color(line)
            .rounded_bl(px(layout.tree_turn_radius)),
    );
    out
}

/// The name, cut with "…" when the line is too narrow; hovering shows `full`.
fn line_name(ix: usize, name: SharedString, full: SharedString) -> impl IntoElement {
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
    h_flex()
        .w_full()
        .h(px(tokens().layout.line_height))
        .gap(px(tokens().layout.column_gap))
}

/// A file-list row's line: as tall as the whole row.
fn row_line() -> Div {
    columns_line().h(px(tokens().layout.row_height))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_preview_file_gets_a_real_file_icon() {
        for (name, ..) in GHOST_FILES {
            assert_ne!(FileKind::of(Path::new(name)), FileKind::Other, "{name}");
        }
    }
}
