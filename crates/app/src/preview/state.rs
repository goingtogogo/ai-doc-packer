//! What the column shows and what is being drawn. It needs no window, so it is tested with
//! real files and the real drawing threads.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_channel::Receiver;
use doc_packer_core::preview::PreviewError;
use gpui_kit::{RenderImage, SharedString};

use super::cache::{Cache, PictureKey};
use super::drawer::{Done, Drawer};
use crate::file_kind::FileKind;
use crate::rows::{Confidence, Row};

const CACHE_BYTES: usize = 128 * 1024 * 1024;
/// A file next to the selected one is drawn ahead only if it is smaller than this.
const BESIDE_MAX_BYTES: u64 = 20_000_000;

/// What the strip over the page says.
#[derive(Debug, Clone, PartialEq)]
pub struct Details {
    pub path: PathBuf,
    pub name: SharedString,
    pub doc_type: SharedString,
    /// The classifier was unsure: the same "check this" dot as in the list.
    pub unsure: bool,
}

impl Details {
    pub fn of(row: &Row) -> Details {
        let doc_type = match row.type_id {
            Some(_) => row.doc_type.clone().into(),
            None => "Not classified yet".into(),
        };
        Details {
            path: row.path.clone(),
            name: row.name.clone().into(),
            doc_type,
            unsure: row.confidence == Confidence::Low,
        }
    }
}

pub enum Picture {
    Drawing,
    Ready(Arc<RenderImage>),
    Failed(PreviewError),
}

pub struct Shown {
    pub details: Details,
    pub picture: Picture,
    /// `None` when the file is gone from the disk.
    key: Option<PictureKey>,
}

/// What `show` changed.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Change {
    /// Another file, or the same one after an edit.
    pub file: bool,
    pub details: bool,
}

pub struct State {
    shown: Option<Shown>,
    /// The files above and below the shown one.
    beside: Vec<PathBuf>,
    width_px: u32,
    cache: Cache,
    /// Each kind has its own thread, so a big photo never holds up a PDF.
    pdfs: Drawer,
    photos: Drawer,
}

impl State {
    pub fn new() -> (State, Receiver<Done>) {
        let (done, results) = async_channel::unbounded();
        let state = State {
            shown: None,
            beside: Vec::new(),
            width_px: 0,
            cache: Cache::new(CACHE_BYTES),
            pdfs: Drawer::start(done.clone()),
            photos: Drawer::start(done),
        };
        (state, results)
    }

    pub fn shown(&self) -> Option<&Shown> {
        self.shown.as_ref()
    }

    pub fn path(&self) -> Option<&Path> {
        self.shown
            .as_ref()
            .map(|shown| shown.details.path.as_path())
    }

    /// Shows a file, or nothing. Its picture is ready at once if it is in the cache.
    pub fn show(
        &mut self,
        details: Option<Details>,
        beside: Vec<PathBuf>,
        width_px: u32,
    ) -> Change {
        self.beside = beside;
        self.set_width(width_px);
        let Some(details) = details else {
            let had_file = self.shown.take().is_some();
            if had_file {
                self.stop_drawing();
            }
            return Change {
                file: had_file,
                details: false,
            };
        };
        let key = PictureKey::first_page(&details.path, width_px);
        if let Some(shown) = &mut self.shown
            && shown.details.path == details.path
            && shown.key == key
        {
            let changed = shown.details != details;
            shown.details = details;
            return Change {
                file: false,
                details: changed,
            };
        }

        // Before anything else: what was asked for the last file no longer matters.
        self.stop_drawing();
        let picture = match &key {
            None => Picture::Failed(PreviewError::CantShow),
            Some(key) => match self.cache.get(key) {
                Some(picture) => Picture::Ready(picture),
                None => {
                    self.drawer(&key.path).draw_only(Some(key.clone()));
                    Picture::Drawing
                }
            },
        };
        self.shown = Some(Shown {
            details,
            picture,
            key,
        });
        Change {
            file: true,
            details: true,
        }
    }

    /// The page has a new width. The old picture stays, stretched, until a sharp one is ready.
    pub fn set_width(&mut self, width_px: u32) {
        self.width_px = width_px;
        let Some(shown) = &mut self.shown else {
            return;
        };
        let Some(key) = shown.key.as_mut().filter(|key| key.width_px != width_px) else {
            return;
        };
        key.width_px = width_px;
        let key = key.clone();
        self.stop_drawing();
        match self.cache.get(&key) {
            Some(picture) => {
                if let Some(shown) = &mut self.shown {
                    shown.picture = Picture::Ready(picture);
                }
            }
            None => self.drawer(&key.path).draw_only(Some(key.clone())),
        }
    }

    /// Draws the files beside the shown one ahead of time.
    pub fn draw_beside(&self) {
        for path in &self.beside {
            if let Some(key) = PictureKey::first_page(path, self.width_px)
                && key.size < BESIDE_MAX_BYTES
                && !self.cache.contains(&key)
            {
                self.drawer(path).draw_also(key);
            }
        }
    }

    /// Takes a drawn picture; true if it is the one on screen. A picture of a file the user
    /// has moved away from is dropped.
    pub fn drawn(&mut self, done: Done) -> bool {
        let shown_key = self.shown.as_ref().and_then(|shown| shown.key.as_ref());
        let on_screen = shown_key == Some(&done.key);
        if !on_screen && !self.beside.contains(&done.key.path) {
            return false;
        }
        // Drawn twice: asked for as a neighbour, then selected before it was ready.
        if self.cache.contains(&done.key) {
            return false;
        }
        if let Ok(picture) = &done.result {
            // Marks the one on screen as just used, so its neighbours don't push it out.
            if let Some(key) = shown_key {
                self.cache.get(key);
            }
            self.cache.insert(done.key, picture.clone());
        }
        if on_screen && let Some(shown) = &mut self.shown {
            shown.picture = match done.result {
                Ok(picture) => Picture::Ready(picture),
                Err(err) => Picture::Failed(err),
            };
        }
        on_screen
    }

    pub fn keep_only(&mut self, paths: &HashSet<&Path>) {
        self.cache.retain(|path| paths.contains(path));
        self.beside.retain(|path| paths.contains(path.as_path()));
    }

    pub fn clear(&mut self) {
        self.stop_drawing();
        self.shown = None;
        self.beside.clear();
        self.cache.clear();
    }

    fn stop_drawing(&self) {
        self.pdfs.draw_only(None);
        self.photos.draw_only(None);
    }

    fn drawer(&self, path: &Path) -> &Drawer {
        match FileKind::of(path) {
            FileKind::Pdf => &self.pdfs,
            _ => &self.photos,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIDTH: u32 = 300;

    fn corpus(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/corpus/v1/jordan")
            .join(name)
    }

    fn details(path: PathBuf) -> Details {
        Details {
            name: "a file".into(),
            path,
            doc_type: "passport".into(),
            unsure: false,
        }
    }

    fn select(state: &mut State, name: &str) -> Change {
        state.show(Some(details(corpus(name))), Vec::new(), WIDTH)
    }

    fn is_ready(state: &State) -> bool {
        matches!(state.shown().unwrap().picture, Picture::Ready(_))
    }

    #[test]
    fn a_pdf_and_a_photo_are_drawn_at_the_column_width() {
        let (mut state, results) = State::new();
        for name in ["passport.pdf", "passport-photo.jpg"] {
            assert!(select(&mut state, name).file);
            assert!(!is_ready(&state));
            assert!(state.drawn(results.recv_blocking().unwrap()));
            let Picture::Ready(picture) = &state.shown().unwrap().picture else {
                panic!("{name} was not drawn");
            };
            assert_eq!(picture.size(0).width.0, WIDTH as i32);
        }
    }

    #[test]
    fn a_picture_that_comes_after_the_user_moved_on_is_not_shown() {
        let (mut state, results) = State::new();
        select(&mut state, "passport.pdf");
        let late = results.recv_blocking().unwrap();
        select(&mut state, "passport-photo.jpg");

        assert!(!state.drawn(late));
        assert!(!is_ready(&state));
    }

    #[test]
    fn going_back_to_a_file_shows_it_at_once() {
        let (mut state, results) = State::new();
        select(&mut state, "passport.pdf");
        state.drawn(results.recv_blocking().unwrap());
        select(&mut state, "brp.pdf");
        assert!(!is_ready(&state));
        select(&mut state, "passport.pdf");
        assert!(is_ready(&state));
    }

    #[test]
    fn the_files_beside_are_ready_before_the_user_gets_there() {
        let (mut state, results) = State::new();
        let beside = vec![corpus("brp.pdf"), corpus("passport-photo.jpg")];
        state.show(Some(details(corpus("passport.pdf"))), beside, WIDTH);
        assert!(state.drawn(results.recv_blocking().unwrap()));
        state.draw_beside();
        for _ in 0..2 {
            assert!(!state.drawn(results.recv_blocking().unwrap()));
        }

        select(&mut state, "brp.pdf");
        assert!(is_ready(&state));
        select(&mut state, "passport-photo.jpg");
        assert!(is_ready(&state));
    }

    #[test]
    fn a_new_type_changes_the_strip_and_keeps_the_picture() {
        let (mut state, results) = State::new();
        select(&mut state, "passport.pdf");
        state.drawn(results.recv_blocking().unwrap());
        assert_eq!(select(&mut state, "passport.pdf"), Change::default());

        let mut renamed = details(corpus("passport.pdf"));
        renamed.doc_type = "evisa".into();
        let change = state.show(Some(renamed), Vec::new(), WIDTH);
        assert_eq!((change.file, change.details), (false, true));
        assert!(is_ready(&state));
    }

    fn shown_width(state: &State) -> i32 {
        match &state.shown().unwrap().picture {
            Picture::Ready(picture) => picture.size(0).width.0,
            _ => panic!("nothing is drawn"),
        }
    }

    #[test]
    fn a_new_width_keeps_the_old_picture_until_the_sharp_one_is_ready() {
        let (mut state, results) = State::new();
        select(&mut state, "passport.pdf");
        state.drawn(results.recv_blocking().unwrap());

        state.set_width(2 * WIDTH);
        assert_eq!(shown_width(&state), WIDTH as i32);
        assert!(state.drawn(results.recv_blocking().unwrap()));
        assert_eq!(shown_width(&state), 2 * WIDTH as i32);

        // Back to the first width: that picture is still in memory.
        state.set_width(WIDTH);
        assert_eq!(shown_width(&state), WIDTH as i32);
    }

    #[test]
    fn a_picture_drawn_for_the_old_width_is_dropped() {
        let (mut state, results) = State::new();
        select(&mut state, "passport.pdf");
        let old_width = results.recv_blocking().unwrap();
        state.set_width(2 * WIDTH);
        assert!(!state.drawn(old_width));
        assert!(state.drawn(results.recv_blocking().unwrap()));
        assert_eq!(shown_width(&state), 2 * WIDTH as i32);
    }

    #[test]
    fn a_missing_file_fails_and_no_selection_shows_nothing() {
        let (mut state, _results) = State::new();
        select(&mut state, "not-there.pdf");
        assert!(matches!(
            state.shown().unwrap().picture,
            Picture::Failed(PreviewError::CantShow)
        ));
        assert!(state.show(None, Vec::new(), WIDTH).file);
        assert!(state.shown().is_none());
        assert_eq!(state.show(None, Vec::new(), WIDTH), Change::default());
    }

    #[test]
    fn a_file_edited_while_shown_is_drawn_again() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("passport.pdf");
        std::fs::copy(corpus("passport.pdf"), &path).unwrap();
        let (mut state, results) = State::new();
        state.show(Some(details(path.clone())), Vec::new(), WIDTH);
        let before_edit = results.recv_blocking().unwrap();

        // Same path and size: only the change time tells the two versions apart.
        let file = std::fs::File::options().write(true).open(&path).unwrap();
        file.set_modified(std::time::SystemTime::UNIX_EPOCH)
            .unwrap();
        let change = state.show(Some(details(path)), Vec::new(), WIDTH);

        assert!(change.file);
        assert!(!state.drawn(before_edit));
        assert!(!is_ready(&state));
        assert!(state.drawn(results.recv_blocking().unwrap()));
        assert!(is_ready(&state));
    }

    #[test]
    fn a_file_that_arrives_from_icloud_is_drawn() {
        let (mut state, results) = State::new();
        select(&mut state, "passport.pdf");
        results.recv_blocking().unwrap();
        // As it was before the download: the message, and the key with the iCloud flag.
        let shown = state.shown.as_mut().unwrap();
        shown.picture = Picture::Failed(PreviewError::CantShow);
        shown.key.as_mut().unwrap().in_icloud_only = true;

        assert!(select(&mut state, "passport.pdf").file);
        assert!(state.drawn(results.recv_blocking().unwrap()));
        assert!(is_ready(&state));
    }

    #[test]
    fn removing_a_folder_forgets_its_pictures() {
        let (mut state, results) = State::new();
        select(&mut state, "passport.pdf");
        state.drawn(results.recv_blocking().unwrap());
        state.keep_only(&HashSet::new());
        let key = state.shown().unwrap().key.clone().unwrap();
        assert!(!state.cache.contains(&key));
    }

    #[test]
    fn closing_forgets_the_pictures() {
        let (mut state, results) = State::new();
        select(&mut state, "passport.pdf");
        state.drawn(results.recv_blocking().unwrap());
        state.clear();
        select(&mut state, "passport.pdf");
        assert!(!is_ready(&state));
    }

    #[test]
    fn a_picture_that_comes_after_closing_is_dropped() {
        let (mut state, results) = State::new();
        select(&mut state, "passport.pdf");
        let late = results.recv_blocking().unwrap();
        state.clear();
        assert!(!state.drawn(late));
        select(&mut state, "passport.pdf");
        assert!(!is_ready(&state));
    }

    #[test]
    fn a_file_with_no_type_says_so() {
        let file = doc_packer_core::index::IndexedFile {
            path: "/docs/scan.pdf".into(),
            size: 1,
            mtime: std::time::SystemTime::UNIX_EPOCH,
            hash: "0".repeat(64),
        };
        let details = Details::of(&crate::rows::make_row(&file, None, None));
        assert_eq!(details.name, "scan.pdf");
        assert_eq!(details.doc_type, "Not classified yet");
        assert!(!details.unsure);
    }
}
