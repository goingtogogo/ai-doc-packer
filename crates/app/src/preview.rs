//! The preview column (docs/specs/preview.md): shows the file selected in the list. All
//! reading and drawing is on background threads; pictures live in memory only.

use std::cell::Cell;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use async_channel::Receiver;
use gpui_kit::component::VirtualListScrollHandle;
use gpui_kit::component::input::InputState;
use gpui_kit::{
    App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Pixels, Point, Size,
    Subscription, Task, Window, point, px, size,
};

use crate::file_list::{FileList, Picked};
use crate::rows::Row;
use crate::theme::tokens;
use crate::user_actions::{Moved, new_path};

mod bar;
mod cache;
mod drawer;
pub mod form;
mod form_layer;
mod page_area;
mod pages;
pub mod print;
mod search_box;
// Not even built for tests, so none can open the panel or reach a printer.
#[cfg(not(test))]
mod print_panel;
mod state;
#[cfg(test)]
pub mod test_pdf;
mod text_layer;
pub mod texts;
mod view;

use cache::FileVersion;
use drawer::Done;
pub use form_layer::TEXT_REFUSED;
#[cfg(test)]
pub use form_layer::in_words;
use pages::{EDGE, Hold, LastTurn, Pages, page_fit, pinch, zoom_in, zoom_out};
use state::{Details, Look, State, is_pdf};

/// How long nothing must change before the files beside the shown one are drawn too, a pinch
/// gets its sharp picture, and "Loading…" shows on a page that is still not ready.
const REST: Duration = Duration::from_millis(150);

pub enum PreviewEvent {
    /// The ⤢ button: fill the window, or go back.
    ToggleExpanded,
    Close,
    OpenInQuickLook(PathBuf),
    SaveFilled,
}

#[derive(Debug, Clone, Copy)]
pub enum Zoom {
    In,
    Out,
    Reset,
}

#[derive(Debug, Clone, Copy)]
pub enum Scroll {
    PageUp,
    PageDown,
    Top,
    Bottom,
}

/// What the window's tests check.
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OnScreen {
    pub page: usize,
    pub pages: usize,
    pub percent: f32,
    pub turns: u8,
    pub thumbs: bool,
    pub drawn_px: u32,
    /// Pages beside the ones on screen are drawn too.
    pub draws_beside: bool,
    /// Pictures still to come.
    pub missing: usize,
    pub bytes: usize,
    pub failed: bool,
}

pub struct Preview {
    open: bool,
    /// The document fills the window.
    expanded: bool,
    state: State,
    /// The space between the strip and the bottom bar, as last laid out.
    body: Size<f32>,
    /// The screen's pixels per point.
    scale: f32,
    /// In percent.
    zoom: f32,
    /// Quarter turns clockwise.
    turns: u8,
    last_turn: Option<LastTurn>,
    /// During a pinch, or while the column's edge is dragged, the picture is only stretched;
    /// drawing each step would be slow.
    resizing: bool,
    thumbs_open: bool,
    /// Where the pages and the thumbnails sit; `None` until the number of pages is known.
    pages: Option<Pages>,
    thumbs: Option<Pages>,
    scroll: VirtualListScrollHandle,
    thumb_scroll: VirtualListScrollHandle,
    /// The top left corner of the space the pages scroll in, as last laid out.
    pages_origin: Rc<Cell<Point<Pixels>>>,
    /// The words in the search box.
    search_input: Entity<InputState>,
    open_box: Option<form_layer::OpenBox>,
    focus: FocusHandle,
    /// Nothing has changed for [`REST`].
    rested: bool,
    // GPUI cancels a task when it is dropped, so running tasks are kept here.
    _rest: Task<()>,
    _results: Task<()>,
    _search: Subscription,
    /// Reads the file to print; dropped when the user moves on, so its panel never opens.
    _print: Task<()>,
}

impl EventEmitter<PreviewEvent> for Preview {}

impl Preview {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (state, results) = State::new();
        let search_input = cx.new(|cx| InputState::new(window, cx).placeholder("Search this file"));
        let search = cx.subscribe_in(&search_input, window, Self::on_search_event);
        Self {
            open: false,
            expanded: false,
            state,
            body: size(0.0, 0.0),
            scale: 1.0,
            zoom: 100.0,
            turns: 0,
            last_turn: None,
            resizing: false,
            thumbs_open: false,
            pages: None,
            thumbs: None,
            scroll: VirtualListScrollHandle::new(),
            thumb_scroll: VirtualListScrollHandle::new(),
            pages_origin: Rc::default(),
            search_input,
            open_box: None,
            focus: cx.focus_handle(),
            rested: false,
            _rest: Task::ready(()),
            _results: Self::take_results(results, cx),
            _search: search,
            _print: Task::ready(()),
        }
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn is_expanded(&self) -> bool {
        self.expanded
    }

    /// The pages get their new size from the next layout.
    pub fn set_expanded(&mut self, expanded: bool, cx: &mut Context<Self>) {
        self.expanded = expanded;
        cx.notify();
    }

    /// The file on screen.
    pub fn path(&self) -> Option<&Path> {
        self.state.path()
    }

    #[cfg(test)]
    pub fn on_screen(&self) -> OnScreen {
        let pages = self.pages.as_ref();
        let look = self.state.look();
        let (missing, bytes) = self.state.missing_and_bytes();
        let content = self.state.shown().map(|shown| &shown.content);
        OnScreen {
            page: pages.map_or(0, |p| p.current(offset(&self.scroll).1) + 1),
            pages: pages.map_or(0, Pages::count),
            percent: self.zoom,
            turns: look.turns,
            thumbs: self.thumbs_shown(),
            drawn_px: look.width_px,
            draws_beside: look.around != look.on_screen,
            missing,
            bytes,
            failed: matches!(content, Some(state::Content::Failed(_))),
        }
    }

    /// The text that ⌘C would copy, and what the search box says.
    #[cfg(test)]
    pub fn text_on_screen(&self) -> (Option<String>, Option<texts::Count>) {
        let texts = self.state.texts();
        let pages = self.state.sizes().map(|sizes| sizes.len());
        let selected = texts.selected_text().map(str::to_string);
        (selected, texts.count(pages))
    }

    /// What is in the boxes of a page, in words.
    #[cfg(test)]
    pub fn boxes_on(&self, page: usize) -> Vec<String> {
        let boxes = self.state.form().boxes(page);
        boxes.iter().map(form_layer::in_words).collect()
    }

    /// The pages on screen have everything the user filled in.
    #[cfg(test)]
    pub fn is_drawn_filled(&self) -> bool {
        let form = self.state.form();
        form.on_screen().is_some() && form.is_shown()
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.focus.focus(window, cx);
    }

    /// The keyboard is on the pages or on one of the buttons.
    pub fn has_keyboard(&self, window: &Window, cx: &App) -> bool {
        self.focus.contains_focused(window, cx)
    }

    /// Opens the column on the list's file. `scale` is the screen's pixels per point.
    pub fn open(
        &mut self,
        list: &Entity<FileList>,
        column_width: f32,
        scale: f32,
        cx: &mut Context<Self>,
    ) {
        self.open = true;
        // The height is not known before the first layout.
        self.body = size(column_width - 2.0 * EDGE, 0.0);
        self.scale = scale;
        self.follow(list, cx);
        cx.notify();
    }

    /// Closes the column and forgets every picture.
    pub fn close(&mut self, cx: &mut Context<Self>) {
        self.open = false;
        self.expanded = false;
        self._rest = Task::ready(());
        self._print = Task::ready(());
        self.state.clear();
        self.start_at_the_top();
        cx.notify();
    }

    /// Shows what the list has selected now. Called on every change in the list, so it does
    /// nothing when the file is the same.
    pub fn follow(&mut self, list: &Entity<FileList>, cx: &mut Context<Self>) {
        if !self.open {
            return;
        }
        let list = list.read(cx);
        let details = self.picked_row(list).map(Details::of);
        let beside = list.files_beside();
        self.show(details, beside, cx);
    }

    fn picked_row<'a>(&self, list: &'a FileList) -> Option<&'a Row> {
        match list.picked() {
            Picked::File(row) => Some(row),
            Picked::Nothing => None,
            Picked::SearchTyped => self.state.path().and_then(|path| list.row(path)),
        }
    }

    /// Following the list would leave a form with unsaved values.
    pub fn would_leave_form(&self, list: &FileList) -> bool {
        let next = self.picked_row(list).map(|row| row.path.as_path());
        self.open && self.has_unsaved_values() && next != self.path()
    }

    fn show(&mut self, details: Option<Details>, beside: Vec<PathBuf>, cx: &mut Context<Self>) {
        let path = details.as_ref().map(|details| details.path.as_path());
        let width_px = path.map_or(0, |path| self.first_width_px(path));
        let change = self.state.show(details, beside, width_px);
        if change.file {
            self._print = Task::ready(());
            self.start_at_the_top();
            self.lay_out(Hold::Top);
            self.wait_for_rest(cx);
        }
        if change.file || change.details {
            cx.notify();
        }
    }

    /// The user moved or renamed these in the list. The shown file stays where it is scrolled to.
    pub fn files_moved(&mut self, moved: &[Moved]) {
        let Some(path) = self.state.path().map(Path::to_path_buf) else {
            return;
        };
        let now = new_path(path.clone(), moved);
        if now != path {
            self.state.file_moved(&now);
        }
    }

    /// Looks at the shown file on disk again: it may have been edited, or downloaded from
    /// iCloud, which changes nothing in the list.
    pub fn look_again(&mut self, cx: &mut Context<Self>) {
        if self.open && self.state.look_again() {
            self.file_may_have_changed(cx);
        }
    }

    fn file_may_have_changed(&mut self, cx: &mut Context<Self>) {
        self.lay_out(Hold::Top);
        self.wait_for_rest(cx);
        cx.notify();
    }

    /// Every file starts at 100%, upright, on page 1.
    fn start_at_the_top(&mut self) {
        self.zoom = 100.0;
        self.turns = 0;
        self.last_turn = None;
        self.resizing = false;
        self.pages = None;
        self.thumbs = None;
        self.scroll.set_offset(point(px(0.0), px(0.0)));
        self.thumb_scroll.set_offset(point(px(0.0), px(0.0)));
    }

    fn thumbs_shown(&self) -> bool {
        self.thumbs_open && self.state.path().is_some_and(is_pdf)
    }

    /// The space the pages scroll in. Only PDFs have thumbnails beside them.
    fn view_size(&self, path: &Path) -> Size<f32> {
        let mut view = self.body;
        if self.thumbs_open && is_pdf(path) {
            view.width -= page_area::thumbs_pane_width();
        }
        view
    }

    /// A page's width at 100%, in points. An expanded one stops growing at a width that is
    /// still easy to read.
    fn fit(&self, path: &Path) -> f32 {
        let layout = &tokens().layout;
        let widest = self.expanded.then_some(layout.preview_page_max_width);
        page_fit(self.view_size(path).width, layout.preview_padding, widest)
    }

    /// How wide a file's first page is drawn when the user gets there.
    fn first_width_px(&self, path: &Path) -> u32 {
        self.to_px(self.fit(path).round())
    }

    fn to_px(&self, points: f32) -> u32 {
        (points * self.scale).round() as u32
    }

    /// Works out where the pages sit, after anything that changes their size.
    fn lay_out(&mut self, hold: Hold) {
        let (Some(path), Some(sizes)) = (self.state.path(), self.state.sizes()) else {
            return;
        };
        let layout = &tokens().layout;
        let width = self.fit(path) * self.zoom / 100.0;
        let view = self.view_size(path);
        let pages = Pages::new(&sizes, self.turns, width, view, layout.preview_padding);
        if let Some(before) = &self.pages {
            let (x, y) = pages.follow(before, offset(&self.scroll), hold);
            self.scroll.set_offset(point(px(x), px(y)));
        }
        self.pages = Some(pages);
        let pane = size(page_area::thumbs_pane_width() - EDGE, self.body.height);
        self.thumbs = self.thumbs_shown().then(|| {
            let (width, padding) = (layout.thumbnail_width, layout.preview_padding);
            Pages::new(&sizes, self.turns, width, pane, padding)
        });
    }

    /// The layout gave the pages this much space.
    fn measured(&mut self, body: Size<Pixels>, cx: &mut Context<Self>) {
        let body = body.map(f32::from);
        if self.body == body {
            return;
        }
        if self.body.width != body.width && self.pages.is_some() {
            self.resizing = true;
            self.wait_for_rest(cx);
        }
        self.body = body;
        self.lay_out(Hold::Top);
        cx.notify();
    }

    /// Asks for the pictures of the pages on screen, if those changed since the last frame.
    fn draw_what_is_on_screen(&mut self, cx: &mut Context<Self>) {
        let Some(pages) = &self.pages else { return };
        // An edited file is opening again: these pages are the ones from before the edit.
        if self.state.sizes().is_none() {
            return;
        }
        let on_screen = pages.on_screen(offset(&self.scroll).1);
        // Zoomed in, a page can take 60 MB, so none are drawn ahead.
        let around = if self.zoom <= 100.0 {
            on_screen.start.saturating_sub(1)..(on_screen.end + 1).min(pages.count())
        } else {
            on_screen.clone()
        };
        let thumbs = self.thumbs.as_ref();
        let look = Look {
            on_screen,
            around,
            width_px: self.to_px(pages.page_width),
            turns: self.turns,
            thumbs: thumbs.map_or(0..0, |t| t.on_screen(offset(&self.thumb_scroll).1)),
            thumb_width_px: thumbs.map_or(0, |t| self.to_px(t.page_width)),
        };
        let look = if self.resizing {
            let width_px = self.state.look().width_px;
            Look { width_px, ..look }
        } else {
            self.state.fitted(look)
        };
        if self.state.look_at(look) {
            self.wait_for_rest(cx);
        }
    }

    fn wait_for_rest(&mut self, cx: &mut Context<Self>) {
        self.rested = false;
        self._rest = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(REST).await;
            let beside = this.update(cx, |preview, cx| {
                preview.rested = true;
                preview.resizing = false;
                cx.notify();
                let paths = preview.state.beside().iter();
                paths
                    .map(|path| (path.clone(), preview.first_width_px(path)))
                    .collect::<Vec<_>>()
            });
            let Ok(beside) = beside else { return };
            let ahead = cx.background_spawn(async move {
                let files = beside.iter();
                files
                    .filter_map(|(path, width_px)| Some((FileVersion::look_up(path)?, *width_px)))
                    .collect()
            });
            let ahead = ahead.await;
            let _ = this.update(cx, |preview, _| preview.state.draw_ahead(ahead));
        });
    }

    fn take_results(results: Receiver<Done>, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            while let Ok(done) = results.recv().await {
                let updated = this.update(cx, |preview, cx| {
                    let opened = matches!(done, Done::Opened { .. } | Done::Changed(_));
                    let changed = matches!(done, Done::Changed(_));
                    if preview.state.drawn(done) {
                        if opened {
                            preview.lay_out(Hold::Top);
                        }
                        preview.show_new_match();
                        if changed {
                            preview.wait_for_rest(cx);
                        }
                        cx.notify();
                    }
                });
                // The window was closed.
                if updated.is_err() {
                    return;
                }
            }
        })
    }

    pub fn zoom(&mut self, zoom: Zoom, cx: &mut Context<Self>) {
        let percent = match zoom {
            Zoom::In => zoom_in(self.zoom),
            Zoom::Out => zoom_out(self.zoom),
            Zoom::Reset => 100.0,
        };
        self.zoom_to(percent, cx);
    }

    fn pinched(&mut self, delta: f32, cx: &mut Context<Self>) {
        if self.pages.is_some() {
            self.resizing = true;
            self.zoom_to(pinch(self.zoom, delta), cx);
            self.wait_for_rest(cx);
        }
    }

    fn zoom_to(&mut self, percent: f32, cx: &mut Context<Self>) {
        // Nothing to zoom: no file, a message, or one that is still opening.
        if self.pages.is_some() && self.zoom != percent {
            self.zoom = percent;
            self.lay_out(Hold::Middle);
            cx.notify();
        }
    }

    /// Turns every page a quarter right (clockwise) or left. Only the view: never saved.
    pub fn rotate(&mut self, right: bool, cx: &mut Context<Self>) {
        let Some(pages) = &self.pages else { return };
        let page = pages.page_to_turn(offset(&self.scroll).1, self.last_turn);
        self.turns = (self.turns + if right { 1 } else { 3 }) % 4;
        self.lay_out(Hold::Page(page));
        let offset_y = offset(&self.scroll).1;
        self.last_turn = Some(LastTurn { page, offset_y });
        cx.notify();
    }

    fn toggle_thumbs(&mut self, cx: &mut Context<Self>) {
        self.thumbs_open = !self.thumbs_open;
        self.lay_out(Hold::Top);
        cx.notify();
    }

    pub fn scroll(&mut self, scroll: Scroll, cx: &mut Context<Self>) {
        let Some(pages) = &self.pages else { return };
        let (_, y) = offset(&self.scroll);
        let y = match scroll {
            Scroll::PageUp => y + pages.screenful(),
            Scroll::PageDown => y - pages.screenful(),
            Scroll::Top => 0.0,
            Scroll::Bottom => f32::MIN,
        };
        self.scroll_to(y, cx);
    }

    fn go_to_page(&mut self, page: usize, cx: &mut Context<Self>) {
        if let Some(pages) = &self.pages {
            self.scroll_to(pages.offset_of(page), cx);
        }
    }

    fn scroll_to(&mut self, y: f32, cx: &mut Context<Self>) {
        let Some(pages) = &self.pages else { return };
        let (x, y) = pages.clamp((offset(&self.scroll).0, y));
        self.scroll.set_offset(point(px(x), px(y)));
        cx.notify();
    }

    /// Forgets the pictures of files no longer in the list, as after removing a folder.
    pub fn keep_only(&mut self, rows: &[Row]) {
        if self.open {
            let paths: HashSet<&Path> = rows.iter().map(|row| row.path.as_path()).collect();
            self.state.keep_only(&paths);
        }
    }
}

fn offset(scroll: &VirtualListScrollHandle) -> (f32, f32) {
    let offset = scroll.offset();
    (offset.x.into(), offset.y.into())
}
