//! Drawing the window: the top bar, the columns, the footer with progress and cost, and the
//! window-wide key actions.

use gpui_kit::component::breadcrumb::Breadcrumb;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::Input;
use gpui_kit::component::resizable::resize_handle;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Sizable as _, TitleBar, h_flex, v_flex,
};
use gpui_kit::{
    App, AppContext as _, Axis, Context, Div, DragMoveEvent, Empty, Entity, FontWeight,
    InteractiveElement as _, IntoElement, ObjectFit, ParentElement as _, Render, RenderOnce,
    Stateful, StatefulInteractiveElement as _, Styled as _, StyledImage as _, Window, div, img, px,
};

use gpui_kit::assets::IconName as AssetIcon;
use gpui_kit::prelude::FluentBuilder as _;

use crate::agent_panel::AgentPanel;
use crate::agent_panel::file_ops::PlanOutput;
use crate::assets::{BACKGROUND, GRAIN};
use crate::file_list::FileList;
use crate::footer::Footer;
use crate::indexer::IndexJob;
use crate::keymap::{
    AddFolder, ApplyPlan, ClosePreview, CloseSettings, FindInFile, FocusAgentInput, LIST_CONTEXT,
    NewChat, OpenInQuickLook, PageDown, PageUp, Print, RotateLeft, RotateRight, ScrollToBottom,
    ScrollToTop, SelectNext, SelectPrev, ToggleFullScreen, TogglePreview, ToggleSettings,
    UndoApply, ZoomIn, ZoomOut, ZoomReset, is_key_repeat,
};
use crate::library::Library;
use crate::meter::{cost_text, details_text};
use crate::preview::{Scroll, Zoom};
use crate::theme::{Appearance, color, tokens};
use crate::ui::{bar_button_look, turning};
use crate::workspace::columns::dragged_preview;
use crate::workspace::{FileOp, Workspace};

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Time from `main` to the first frame being drawn (spec §6 budget 500 ms).
        if let Some(started) = self.started.take() {
            window.on_next_frame(move |_, _| {
                eprintln!("first frame after {} ms", started.elapsed().as_millis());
            });
        }

        if let Some(step) = self.onboarding_step(cx) {
            return self.render_onboarding(step, window, cx);
        }
        if self.chat_shows(cx) {
            self.answer_unseen = false;
        }
        let right = if self.settings_open {
            self.settings.clone().into_any_element()
        } else {
            self.panel.clone().into_any_element()
        };

        let gap = tokens().layout.panel_gap;
        let columns = self.columns(window, cx);
        let expanded = self.preview.read(cx).is_expanded();
        if let Some(width) = columns.list {
            self.file_list.update(cx, |list, _| list.set_width(width));
        }
        let preview = columns
            .preview
            .map(|width| self.preview_column(width, columns.list.is_some(), window, cx));
        v_flex()
            .size_full()
            .relative()
            // The soft background first, so everything else draws over it.
            .children(background(window, cx))
            // On the root, so these work whether the list or a text box has focus.
            .on_action(cx.listener(|this, _: &FocusAgentInput, window, cx| {
                this.focus_agent_input(window, cx)
            }))
            // These show their result in the chat or the footer, which an expanded preview hides.
            .on_action(cx.listener(|this, _: &AddFolder, window, cx| {
                this.leave_expanded(window, cx);
                this.add_folder(cx)
            }))
            .on_action(cx.listener(|this, _: &NewChat, window, cx| {
                this.open_chat(window, cx);
                this.panel.update(cx, |panel, cx| panel.clear(cx))
            }))
            .on_action(
                cx.listener(|this, _: &TogglePreview, window, cx| this.toggle_preview(window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &ClosePreview, window, cx| this.escape_preview(window, cx)),
            )
            // The list runs these itself; they get here while it is hidden or the preview has
            // the keyboard.
            .on_action(cx.listener(|this, _: &SelectNext, _, cx| this.select_file(true, cx)))
            .on_action(cx.listener(|this, _: &SelectPrev, _, cx| this.select_file(false, cx)))
            .on_action(cx.listener(|this, _: &OpenInQuickLook, window, cx| {
                if let Some(path) = this.preview.read(cx).path() {
                    window.preview_file(path, &OpenInQuickLook);
                }
            }))
            .on_action(cx.listener(|this, _: &ZoomIn, _, cx| this.zoom_preview(Zoom::In, cx)))
            .on_action(cx.listener(|this, _: &ZoomOut, _, cx| this.zoom_preview(Zoom::Out, cx)))
            .on_action(cx.listener(|this, _: &ZoomReset, _, cx| this.zoom_preview(Zoom::Reset, cx)))
            .on_action(cx.listener(|this, _: &RotateLeft, _, cx| this.rotate_preview(false, cx)))
            .on_action(cx.listener(|this, _: &RotateRight, _, cx| this.rotate_preview(true, cx)))
            .on_action(cx.listener(|this, _: &FindInFile, window, cx| {
                this.preview
                    .update(cx, |preview, cx| preview.open_search(window, cx))
            }))
            .on_action(cx.listener(|this, _: &Print, window, cx| this.print_preview(window, cx)))
            .on_action(
                cx.listener(|this, _: &PageUp, _, cx| this.scroll_preview(Scroll::PageUp, cx)),
            )
            .on_action(
                cx.listener(|this, _: &PageDown, _, cx| this.scroll_preview(Scroll::PageDown, cx)),
            )
            .on_action(
                cx.listener(|this, _: &ScrollToTop, _, cx| this.scroll_preview(Scroll::Top, cx)),
            )
            .on_action(cx.listener(|this, _: &ScrollToBottom, _, cx| {
                this.scroll_preview(Scroll::Bottom, cx)
            }))
            .on_action(|_: &ToggleFullScreen, window, _| window.toggle_fullscreen())
            .on_action(
                cx.listener(|this, _: &ToggleSettings, window, cx| {
                    this.toggle_settings(window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &CloseSettings, window, cx| this.close_settings(window, cx)),
            )
            .on_action(cx.listener(|this, _: &ApplyPlan, window, cx| {
                if this.preview.read(cx).is_filling_in(window, cx) {
                    return;
                }
                // The plan is on screen before the folder dialog opens over it.
                this.open_chat(window, cx);
                this.request_file_op(FileOp::Save(PlanOutput::Copies), cx)
            }))
            .on_action(cx.listener(|this, _: &UndoApply, window, cx| {
                // A form's text box has nothing left to undo. That must not reach the files.
                // Nor may ⌘Z after a tick, which the user would expect to take back the tick.
                let preview = this.preview.read(cx);
                let is_in_form = preview.has_unsaved_values() && preview.has_keyboard(window, cx);
                if is_in_form || preview.is_typing(window, cx) {
                    return;
                }
                this.leave_expanded(window, cx);
                this.undo(cx)
            }))
            .child(self.render_top_bar(!expanded, cx))
            // The file list is a white card; the chat sits on the base itself and ends
            // where the card does. The footer runs under the card only.
            .child(
                h_flex()
                    .flex_1()
                    .w_full()
                    .min_h_0()
                    .pl(px(gap))
                    // The chat has its own space at the window's edge.
                    .when(columns.chat.is_none(), |row| row.pr(px(gap)))
                    .gap(px(gap))
                    .on_drag_move(cx.listener(
                        |this, drag: &DragMoveEvent<PreviewEdge>, window, cx| {
                            let window_width = f32::from(window.viewport_size().width);
                            let x = f32::from(drag.event.position.x);
                            this.preview_width = dragged_preview(
                                x,
                                window_width,
                                this.side_open(),
                                &tokens().layout,
                            );
                            cx.notify();
                        },
                    ))
                    .children(columns.list.map(|_| {
                        v_flex()
                            .debug_selector(|| "file-card".into())
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .bg(color(&tokens().colors.background))
                            .border_1()
                            .border_color(cx.theme().border)
                            .rounded(cx.theme().radius_lg)
                            .overflow_hidden()
                            .children(self.labelling_bar(cx))
                            .child(self.file_list.clone())
                    }))
                    .children(preview)
                    .children(columns.chat.map(|width| {
                        div()
                            .w(px(width))
                            .flex_shrink_0()
                            .h_full()
                            // Not clipped: the message box's focus ring reaches past the bottom.
                            .child(right)
                    })),
            )
            .child(if expanded {
                // The document fills the window: only the space the footer's edge leaves.
                div().h(px(gap)).flex_shrink_0()
            } else {
                h_flex()
                    .w_full()
                    .pl(px(gap))
                    .when(columns.chat.is_none(), |row| row.pr(px(gap)))
                    .gap(px(gap))
                    .child(div().flex_1().min_w_0().child(StatusLine {
                        list_hidden: columns.list.is_none(),
                        library: self.library.clone(),
                        file_list: self.file_list.clone(),
                        panel: self.panel.clone(),
                        workspace: cx.entity(),
                        new_files: self.follower.question(),
                        waiting: self.waiting_drops.text(),
                    }))
                    .children(columns.chat.map(|width| div().w(px(width)).flex_shrink_0()))
            })
    }
}

/// What dragging the preview's left edge carries.
struct PreviewEdge;

impl Workspace {
    fn zoom_preview(&mut self, zoom: Zoom, cx: &mut Context<Self>) {
        self.preview
            .update(cx, |preview, cx| preview.zoom(zoom, cx));
    }

    fn rotate_preview(&mut self, right: bool, cx: &mut Context<Self>) {
        self.preview
            .update(cx, |preview, cx| preview.rotate(right, cx));
    }

    /// Holding ⌘P down counts once, or each repeat would start the reading again.
    fn print_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !is_key_repeat() {
            self.preview
                .update(cx, |preview, cx| preview.print(window, cx));
        }
    }

    fn scroll_preview(&mut self, scroll: Scroll, cx: &mut Context<Self>) {
        self.preview
            .update(cx, |preview, cx| preview.scroll(scroll, cx));
    }

    /// The preview, with an edge to drag while the list is beside it.
    fn preview_column(
        &self,
        width: f32,
        list_shown: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let column = div()
            .relative()
            .w(px(width))
            .flex_shrink_0()
            .h_full()
            .child(self.preview.clone());
        if !list_shown {
            // The hidden list's keyboard focus and keys, so ↑/↓, Space and Esc go on working.
            // Not its keys while the user types in the preview's search box.
            let typing = self.preview.read(cx).is_typing(window, cx);
            return column
                .track_focus(&self.file_list.read(cx).focus_handle())
                .when(!typing, |column| column.key_context(LIST_CONTEXT));
        }
        let handle = resize_handle("preview-edge", Axis::Horizontal)
            .on_drag(PreviewEdge, |_, _, _, cx| cx.new(|_| Empty));
        // Lies on the card's own border, between its round corners.
        let corner = cx.theme().radius_lg;
        let edge = div().absolute().left_0().top(corner).bottom(corner);
        column.child(edge.child(handle))
    }

    /// One row with the window's traffic lights: where you are, search, then the chat button.
    /// Just the traffic lights while the document fills the window.
    fn render_top_bar(&self, full: bool, cx: &mut Context<Self>) -> TitleBar {
        // No fill or line of its own: the bar sits on the background.
        let bar = TitleBar::new()
            .h(px(tokens().layout.top_bar_height))
            .bg(gpui_kit::transparent_black())
            .border_b_0();
        if !full {
            return bar;
        }
        let file_list = self.file_list.read(cx);
        let folders = file_list.breadcrumb();
        let filter = file_list.filter();
        let muted = cx.theme().muted_foreground;
        // "All folders" is a one-item breadcrumb, so it looks like any other place.
        let place = if folders.is_empty() {
            Breadcrumb::new().child("All folders")
        } else {
            Breadcrumb::new().children(folders)
        };
        let new_chat = self.chat_shows(cx).then(|| {
            self.panel
                .update(cx, |panel, cx| panel.render_new_chat(cx).into_any_element())
        });
        let no_ai = self.library.read(cx).settings().chosen_model().is_none();
        let choose_ai = no_ai.then(|| {
            Button::new("choose-ai")
                .custom(bar_button_look(cx).foreground(muted))
                .label("Choose an AI")
                .on_click(cx.listener(|this, _, window, cx| this.choose_ai(window, cx)))
        });

        // Two parts with the same widths as the columns below, so search ends where the
        // list does while the chat is open.
        let row = h_flex()
            // The title bar grows with its content, past the window's edge, unless the
            // content is absolute. Now the folder's name is cut and search shrinks instead.
            .absolute()
            .size_full()
            .gap(px(tokens().layout.panel_gap))
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .gap_3()
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .gap_2()
                            .text_lg()
                            .font_weight(FontWeight(tokens().font.heading_weight))
                            .child(Icon::new(IconName::Folder).size_5().text_color(muted))
                            .child(place),
                    )
                    .child(
                        div()
                            .debug_selector(|| "top-search".into())
                            .w(px(tokens().layout.search_width))
                            .min_w_0()
                            .child(
                                Input::new(&filter)
                                    .cleanable(true)
                                    .rounded(cx.theme().radius)
                                    .bg(color(&tokens().colors.background))
                                    .gap_1()
                                    .prefix(Icon::new(IconName::Search).small().text_color(muted)),
                            ),
                    ),
            )
            .child(
                h_flex()
                    .when(self.side_open(), |part| {
                        part.w(px(tokens().layout.chat_width))
                    })
                    .flex_shrink_0()
                    .h_full()
                    .justify_end()
                    .gap_1()
                    // Ends where the file card does with the chat closed, and stays there.
                    .pr(px(tokens().layout.panel_gap))
                    .children(choose_ai)
                    .children(new_chat)
                    .child(self.render_chat_button(cx)),
            );
        bar.child(div().relative().size_full().child(row))
    }

    /// White with a border, like the search box, while the chat is on screen. The dot says an
    /// answer came while it was not.
    fn render_chat_button(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let shows = self.chat_shows(cx);
        let colors = &tokens().colors;
        let white = color(&colors.background);
        let mut look = bar_button_look(cx);
        if shows {
            look = look
                .color(color(&colors.border))
                .foreground(color(&colors.accent))
                .hover(white);
        }
        // Not `.selected`: the kit then shows no change while the mouse is down.
        let button = Button::new("toggle-chat")
            .custom(look)
            .icon(AssetIcon::MessageCircle)
            .accessibility_label("Chat")
            .tooltip("Chat")
            .toggled(shows)
            .when(shows, |button| button.bg(white).border_1())
            .on_click(cx.listener(|this, _, window, cx| this.toggle_chat(window, cx)));
        div()
            .relative()
            .child(button)
            .when(self.has_unseen_answer(cx), |this| {
                this.child(
                    div()
                        .debug_selector(|| "answer-dot".into())
                        .absolute()
                        .top(px(4.0))
                        .right(px(4.0))
                        .size(px(7.0))
                        .rounded_full()
                        .bg(color(&colors.accent)),
                )
            })
    }
}

/// The grain tile's size on screen; the image is twice that, for Retina screens.
const GRAIN_TILE: f32 = 128.0;

/// The pastel image, the canvas over it (less colour, more canvas) and the grain tiles.
pub(super) fn background(window: &Window, cx: &App) -> Vec<gpui_kit::AnyElement> {
    let appearance = *cx.global::<Appearance>();
    let mut layers = vec![
        img(BACKGROUND)
            .absolute()
            .inset_0()
            .size_full()
            .object_fit(ObjectFit::Cover)
            .into_any_element(),
        div()
            .absolute()
            .inset_0()
            .bg(color(&tokens().colors.canvas).opacity(1.0 - appearance.colour))
            .into_any_element(),
    ];
    if appearance.grain > 0.0 {
        let size = window.viewport_size();
        let columns = tiles_to_cover(f32::from(size.width), GRAIN_TILE);
        let rows = tiles_to_cover(f32::from(size.height), GRAIN_TILE);
        for row in 0..rows {
            for column in 0..columns {
                layers.push(
                    img(GRAIN)
                        .absolute()
                        .left(px(column as f32 * GRAIN_TILE))
                        .top(px(row as f32 * GRAIN_TILE))
                        .size(px(GRAIN_TILE))
                        .opacity(appearance.grain)
                        .into_any_element(),
                );
            }
        }
    }
    layers
}

/// How many tiles of `tile` it takes to cover `length`.
fn tiles_to_cover(length: f32, tile: f32) -> usize {
    (length / tile).ceil().max(0.0) as usize
}

/// The hover text's width, which about this many characters always fit in.
const HOVER_WIDTH: f32 = 600.0;
const HOVER_WRAPS_AT: usize = 50;

/// The line under the list: progress and Cancel while indexing (and while labelling, if the list
/// with its bar is hidden), otherwise the app's last message (if any) and the cost.
#[derive(IntoElement)]
struct StatusLine {
    list_hidden: bool,
    library: Entity<Library>,
    file_list: Entity<FileList>,
    panel: Entity<AgentPanel>,
    workspace: Entity<Workspace>,
    /// More new files than are labelled without asking.
    new_files: Option<usize>,
    /// Dropped files that are copied next.
    waiting: Option<String>,
}

impl RenderOnce for StatusLine {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let question = self
            .new_files
            .map(|count| label_question(count, self.workspace.clone()));
        let waiting = self
            .waiting
            .clone()
            .map(|text| div().min_w_0().truncate().child(text));
        // On a row of its own, so its buttons stay in place when a message comes or goes.
        let others = (question.is_some() || waiting.is_some()).then(|| {
            h_flex()
                .debug_selector(|| "footer-others".into())
                .w_full()
                .gap_2()
                .children(question)
                .children(waiting)
        });
        v_flex()
            .w_full()
            .px_1()
            .py_1p5()
            .gap_1()
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .child(self.first_row(cx))
            .children(others)
    }
}

impl StatusLine {
    /// What the app is doing, else the message that matters now.
    fn first_row(self, cx: &mut App) -> impl IntoElement {
        // As high as a line of text, also when it is empty.
        let row = h_flex().w_full().min_h_5().gap_2();
        let library = self.library.read(cx);
        let is_busy = library.footer().is_busy();
        // Labelling has a bar over the list.
        let here = library
            .job()
            .filter(|job| !job.classifying || self.list_hidden);
        if let Some(job) = here.filter(|job| job.shows_progress()) {
            let waiting = self.panel.read(cx).notice_waiting();
            let text = with_busy_answer(job_text(job, waiting), is_busy);
            let cancel = (!job.stop_requested()).then(|| cancel_button(self.library.clone()));
            return row.child(working_label(text)).children(cancel);
        }
        if let Some(text) = library.copying() {
            let text = with_busy_answer(text.to_string(), is_busy);
            return row.child(working_label(text));
        }
        let selected = selection_text(self.file_list.read(cx).selected_count());
        row.children(selected.map(|text| div().flex_shrink_0().child(text)))
            .child(footer_text(library.footer()))
            .child(ModelStatus { panel: self.panel })
    }
}

pub(super) fn job_text(job: &IndexJob, notice_waiting: bool) -> String {
    let (walking, done, total) = job.progress();
    if job.stop_requested() {
        "Cancelling".to_string()
    } else if job.classifying {
        classify_progress_text(notice_waiting, done, total)
    } else {
        progress_text(walking, done, total)
    }
}

pub(super) fn cancel_button(library: Entity<Library>) -> Button {
    Button::new("cancel-index")
        .label("Cancel")
        .on_click(move |_, _, cx| library.update(cx, |library, cx| library.cancel_index(cx)))
}

/// Progress has the whole line, so it also answers a click that can't work yet.
fn with_busy_answer(text: String, is_busy: bool) -> String {
    match is_busy {
        true => format!("{text}; try again after that"),
        false => text,
    }
}

/// "Label 300 new files?" below the status, which still says why a click can't start yet.
fn label_question(count: usize, workspace: Entity<Workspace>) -> impl IntoElement {
    let (yes, no) = (workspace.clone(), workspace);
    h_flex()
        .flex_shrink_0()
        .gap_2()
        .child(format!("Label {count} new files?"))
        .child(
            Button::new("label-new")
                .label("Label")
                .on_click(move |_, _, cx| {
                    yes.update(cx, |workspace, cx| workspace.accept_labelling(cx))
                }),
        )
        .child(
            Button::new("label-later")
                .label("Not now")
                .on_click(move |_, _, cx| {
                    no.update(cx, |workspace, cx| workspace.decline_labelling(cx))
                }),
        )
}

/// The footer's right side: the session's cost, nothing before the first model call. The
/// rest of spec §6 (model, fallback, latency) is on hover; a dot says a fallback answered.
/// Offline (mock or replay) it says "offline" instead, as nothing is spent.
#[derive(IntoElement)]
struct ModelStatus {
    panel: Entity<AgentPanel>,
}

impl RenderOnce for ModelStatus {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let panel = self.panel.read(cx);
        // Recordings and the mock script cost nothing; a grey word says so instead.
        if let Some(note) = panel.offline_note() {
            return h_flex()
                .id("offline")
                .gap_1()
                .tooltip(move |window, cx| Tooltip::new(note).build(window, cx))
                .child(Icon::new(AssetIcon::CloudOff).size_3p5())
                .child("offline")
                .into_any_element();
        }
        let stats = panel.meter_stats();
        let (Some(cost), Some(details)) = (cost_text(&stats), details_text(&stats)) else {
            return div().into_any_element();
        };
        h_flex()
            .id("model-status")
            .tooltip(move |window, cx| Tooltip::new(details.clone()).build(window, cx))
            .gap_1p5()
            .flex_shrink_0()
            .children(
                stats
                    .fallback
                    .then(|| div().size_1p5().rounded_full().bg(cx.theme().warning)),
            )
            .child(cost)
            .into_any_element()
    }
}

/// "N selected", only once there is more than one; a single line needs no count.
fn selection_text(count: usize) -> Option<String> {
    (count > 1).then(|| format!("{count} selected"))
}

/// A small turning hourglass, then the text: what the app is busy with.
pub(super) fn working_label(text: String) -> Div {
    h_flex()
        .flex_1()
        .min_w_0()
        .gap_1p5()
        .child(turning(
            Icon::new(AssetIcon::Hourglass).size_3().flex_shrink_0(),
        ))
        .child(div().truncate().child(text))
}

/// The one message that matters now. All there is to tell shows on hover.
pub(super) fn footer_text(footer: &Footer) -> Stateful<Div> {
    let full = footer.hover();
    let mut line = div()
        .id("status")
        .debug_selector(|| "footer-text".into())
        .flex_1()
        .min_w_0()
        .truncate();
    if !full.is_empty() {
        line = line.tooltip(move |window, cx| hover_text(full.clone()).build(window, cx));
    }
    line.child(footer.text().to_string())
}

/// A tooltip doesn't wrap a long text by itself: it would go on past the window's edge.
fn hover_text(text: String) -> Tooltip {
    let is_long = text
        .lines()
        .any(|line| line.chars().count() > HOVER_WRAPS_AT);
    Tooltip::element(move |window, _| {
        // Room for the tooltip's own edges in a narrow window.
        let widest = window.viewport_size().width - px(40.0);
        div()
            .debug_selector(|| "footer-hover".into())
            .when(is_long, |hover| hover.w(px(HOVER_WIDTH).min(widest)))
            .child(text.clone())
    })
}

fn progress_text(walking: bool, done: usize, total: usize) -> String {
    if walking || total == 0 {
        format!("Looking for documents ({total} found)")
    } else {
        format!("Reading {done} of {total} files")
    }
}

fn classify_progress_text(waiting: bool, done: usize, total: usize) -> String {
    if waiting {
        "Waiting for your OK in the chat".to_string()
    } else if total == 0 {
        "Looking for new documents".to_string()
    } else {
        format!("Labelling {done} of {total}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_answers_a_click_that_came_too_early() {
        let job = IndexJob::default();
        job.total.store(5, std::sync::atomic::Ordering::Relaxed);
        let text = |is_busy| with_busy_answer(job_text(&job, false), is_busy);
        assert_eq!(text(false), "Reading 0 of 5 files");
        assert_eq!(text(true), "Reading 0 of 5 files; try again after that");
        job.request_stop();
        assert_eq!(text(true), "Cancelling; try again after that");
    }

    #[test]
    fn grain_tiles_cover_the_window_with_no_gap() {
        assert_eq!(tiles_to_cover(0.0, 128.0), 0);
        assert_eq!(tiles_to_cover(128.0, 128.0), 1);
        assert_eq!(tiles_to_cover(129.0, 128.0), 2);
    }

    #[test]
    fn the_footer_counts_the_selection_only_past_one_line() {
        assert_eq!(selection_text(0), None);
        assert_eq!(selection_text(1), None);
        assert_eq!(selection_text(3), Some("3 selected".to_string()));
    }

    #[test]
    fn progress_says_files_found_until_the_walk_ends() {
        assert_eq!(progress_text(true, 0, 7), "Looking for documents (7 found)");
        assert_eq!(
            progress_text(false, 0, 0),
            "Looking for documents (0 found)"
        );
        assert_eq!(progress_text(false, 3, 7), "Reading 3 of 7 files");
    }

    #[test]
    fn classify_progress_asks_for_the_notice_while_it_waits() {
        assert_eq!(
            classify_progress_text(true, 0, 5),
            "Waiting for your OK in the chat"
        );
    }

    #[test]
    fn classify_progress_counts_documents_once_it_knows_how_many() {
        assert_eq!(
            classify_progress_text(false, 0, 0),
            "Looking for new documents"
        );
        assert_eq!(classify_progress_text(false, 2, 5), "Labelling 2 of 5");
    }
}
