//! A thread that opens files and draws pages, one at a time. A new list of jobs replaces
//! whatever is waiting, so holding ↓ or scrolling fast never builds a queue.

use std::collections::VecDeque;
use std::sync::Arc;

use async_channel::{Receiver, Sender};
use doc_packer_core::preview::{
    Area, CantFill, FormBox, Link, PageSize, PageText, Pixels, PreviewError, PreviewFile, Spot,
    may_change,
};
use gpui_kit::{RenderImage, SharedString};
use image::{Frame, RgbaImage};

use super::cache::{FileVersion, PictureKey};
use super::form::{Filled, InMemory, Made, ToFill, Values, read_original};
use crate::user_actions::PdfBytes;

/// How much text to select.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Reach {
    Word(Spot),
    Between(Spot, Spot),
}

impl Reach {
    pub fn start(self) -> Spot {
        match self {
            Reach::Word(spot) | Reach::Between(spot, _) => spot,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Job {
    /// Read the size of every page.
    Open(Arc<FileVersion>),
    Draw(PictureKey),
    /// Read a form's bytes, so the user can fill it in.
    ReadOriginal(Arc<FileVersion>),
    /// Put the user's values into the form.
    Fill(ToFill),
    /// Read the form boxes of a page.
    Boxes {
        file: Arc<FileVersion>,
        filled: Option<Filled>,
        page: usize,
        /// Finding out takes a while, so it is done once.
        can_fill: Option<bool>,
    },
    Select {
        file: Arc<FileVersion>,
        page: usize,
        reach: Reach,
    },
    Links {
        file: Arc<FileVersion>,
        page: usize,
    },
    Find {
        file: Arc<FileVersion>,
        page: usize,
        words: SharedString,
    },
}

impl Job {
    pub fn file(&self) -> &Arc<FileVersion> {
        match self {
            Job::Open(file)
            | Job::ReadOriginal(file)
            | Job::Fill(ToFill { file, .. })
            | Job::Boxes { file, .. }
            | Job::Select { file, .. }
            | Job::Links { file, .. }
            | Job::Find { file, .. } => file,
            Job::Draw(key) => &key.file,
        }
    }

    /// The document it needs: a filled form, or `None` for the file itself. Text and links are
    /// the same in both, so those jobs take whichever is open.
    fn document(&self) -> Option<Option<&Filled>> {
        match self {
            Job::Draw(key) => Some(key.filled.as_ref()),
            Job::Boxes { filled, .. } => Some(filled.as_ref()),
            _ => None,
        }
    }

    /// The file on disk doesn't matter to it.
    fn is_from_memory(&self) -> bool {
        matches!(self, Job::Fill(_)) || matches!(self.document(), Some(Some(_)))
    }
}

pub enum Done {
    Opened {
        file: Arc<FileVersion>,
        sizes: Result<Vec<PageSize>, PreviewError>,
    },
    Drawn {
        key: PictureKey,
        result: Result<Arc<RenderImage>, PreviewError>,
    },
    ReadOriginal {
        file: Arc<FileVersion>,
        /// `Err` if it is signed.
        pdf: Result<PdfBytes, CantFill>,
    },
    Filled {
        file: Arc<FileVersion>,
        values: Arc<Values>,
        made: Made,
    },
    Boxes {
        file: Arc<FileVersion>,
        filled: Option<Filled>,
        page: usize,
        boxes: Result<Vec<FormBox>, CantFill>,
    },
    Selected {
        file: Arc<FileVersion>,
        page: usize,
        reach: Reach,
        text: Option<PageText>,
    },
    Links {
        file: Arc<FileVersion>,
        page: usize,
        links: Vec<Link>,
    },
    Found {
        file: Arc<FileVersion>,
        page: usize,
        words: SharedString,
        matches: Vec<Vec<Area>>,
    },
    /// The file on disk is not the version asked for any more, so there is no result.
    Changed(Arc<FileVersion>),
}

/// Jobs, and the file they must not read from the disk, if there is one.
type Request = (Vec<Job>, Option<InMemory>);

pub struct Drawer {
    requests: Sender<Request>,
}

impl Drawer {
    /// The thread ends when the `Drawer` is dropped.
    pub fn start(done: Sender<Done>) -> Drawer {
        let (requests, incoming) = async_channel::unbounded();
        std::thread::spawn(move || run(&incoming, &done, work));
        Drawer { requests }
    }

    /// Forgets what is waiting and does these, in this order.
    pub fn only(&self, jobs: Vec<Job>, in_memory: Option<InMemory>) {
        // Fails only if the thread is gone, and then there is nothing to tell it.
        let _ = self.requests.try_send((jobs, in_memory));
    }
}

/// A file, or the filled form made from it, kept open between its pages.
struct OpenFile {
    file: Arc<FileVersion>,
    filled: Option<Filled>,
    /// Or why it can't be opened.
    opened: Result<PreviewFile, PreviewError>,
    from_disk: bool,
    can_fill: Option<bool>,
}

impl OpenFile {
    fn new(
        file: &Arc<FileVersion>,
        filled: Option<&Filled>,
        original: Option<&PdfBytes>,
    ) -> OpenFile {
        let pdf = filled.map(|filled| &filled.pdf).or(original);
        OpenFile {
            file: file.clone(),
            filled: filled.cloned(),
            opened: match pdf {
                Some(pdf) => PreviewFile::from_pdf(&pdf.0),
                None => PreviewFile::open(&file.path),
            },
            from_disk: pdf.is_none(),
            can_fill: None,
        }
    }

    fn is_for(&self, job: &Job, is_in_memory: bool) -> bool {
        let same_document = |document| document == self.filled.as_ref();
        self.file == *job.file()
            && job.document().is_none_or(same_document)
            && !(self.from_disk && is_in_memory)
    }

    fn opened(&self) -> Result<&PreviewFile, PreviewError> {
        self.opened.as_ref().map_err(|err| *err)
    }

    fn boxes(&mut self, page: usize, can_fill: Option<bool>) -> Result<Vec<FormBox>, CantFill> {
        let opened = self.opened.as_ref().map_err(|_| CantFill)?;
        let boxes = opened.form_boxes(page);
        let known = can_fill.or(self.can_fill);
        // Asked only once there are boxes, as most files are no forms.
        if boxes.is_empty() || known.unwrap_or_else(|| opened.can_fill()) {
            self.can_fill = known.or((!boxes.is_empty()).then_some(true));
            Ok(boxes)
        } else {
            self.can_fill = Some(false);
            Err(CantFill)
        }
    }
}

fn run(
    incoming: &Receiver<Request>,
    done: &Sender<Done>,
    mut work: impl FnMut(&Job, &mut Option<OpenFile>, Option<&InMemory>) -> Done,
) {
    let mut open = None;
    while let Ok(request) = incoming.recv_blocking() {
        let (jobs, mut in_memory) = newest(incoming).unwrap_or(request);
        let mut waiting = VecDeque::from(jobs);
        let mut selecting = false;
        while let Some(job) = waiting.pop_front() {
            let result = work(&job, &mut open, in_memory.as_ref());
            if let Some(newer) = newest(incoming) {
                waiting = newer.0.into();
                in_memory = newer.1;
                // Asked for again while it was being drawn. With no result it is still to do.
                waiting.retain(|next| *next != job || matches!(result, Done::Changed(_)));
            }
            if done.try_send(result).is_err() {
                return;
            }
            selecting = matches!(job, Job::Select { .. });
        }
        // Closed when the work runs out: the user may edit or delete the file. Not between the
        // steps of a drag, as opening it for each would be slow; a new list comes at its rest.
        if !selecting {
            open = None;
        }
    }
}

/// The last list asked for, if any came in.
fn newest(incoming: &Receiver<Request>) -> Option<Request> {
    std::iter::from_fn(|| incoming.try_recv().ok()).last()
}

fn work(job: &Job, open: &mut Option<OpenFile>, in_memory: Option<&InMemory>) -> Done {
    let in_memory = in_memory.filter(|form| form.file == *job.file());
    let original = in_memory.map(|form| &form.pdf);
    let done = match job {
        Job::Open(file) => Done::Opened {
            file: file.clone(),
            sizes: document(job, open, original)
                .opened()
                .map(PreviewFile::page_sizes),
        },
        Job::Draw(key) => Done::Drawn {
            key: key.clone(),
            result: document(job, open, original)
                .opened()
                .and_then(|opened| opened.draw(key.page, key.width_px, key.turns))
                .and_then(|pixels| into_image(pixels).ok_or(PreviewError::CantShow)),
        },
        Job::ReadOriginal(file) => match read_original(file) {
            Some(pdf) => Done::ReadOriginal {
                file: file.clone(),
                pdf: may_change(&pdf.0).then_some(pdf).ok_or(CantFill),
            },
            None => Done::Changed(file.clone()),
        },
        Job::Fill(to_fill) => Done::Filled {
            file: to_fill.file.clone(),
            values: to_fill.values.clone(),
            made: to_fill.make(),
        },
        Job::Boxes {
            file,
            filled,
            page,
            can_fill,
        } => Done::Boxes {
            file: file.clone(),
            filled: filled.clone(),
            page: *page,
            boxes: document(job, open, original).boxes(*page, *can_fill),
        },
        Job::Select { file, page, reach } => match document(job, open, original).opened() {
            Ok(opened) => Done::Selected {
                file: file.clone(),
                page: *page,
                reach: *reach,
                text: match *reach {
                    Reach::Word(spot) => opened.word_at(*page, spot),
                    Reach::Between(from, to) => opened.text_between(*page, from, to),
                },
            },
            Err(err) => unreadable(file, err),
        },
        Job::Links { file, page } => match document(job, open, original).opened() {
            Ok(opened) => Done::Links {
                file: file.clone(),
                page: *page,
                links: opened.links(*page),
            },
            Err(err) => unreadable(file, err),
        },
        Job::Find { file, page, words } => match document(job, open, original).opened() {
            Ok(opened) => Done::Found {
                file: file.clone(),
                page: *page,
                words: words.clone(),
                matches: opened.find(*page, words),
            },
            Err(err) => unreadable(file, err),
        },
    };
    let file = job.file();
    // Looked up last, so an edit at any moment before this is noticed.
    if job.is_from_memory()
        || in_memory.is_some()
        || FileVersion::look_up(&file.path).as_ref() == Some(file)
    {
        done
    } else {
        *open = None;
        Done::Changed(file.clone())
    }
}

/// The document this job is about: the one already open, if it is that one.
/// `original` is the file's content if it must not be read from the disk.
fn document<'a>(
    job: &Job,
    open: &'a mut Option<OpenFile>,
    original: Option<&PdfBytes>,
) -> &'a mut OpenFile {
    let is_this = |open: &OpenFile| open.is_for(job, original.is_some());
    if !open.as_ref().is_some_and(is_this) {
        *open = None;
    }
    open.get_or_insert_with(|| OpenFile::new(job.file(), job.document().flatten(), original))
}

/// The file could be opened before and can't be now. "No matches" would be wrong then.
fn unreadable(file: &Arc<FileVersion>, err: PreviewError) -> Done {
    Done::Opened {
        file: file.clone(),
        sizes: Err(err),
    }
}

/// `RgbaImage` is only the container: GPUI reads the bytes as blue, green, red, alpha.
fn into_image(pixels: Pixels) -> Option<Arc<RenderImage>> {
    let buffer = RgbaImage::from_raw(pixels.width, pixels.height, pixels.bgra)?;
    Some(Arc::new(RenderImage::new(vec![Frame::new(buffer)])))
}

/// The next result, for tests. They fail when none comes, instead of waiting forever.
#[cfg(test)]
pub fn next_result(results: &Receiver<Done>) -> Done {
    use std::time::{Duration, Instant};
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Ok(done) = results.try_recv() {
            return done;
        }
        assert!(Instant::now() < deadline, "no picture came");
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::preview::test_pdf::{A4, blank_pdf, text_pdf};
    use tempfile::TempDir;

    /// A file that is no real document, so every job on it fails at once.
    fn job(dir: &TempDir, name: &str) -> Job {
        let path = dir.path().join(name);
        std::fs::write(&path, "x").unwrap();
        Job::Draw(PictureKey {
            page: 0,
            width_px: 10,
            turns: 0,
            file: FileVersion::look_up(&path).unwrap(),
            filled: None,
        })
    }

    fn drawn(done: Done) -> Job {
        match done {
            Done::Drawn { key, .. } => Job::Draw(key),
            Done::Opened { file, .. } => Job::Open(file),
            _ => panic!("nobody asked for text or touched the file"),
        }
    }

    #[test]
    fn holding_the_arrow_key_draws_only_the_last_file() {
        let (requests, incoming) = async_channel::unbounded();
        let (done, results) = async_channel::unbounded();
        let dir = TempDir::new().unwrap();
        let last = job(&dir, "c.pdf");
        for job in [job(&dir, "a.pdf"), job(&dir, "b.pdf"), last.clone()] {
            requests.try_send((vec![job], None)).unwrap();
        }
        drop(requests);
        run(&incoming, &done, work);
        drop(done);

        assert_eq!(drawn(next_result(&results)), last);
        assert!(results.try_recv().is_err());
    }

    #[test]
    fn a_new_list_replaces_the_waiting_one_while_a_page_is_being_drawn() {
        let (requests, incoming) = async_channel::unbounded();
        let (done, results) = async_channel::unbounded();
        let dir = TempDir::new().unwrap();
        let [a, b, c] = ["a.pdf", "b.pdf", "c.pdf"].map(|name| job(&dir, name));
        requests.try_send((vec![a.clone(), b], None)).unwrap();

        // The new list comes in during the first page, and asks for that page again.
        let mut requests = Some(requests);
        let new_list = vec![a.clone(), c.clone()];
        run(&incoming, &done, |job, open, in_memory| {
            if let Some(requests) = requests.take() {
                requests.try_send((new_list.clone(), None)).unwrap();
            }
            work(job, open, in_memory)
        });
        assert_eq!(drawn(next_result(&results)), a);
        assert_eq!(drawn(next_result(&results)), c);
        assert!(results.try_recv().is_err());
    }

    #[test]
    fn the_file_stays_open_only_between_the_steps_of_a_drag() {
        let (requests, incoming) = async_channel::unbounded();
        let (done, results) = async_channel::unbounded();
        let dir = TempDir::new().unwrap();
        let page = job(&dir, "a.pdf");
        let spot = Spot { x: 0.0, y: 0.0 };
        let step = Job::Select {
            file: page.file().clone(),
            page: 0,
            reach: Reach::Between(spot, spot),
        };
        let (was_open, seen) = async_channel::unbounded();
        std::thread::spawn(move || {
            run(&incoming, &done, |job, open, in_memory| {
                was_open.try_send(open.is_some()).unwrap();
                work(job, open, in_memory)
            })
        });
        let open = [step.clone(), step, page.clone(), page].map(|job| {
            requests.try_send((vec![job], None)).unwrap();
            // The thread has nothing left to do before the next list comes.
            next_result(&results);
            seen.try_recv().unwrap()
        });
        assert_eq!(open, [false, true, true, false]);
    }

    #[test]
    fn a_file_that_changed_since_it_was_looked_up_gives_no_result() {
        let dir = TempDir::new().unwrap();
        let (edited, deleted) = (job(&dir, "a.pdf"), job(&dir, "b.pdf"));
        std::fs::write(&edited.file().path, "longer").unwrap();
        std::fs::remove_file(&deleted.file().path).unwrap();
        for job in [edited, deleted] {
            assert!(
                matches!(work(&job, &mut None, None), Done::Changed(file) if file == *job.file())
            );
        }
    }

    #[test]
    fn a_file_that_cannot_be_drawn_gives_an_error_and_the_thread_goes_on() {
        let (done, results) = async_channel::unbounded();
        let drawer = Drawer::start(done);
        let dir = TempDir::new().unwrap();
        for name in ["a.pdf", "b.pdf"] {
            let asked = job(&dir, name);
            drawer.only(vec![asked.clone()], None);
            let Done::Drawn { key, result } = next_result(&results) else {
                panic!("asked for a page");
            };
            assert_eq!(Job::Draw(key), asked);
            assert_eq!(result.err(), Some(PreviewError::CantShow));
        }
    }

    /// `a.pdf` with one line of text, as it was before `change` was made to the file.
    fn in_memory(dir: &TempDir, change: impl Fn(&std::path::Path)) -> InMemory {
        let path = dir.path().join("a.pdf");
        std::fs::write(&path, text_pdf(&["one tax form", "two", "three"])).unwrap();
        let file = FileVersion::look_up(&path).unwrap();
        let pdf = read_original(&file).unwrap();
        change(&path);
        InMemory { file, pdf }
    }

    #[test]
    fn a_file_kept_in_memory_is_read_from_there_after_an_edit_or_a_delete() {
        let edit = |path: &std::path::Path| std::fs::write(path, blank_pdf(1, A4)).unwrap();
        let delete = |path: &std::path::Path| std::fs::remove_file(path).unwrap();
        for change in [&edit as &dyn Fn(&std::path::Path), &delete] {
            let dir = TempDir::new().unwrap();
            let form = in_memory(&dir, change);
            let (file, page) = (form.file.clone(), 0);
            // Opened from the disk just before the user filled in the first box.
            let mut open = Some(OpenFile::new(&file, None, None));
            let mut result = |job| work(&job, &mut open, Some(&form));

            let words = "tax".into();
            let Done::Found { matches, .. } = result(Job::Find {
                file: file.clone(),
                page,
                words,
            }) else {
                panic!("asked for a search");
            };
            assert_eq!(matches.len(), 1);
            let Done::Selected { text, .. } = result(Job::Select {
                file: file.clone(),
                page,
                reach: Reach::Between(Spot { x: 0.0, y: 0.0 }, Spot { x: 1.0, y: 1.0 }),
            }) else {
                panic!("asked for text");
            };
            assert_eq!(text.unwrap().text.trim(), "one tax form");
            let Done::Links { links, .. } = result(Job::Links {
                file: file.clone(),
                page,
            }) else {
                panic!("asked for links");
            };
            assert_eq!(links.len(), 3);
            let Done::Drawn { result, .. } = result(Job::Draw(PictureKey {
                page: 2,
                width_px: 10,
                turns: 0,
                file,
                filled: None,
            })) else {
                panic!("asked for a page");
            };
            assert!(result.is_ok());
        }
    }

    #[test]
    fn a_job_that_gave_nothing_is_done_when_it_is_asked_for_again() {
        let (requests, incoming) = async_channel::unbounded();
        let (done, results) = async_channel::unbounded();
        let dir = TempDir::new().unwrap();
        let form = in_memory(&dir, |path| std::fs::remove_file(path).unwrap());
        let page = Job::Links {
            file: form.file.clone(),
            page: 0,
        };
        requests.try_send((vec![page.clone()], None)).unwrap();

        // The user fills in the first box while the page is being read from the disk.
        let mut again = Some((requests, (vec![page], Some(form))));
        run(&incoming, &done, |job, open, in_memory| {
            if let Some((requests, request)) = again.take() {
                requests.try_send(request).unwrap();
            }
            work(job, open, in_memory)
        });
        assert!(matches!(next_result(&results), Done::Changed(_)));
        assert!(matches!(next_result(&results), Done::Links { .. }));
    }
}
