//! Drawn pages kept in memory, so going back to a file is instant. Never on disk.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::SystemTime;

use doc_packer_core::preview::{FALLBACK_SIZE, PageSize, in_icloud_only};
use gpui_kit::RenderImage;

use super::form::Filled;

/// A file as it was on disk when looked up. Size and change time are in it, so an edited
/// file is drawn again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileVersion {
    pub path: PathBuf,
    pub size: u64,
    modified: SystemTime,
    /// A download from iCloud changes neither the size nor the change time.
    pub in_icloud_only: bool,
}

impl FileVersion {
    /// The file as it is on disk now; `None` if it is gone. Only looks the file up, never
    /// opens it, so it is quick and can't start an iCloud download.
    pub fn look_up(path: &Path) -> Option<Arc<FileVersion>> {
        let metadata = std::fs::symlink_metadata(path).ok()?;
        Some(Arc::new(FileVersion {
            path: path.to_path_buf(),
            size: metadata.len(),
            modified: metadata.modified().ok()?,
            in_icloud_only: in_icloud_only(&metadata),
        }))
    }

    /// The same file at its new path.
    pub fn moved_to(&self, path: &Path) -> Arc<FileVersion> {
        Arc::new(FileVersion {
            path: path.to_path_buf(),
            ..self.clone()
        })
    }
}

/// Which picture this is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PictureKey {
    pub page: usize,
    pub width_px: u32,
    /// Quarter turns clockwise.
    pub turns: u8,
    pub file: Arc<FileVersion>,
    /// The filled form it is drawn from; `None` for the file itself.
    pub filled: Option<Filled>,
}

impl PictureKey {
    fn same_page(&self, other: &PictureKey) -> bool {
        self.page == other.page
            && self.turns == other.turns
            && self.file == other.file
            && self.filled == other.filled
    }
}

pub struct Cache {
    /// The one used longest ago is first.
    pictures: VecDeque<(PictureKey, Arc<RenderImage>)>,
    /// The page sizes of every file that has been opened.
    sizes: Vec<(Arc<FileVersion>, Rc<[PageSize]>)>,
    limit_bytes: usize,
}

impl Cache {
    pub fn new(limit_bytes: usize) -> Cache {
        Cache {
            pictures: VecDeque::new(),
            sizes: Vec::new(),
            limit_bytes,
        }
    }

    /// True if there is a picture as sharp as this one can be.
    pub fn contains(&self, key: &PictureKey) -> bool {
        self.pictures
            .iter()
            .any(|(have, picture)| is_as_sharp(have, picture, key))
    }

    /// The page's picture. While the sharp one is not there yet, the widest other one, to be
    /// stretched.
    pub fn get(&mut self, key: &PictureKey) -> Option<Arc<RenderImage>> {
        let of_page = || {
            let pictures = self.pictures.iter().enumerate();
            pictures.filter(|(_, (have, _))| have.same_page(key))
        };
        let (ix, _) = of_page()
            .find(|(_, (have, picture))| is_as_sharp(have, picture, key))
            .or_else(|| of_page().max_by_key(|(_, (_, picture))| width_px(picture)))?;
        let found = self.pictures.remove(ix)?;
        let picture = found.1.clone();
        self.pictures.push_back(found);
        Some(picture)
    }

    /// Adds a picture and drops others while over the limit: first the ones not in `wanted`,
    /// used longest ago, then the last in `wanted`, which starts with the most important.
    pub fn insert(&mut self, key: PictureKey, picture: Arc<RenderImage>, wanted: &[PictureKey]) {
        self.pictures.push_back((key, picture));
        while self.bytes() > self.limit_bytes {
            let place = |(have, picture): &(PictureKey, Arc<RenderImage>)| {
                wanted
                    .iter()
                    .position(|key| is_as_sharp(have, picture, key))
            };
            let mut pictures = self.pictures.iter();
            let unwanted = pictures.position(|picture| place(picture).is_none());
            let last = || (0..self.pictures.len()).max_by_key(|&ix| place(&self.pictures[ix]));
            let Some(ix) = unwanted.or_else(last) else {
                return;
            };
            self.pictures.remove(ix);
        }
    }

    pub fn sizes(&self, file: &FileVersion) -> Option<Rc<[PageSize]>> {
        let found = self.sizes.iter().find(|(have, _)| **have == *file)?;
        Some(found.1.clone())
    }

    pub fn insert_sizes(&mut self, file: Arc<FileVersion>, sizes: Rc<[PageSize]>) {
        self.sizes.retain(|(have, _)| have.path != file.path);
        self.sizes.push((file, sizes));
    }

    /// The user moved or renamed the file, so its pictures are still right.
    pub fn file_moved(&mut self, old: &FileVersion, new: &Arc<FileVersion>) {
        let pictures = self.pictures.iter_mut().map(|(key, _)| &mut key.file);
        let sizes = self.sizes.iter_mut().map(|(file, _)| file);
        for file in pictures.chain(sizes).filter(|file| ***file == *old) {
            *file = new.clone();
        }
    }

    pub fn retain(&mut self, keep: impl Fn(&Path) -> bool) {
        self.pictures.retain(|(key, _)| keep(&key.file.path));
        self.sizes.retain(|(file, _)| keep(&file.path));
    }

    /// Drops the pictures of filled forms, except of the ones in `keep`.
    pub fn keep_filled(&mut self, keep: &[Option<&Filled>]) {
        self.pictures
            .retain(|(key, _)| key.filled.is_none() || keep.contains(&key.filled.as_ref()));
    }

    pub fn clear(&mut self) {
        self.pictures.clear();
        self.sizes.clear();
    }

    /// What a picture will take. A4 stands in for a page whose size is not known yet.
    pub fn expected_bytes(&self, key: &PictureKey) -> usize {
        let sizes = self.sizes(&key.file);
        let page = sizes.and_then(|sizes| sizes.get(key.page).copied());
        let page = page.unwrap_or(FALLBACK_SIZE).turned(key.turns);
        page.drawn_bytes(key.width_px)
    }

    pub fn bytes(&self) -> usize {
        self.pictures
            .iter()
            .filter_map(|(_, picture)| picture.as_bytes(0))
            .map(<[u8]>::len)
            .sum()
    }
}

/// A picture that came out narrower than asked for is as large as core draws that page (a
/// small photo, or the size limit), so asking for a wider one would give the same.
fn is_as_sharp(have: &PictureKey, picture: &RenderImage, key: &PictureKey) -> bool {
    let width = width_px(picture);
    have.same_page(key)
        && (have.width_px == key.width_px || (width < have.width_px && width <= key.width_px))
}

fn width_px(picture: &RenderImage) -> u32 {
    picture.size(0).width.0.unsigned_abs()
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Frame, RgbaImage};

    fn key(name: &str, width_px: u32) -> PictureKey {
        PictureKey {
            page: 0,
            width_px,
            turns: 0,
            file: Arc::new(FileVersion {
                path: name.into(),
                size: 1,
                modified: SystemTime::UNIX_EPOCH,
                in_icloud_only: false,
            }),
            filled: None,
        }
    }

    /// 40 bytes for each pixel of width.
    fn picture(width_px: u32) -> Arc<RenderImage> {
        let frame = Frame::new(RgbaImage::new(width_px, 10));
        Arc::new(RenderImage::new(vec![frame]))
    }

    #[test]
    fn over_the_limit_the_picture_used_longest_ago_goes() {
        let mut cache = Cache::new(1000);
        cache.insert(key("a", 10), picture(10), &[]);
        cache.insert(key("b", 10), picture(10), &[]);
        assert!(cache.get(&key("a", 10)).is_some());
        cache.insert(key("c", 10), picture(10), &[]);

        assert!(cache.contains(&key("a", 10)));
        assert!(!cache.contains(&key("b", 10)));
        assert!(cache.contains(&key("c", 10)));
    }

    #[test]
    fn the_pictures_wanted_most_are_kept_and_the_limit_always_holds() {
        let mut cache = Cache::new(1000);
        let wanted = ["a", "b", "c"].map(|name| key(name, 10));
        cache.insert(key("a", 10), picture(10), &wanted);
        cache.insert(key("b", 10), picture(10), &wanted);
        // One nobody wants goes at once.
        cache.insert(key("d", 10), picture(10), &wanted);
        assert!(!cache.contains(&key("d", 10)));

        cache.insert(key("c", 10), picture(10), &wanted);
        assert!(cache.contains(&key("a", 10)) && cache.contains(&key("b", 10)));
        assert!(!cache.contains(&key("c", 10)));
        assert!(cache.bytes() <= 1000);
    }

    #[test]
    fn until_the_sharp_picture_is_there_the_widest_other_one_is_used() {
        let mut cache = Cache::new(10_000);
        cache.insert(key("a", 5), picture(5), &[]);
        cache.insert(key("a", 10), picture(10), &[]);
        let wanted = key("a", 20);
        assert!(!cache.contains(&wanted));
        assert_eq!(width_px(&cache.get(&wanted).unwrap()), 10);

        cache.insert(wanted.clone(), picture(20), &[]);
        assert!(cache.contains(&wanted));
        assert_eq!(width_px(&cache.get(&wanted).unwrap()), 20);
        // Another turn or another file is never a stand-in.
        let turned = PictureKey { turns: 1, ..wanted };
        assert!(cache.get(&turned).is_none());
        assert!(cache.get(&key("b", 20)).is_none());
    }

    #[test]
    fn a_page_that_cannot_get_any_larger_is_not_drawn_again() {
        let mut cache = Cache::new(10_000);
        cache.insert(key("small.jpg", 50), picture(30), &[]);
        assert!(cache.contains(&key("small.jpg", 100)));
        assert!(cache.contains(&key("small.jpg", 30)));
        assert!(!cache.contains(&key("small.jpg", 20)));
    }

    #[test]
    fn an_edited_file_is_another_version() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("a.pdf");
        std::fs::write(&path, "one").unwrap();
        let before = FileVersion::look_up(&path).unwrap();
        assert_eq!(FileVersion::look_up(&path).unwrap(), before);

        std::fs::write(&path, "three").unwrap();
        assert_ne!(FileVersion::look_up(&path).unwrap(), before);
        std::fs::remove_file(&path).unwrap();
        assert_eq!(FileVersion::look_up(&path), None);
    }
}
