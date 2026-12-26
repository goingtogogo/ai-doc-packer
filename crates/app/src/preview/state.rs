//! What the column shows and what is being drawn. It needs no window, so it is tested with
//! real files and the real drawing threads.

use std::collections::HashSet;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use async_channel::Receiver;
use doc_packer_core::index::file_name;
use doc_packer_core::preview::{Area, BoxId, PageSize, PreviewError, Value};
use gpui_kit::{RenderImage, SharedString};

use super::cache::{Cache, FileVersion, PictureKey};
use super::drawer::{Done, Drawer, Job};
use super::form::{Form, Made, ToFill, Values};
use super::texts::Texts;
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

pub enum Content {
    /// The number of pages is not known yet.
    Opening,
    Pages(Rc<[PageSize]>),
    Failed(PreviewError),
}

pub struct Shown {
    pub details: Details,
    pub content: Content,
    /// `None` when the file is gone from the disk.
    file: Option<Arc<FileVersion>>,
    /// Pages that can't be drawn, in a PDF that has others.
    failed_pages: Vec<usize>,
}

/// One page's picture.
pub enum Picture {
    Drawing,
    Ready(Arc<RenderImage>),
    Failed,
}

/// Which pages the column shows, and how large.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Look {
    pub on_screen: Range<usize>,
    /// The pages on screen and the ones to draw ahead beside them.
    pub around: Range<usize>,
    pub width_px: u32,
    /// Quarter turns clockwise.
    pub turns: u8,
    /// The thumbnails on screen.
    pub thumbs: Range<usize>,
    pub thumb_width_px: u32,
}

impl Look {
    /// All there is to draw before the number of pages is known.
    fn at_the_first_page(self) -> Look {
        Look {
            on_screen: 0..1,
            around: 0..1,
            thumbs: 0..0,
            ..self
        }
    }
}

/// What `show` changed.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Change {
    pub file: bool,
    pub details: bool,
}

pub struct State {
    shown: Option<Shown>,
    /// Always about the shown file, like `form`.
    texts: Texts,
    form: Form,
    /// A tick or a choice had to go back to what it was.
    went_back: bool,
    look: Look,
    /// The files above and below the shown one.
    beside: Vec<PathBuf>,
    /// The ones to draw ahead, each with its page width, once the user rests on a file.
    ahead: Vec<(Arc<FileVersion>, u32)>,
    /// Files that can't be drawn, so they are not tried ahead again and again.
    broken: Vec<Arc<FileVersion>>,
    /// The pictures the column needs now, drawn or not, the most important first.
    wanted: Vec<PictureKey>,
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
            texts: Texts::default(),
            form: Form::default(),
            went_back: false,
            look: Look::default(),
            beside: Vec::new(),
            ahead: Vec::new(),
            broken: Vec::new(),
            wanted: Vec::new(),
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

    /// The shown file's page sizes, once known.
    pub fn sizes(&self) -> Option<Rc<[PageSize]>> {
        match &self.shown.as_ref()?.content {
            Content::Pages(sizes) => Some(sizes.clone()),
            _ => None,
        }
    }

    /// The shown file, unless the column has only a message about it.
    pub fn file_to_print(&self) -> Option<Arc<FileVersion>> {
        let shown = self.shown.as_ref()?;
        match shown.content {
            Content::Failed(_) => None,
            _ => shown.file.clone(),
        }
    }

    pub fn look(&self) -> &Look {
        &self.look
    }

    pub fn texts(&self) -> &Texts {
        &self.texts
    }

    /// Changes what is selected or searched, and asks for what that needs.
    pub fn change_texts<T>(&mut self, change: impl FnOnce(&mut Texts) -> T) -> T {
        let changed = change(&mut self.texts);
        self.ask();
        changed
    }

    pub fn form(&self) -> &Form {
        &self.form
    }

    /// A tick or a choice the user made just now can't go into the PDF.
    pub fn went_back(&self) -> bool {
        self.went_back
    }

    /// The user went into a text box, or left the one they were in.
    pub fn type_in(&mut self, id: Option<BoxId>) {
        self.form.type_in(id);
        self.ask();
    }

    pub fn fill_in(&mut self, id: BoxId, value: Value) {
        self.went_back = false;
        self.form.fill_in(id, value);
        self.ask();
    }

    /// The path of the form and what the filled PDF is made from, if there is any.
    pub fn to_fill(&self) -> Option<ToFill> {
        self.form.to_fill(self.shown.as_ref()?.file.as_ref()?)
    }

    pub fn form_saved(&mut self, values: Arc<Values>) {
        self.form.saved(values);
        self.look_again(); // it may have been edited while it had unsaved values
    }

    /// Takes the PDF made from these values; false if the user has filled in more since.
    pub fn form_made(&mut self, values: &Arc<Values>, made: Made) -> bool {
        let Some(went_back) = self.form.take_made(values, made) else {
            return false;
        };
        self.went_back |= went_back;
        self.ask();
        // It may have been edited while it had unsaved values, and now it has none.
        self.look_again();
        true
    }

    /// Back to the form as it is on disk.
    pub fn discard_form(&mut self) {
        self.forget_form();
        if !self.look_again() {
            self.ask();
        }
    }

    fn forget_form(&mut self) {
        self.form = Form::default();
        self.went_back = false;
        self.cache.keep_filled(&[]);
    }

    /// Where the view should go to show a new match.
    pub fn match_to_show(&mut self) -> Option<(usize, Area)> {
        self.texts.go_to()
    }

    pub fn beside(&self) -> &[PathBuf] {
        &self.beside
    }

    /// Shows a file from its first page, or nothing. The list calls this many times a second
    /// while indexing, so it doesn't look at the disk for the file already shown.
    pub fn show(
        &mut self,
        details: Option<Details>,
        beside: Vec<PathBuf>,
        width_px: u32,
    ) -> Change {
        self.beside = beside;
        let Some(details) = details else {
            let had_file = self.shown.take().is_some();
            self.texts = Texts::default();
            self.forget_form();
            if had_file {
                self.ahead.clear();
                self.ask();
            }
            return Change {
                file: had_file,
                details: false,
            };
        };
        if let Some(shown) = &mut self.shown
            && shown.details.path == details.path
        {
            let changed = shown.details != details;
            shown.details = details;
            return Change {
                file: false,
                details: changed,
            };
        }
        let file = FileVersion::look_up(&details.path);
        self.texts = Texts::default();
        self.forget_form();
        self.look = Look {
            width_px,
            ..Look::default()
        };
        self.start(details, file);
        Change {
            file: true,
            details: true,
        }
    }

    /// The user moved or renamed the shown file. What they see and filled in stays.
    pub fn file_moved(&mut self, to: &Path) {
        let Some(shown) = &mut self.shown else { return };
        // With another ending it opens as another kind of file.
        if is_pdf(&shown.details.path) != is_pdf(to) {
            return;
        }
        shown.details.path = to.to_path_buf();
        shown.details.name = file_name(to).into();
        if let Some(old) = shown.file.take() {
            let new = old.moved_to(to);
            self.cache.file_moved(&old, &new);
            shown.file = Some(new);
        }
        self.ask();
    }

    /// Looks at the shown file on disk again; true if it was edited, deleted or downloaded.
    pub fn look_again(&mut self) -> bool {
        // The unsaved values belong to the version in memory, whatever happens to the file.
        if self.form.is_unsaved() {
            return false;
        }
        let Some(shown) = &self.shown else {
            return false;
        };
        let file = FileVersion::look_up(&shown.details.path);
        if shown.file == file {
            return false;
        }
        let details = shown.details.clone();
        self.texts.file_changed();
        self.forget_form();
        self.start(details, file);
        true
    }

    fn start(&mut self, details: Details, file: Option<Arc<FileVersion>>) {
        let content = match &file {
            None => Content::Failed(PreviewError::CantShow),
            Some(file) => match self.cache.sizes(file) {
                Some(sizes) => Content::Pages(sizes),
                None => Content::Opening,
            },
        };
        self.shown = Some(Shown {
            details,
            content,
            file,
            failed_pages: Vec::new(),
        });
        self.forget_text_if_failed();
        self.look = std::mem::take(&mut self.look).at_the_first_page();
        self.ahead.clear();
        self.ask();
    }

    /// Tells which pages are on screen; true if that changed.
    pub fn look_at(&mut self, look: Look) -> bool {
        if self.look == look {
            return false;
        }
        self.look = look;
        self.ask();
        self.show_filled_pages();
        true
    }

    /// The same look, drawn narrower if the pages on screen would not fit in memory together.
    pub fn fitted(&self, mut look: Look) -> Look {
        let Some(sizes) = self.sizes() else {
            return look;
        };
        let turns = look.turns;
        let bytes = |pages: &Range<usize>, width_px| -> usize {
            let sizes = pages.clone().filter_map(|page| sizes.get(page));
            sizes
                .map(|size| size.turned(turns).drawn_bytes(width_px))
                .sum()
        };
        let room = CACHE_BYTES.saturating_sub(bytes(&look.thumbs, look.thumb_width_px));
        while look.width_px > 1 && bytes(&look.on_screen, look.width_px) > room {
            look.width_px = look.width_px * 9 / 10;
        }
        look
    }

    /// Draws the first page of the files beside the shown one ahead of time.
    pub fn draw_ahead(&mut self, files: Vec<(Arc<FileVersion>, u32)>) {
        self.ahead = files;
        self.ahead.retain(|(file, _)| {
            file.size < BESIDE_MAX_BYTES
                && self.beside.contains(&file.path)
                && !self.broken.contains(file)
        });
        self.ask();
    }

    /// Sends both threads what is missing, most important first. It replaces what they were
    /// told before, so what was asked for the last file no longer matters.
    fn ask(&mut self) {
        let jobs = self.missing_jobs().into_iter();
        let (pdfs, photos) = jobs.partition(|job| is_pdf(&job.file().path));
        let file = self.shown.as_ref().and_then(|shown| shown.file.as_ref());
        let in_memory = file.and_then(|file| self.form.in_memory(file));
        self.pdfs.only(pdfs, in_memory);
        self.photos.only(photos, None);
    }

    /// Everything still to do, the most important first.
    fn missing_jobs(&mut self) -> Vec<Job> {
        let mut jobs = Vec::new();
        if let Some(shown) = &self.shown
            && let Some(file) = &shown.file
            && !matches!(shown.content, Content::Failed(_))
        {
            if matches!(shown.content, Content::Opening) {
                jobs.push(Job::Open(file.clone()));
            }
            jobs.extend(self.form.fill_job(file));
            let look = &self.look;
            let key = |page, width_px| PictureKey {
                page,
                width_px,
                turns: look.turns,
                file: file.clone(),
                filled: self.form.filled().cloned(),
            };
            let can_draw = |page: &usize| !shown.failed_pages.contains(page);
            let beside = look
                .around
                .clone()
                .filter(|page| !look.on_screen.contains(page));
            let page = |page| key(page, look.width_px);
            let thumb = |page| key(page, look.thumb_width_px);
            let on_screen = look.on_screen.clone().filter(can_draw).map(page);
            let thumbs = look.thumbs.clone().filter(can_draw).map(thumb);
            let beside = beside.filter(can_draw).map(page);
            jobs.extend(on_screen.map(Job::Draw));
            if is_pdf(&file.path) {
                jobs.extend(self.form.box_jobs(file, look.on_screen.clone()));
                jobs.extend(self.form.original_job(file));
                jobs.extend(self.texts.selection_job(file));
                jobs.extend(self.texts.link_jobs(file, look.on_screen.clone()));
            }
            jobs.extend(thumbs.chain(beside).map(Job::Draw));
        }
        for (file, width_px) in &self.ahead {
            if self.cache.sizes(file).is_none() {
                jobs.push(Job::Open(file.clone()));
            }
            jobs.push(Job::Draw(PictureKey {
                page: 0,
                width_px: *width_px,
                turns: 0,
                file: file.clone(),
                filled: None,
            }));
        }
        // Searching a long file takes a while, so all drawing goes first.
        if let Some(shown) = &self.shown
            && let (Some(file), Content::Pages(sizes)) = (&shown.file, &shown.content)
        {
            jobs.extend(self.form.other_box_jobs(file, sizes.len()));
            jobs.extend(self.texts.search_jobs(file, sizes.len()));
        }
        // What doesn't fit in memory with the more important ones is not drawn.
        let mut room = CACHE_BYTES;
        jobs.retain(|job| {
            let Job::Draw(key) = job else { return true };
            let bytes = self.cache.expected_bytes(key);
            let fits = bytes <= room;
            if fits {
                room -= bytes;
            }
            fits
        });
        self.wanted = jobs
            .iter()
            .filter_map(|job| match job {
                Job::Draw(key) => Some(key.clone()),
                _ => None,
            })
            .collect();
        jobs.retain(|job| match job {
            Job::Draw(key) => !self.cache.contains(key),
            _ => true,
        });
        jobs
    }

    /// Takes a finished job; true if it is about the shown file. One about a file the user
    /// has moved away from is dropped.
    pub fn drawn(&mut self, done: Done) -> bool {
        match done {
            Done::Opened { file, sizes } => {
                let on_screen = self.is_shown(&file);
                if !on_screen && !self.beside.contains(&file.path) {
                    return false;
                }
                let content = match sizes {
                    Ok(sizes) if !sizes.is_empty() => {
                        let sizes: Rc<[PageSize]> = sizes.into();
                        self.cache.insert_sizes(file, sizes.clone());
                        Content::Pages(sizes)
                    }
                    Ok(_) => self.give_up(&file, PreviewError::CantShow),
                    Err(err) => self.give_up(&file, err),
                };
                let failed = matches!(content, Content::Failed(_));
                // It may come twice, and the second must not undo a failed drawing.
                match &mut self.shown {
                    Some(shown)
                        if on_screen && (failed || matches!(shown.content, Content::Opening)) =>
                    {
                        shown.content = content;
                        self.forget_text_if_failed();
                        // The pages to search are known now, or there is nothing left to do.
                        if failed || self.texts.is_searching() {
                            self.ask();
                        }
                        true
                    }
                    _ => false,
                }
            }
            Done::Selected {
                file,
                page,
                reach,
                text,
            } => self.is_shown(&file) && self.texts.take_selection(page, reach, text),
            Done::Links { file, page, links } => {
                self.is_shown(&file) && self.texts.take_links(page, links)
            }
            Done::Found {
                file,
                page,
                words,
                matches,
            } => {
                let taken = self.is_shown(&file) && self.texts.take_matches(page, &words, matches);
                if taken && self.texts.search_is_full() {
                    self.ask(); // without the pages still to search
                }
                taken
            }
            Done::ReadOriginal { file, pdf } => {
                let taken = self.is_shown(&file);
                if taken {
                    self.form.take_original(pdf);
                    self.ask();
                }
                taken
            }
            Done::Filled { file, values, made } => {
                self.is_shown(&file) && self.form_made(&values, made)
            }
            Done::Boxes {
                file,
                filled,
                page,
                boxes,
            } => {
                let taken = self.is_shown(&file);
                if taken {
                    self.form.take_boxes(page, filled, boxes);
                    // The first boxes: the user can fill them in once the original is read.
                    if self.form.original_job(&file).is_some() {
                        self.ask();
                    }
                }
                taken
            }
            Done::Changed(file) => {
                self.ahead.retain(|(ahead, _)| *ahead != file);
                self.is_shown(&file) && self.look_again()
            }
            Done::Drawn { key, result } => {
                let on_screen = self.is_shown(&key.file);
                if !on_screen && !self.beside.contains(&key.file.path) {
                    return false;
                }
                // Filled in with values the user has changed or discarded since.
                let filled = key.filled.as_ref();
                if filled.is_some() && filled != self.form.filled() {
                    return false;
                }
                match result {
                    // Drawn twice: as a neighbour, and again after the user got there.
                    Ok(_) if self.cache.contains(&key) => return false,
                    Ok(picture) => self.cache.insert(key, picture, &self.wanted),
                    Err(err) => {
                        let content = if key.page == 0 {
                            self.give_up(&key.file, err)
                        } else {
                            Content::Failed(err)
                        };
                        if on_screen && let Some(shown) = &mut self.shown {
                            match &shown.content {
                                // Asked for before an edit made the file shorter.
                                Content::Pages(sizes) if key.page >= sizes.len() => {}
                                Content::Pages(sizes) if sizes.len() > 1 => {
                                    shown.failed_pages.push(key.page)
                                }
                                Content::Failed(_) => {}
                                _ => shown.content = content,
                            }
                        }
                        self.forget_text_if_failed();
                    }
                }
                self.show_filled_pages();
                on_screen
            }
        }
    }

    /// The pages with the newest values replace the ones before them all at once, when each
    /// page and thumbnail on screen is drawn.
    fn show_filled_pages(&mut self) {
        let Some(shown) = &self.shown else { return };
        let look = &self.look;
        let is_on_screen = |key: &PictureKey| {
            let is_thumb = key.width_px == look.thumb_width_px && look.thumbs.contains(&key.page);
            shown.file.as_ref() == Some(&key.file)
                && (is_thumb || look.on_screen.contains(&key.page))
        };
        let is_missing =
            |key: &PictureKey| !self.cache.contains(key) && !shown.failed_pages.contains(&key.page);
        let mut wanted = self.wanted.iter().filter(|key| is_on_screen(key));
        if !wanted.any(is_missing) && self.form.put_on_screen() {
            self.cache.keep_filled(&[self.form.filled()]);
        }
    }

    /// A file that can't be shown has no text, so its search box closes too.
    fn forget_text_if_failed(&mut self) {
        let content = self.shown.as_ref().map(|shown| &shown.content);
        if matches!(content, Some(Content::Failed(_))) {
            self.texts = Texts::default();
        }
    }

    /// Never draws this version of the file ahead again: it would fail each time.
    fn give_up(&mut self, file: &Arc<FileVersion>, err: PreviewError) -> Content {
        self.ahead.retain(|(ahead, _)| ahead != file);
        if !self.broken.contains(file) {
            self.broken.push(file.clone());
        }
        Content::Failed(err)
    }

    fn is_shown(&self, file: &Arc<FileVersion>) -> bool {
        self.shown
            .as_ref()
            .is_some_and(|shown| shown.file.as_ref() == Some(file))
    }

    /// The picture of one of the shown file's pages, or a stand-in to stretch meanwhile.
    pub fn picture(&mut self, page: usize, width_px: u32) -> Picture {
        let Some(shown) = &self.shown else {
            return Picture::Drawing;
        };
        if shown.failed_pages.contains(&page) {
            return Picture::Failed;
        }
        let Some(file) = &shown.file else {
            return Picture::Failed;
        };
        let key = PictureKey {
            page,
            width_px,
            turns: self.look.turns,
            file: file.clone(),
            filled: self.form.on_screen().cloned(),
        };
        match self.cache.get(&key) {
            Some(picture) => Picture::Ready(picture),
            None => Picture::Drawing,
        }
    }

    pub fn keep_only(&mut self, paths: &HashSet<&Path>) {
        // A form with unsaved values stays until the user says what to do with them.
        let form = self.path().filter(|_| self.form.is_unsaved());
        let form = form.map(Path::to_path_buf);
        self.cache
            .retain(|path| paths.contains(path) || Some(path) == form.as_deref());
        self.beside.retain(|path| paths.contains(path.as_path()));
        self.ahead
            .retain(|(file, _)| paths.contains(file.path.as_path()));
        self.broken
            .retain(|file| paths.contains(file.path.as_path()));
    }

    /// Pictures the column still waits for, and the memory the drawn ones take.
    #[cfg(test)]
    pub fn missing_and_bytes(&self) -> (usize, usize) {
        let missing = match self.shown.as_ref().map(|shown| &shown.content) {
            Some(Content::Opening) => 1,
            _ => {
                let wanted = self.wanted.iter();
                wanted.filter(|key| !self.cache.contains(key)).count()
            }
        };
        (missing, self.cache.bytes())
    }

    pub fn clear(&mut self) {
        self.shown = None;
        self.texts = Texts::default();
        self.forget_form();
        self.beside.clear();
        self.ahead.clear();
        self.broken.clear();
        self.cache.clear();
        self.ask();
    }
}

pub fn is_pdf(path: &Path) -> bool {
    matches!(FileKind::of(path), FileKind::Pdf)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::preview::drawer;
    use crate::preview::test_pdf::{blank_pdf, form_pdf, text_pdf};
    use crate::preview::texts::Count;
    use doc_packer_core::preview::{MAX_MATCHES, Spot};

    const WIDTH: u32 = 300;

    /// A page's links and form boxes come after its picture, and most tests are not about them.
    fn next_result(results: &Receiver<Done>) -> Done {
        loop {
            match drawer::next_result(results) {
                Done::Links { .. } | Done::Boxes { .. } => {}
                done => return done,
            }
        }
    }

    fn fixture(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures")
            .join(name)
    }

    fn corpus(name: &str) -> PathBuf {
        fixture("corpus/v1/jordan").join(name)
    }

    /// Two pages, portrait then landscape.
    fn two_pages() -> PathBuf {
        fixture("scanned-pdf/sample-scanned.pdf")
    }

    fn details(path: PathBuf) -> Details {
        Details {
            name: "a file".into(),
            path,
            doc_type: "passport".into(),
            unsure: false,
        }
    }

    fn show(state: &mut State, path: PathBuf) -> Change {
        state.show(Some(details(path)), Vec::new(), WIDTH)
    }

    fn select(state: &mut State, name: &str) -> Change {
        show(state, corpus(name))
    }

    /// The first page's picture is there, at the asked width.
    fn is_ready(state: &mut State) -> bool {
        width_of(state, 0, WIDTH) == Some(WIDTH)
    }

    fn width_of(state: &mut State, page: usize, width_px: u32) -> Option<u32> {
        match state.picture(page, width_px) {
            Picture::Ready(picture) => Some(picture.size(0).width.0 as u32),
            _ => None,
        }
    }

    /// Takes results until `count` pages are drawn; false if any was about another file.
    fn draw(state: &mut State, results: &Receiver<Done>, count: usize) -> bool {
        let mut all_shown = true;
        for _ in 0..count {
            loop {
                let done = next_result(results);
                let is_page = matches!(done, Done::Drawn { .. });
                // An edit can be noticed twice: by the picture and by the page's links.
                let changed = matches!(done, Done::Changed(_));
                all_shown &= state.drawn(done) || changed;
                if is_page {
                    break;
                }
            }
        }
        all_shown
    }

    /// The results for one page, not yet taken: its file opened, and the page drawn.
    fn late(results: &Receiver<Done>) -> [Done; 2] {
        [(); 2].map(|()| next_result(results))
    }

    #[test]
    fn a_pdf_and_a_photo_are_drawn_at_the_column_width() {
        let (mut state, results) = State::new();
        for name in ["passport.pdf", "passport-photo.jpg"] {
            assert!(select(&mut state, name).file);
            assert!(!is_ready(&mut state));
            assert!(draw(&mut state, &results, 1));
            assert!(is_ready(&mut state), "{name}");
            assert_eq!(state.sizes().unwrap().len(), 1);
        }
    }

    #[test]
    fn results_that_come_after_the_user_moved_on_are_dropped() {
        let (mut state, results) = State::new();
        select(&mut state, "passport.pdf");
        let late = late(&results);
        select(&mut state, "passport-photo.jpg");

        assert!(late.into_iter().all(|done| !state.drawn(done)));
        assert!(!is_ready(&mut state));
        assert!(state.sizes().is_none());
    }

    #[test]
    fn going_back_to_a_file_shows_it_at_once() {
        let (mut state, results) = State::new();
        select(&mut state, "passport.pdf");
        draw(&mut state, &results, 1);
        select(&mut state, "brp.pdf");
        assert!(!is_ready(&mut state));
        select(&mut state, "passport.pdf");
        assert!(is_ready(&mut state));
        assert!(state.sizes().is_some());
    }

    #[test]
    fn the_files_beside_are_ready_before_the_user_gets_there() {
        let (mut state, results) = State::new();
        let beside = vec![corpus("brp.pdf"), corpus("passport-photo.jpg")];
        state.show(Some(details(corpus("passport.pdf"))), beside.clone(), WIDTH);
        assert!(draw(&mut state, &results, 1));
        let ahead = beside.iter().filter_map(|path| FileVersion::look_up(path));
        state.draw_ahead(ahead.map(|file| (file, WIDTH)).collect());
        assert!(!draw(&mut state, &results, 2));

        for name in ["brp.pdf", "passport-photo.jpg"] {
            select(&mut state, name);
            assert!(is_ready(&mut state), "{name}");
            assert!(state.sizes().is_some(), "{name}");
        }
    }

    #[test]
    fn a_new_type_changes_the_strip_and_keeps_the_picture() {
        let (mut state, results) = State::new();
        select(&mut state, "passport.pdf");
        draw(&mut state, &results, 1);
        assert_eq!(select(&mut state, "passport.pdf"), Change::default());

        let mut renamed = details(corpus("passport.pdf"));
        renamed.doc_type = "evisa".into();
        let change = state.show(Some(renamed), Vec::new(), WIDTH);
        assert_eq!((change.file, change.details), (false, true));
        assert!(is_ready(&mut state));
    }

    #[test]
    fn a_missing_file_fails_and_no_selection_shows_nothing() {
        let (mut state, _results) = State::new();
        select(&mut state, "not-there.pdf");
        assert!(matches!(
            state.shown().unwrap().content,
            Content::Failed(PreviewError::CantShow)
        ));
        assert!(state.show(None, Vec::new(), WIDTH).file);
        assert!(state.shown().is_none());
        assert_eq!(state.show(None, Vec::new(), WIDTH), Change::default());
    }

    #[test]
    fn a_broken_file_says_so_and_is_not_tried_again() {
        let dir = tempfile::TempDir::new().unwrap();
        for name in ["broken.pdf", "broken.jpg"] {
            let path = dir.path().join(name);
            std::fs::write(&path, "not a document").unwrap();
            let (mut state, results) = State::new();
            show(&mut state, path);
            // Asked for while the file was still opening.
            search(&mut state, "tax");
            assert!(draw(&mut state, &results, 1));
            assert!(!state.texts().is_searching());
            assert!(matches!(
                state.shown().unwrap().content,
                Content::Failed(PreviewError::CantShow)
            ));
            state.look_at(Look {
                width_px: 500,
                ..state.look().clone()
            });
            assert!(state.wanted.is_empty(), "{name}");
        }
    }

    #[test]
    fn a_file_edited_while_shown_is_drawn_again() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("passport.pdf");
        std::fs::copy(corpus("passport.pdf"), &path).unwrap();
        let (mut state, results) = State::new();
        show(&mut state, path.clone());
        let before_edit = late(&results);
        assert!(!state.look_again());

        // Same path and size: only the change time tells the two versions apart.
        let file = std::fs::File::options().write(true).open(&path).unwrap();
        file.set_modified(std::time::SystemTime::UNIX_EPOCH)
            .unwrap();
        // The list's many calls while indexing never look at the disk.
        assert_eq!(show(&mut state, path), Change::default());
        assert!(state.look_again());

        assert!(before_edit.into_iter().all(|done| !state.drawn(done)));
        assert!(!is_ready(&mut state));
        assert!(draw(&mut state, &results, 1));
        assert!(is_ready(&mut state));
    }

    #[test]
    fn pages_of_two_versions_of_a_file_never_mix() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("a.pdf");
        std::fs::write(&path, blank_pdf(2, (300, 300))).unwrap();
        let (mut state, results) = State::new();
        show(&mut state, path.clone());
        draw(&mut state, &results, 1);

        std::fs::write(&path, blank_pdf(2, (300, 600))).unwrap();
        let both = Look {
            on_screen: 0..2,
            around: 0..2,
            ..state.look().clone()
        };
        state.look_at(both.clone());
        let done = next_result(&results);
        assert!(matches!(done, Done::Changed(_)));
        assert!(state.drawn(done));
        // Nothing of the old version is left, and the new one opens.
        assert!(!is_ready(&mut state));
        assert!(draw(&mut state, &results, 1));
        state.look_at(both);
        assert!(draw(&mut state, &results, 1));
        for page in 0..2 {
            let Picture::Ready(picture) = state.picture(page, WIDTH) else {
                panic!("page {page} is not drawn");
            };
            assert_eq!(picture.size(0).height.0 as u32, 2 * WIDTH);
        }
    }

    #[test]
    fn a_file_deleted_while_shown_says_so_on_the_next_page() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("a.pdf");
        std::fs::write(&path, blank_pdf(2, (300, 300))).unwrap();
        let (mut state, results) = State::new();
        show(&mut state, path.clone());
        draw(&mut state, &results, 1);
        std::fs::remove_file(&path).unwrap();
        state.look_at(Look {
            on_screen: 1..2,
            ..state.look().clone()
        });
        assert!(state.drawn(next_result(&results)));
        assert!(matches!(
            state.shown().unwrap().content,
            Content::Failed(PreviewError::CantShow)
        ));
    }

    #[test]
    fn a_late_second_opening_does_not_undo_a_failed_drawing() {
        let (mut state, results) = State::new();
        select(&mut state, "passport.pdf");
        let [opened, drawn] = late(&results);
        let (Done::Opened { file, sizes }, Done::Drawn { key, .. }) = (opened, drawn) else {
            panic!("asked for the file, then its page");
        };
        let opened = || Done::Opened {
            file: file.clone(),
            sizes: sizes.clone(),
        };
        assert!(state.drawn(opened()));
        let result = Err(PreviewError::CantShow);
        state.drawn(Done::Drawn { key, result });
        assert!(!state.drawn(opened()));
        assert!(matches!(state.shown().unwrap().content, Content::Failed(_)));
    }

    #[test]
    fn a_broken_file_beside_is_tried_once() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("broken.pdf");
        std::fs::write(&path, "not a document").unwrap();
        let (mut state, results) = State::new();
        let beside = vec![path.clone()];
        state.show(Some(details(corpus("passport.pdf"))), beside, WIDTH);
        draw(&mut state, &results, 1);

        let ahead = || vec![(FileVersion::look_up(&path).unwrap(), WIDTH)];
        state.draw_ahead(ahead());
        state.drawn(next_result(&results));
        // The user scrolls and rests again.
        state.draw_ahead(ahead());
        assert!(state.ahead.is_empty());
        // Once edited it is another file.
        std::fs::write(&path, "still not a document").unwrap();
        state.draw_ahead(ahead());
        assert_eq!(state.ahead.len(), 1);
    }

    #[test]
    fn pages_that_do_not_fit_in_memory_together_are_drawn_narrower() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("a.pdf");
        std::fs::write(&path, blank_pdf(12, (300, 300))).unwrap();
        let (mut state, results) = State::new();
        show(&mut state, path);
        draw(&mut state, &results, 1);
        let look = |on_screen: Range<usize>| Look {
            around: on_screen.clone(),
            on_screen,
            width_px: 4000,
            ..Look::default()
        };
        assert_eq!(state.fitted(look(0..2)), look(0..2)); // 2 of 64 MB
        let fitted = state.fitted(look(0..4));
        assert!((2500..4000).contains(&fitted.width_px), "{fitted:?}");
        // All four are asked for, and the old ones make room.
        state.look_at(fitted);
        assert_eq!(state.wanted.len(), 4);
        draw(&mut state, &results, 4);
        let (missing, bytes) = state.missing_and_bytes();
        assert!(missing == 0 && bytes <= CACHE_BYTES, "{missing} {bytes}");
    }

    #[test]
    fn a_file_that_arrives_from_icloud_is_drawn() {
        let (mut state, results) = State::new();
        select(&mut state, "passport.pdf");
        late(&results);
        // As it was before the download: the message, and the file with the iCloud flag.
        let shown = state.shown.as_mut().unwrap();
        shown.content = Content::Failed(PreviewError::CantShow);
        Arc::make_mut(shown.file.as_mut().unwrap()).in_icloud_only = true;

        assert!(state.look_again());
        assert!(draw(&mut state, &results, 1));
        assert!(is_ready(&mut state));
    }

    #[test]
    fn a_page_scrolled_into_view_and_its_thumbnail_are_drawn() {
        let (mut state, results) = State::new();
        show(&mut state, two_pages());
        draw(&mut state, &results, 1);
        assert_eq!(state.sizes().unwrap().len(), 2);
        assert!(width_of(&mut state, 1, WIDTH).is_none());

        let look = Look {
            on_screen: 1..2,
            around: 0..2,
            width_px: WIDTH,
            turns: 0,
            thumbs: 0..2,
            thumb_width_px: 50,
        };
        assert!(state.look_at(look.clone()));
        assert!(!state.look_at(look));
        draw(&mut state, &results, 3);
        assert_eq!(width_of(&mut state, 1, WIDTH), Some(WIDTH));
        assert_eq!(width_of(&mut state, 0, 50), Some(50));
        assert_eq!(width_of(&mut state, 1, 50), Some(50));
    }

    #[test]
    fn zooming_stretches_the_old_picture_until_the_sharp_one_is_there() {
        let (mut state, results) = State::new();
        select(&mut state, "passport.pdf");
        draw(&mut state, &results, 1);
        state.look_at(Look {
            width_px: 600,
            ..state.look().clone()
        });
        assert_eq!(width_of(&mut state, 0, 600), Some(WIDTH));
        draw(&mut state, &results, 1);
        assert_eq!(width_of(&mut state, 0, 600), Some(600));
    }

    #[test]
    fn a_turned_page_never_shows_the_picture_from_before() {
        let (mut state, results) = State::new();
        select(&mut state, "passport.pdf");
        draw(&mut state, &results, 1);
        state.look_at(Look {
            turns: 1,
            ..state.look().clone()
        });
        assert!(!is_ready(&mut state));
        draw(&mut state, &results, 1);
        assert!(is_ready(&mut state));
    }

    #[test]
    fn one_page_that_cannot_be_drawn_leaves_the_others() {
        let (mut state, results) = State::new();
        show(&mut state, two_pages());
        draw(&mut state, &results, 1);
        state.look_at(Look {
            on_screen: 0..2,
            around: 0..2,
            ..state.look().clone()
        });
        let Done::Drawn { key, .. } = next_result(&results) else {
            panic!("asked for a page");
        };
        state.drawn(Done::Drawn {
            key,
            result: Err(PreviewError::CantShow),
        });
        assert!(matches!(state.picture(1, WIDTH), Picture::Failed));
        assert!(is_ready(&mut state));
        // Not asked for again on the next scroll.
        state.look_at(Look {
            on_screen: 1..2,
            ..state.look().clone()
        });
        assert!(state.wanted.iter().all(|key| key.page == 0));
    }

    #[test]
    fn a_page_the_file_no_longer_has_is_not_an_error() {
        let (mut state, results) = State::new();
        select(&mut state, "passport.pdf"); // one page
        draw(&mut state, &results, 1);
        let file = state.shown().unwrap().file.clone().unwrap();
        state.drawn(Done::Drawn {
            key: PictureKey {
                page: 4,
                width_px: WIDTH,
                turns: 0,
                file,
                filled: None,
            },
            result: Err(PreviewError::CantShow),
        });
        assert!(is_ready(&mut state));
        assert!(state.sizes().is_some());
    }

    /// The next selection. One can come twice, so searches are waited for on their own.
    fn next_selected(results: &Receiver<Done>) -> Done {
        loop {
            let done = drawer::next_result(results);
            if matches!(done, Done::Selected { .. }) {
                return done;
            }
        }
    }

    fn next_found(results: &Receiver<Done>) -> Done {
        loop {
            let done = drawer::next_result(results);
            if matches!(done, Done::Found { .. }) {
                return done;
            }
        }
    }

    fn select_all(state: &mut State) {
        let corner = |at| Spot { x: at, y: at };
        state.change_texts(|texts| {
            texts.press(0, corner(0.0));
            texts.drag_to(corner(1.0));
        });
    }

    fn search(state: &mut State, words: &str) {
        state.change_texts(|texts| {
            texts.open_search();
            texts.search_for(words, 0);
        });
    }

    #[test]
    fn text_that_comes_after_the_user_moved_on_is_dropped() {
        let (mut state, results) = State::new();
        select(&mut state, "passport.pdf");
        draw(&mut state, &results, 1);
        select_all(&mut state);
        let selected = next_selected(&results);
        search(&mut state, "jordan");
        let found = next_found(&results);

        select(&mut state, "brp.pdf");
        // The same place is pressed and the same words are typed there.
        select_all(&mut state);
        search(&mut state, "jordan");
        for late in [selected, found] {
            assert!(!state.drawn(late));
        }
        assert_eq!(state.texts().selected_text(), None);
        assert!(state.texts().marks(0).matches.is_empty());

        while state.texts().selected_text().is_none() || state.texts().marks(0).matches.is_empty() {
            state.drawn(drawer::next_result(&results));
        }
        assert!(state.texts().selected_text().unwrap().contains("PERMIT"));
    }

    #[test]
    fn text_read_before_an_edit_is_dropped() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("a.pdf");
        std::fs::write(&path, text_pdf(&["tax", "no", "tax"])).unwrap();
        let (mut state, results) = State::new();
        show(&mut state, path.clone());
        draw(&mut state, &results, 1);
        select_all(&mut state);
        let selected = next_selected(&results);
        search(&mut state, "tax");
        let found = next_found(&results);

        std::fs::write(&path, text_pdf(&["free", "free", "free", "tax"])).unwrap();
        assert!(state.look_again());
        assert!(!state.drawn(selected) && !state.drawn(found));
        // The words are looked for in the new version, once it is open.
        let done = std::iter::from_fn(|| {
            let done = drawer::next_result(&results);
            state.drawn(done);
            let count = state.texts().count(state.sizes().map(|sizes| sizes.len()));
            Some(count.unwrap())
        });
        let mut done = done.skip_while(|count| *count == Count::Searching);
        assert_eq!(done.next(), Some(Count::Matches(1, 1)));
        assert_eq!(state.texts().selected_text(), None);
    }

    #[test]
    fn links_of_another_file_are_dropped() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("a.pdf");
        std::fs::write(&path, text_pdf(&["one", "two", "three"])).unwrap();
        let (mut state, results) = State::new();
        show(&mut state, path);
        let links = loop {
            match drawer::next_result(&results) {
                links @ Done::Links { .. } => break links,
                done => state.drawn(done),
            };
        };
        select(&mut state, "brp.pdf");
        assert!(!state.drawn(links));
        assert!(state.texts().links(0).is_empty());
    }

    #[test]
    fn a_search_leaves_the_other_pages_once_it_is_full() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("a.pdf");
        let line = "l".repeat(20);
        // Full after a quarter of these.
        let pages = vec![line.as_str(); MAX_MATCHES / 20 * 4];
        std::fs::write(&path, text_pdf(&pages)).unwrap();
        let (mut state, results) = State::new();
        show(&mut state, path);
        draw(&mut state, &results, 1);
        search(&mut state, "l");
        while !state.texts().search_is_full() {
            state.drawn(drawer::next_result(&results));
        }
        // A few may be on their way already, but not all the pages left.
        let mut searched = 0;
        let mut quiet = 0;
        while quiet < 200 {
            match results.try_recv() {
                Ok(_) => (searched, quiet) = (searched + 1, 0),
                Err(_) => quiet += 1,
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(searched < pages.len() / 2, "{searched}");
    }

    /// Its size and date are the same, so only opening it again tells.
    #[test]
    fn a_file_that_became_unreadable_does_not_say_no_matches() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("a.pdf");
        std::fs::write(&path, text_pdf(&["one", "two", "three"])).unwrap();
        let (mut state, results) = State::new();
        show(&mut state, path.clone());
        // The links come last, so the file is closed again after them.
        while state.texts().links(0).is_empty() {
            state.drawn(drawer::next_result(&results));
        }
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
        search(&mut state, "one");
        while !matches!(state.shown().unwrap().content, Content::Failed(_)) {
            state.drawn(drawer::next_result(&results));
            assert_ne!(state.texts().count(Some(3)), Some(Count::NoMatches));
        }
        assert!(!state.texts().is_searching());
        assert!(state.missing_jobs().is_empty());
    }

    #[test]
    fn pages_are_drawn_before_a_file_is_searched() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("a.pdf");
        std::fs::write(&path, text_pdf(&["tax"; 4])).unwrap();
        let (mut state, results) = State::new();
        show(&mut state, path);
        draw(&mut state, &results, 1);
        search(&mut state, "tax");
        state.look_at(Look {
            on_screen: 1..2,
            around: 1..3,
            ..state.look().clone()
        });
        let jobs = state.missing_jobs();
        let kinds = jobs.iter().filter_map(|job| match job {
            Job::Draw(key) => Some(("draw", key.page)),
            Job::Find { page, .. } => Some(("find", *page)),
            _ => None,
        });
        let draws = [("draw", 1), ("draw", 2)];
        let finds = [0, 1, 2, 3].map(|page| ("find", page));
        assert!(kinds.eq(draws.into_iter().chain(finds)));
    }

    #[test]
    fn links_come_for_the_pages_on_screen() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("a.pdf");
        std::fs::write(&path, text_pdf(&["one", "two", "three"])).unwrap();
        let (mut state, results) = State::new();
        show(&mut state, path);
        while state.texts().links(0).is_empty() {
            state.drawn(drawer::next_result(&results));
        }
        assert_eq!(state.texts().links(0).len(), 3);
        select(&mut state, "passport.pdf");
        assert!(state.texts().links(0).is_empty());
    }

    #[test]
    fn removing_a_folder_forgets_its_pictures() {
        let (mut state, results) = State::new();
        select(&mut state, "passport.pdf");
        draw(&mut state, &results, 1);
        state.keep_only(&HashSet::new());
        assert!(!is_ready(&mut state));
    }

    #[test]
    fn closing_forgets_the_pictures() {
        let (mut state, results) = State::new();
        select(&mut state, "passport.pdf");
        draw(&mut state, &results, 1);
        state.clear();
        select(&mut state, "passport.pdf");
        assert!(!is_ready(&mut state));
        assert!(state.sizes().is_none());
    }

    #[test]
    fn a_picture_that_comes_after_closing_is_dropped() {
        let (mut state, results) = State::new();
        select(&mut state, "passport.pdf");
        let late = late(&results);
        state.clear();
        assert!(late.into_iter().all(|done| !state.drawn(done)));
        select(&mut state, "passport.pdf");
        assert!(!is_ready(&mut state));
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

    /// A form with both its pages and their thumbnails on screen, all drawn.
    fn show_form(dir: &tempfile::TempDir) -> (State, Receiver<Done>) {
        let path = dir.path().join("a.pdf");
        std::fs::write(&path, form_pdf()).unwrap();
        let (mut state, results) = State::new();
        show(&mut state, path);
        draw(&mut state, &results, 1);
        state.look_at(Look {
            on_screen: 0..2,
            around: 0..2,
            thumbs: 0..2,
            thumb_width_px: 50,
            ..state.look().clone()
        });
        take_until(&mut state, &results, |state| {
            state.missing_and_bytes().0 == 0 && state.form().boxes(0).len() == 6
        });
        (state, results)
    }

    fn take_until(state: &mut State, results: &Receiver<Done>, ready: impl Fn(&State) -> bool) {
        while !ready(state) {
            state.drawn(drawer::next_result(results));
        }
    }

    fn picture_of(state: &mut State, page: usize, width_px: u32) -> Arc<RenderImage> {
        match state.picture(page, width_px) {
            Picture::Ready(picture) => picture,
            _ => panic!("page {page} is not drawn"),
        }
    }

    const TICK: BoxId = BoxId { page: 0, index: 1 };

    #[test]
    fn the_pages_change_together_once_the_new_values_are_drawn() {
        let dir = tempfile::TempDir::new().unwrap();
        let (mut state, results) = show_form(&dir);
        let all = [(0, WIDTH), (1, WIDTH), (0, 50), (1, 50)];
        let pictures = |state: &mut State| all.map(|(page, px)| picture_of(state, page, px).id);
        let before = pictures(&mut state);
        let bytes = state.missing_and_bytes().1;
        for on in [true, false, true] {
            state.fill_in(TICK, Value::Tick(on));
            let old = pictures(&mut state);
            while !state.form().is_shown() {
                assert_eq!(pictures(&mut state), old);
                state.drawn(drawer::next_result(&results));
            }
            let new = pictures(&mut state);
            assert!(new.iter().all(|picture| !old.contains(picture)));
            // The ones with older values don't pile up in memory.
            assert_eq!(state.missing_and_bytes(), (0, 2 * bytes));
        }
        state.discard_form();
        assert_eq!(pictures(&mut state), before);
        assert!(!state.form().is_unsaved());
    }

    #[test]
    fn what_was_discarded_never_comes_back() {
        let dir = tempfile::TempDir::new().unwrap();
        let (mut state, results) = show_form(&dir);
        state.fill_in(TICK, Value::Tick(true));
        let bytes = state.missing_and_bytes().1;
        // One page is drawn with the new values, but not looked at yet.
        let late = loop {
            let done = drawer::next_result(&results);
            if matches!(&done, Done::Drawn { key, .. } if key.filled.is_some()) {
                break done;
            }
            state.drawn(done);
        };
        state.discard_form();
        assert!(!state.drawn(late));
        assert_eq!(state.missing_and_bytes().1, bytes);
        assert!(state.form().filled().is_none());
        assert!(!state.form().is_unsaved());
    }

    #[test]
    fn a_tick_that_goes_back_says_so_until_the_next_one() {
        let dir = tempfile::TempDir::new().unwrap();
        let (mut state, results) = show_form(&dir);
        state.fill_in(TICK, Value::Tick(true));
        state.fill_in(BoxId { page: 0, index: 99 }, Value::Tick(true));
        take_until(&mut state, &results, State::went_back);
        assert!(state.to_fill().unwrap().values.list() == [(TICK, Value::Tick(true))]);
        state.fill_in(TICK, Value::Tick(false));
        assert!(!state.went_back());
    }

    /// Tab goes to boxes on pages the user has not seen yet.
    #[test]
    fn the_boxes_of_all_pages_are_read() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("a.pdf");
        std::fs::write(&path, form_pdf()).unwrap();
        let (mut state, results) = State::new();
        show(&mut state, path);
        assert_eq!(state.look().on_screen, 0..1);
        take_until(&mut state, &results, |state| {
            !state.form().boxes(1).is_empty()
        });
    }

    #[test]
    fn a_signed_form_is_found_when_its_original_is_read() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("a.pdf");
        // As long as before, so the PDF stays whole.
        let signed = form_pdf().replace("/FT /Tx /T (second)", "/FT /Sig /V <<>>   ");
        std::fs::write(&path, signed).unwrap();
        let (mut state, results) = State::new();
        show(&mut state, path);
        loop {
            let done = drawer::next_result(&results);
            if let Done::ReadOriginal { pdf, .. } = &done {
                assert!(pdf.is_err());
                break;
            }
            state.drawn(done);
        }
    }

    #[test]
    fn a_signed_form_shows_no_boxes() {
        let dir = tempfile::TempDir::new().unwrap();
        let (mut state, _results) = show_form(&dir);
        let file = state.shown().unwrap().file.clone().unwrap();
        assert!(!state.form().boxes(0).is_empty());
        state.drawn(Done::ReadOriginal {
            file,
            pdf: Err(doc_packer_core::preview::CantFill),
        });
        assert!(state.form().boxes(0).is_empty());
    }

    #[test]
    fn a_file_the_user_renames_keeps_its_picture_and_goes_on_from_the_new_path() {
        let dir = tempfile::TempDir::new().unwrap();
        let [old, new] = ["a.pdf", "z.pdf"].map(|name| dir.path().join(name));
        std::fs::write(&old, blank_pdf(2, (300, 600))).unwrap();
        let (mut state, results) = State::new();
        show(&mut state, old.clone());
        draw(&mut state, &results, 1);

        std::fs::rename(&old, &new).unwrap();
        state.file_moved(&new);
        assert_eq!(state.path(), Some(new.as_path()));
        assert_eq!(state.shown().unwrap().details.name, "z.pdf");
        assert!(is_ready(&mut state));
        assert!(!state.look_again(), "the file itself did not change");
        state.look_at(Look {
            on_screen: 0..2,
            around: 0..2,
            ..state.look().clone()
        });
        assert!(draw(&mut state, &results, 1));
        assert_eq!(width_of(&mut state, 1, WIDTH), Some(WIDTH));

        // As a photo it opens in another way, so it is not the same file to the preview.
        state.file_moved(&dir.path().join("z.jpg"));
        assert_eq!(state.path(), Some(new.as_path()));
    }

    #[test]
    fn a_file_renamed_while_it_is_being_drawn_is_still_drawn() {
        let dir = tempfile::TempDir::new().unwrap();
        let [old, new] = ["a.pdf", "z.pdf"].map(|name| dir.path().join(name));
        std::fs::write(&old, blank_pdf(2, (300, 600))).unwrap();
        let (mut state, results) = State::new();
        show(&mut state, old.clone());
        std::fs::rename(&old, &new).unwrap();
        state.file_moved(&new);
        while !is_ready(&mut state) {
            state.drawn(next_result(&results));
        }
    }

    /// The new name is on disk before the list says so.
    #[test]
    fn a_file_found_gone_comes_back_when_the_list_has_its_new_path() {
        let dir = tempfile::TempDir::new().unwrap();
        let [old, new] = ["a.pdf", "z.pdf"].map(|name| dir.path().join(name));
        std::fs::write(&old, blank_pdf(2, (300, 600))).unwrap();
        let (mut state, results) = State::new();
        show(&mut state, old.clone());
        let before = FileVersion::look_up(&old).unwrap();
        std::fs::rename(&old, &new).unwrap();
        state.drawn(Done::Changed(before));
        assert!(matches!(state.shown().unwrap().content, Content::Failed(_)));

        state.file_moved(&new);
        assert!(state.look_again());
        while !is_ready(&mut state) {
            state.drawn(next_result(&results));
        }
    }
}
