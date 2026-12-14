//! Icons: gpui-kit's default set plus the few extra Lucide icons the file list uses
//! (Lucide is ISC; see `assets/README.md`).

use std::borrow::Cow;

use gpui_kit::{AssetSource, Result, SharedString};

gpui_kit::assets::icon_assets!(
    ExtraIcons,
    [FileImage, FileSpreadsheet, FileArchive, Hourglass]
);

pub struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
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
        ] {
            assert!(AppAssets.load(&name.path()).unwrap().is_some(), "{name:?}");
        }
        assert!(
            AppAssets
                .load(&IconName::FileText.path())
                .unwrap()
                .is_some()
        );
    }
}
