//! The app's look: a light theme from gpui-kit's theme set, built into the binary, with the
//! sizes and colours from `design-tokens.json` on top (edit them with `design/index.html`).

use std::borrow::Cow;
use std::sync::LazyLock;

use gpui_kit::component::{Theme, ThemeMode, ThemeRegistry};
use gpui_kit::{App, Hsla, px, rgb};
use serde::Deserialize;

/// Copied from gpui-kit (Apache-2.0; see `themes/README.md`), so the binary needs no theme folder.
const THEME_FILES: [&str; 2] = [
    include_str!("../themes/macos-classic.json"),
    include_str!("../themes/hybrid.json"),
];
const DEFAULT_THEME: &str = "macOS Classic Light";
/// Names a built-in theme to try instead, e.g. `AIDM_THEME="Hybrid Light"`.
const THEME_ENV: &str = "AIDM_THEME";

/// Inter 4.1 (OFL-1.1; see `fonts/README.md`), built in so every Mac shows the same text.
const FONT_FILES: [&[u8]; 4] = [
    include_bytes!("../fonts/Inter-Regular.ttf"),
    include_bytes!("../fonts/Inter-Medium.ttf"),
    include_bytes!("../fonts/Inter-SemiBold.ttf"),
    include_bytes!("../fonts/Inter-Bold.ttf"),
];

const TOKENS_FILE: &str = include_str!("../design-tokens.json");
static TOKENS: LazyLock<Tokens> = LazyLock::new(|| {
    serde_json::from_str(TOKENS_FILE).expect("design-tokens.json is checked by a test")
});

/// The app's font size, colours and layout sizes, read from `design-tokens.json`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tokens {
    pub font: Font,
    pub colors: Colors,
    pub layout: Layout,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Font {
    /// The built-in font (Inter).
    pub family: String,
    /// Weight of the few headings that matter (the Plan card's pack name); 500 is medium.
    pub heading_weight: f32,
    /// The size of body text. Every rem-based size (`text_sm`, `p_2`, …) scales from it;
    /// gpui-kit's 16 px is web scale; we use 14.
    pub base: f32,
}

/// Colours as `#RRGGBB`, so the web page can show and edit them as they are.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Colors {
    pub background: String,
    pub border: String,
    pub text: String,
    pub text_muted: String,
    /// List lines under the pointer, and the selected ones.
    pub hover: String,
    pub selected: String,
    /// Chevrons, folder icons and plain file icons in the list.
    pub icon: String,
    /// Type tags, by what the document is about (see `rows::TagGroup`): a pastel fill, a
    /// slightly deeper border and dark text of the same hue.
    pub tag_identity_fill: String,
    pub tag_identity_border: String,
    pub tag_identity_text: String,
    pub tag_money_fill: String,
    pub tag_money_border: String,
    pub tag_money_text: String,
    pub tag_home_fill: String,
    pub tag_home_border: String,
    pub tag_home_text: String,
    pub tag_receipt_fill: String,
    pub tag_receipt_border: String,
    pub tag_receipt_text: String,
    pub tag_other_fill: String,
    pub tag_other_border: String,
    pub tag_other_text: String,
    /// The tree's guide lines.
    pub tree_line: String,
    /// "Needs a look". Only small icons and dots use it, never text, so it can be bright.
    pub warning: String,
    /// File-type icons in the list; any other file keeps the muted grey.
    pub icon_pdf: String,
    pub icon_image: String,
    pub icon_spreadsheet: String,
    pub icon_document: String,
    pub icon_archive: String,
}

/// Sizes in pixels.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Layout {
    /// The chat panel keeps one width, whatever it shows; the file list takes the rest.
    pub chat_width: f32,
    /// Wide enough for a file name; the rest of the bar is for where you are and the packs.
    pub search_width: f32,
    /// File-list column widths, shared by the header and every line.
    pub type_width: f32,
    pub date_width: f32,
    pub size_width: f32,
    /// One fixed height for every file-list line, so a long name can never make it taller.
    pub line_height: f32,
    /// How far each folder level moves its lines right.
    pub indent: f32,
    /// The bar with the traffic lights, breadcrumbs, search and packs.
    pub top_bar_height: f32,
    /// Corner radius of list lines, inputs and buttons; `radius_lg` is for cards.
    pub radius: f32,
    pub radius_lg: f32,
}

pub fn tokens() -> &'static Tokens {
    &TOKENS
}

/// Turns `#RRGGBB` into a colour; a bad value gives magenta, so it is easy to spot.
pub fn color(hex: &str) -> Hsla {
    rgb(parse_hex(hex).unwrap_or(0xFF00FF)).into()
}

fn parse_hex(hex: &str) -> Option<u32> {
    let digits = hex.strip_prefix('#')?;
    if digits.len() != 6 {
        return None;
    }
    u32::from_str_radix(digits, 16).ok()
}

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
    let tokens = tokens();
    let fonts = FONT_FILES
        .iter()
        .map(|bytes| Cow::Borrowed(*bytes))
        .collect();
    let fonts_loaded = match cx.text_system().add_fonts(fonts) {
        Ok(()) => true,
        Err(err) => {
            eprintln!("font: {err}; keeping the system font");
            false
        }
    };
    Theme::update(cx, |theme| {
        if fonts_loaded {
            theme.font_family = tokens.font.family.clone().into();
        }
        theme.font_size = px(tokens.font.base);
        theme.background = color(&tokens.colors.background);
        theme.border = color(&tokens.colors.border);
        theme.foreground = color(&tokens.colors.text);
        theme.muted_foreground = color(&tokens.colors.text_muted);
        theme.list_hover = color(&tokens.colors.hover);
        theme.list_active = color(&tokens.colors.selected);
        theme.list_active_border = color(&tokens.colors.selected);
        theme.radius = px(tokens.layout.radius);
        theme.radius_lg = px(tokens.layout.radius_lg);
        theme.warning = color(&tokens.colors.warning);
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

    #[test]
    fn the_tokens_file_parses_and_its_colours_are_hex() {
        let tokens: Tokens = serde_json::from_str(TOKENS_FILE).expect("valid tokens");
        for hex in [
            &tokens.colors.background,
            &tokens.colors.border,
            &tokens.colors.warning,
            &tokens.colors.text,
            &tokens.colors.text_muted,
            &tokens.colors.hover,
            &tokens.colors.selected,
            &tokens.colors.icon,
            &tokens.colors.tag_identity_fill,
            &tokens.colors.tag_identity_border,
            &tokens.colors.tag_identity_text,
            &tokens.colors.tag_money_fill,
            &tokens.colors.tag_money_border,
            &tokens.colors.tag_money_text,
            &tokens.colors.tag_home_fill,
            &tokens.colors.tag_home_border,
            &tokens.colors.tag_home_text,
            &tokens.colors.tag_receipt_fill,
            &tokens.colors.tag_receipt_border,
            &tokens.colors.tag_receipt_text,
            &tokens.colors.tag_other_fill,
            &tokens.colors.tag_other_border,
            &tokens.colors.tag_other_text,
            &tokens.colors.tree_line,
            &tokens.colors.icon_pdf,
            &tokens.colors.icon_image,
            &tokens.colors.icon_spreadsheet,
            &tokens.colors.icon_document,
            &tokens.colors.icon_archive,
        ] {
            assert!(parse_hex(hex).is_some(), "{hex} is not #RRGGBB");
        }
    }

    #[test]
    fn the_built_in_fonts_are_truetype_files() {
        for bytes in FONT_FILES {
            assert_eq!(bytes[..4], [0, 1, 0, 0]);
        }
    }

    #[test]
    fn hex_colours_parse_and_bad_ones_are_refused() {
        assert_eq!(parse_hex("#F5A524"), Some(0xF5A524));
        assert_eq!(parse_hex("#ebebeb"), Some(0xEBEBEB));
        assert_eq!(parse_hex("EBEBEB"), None);
        assert_eq!(parse_hex("#EBE"), None);
        assert_eq!(parse_hex("#GGGGGG"), None);
    }
}
