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
    AnyElement, App, AppContext as _, ClickEvent, Context, Div, DragMoveEvent, Entity,
    ExternalPaths, FontWeight, Hsla, InteractiveElement as _, IntoElement, ParentElement as _,
    Pixels, PlatformInput, Render, RenderOnce, SharedString, StatefulInteractiveElement as _,
    Styled as _, Window, div, px, uniform_list,
};

use crate::file_kind::FileKind;
use crate::file_list::FileList;
use crate::file_list::FileListEvent;
use crate::file_list::edit::DraggedFiles;
use crate::file_list::type_menu::{TagPick, TagTrigger, type_menu};
use crate::keymap::{
    AddFolder, AddToChat, CancelRename, CloseFolder, CloseSettings, CopyFiles, CopyPath, CutFiles,
    FocusFilter, GrowDown, GrowUp, LIST_CONTEXT, OpenFolder, OpenInQuickLook, PasteFiles,
    RENAMING_CONTEXT, RenameFile, RevealInFinder, SelectAll, SelectNext, SelectPrev,
};
use crate::rows::{Confidence, TagGroup, UNCLASSIFIED};
use crate::theme::color;
use crate::theme::tokens;
use crate::tree::{Guides, LineKind};
use crate::ui::{ClickHandler, dark_button, hint};
use crate::user_actions::FileAction;
use gpui_kit::assets::IconName as AssetIcon;
use gpui_kit::prelude::FluentBuilder as _;

/// What a line does when files are dropped on it.
type DropHandler = Box<dyn Fn(&DraggedFiles, &mut Window, &mut App)>;
/// What a line does while files from Finder are dragged anywhere in the window.
type FinderDragHandler = Box<dyn Fn(&DragMoveEvent<ExternalPaths>, &mut Window, &mut App)>;
/// Builds the right-click menu of a line.
type MenuBuilder = Box<dyn Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu>;

impl Render for FileList {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The files may have been dragged out of the window again.
        if !cx.has_active_drag() {
            self.drop_target = None;
            self.drag_at = None;
            self.drag_inside = false;
            if !self.arrived.is_empty() {
                cx.defer_in(window, |list, window, cx| list.show_arrived(window, cx));
            }
        }
        if self.drag_inside {
            self.drag_inside_to(window.mouse_position());
        }
        if !self.library.read(cx).is_indexing() {
            self.dropped_too_early = false;
        }
        let empty = self.rows.is_empty() && !self.library.read(cx).shows_progress();
        let body = if empty {
            let folders = self.library.read(cx).settings().folders.len();
            if folders == 0 {
                first_run(self.fitting, cx).into_any_element()
            } else {
                empty_card(&NOTHING_FOUND, cx).into_any_element()
            }
        } else if self.dropped_too_early {
            let text = "Your folder is still being read. Drop the files again when it is done.";
            let middle = v_flex().flex_1().items_center().justify_center().p_8();
            let note = hint(text, cx).debug_selector(|| "dropped-too-early".into());
            middle.child(note).into_any_element()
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
            .on_action(
                cx.listener(|this, _: &OpenInQuickLook, window, _| {
                    this.quick_look_selected(window)
                }),
            )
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
            // Runs before the lines' own `on_drag_move`, which then name their folder. GPUI
            // redraws on each move, so neither needs a `notify`.
            .on_drag_move(
                cx.listener(|this, drag: &DragMoveEvent<ExternalPaths>, window, cx| {
                    let event = drag.event.clone();
                    // After a key press GPUI ignores a drop until the mouse moves, and a drag
                    // from Finder doesn't count.
                    if window.last_input_was_keyboard() {
                        window.defer(cx, |window, cx| {
                            window.dispatch_event(PlatformInput::MouseMove(event), cx);
                        });
                    }
                    this.drag_to(drag.event.position);
                    if !this.drag_moved {
                        return;
                    }
                    if drag.bounds.contains(&drag.event.position) {
                        this.drag_over_list(cx);
                    } else {
                        this.drop_target = None;
                    }
                }),
            )
            // GPUI redraws on each move, and the folder is marked then.
            .on_drag_move(
                cx.listener(|this, _: &DragMoveEvent<DraggedFiles>, _, _| this.drag_inside = true),
            )
            .on_drop(cx.listener(|this, dropped: &ExternalPaths, _, cx| {
                this.drop_from_finder(dropped.paths(), cx)
            }))
            .child(header(self.fitting, cx))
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
                LineContent::File {
                    name: row.name.clone().into(),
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
            match on_row_click(is_folder, event.click_count()) {
                RowClick::Preview if plain => this.preview_line(ix, cx),
                _ => this.click_line(ix, modifiers.shift, modifiers.platform, cx),
            }
        });
        let on_drop =
            cx.listener(move |this, dragged: &DraggedFiles, _, cx| this.drop_on(ix, dragged, cx));
        let on_finder_drag = cx.listener(move |this, drag: &DragMoveEvent<ExternalPaths>, _, _| {
            // A line at the edge reaches past the list, where nothing can be dropped.
            let over_list = this.drag_moved && this.drop_target.is_some();
            if over_list && drag.bounds.contains(&drag.event.position) {
                this.drag_over_line(ix);
            }
        });
        // The menu is built after the press, so it sees the selection the press made.
        let list = cx.weak_entity();
        let menu: MenuBuilder = Box::new(move |menu, _, cx| match list.upgrade() {
            Some(list) => list.update(cx, |list, cx| list.context_menu(ix, menu, cx)),
            None => menu,
        });
        let gets_drop = self.is_in_drop_target(ix);
        FileLine {
            ix,
            depth: line.depth,
            guides: self.guides[ix].clone(),
            selected: self.selection.contains(ix),
            fitting: self.fitting,
            content,
            on_click: Box::new(on_click),
            drag: if editing { None } else { self.drag_payload(ix) },
            on_drop: Box::new(on_drop),
            on_finder_drag: Box::new(on_finder_drag),
            gets_drop,
            joins_above: gets_drop && ix > 0 && self.is_in_drop_target(ix - 1),
            joins_below: gets_drop && self.is_in_drop_target(ix + 1),
            menu,
        }
    }
}

/// What a click on a list line does. GPUI calls the handler once per click, so a
/// double-click arrives as a click with count 1, then one with count 2.
#[derive(Debug, PartialEq, Eq)]
enum RowClick {
    ToggleFolder,
    Select,
    Preview,
}

fn on_row_click(is_folder: bool, click_count: usize) -> RowClick {
    if is_folder {
        RowClick::ToggleFolder
    } else if click_count >= 2 {
        RowClick::Preview
    } else {
        RowClick::Select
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
fn first_run(fitting: Fitting, cx: &App) -> impl IntoElement {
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
        ghost = ghost.child(
            div()
                .px_3()
                .child(ghost_file(file, ix == last, fitting, cx)),
        );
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

fn ghost_file(file: &GhostFile, last: bool, fitting: Fitting, cx: &App) -> Div {
    let (name, doc_type, group, modified, size) = *file;
    let layout = &tokens().layout;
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
        .children(details(
            fitting,
            type_tag(doc_type.into(), group, None, None, cx),
            modified.into(),
            size.into(),
            cx,
        ))
}

/// Which columns there is room for beside the names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fitting {
    doc_type: bool,
    date: bool,
    size: bool,
}

impl Fitting {
    pub fn in_list(width: f32) -> Fitting {
        let layout = &tokens().layout;
        Fitting {
            doc_type: width >= layout.hide_type_below,
            date: width >= layout.hide_date_below,
            size: width >= layout.hide_size_below,
        }
    }
}

/// A file's cells after its name: type, date and size, as far as they fit.
fn details(
    fitting: Fitting,
    tag: AnyElement,
    modified: SharedString,
    size: SharedString,
    cx: &App,
) -> Vec<Div> {
    let layout = &tokens().layout;
    let muted = cx.theme().muted_foreground;
    let mut cells = Vec::new();
    if fitting.doc_type {
        // A row, so the tag takes its text's width, not the column's.
        let cell = h_flex().w(px(layout.type_width)).flex_shrink_0();
        cells.push(cell.child(tag));
    }
    if fitting.date {
        let cell = column(px(layout.date_width)).text_sm().text_color(muted);
        cells.push(cell.child(modified));
    }
    if fitting.size {
        let cell = column(px(layout.size_width)).text_sm().text_color(muted);
        cells.push(cell.text_right().child(size));
    }
    cells
}

/// Column headers over the list. The side padding is `ListItem`'s (12 px) plus the card's,
/// so the columns line up with each [`FileLine`].
fn header(fitting: Fitting, cx: &App) -> impl IntoElement {
    let layout = &tokens().layout;
    let doc_type = column(px(layout.type_width)).child("Type");
    let date = column(px(layout.date_width)).child("Last modified");
    let size = column(px(layout.size_width)).text_right().child("Size");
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
                .children(fitting.doc_type.then_some(doc_type))
                .children(fitting.date.then_some(date))
                .children(fitting.size.then_some(size)),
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
        /// Opens the type menu from the tag; `None` while the file has no type yet.
        pick: Option<TagPick>,
    },
}

/// One line of the list: a folder, or a file with its columns.
#[derive(IntoElement)]
struct FileLine {
    ix: usize,
    depth: usize,
    guides: Guides,
    selected: bool,
    fitting: Fitting,
    content: LineContent,
    on_click: ClickHandler,
    /// What dragging this line carries; `None` for a folder.
    drag: Option<DraggedFiles>,
    on_drop: DropHandler,
    on_finder_drag: FinderDragHandler,
    /// Marked as the place the dragged files go to.
    gets_drop: bool,
    /// Whether the line above, and the one below, is marked too.
    joins_above: bool,
    joins_below: bool,
    menu: MenuBuilder,
}

impl RenderOnce for FileLine {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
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
                            None => line_name(self.ix, name).into_any_element(),
                        }),
                )
                .children(details(
                    self.fitting,
                    type_tag(doc_type, tag_group, dot, pick, cx),
                    modified,
                    size,
                    cx,
                )),
        };
        // A ListItem only takes its content's width unless told otherwise; rows must span the header.
        let on_drop = self.on_drop;
        let on_finder_drag = self.on_finder_drag;
        // The row's padding is in `row_line`, so guide lines can run its full height.
        let mut item = ListItem::new(self.ix)
            .w_full()
            .py_0()
            // The selection's colour would cover the mark.
            .selected(self.selected && !self.gets_drop)
            .when(self.gets_drop, |item| item.bg(cx.theme().drop_target))
            // Square where marked lines meet, so they join into one block.
            .when(!self.joins_above, |item| item.rounded_t(cx.theme().radius))
            .when(!self.joins_below, |item| item.rounded_b(cx.theme().radius))
            .on_click(self.on_click)
            .on_drop(move |dragged: &DraggedFiles, window, cx| on_drop(dragged, window, cx))
            .on_drag_move(move |drag, window, cx| on_finder_drag(drag, window, cx));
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
    fn a_double_click_on_a_file_previews_it() {
        assert_eq!(on_row_click(false, 2), RowClick::Preview);
    }

    #[test]
    fn a_single_click_on_a_file_only_selects_it() {
        assert_eq!(on_row_click(false, 1), RowClick::Select);
    }

    #[test]
    fn clicks_on_a_folder_still_toggle_it() {
        assert_eq!(on_row_click(true, 1), RowClick::ToggleFolder);
        assert_eq!(on_row_click(true, 2), RowClick::ToggleFolder);
    }

    #[test]
    fn a_narrow_list_gives_up_size_then_date_then_type() {
        let shown = |width| {
            let fitting = Fitting::in_list(width);
            (fitting.doc_type, fitting.date, fitting.size)
        };
        assert_eq!(shown(588.0), (true, true, true));
        assert_eq!(shown(587.0), (true, true, false));
        assert_eq!(shown(484.0), (true, true, false));
        assert_eq!(shown(483.0), (true, false, false));
        assert_eq!(shown(348.0), (true, false, false));
        assert_eq!(shown(347.0), (false, false, false));
    }

    #[test]
    fn every_preview_file_gets_a_real_file_icon() {
        for (name, ..) in GHOST_FILES {
            assert_ne!(FileKind::of(Path::new(name)), FileKind::Other, "{name}");
        }
    }
}
