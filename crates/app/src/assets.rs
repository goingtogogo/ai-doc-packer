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
        Sparkles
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

pub struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if path == BACKGROUND {
            return Ok(Some(Cow::Borrowed(BACKGROUND_BYTES)));
        }
        if path == GRAIN {
            return Ok(Some(Cow::Borrowed(GRAIN_BYTES)));
        }
        if path == APP_ICON {
            return Ok(Some(Cow::Borrowed(APP_ICON_BYTES)));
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
        ] {
            assert!(AppAssets.load(&name.path()).unwrap().is_some(), "{name:?}");
        }
        assert!(AppAssets.load(BACKGROUND).unwrap().is_some());
        assert!(AppAssets.load(GRAIN).unwrap().is_some());
        assert!(AppAssets.load(APP_ICON).unwrap().is_some());
        assert!(
            AppAssets
                .load(&IconName::FileText.path())
                .unwrap()
                .is_some()
        );
    }
}
