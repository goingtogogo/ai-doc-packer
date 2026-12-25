//! Drawn pages kept in memory, so going back to a file is instant. Never on disk.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use doc_packer_core::preview::in_icloud_only;
use gpui_kit::RenderImage;

/// Which picture this is. Size and change time are in it, so an edited file is drawn again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PictureKey {
    pub path: PathBuf,
    pub size: u64,
    modified: SystemTime,
    /// A download from iCloud changes neither the size nor the change time.
    pub in_icloud_only: bool,
    pub page: usize,
    pub width_px: u32,
}

impl PictureKey {
    /// The first page of the file as it is on disk now; `None` if it is gone. Only looks the
    /// file up, never opens it, so it is quick and can't start an iCloud download.
    pub fn first_page(path: &Path, width_px: u32) -> Option<PictureKey> {
        let metadata = std::fs::symlink_metadata(path).ok()?;
        Some(PictureKey {
            path: path.to_path_buf(),
            size: metadata.len(),
            modified: metadata.modified().ok()?,
            in_icloud_only: in_icloud_only(&metadata),
            page: 0,
            width_px,
        })
    }
}

pub struct Cache {
    /// The one used longest ago is first.
    pictures: VecDeque<(PictureKey, Arc<RenderImage>)>,
    limit_bytes: usize,
}

impl Cache {
    pub fn new(limit_bytes: usize) -> Cache {
        Cache {
            pictures: VecDeque::new(),
            limit_bytes,
        }
    }

    pub fn get(&mut self, key: &PictureKey) -> Option<Arc<RenderImage>> {
        let ix = self.pictures.iter().position(|(have, _)| have == key)?;
        let found = self.pictures.remove(ix)?;
        let picture = found.1.clone();
        self.pictures.push_back(found);
        Some(picture)
    }

    pub fn contains(&self, key: &PictureKey) -> bool {
        self.pictures.iter().any(|(have, _)| have == key)
    }

    /// Adds a picture and drops the ones used longest ago while over the limit.
    pub fn insert(&mut self, key: PictureKey, picture: Arc<RenderImage>) {
        self.pictures.push_back((key, picture));
        while self.bytes() > self.limit_bytes && self.pictures.len() > 1 {
            self.pictures.pop_front();
        }
    }

    pub fn retain(&mut self, keep: impl Fn(&Path) -> bool) {
        self.pictures.retain(|(key, _)| keep(&key.path));
    }

    pub fn clear(&mut self) {
        self.pictures.clear();
    }

    fn bytes(&self) -> usize {
        self.pictures
            .iter()
            .filter_map(|(_, picture)| picture.as_bytes(0))
            .map(<[u8]>::len)
            .sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Frame, RgbaImage};

    fn key(name: &str) -> PictureKey {
        PictureKey {
            path: name.into(),
            size: 1,
            modified: SystemTime::UNIX_EPOCH,
            in_icloud_only: false,
            page: 0,
            width_px: 10,
        }
    }

    /// 400 bytes.
    fn picture() -> Arc<RenderImage> {
        Arc::new(RenderImage::new(vec![Frame::new(RgbaImage::new(10, 10))]))
    }

    #[test]
    fn over_the_limit_the_picture_used_longest_ago_goes() {
        let mut cache = Cache::new(1000);
        cache.insert(key("a"), picture());
        cache.insert(key("b"), picture());
        assert!(cache.get(&key("a")).is_some());
        cache.insert(key("c"), picture());

        assert!(cache.contains(&key("a")));
        assert!(!cache.contains(&key("b")));
        assert!(cache.contains(&key("c")));
    }

    #[test]
    fn a_picture_larger_than_the_limit_is_still_kept() {
        let mut cache = Cache::new(100);
        cache.insert(key("a"), picture());
        assert!(cache.contains(&key("a")));
    }

    #[test]
    fn an_edited_file_has_another_key() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("a.pdf");
        std::fs::write(&path, "one").unwrap();
        let before = PictureKey::first_page(&path, 10).unwrap();
        assert_eq!(PictureKey::first_page(&path, 10).unwrap(), before);
        assert_ne!(PictureKey::first_page(&path, 20).unwrap(), before);

        std::fs::write(&path, "three").unwrap();
        assert_ne!(PictureKey::first_page(&path, 10).unwrap(), before);
        std::fs::remove_file(&path).unwrap();
        assert_eq!(PictureKey::first_page(&path, 10), None);
    }
}
