//! The app's look: a light theme from gpui-kit's theme set, built into the binary.

use gpui_kit::component::{Theme, ThemeMode, ThemeRegistry};
use gpui_kit::{App, Pixels, px, rgb};

/// Copied from gpui-kit (Apache-2.0; see `themes/README.md`), so the binary needs no theme folder.
const THEME_FILES: [&str; 2] = [
    include_str!("../themes/macos-classic.json"),
    include_str!("../themes/hybrid.json"),
];
const DEFAULT_THEME: &str = "macOS Classic Light";
/// Names a built-in theme to try instead, e.g. `AIDM_THEME="Hybrid Light"`.
const THEME_ENV: &str = "AIDM_THEME";
/// The size of body text. Every rem-based size (`text_sm`, `p_2`, …) scales from it;
/// gpui-kit's 16 px is web scale, 13 px is what native Mac apps use.
const BASE_FONT_SIZE: Pixels = px(13.0);
/// Calm surfaces in the spirit of Things 3: white content, hairline borders.
const BACKGROUND: u32 = 0xFFFFFF;
const BORDER: u32 = 0xEBEBEB;
/// "Needs a look". Only small icons and dots use it, never text, so it can be bright.
const WARNING: u32 = 0xF5A524;

/// Must run after `gpui_kit::init`, which sets up the registry and the default theme.
pub fn apply(cx: &mut App) {
    for file in THEME_FILES {
        if let Err(err) = ThemeRegistry::global_mut(cx).load_themes_from_str(file) {
            eprintln!("theme: {err}");
        }
    }
    let wanted = std::env::var(THEME_ENV).unwrap_or_else(|_| DEFAULT_THEME.to_string());
    let Some(light) = ThemeRegistry::global(cx)
        .themes()
        .get(wanted.as_str())
        .cloned()
    else {
        eprintln!("theme: {wanted} not found; keeping the default look");
        return;
    };
    Theme::update(cx, |theme| theme.light_theme = light);
    Theme::change(ThemeMode::Light, None, cx);
    Theme::update(cx, |theme| {
        theme.font_size = BASE_FONT_SIZE;
        theme.background = rgb(BACKGROUND).into();
        theme.border = rgb(BORDER).into();
        theme.warning = rgb(WARNING).into();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn theme_names() -> Vec<String> {
        let mut names = Vec::new();
        for file in THEME_FILES {
            let set: serde_json::Value = serde_json::from_str(file).expect("valid JSON");
            for theme in set["themes"].as_array().expect("a themes list") {
                names.push(theme["name"].as_str().expect("a name").to_string());
            }
        }
        names
    }

    #[test]
    fn the_built_in_theme_files_hold_the_default_and_the_alternative() {
        let names = theme_names();
        assert!(names.contains(&DEFAULT_THEME.to_string()));
        assert!(names.contains(&"Hybrid Light".to_string()));
    }
}
