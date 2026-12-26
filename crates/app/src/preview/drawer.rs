//! A thread that opens files and draws pages, one at a time. A new list of jobs replaces
//! whatever is waiting, so holding ↓ or scrolling fast never builds a queue.

use std::collections::VecDeque;
use std::sync::Arc;

use async_channel::{Receiver, Sender};
use doc_packer_core::preview::{
    Area, Link, PageSize, PageText, Pixels, PreviewError, PreviewFile, Spot,
};
use gpui_kit::{RenderImage, SharedString};
use image::{Frame, RgbaImage};

use super::cache::{FileVersion, PictureKey};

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
            | Job::Select { file, .. }
            | Job::Links { file, .. }
            | Job::Find { file, .. } => file,
            Job::Draw(key) => &key.file,
        }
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

pub struct Drawer {
    requests: Sender<Vec<Job>>,
}

impl Drawer {
    /// The thread ends when the `Drawer` is dropped.
    pub fn start(done: Sender<Done>) -> Drawer {
        let (requests, incoming) = async_channel::unbounded();
        std::thread::spawn(move || run(&incoming, &done, work));
        Drawer { requests }
    }

    /// Forgets what is waiting and does these, in this order.
    pub fn only(&self, jobs: Vec<Job>) {
        // Fails only if the thread is gone, and then there is nothing to tell it.
        let _ = self.requests.try_send(jobs);
    }
}

/// A file kept open between its pages, or why it can't be.
type OpenFile = (Arc<FileVersion>, Result<PreviewFile, PreviewError>);

fn run(
    incoming: &Receiver<Vec<Job>>,
    done: &Sender<Done>,
    mut work: impl FnMut(&Job, &mut Option<OpenFile>) -> Done,
) {
    let mut open = None;
    while let Ok(jobs) = incoming.recv_blocking() {
        let mut waiting = VecDeque::from(newest(incoming).unwrap_or(jobs));
        let mut selecting = false;
        while let Some(job) = waiting.pop_front() {
            let result = work(&job, &mut open);
            if let Some(jobs) = newest(incoming) {
                waiting = jobs.into();
                // Asked for again while it was being drawn.
                waiting.retain(|next| *next != job);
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
fn newest(incoming: &Receiver<Vec<Job>>) -> Option<Vec<Job>> {
    std::iter::from_fn(|| incoming.try_recv().ok()).last()
}

fn work(job: &Job, open: &mut Option<OpenFile>) -> Done {
    let file = job.file();
    if open.as_ref().is_none_or(|(have, _)| have != file) {
        *open = Some((file.clone(), PreviewFile::open(&file.path)));
    }
    let opened = match open {
        Some((_, Ok(opened))) => Ok(&*opened),
        Some((_, Err(err))) => Err(*err),
        None => Err(PreviewError::CantShow),
    };
    let done = match job {
        Job::Open(file) => Done::Opened {
            file: file.clone(),
            sizes: opened.map(PreviewFile::page_sizes),
        },
        Job::Draw(key) => Done::Drawn {
            key: key.clone(),
            result: opened
                .and_then(|opened| opened.draw(key.page, key.width_px, key.turns))
                .and_then(|pixels| into_image(pixels).ok_or(PreviewError::CantShow)),
        },
        Job::Select { file, page, reach } => match opened {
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
        Job::Links { file, page } => match opened {
            Ok(opened) => Done::Links {
                file: file.clone(),
                page: *page,
                links: opened.links(*page),
            },
            Err(err) => unreadable(file, err),
        },
        Job::Find { file, page, words } => match opened {
            Ok(opened) => Done::Found {
                file: file.clone(),
                page: *page,
                words: words.clone(),
                matches: opened.find(*page, words),
            },
            Err(err) => unreadable(file, err),
        },
    };
    // Looked up last, so an edit at any moment before this is noticed.
    if FileVersion::look_up(&file.path).as_ref() != Some(file) {
        *open = None;
        return Done::Changed(file.clone());
    }
    done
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
            requests.try_send(vec![job]).unwrap();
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
        requests.try_send(vec![a.clone(), b]).unwrap();

        // The new list comes in during the first page, and asks for that page again.
        let mut requests = Some(requests);
        let new_list = vec![a.clone(), c.clone()];
        run(&incoming, &done, |job, open| {
            if let Some(requests) = requests.take() {
                requests.try_send(new_list.clone()).unwrap();
            }
            work(job, open)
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
            run(&incoming, &done, |job, open| {
                was_open.try_send(open.is_some()).unwrap();
                work(job, open)
            })
        });
        let open = [step.clone(), step, page.clone(), page].map(|job| {
            requests.try_send(vec![job]).unwrap();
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
            assert!(matches!(work(&job, &mut None), Done::Changed(file) if file == *job.file()));
        }
    }

    #[test]
    fn a_file_that_cannot_be_drawn_gives_an_error_and_the_thread_goes_on() {
        let (done, results) = async_channel::unbounded();
        let drawer = Drawer::start(done);
        let dir = TempDir::new().unwrap();
        for name in ["a.pdf", "b.pdf"] {
            let asked = job(&dir, name);
            drawer.only(vec![asked.clone()]);
            let Done::Drawn { key, result } = next_result(&results) else {
                panic!("asked for a page");
            };
            assert_eq!(Job::Draw(key), asked);
            assert_eq!(result.err(), Some(PreviewError::CantShow));
        }
    }
}
