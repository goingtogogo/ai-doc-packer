//! Icons: gpui-kit's default set plus the few extra Lucide icons the file list uses
//! (Lucide is ISC; see `assets/README.md`).

use std::borrow::Cow;

use gpui_kit::{AssetSource, Result, SharedString};

gpui_kit::assets::icon_assets!(
    ExtraIcons,
    [
        FileImage,
        FileSpreadsheet,
        FileArchive,
        Hourglass,
        IdCard,
        Banknote,
        House,
        Receipt,
        Tag,
        Square,
        CloudOff,
        User,
        Palette,
        FileSearch,
        ScanText,
        ListChecks,
        ClipboardList,
        Undo2,
        Wrench,
        FolderSearch,
        FolderPlus,
        KeyRound,
        LayoutPanelLeft,
        MessageCircle,
        Sparkles,
        ScanSearch,
        ShieldCheck,
        Box,
        Cloud,
        LaptopMinimal,
        Info
    ]
);

/// The soft pastel image behind everything (`assets/README.md` says how it was made).
pub const BACKGROUND: &str = "app/background.png";
const BACKGROUND_BYTES: &[u8] = include_bytes!("../assets/background.png");

/// A 256 px tile of film grain, laid over the background (`assets/README.md`).
pub const GRAIN: &str = "app/grain.png";
const GRAIN_BYTES: &[u8] = include_bytes!("../assets/grain.png");

/// The app icon, drawn for this app (`assets/README.md`).
pub const APP_ICON: &str = "app/icon.svg";
const APP_ICON_BYTES: &[u8] = include_bytes!("../assets/icon.svg");

/// The onboarding's drawing (`assets/README.md`). The papers have one colour each, so GPUI can
/// turn them; the folder keeps its own colours.
pub const FOLDER_BACK: &str = "app/folder-back.svg";
pub const FOLDER_FRONT: &str = "app/folder-front.svg";
pub const PAPER: &str = "app/paper.svg";
pub const PAPER_LINES: &str = "app/paper-lines.svg";
pub const PAPER_SHADOW: &str = "app/paper-shadow.svg";

/// The app's own files, by the names above.
fn own_file(path: &str) -> Option<&'static [u8]> {
    Some(match path {
        BACKGROUND => BACKGROUND_BYTES,
        GRAIN => GRAIN_BYTES,
        APP_ICON => APP_ICON_BYTES,
        FOLDER_BACK => include_bytes!("../assets/folder-back.svg"),
        FOLDER_FRONT => include_bytes!("../assets/folder-front.svg"),
        PAPER => include_bytes!("../assets/paper.svg"),
        PAPER_LINES => include_bytes!("../assets/paper-lines.svg"),
        PAPER_SHADOW => include_bytes!("../assets/paper-shadow.svg"),
        _ => return None,
    })
}

pub struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if let Some(bytes) = own_file(path) {
            return Ok(Some(Cow::Borrowed(bytes)));
        }
        if let Some(bytes) = ExtraIcons.load(path)? {
            return Ok(Some(bytes));
        }
        gpui_kit::assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut paths = gpui_kit::assets::Assets.list(path)?;
        paths.extend(ExtraIcons.list(path)?);
        paths.sort();
        paths.dedup();
        Ok(paths)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::assets::IconName;

    #[test]
    fn the_extra_icons_and_the_default_ones_both_load() {
        for name in [
            IconName::FileImage,
            IconName::FileSpreadsheet,
            IconName::FileArchive,
            IconName::Hourglass,
            IconName::IdCard,
            IconName::Banknote,
            IconName::House,
            IconName::Receipt,
            IconName::Tag,
            IconName::Square,
            IconName::CloudOff,
            IconName::User,
            IconName::Palette,
            IconName::KeyRound,
            IconName::Sparkles,
            IconName::ScanSearch,
            IconName::ShieldCheck,
            IconName::Box,
        ] {
            assert!(AppAssets.load(&name.path()).unwrap().is_some(), "{name:?}");
        }
        for path in [
            BACKGROUND,
            GRAIN,
            APP_ICON,
            FOLDER_BACK,
            FOLDER_FRONT,
            PAPER,
            PAPER_LINES,
            PAPER_SHADOW,
        ] {
            assert!(AppAssets.load(path).unwrap().is_some(), "{path}");
        }
        assert!(
            AppAssets
                .load(&IconName::FileText.path())
                .unwrap()
                .is_some()
        );
    }
}
