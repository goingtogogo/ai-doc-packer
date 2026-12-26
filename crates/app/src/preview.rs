//! The preview column (docs/specs/preview.md): shows the file selected in the list. All
//! reading and drawing is on background threads; pictures live in memory only.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use async_channel::Receiver;
use gpui_kit::{Context, Entity, EventEmitter, Task};

use crate::file_list::{FileList, Picked};
use crate::rows::Row;

mod cache;
mod drawer;
mod state;
mod view;

use drawer::Done;
use state::{Details, State};

/// How long the user stays on a file before the files beside it are drawn too, and before
/// "Loading…" shows for one that is still not ready.
const REST: Duration = Duration::from_millis(150);

pub enum PreviewEvent {
    /// The ⤢ button: fill the window, or go back.
    ToggleExpanded,
    Close {
        by_keyboard: bool,
    },
    OpenInQuickLook(PathBuf),
}

pub struct Preview {
    open: bool,
    /// The document fills the window.
    expanded: bool,
    /// The page's width on screen, now.
    page_width: f32,
    /// The same in the screen's pixels.
    page_px: u32,
    /// The width pictures are drawn at. It follows `page_px` once that rests, so dragging
    /// the column doesn't draw a picture at every step.
    drawn_px: u32,
    state: State,
    /// The user has stayed on this file for [`REST`].
    rested: bool,
    // GPUI cancels a task when it is dropped, so running tasks are kept here.
    _rest: Task<()>,
    _width_rest: Task<()>,
    _results: Task<()>,
}

impl EventEmitter<PreviewEvent> for Preview {}

impl Preview {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let (state, results) = State::new();
        Self {
            open: false,
            expanded: false,
            page_width: 0.0,
            page_px: 0,
            drawn_px: 0,
            state,
            rested: false,
            _rest: Task::ready(()),
            _width_rest: Task::ready(()),
            _results: Self::take_results(results, cx),
        }
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn is_expanded(&self) -> bool {
        self.expanded
    }

    pub fn set_expanded(&mut self, expanded: bool, cx: &mut Context<Self>) {
        self.expanded = expanded;
        cx.notify();
    }

    #[cfg(test)]
    pub fn drawn_px(&self) -> u32 {
        self.drawn_px
    }

    /// The file on screen.
    pub fn path(&self) -> Option<&Path> {
        self.state.path()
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
        self.page_width = view::page_width(column_width, self.expanded);
        self.page_px = in_pixels(self.page_width, scale);
        self.drawn_px = self.page_px;
        self.follow(list, cx);
        cx.notify();
    }

    /// Called on every frame with the column's width. A new one stretches the picture at once;
    /// a sharp one is drawn when the width rests.
    pub fn fit(&mut self, column_width: f32, scale: f32, cx: &mut Context<Self>) {
        self.page_width = view::page_width(column_width, self.expanded);
        let page_px = in_pixels(self.page_width, scale);
        if page_px == self.page_px {
            return;
        }
        self.page_px = page_px;
        self._width_rest = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(REST).await;
            let _ = this.update(cx, |preview, cx| {
                preview.drawn_px = page_px;
                preview.state.set_width(page_px);
                preview.state.draw_beside();
                cx.notify();
            });
        });
    }

    /// Closes the column and forgets every picture.
    pub fn close(&mut self, cx: &mut Context<Self>) {
        self.open = false;
        self.expanded = false;
        self._rest = Task::ready(());
        self._width_rest = Task::ready(());
        self.state.clear();
        cx.notify();
    }

    /// Shows what the list has selected now. Called on every change in the list, so it does
    /// nothing when the file is the same.
    pub fn follow(&mut self, list: &Entity<FileList>, cx: &mut Context<Self>) {
        if !self.open {
            return;
        }
        let list = list.read(cx);
        let row = match list.picked() {
            Picked::File(row) => Some(row),
            Picked::Nothing => None,
            Picked::SearchTyped => self.state.path().and_then(|path| list.row(path)),
        };
        let details = row.map(Details::of);
        let beside = list.files_beside();
        let change = self.state.show(details, beside, self.drawn_px);
        if change.file {
            self.rested = false;
            self.wait_for_rest(cx);
        }
        if change.file || change.details {
            cx.notify();
        }
    }

    fn wait_for_rest(&mut self, cx: &mut Context<Self>) {
        self._rest = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(REST).await;
            let _ = this.update(cx, |preview, cx| {
                preview.rested = true;
                preview.state.draw_beside();
                cx.notify();
            });
        });
    }

    fn take_results(results: Receiver<Done>, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            while let Ok(done) = results.recv().await {
                let updated = this.update(cx, |preview, cx| {
                    if preview.state.drawn(done) {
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

    /// Forgets the pictures of files no longer in the list, as after removing a folder.
    pub fn keep_only(&mut self, rows: &[Row]) {
        if self.open {
            let paths: HashSet<&Path> = rows.iter().map(|row| row.path.as_path()).collect();
            self.state.keep_only(&paths);
        }
    }
}

fn in_pixels(width: f32, scale: f32) -> u32 {
    (width * scale).round() as u32
}
