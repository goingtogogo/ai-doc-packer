//! A thread that draws pages, one at a time. A new selection replaces whatever is waiting,
//! so holding ↓ never builds a queue.

use std::collections::VecDeque;
use std::sync::Arc;

use async_channel::{Receiver, Sender};
use doc_packer_core::preview::{Pixels, PreviewError, PreviewFile};
use gpui_kit::RenderImage;
use image::{Frame, RgbaImage};

use super::cache::PictureKey;

pub struct Done {
    pub key: PictureKey,
    pub result: Result<Arc<RenderImage>, PreviewError>,
}

enum Request {
    /// Forget what is waiting and draw this, if anything.
    Only(Option<PictureKey>),
    /// Draw this after what is waiting.
    Also(PictureKey),
}

pub struct Drawer {
    requests: Sender<Request>,
}

impl Drawer {
    /// The thread ends when the `Drawer` is dropped.
    pub fn start(done: Sender<Done>) -> Drawer {
        let (requests, incoming) = async_channel::unbounded();
        std::thread::spawn(move || run(&incoming, &done));
        Drawer { requests }
    }

    pub fn draw_only(&self, key: Option<PictureKey>) {
        // Fails only if the thread is gone, and then there is nothing to tell it.
        let _ = self.requests.try_send(Request::Only(key));
    }

    pub fn draw_also(&self, key: PictureKey) {
        let _ = self.requests.try_send(Request::Also(key));
    }
}

fn run(incoming: &Receiver<Request>, done: &Sender<Done>) {
    let mut waiting = VecDeque::new();
    loop {
        if waiting.is_empty() {
            let Ok(request) = incoming.recv_blocking() else {
                return;
            };
            take(request, &mut waiting);
        }
        // Read everything asked for meanwhile, so only the newest file is drawn.
        while let Ok(request) = incoming.try_recv() {
            take(request, &mut waiting);
        }
        let Some(key) = waiting.pop_front() else {
            continue;
        };
        let result = draw(&key);
        if done.try_send(Done { key, result }).is_err() {
            return;
        }
    }
}

fn take(request: Request, waiting: &mut VecDeque<PictureKey>) {
    match request {
        Request::Only(key) => *waiting = key.into_iter().collect(),
        Request::Also(key) => waiting.push_back(key),
    }
}

fn draw(key: &PictureKey) -> Result<Arc<RenderImage>, PreviewError> {
    let pixels = PreviewFile::open(&key.path)?.draw(key.page, key.width_px)?;
    into_image(pixels).ok_or(PreviewError::CantShow)
}

/// `RgbaImage` is only the container: GPUI reads the bytes as blue, green, red, alpha.
fn into_image(pixels: Pixels) -> Option<Arc<RenderImage>> {
    let buffer = RgbaImage::from_raw(pixels.width, pixels.height, pixels.bgra)?;
    Some(Arc::new(RenderImage::new(vec![Frame::new(buffer)])))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(name: &str) -> PictureKey {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join(name);
        std::fs::write(&path, "x").unwrap();
        PictureKey::first_page(&path, 10).unwrap()
    }

    #[test]
    fn a_new_selection_replaces_what_is_waiting() {
        let (a, b, c) = (key("a"), key("b"), key("c"));
        let mut waiting = VecDeque::new();
        take(Request::Only(Some(a)), &mut waiting);
        take(Request::Only(Some(b.clone())), &mut waiting);
        take(Request::Also(c.clone()), &mut waiting);
        assert_eq!(waiting, [b, c]);
        take(Request::Only(None), &mut waiting);
        assert!(waiting.is_empty());
    }

    #[test]
    fn a_file_that_cannot_be_drawn_gives_an_error_and_the_thread_goes_on() {
        let (done, results) = async_channel::unbounded();
        let drawer = Drawer::start(done);
        for name in ["a.pdf", "b.pdf"] {
            let key = key(name);
            drawer.draw_only(Some(key.clone()));
            let done = results.recv_blocking().unwrap();
            assert_eq!(done.key, key);
            assert_eq!(done.result.err(), Some(PreviewError::CantShow));
        }
    }
}
