//! What kind of file a path is, from its extension, so the list and the chat can give it
//! an icon.

use std::path::Path;

use gpui_kit::assets::IconName as AssetIcon;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    Pdf,
    Image,
    Spreadsheet,
    Document,
    Archive,
    Other,
}

impl FileKind {
    pub fn icon(self) -> AssetIcon {
        match self {
            FileKind::Pdf | FileKind::Document => AssetIcon::FileText,
            FileKind::Image => AssetIcon::FileImage,
            FileKind::Spreadsheet => AssetIcon::FileSpreadsheet,
            FileKind::Archive => AssetIcon::FileArchive,
            FileKind::Other => AssetIcon::File,
        }
    }

    pub fn of(path: &Path) -> FileKind {
        let ext = path
            .extension()
            .map(|ext| ext.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        match ext.as_str() {
            "pdf" => FileKind::Pdf,
            "jpg" | "jpeg" | "png" | "heic" | "heif" | "gif" | "webp" | "tif" | "tiff" | "bmp" => {
                FileKind::Image
            }
            "xls" | "xlsx" | "csv" | "numbers" | "ods" => FileKind::Spreadsheet,
            "doc" | "docx" | "pages" | "rtf" | "txt" | "odt" | "md" => FileKind::Document,
            "zip" | "rar" | "7z" | "tar" | "gz" => FileKind::Archive,
            _ => FileKind::Other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_extension_picks_the_kind_whatever_its_case() {
        assert_eq!(FileKind::of(Path::new("/d/lease.PDF")), FileKind::Pdf);
        assert_eq!(FileKind::of(Path::new("/d/IMG_0412.HEIC")), FileKind::Image);
        assert_eq!(
            FileKind::of(Path::new("/d/budget.xlsx")),
            FileKind::Spreadsheet
        );
        assert_eq!(
            FileKind::of(Path::new("/d/letter.docx")),
            FileKind::Document
        );
        assert_eq!(FileKind::of(Path::new("/d/old.zip")), FileKind::Archive);
        assert_eq!(FileKind::of(Path::new("/d/notes")), FileKind::Other);
        assert_eq!(FileKind::of(Path::new("/d/model.blend")), FileKind::Other);
    }
}
