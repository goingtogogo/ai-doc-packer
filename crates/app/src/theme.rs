//! The app's look: a light theme from gpui-kit's theme set, built into the binary, with the
//! sizes and colours from `design-tokens.json` on top (edit them with `design/index.html`).

use std::borrow::Cow;
use std::sync::LazyLock;

use gpui_kit::component::{Theme, ThemeMode, ThemeRegistry};
use gpui_kit::{App, Global, Hsla, px, rgb};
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
    /// The page behind the file list's card.
    pub canvas: String,
    pub border: String,
    pub text: String,
    pub text_muted: String,
    /// The logo's deep lavender (its chat cloud), for the few words that greet you.
    pub accent: String,
    /// List lines under the pointer, and the selected ones.
    pub hover: String,
    pub selected: String,
    /// Folder and file icons in the list.
    pub icon: String,
    /// Type tags: one neutral pill for all, with a tiny icon in its group's colour
    /// (see `rows::TagGroup`).
    pub tag_fill: String,
    pub tag_border: String,
    pub tag_text: String,
    pub tag_icon_identity: String,
    pub tag_icon_money: String,
    pub tag_icon_home: String,
    pub tag_icon_receipt: String,
    pub tag_icon_other: String,
    /// The tree's guide lines.
    pub tree_line: String,
    /// "Needs a look". Only small icons and dots use it, never text, so it can be bright.
    pub warning: String,
}

/// Sizes in pixels.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Layout {
    /// The chat panel keeps one width, whatever it shows; the file list takes the rest.
    pub chat_width: f32,
    /// The window's size when the app opens, shrunk to fit a smaller screen.
    pub window_width: f32,
    pub window_height: f32,
    /// A narrower window grows to this when the preview opens.
    pub window_width_with_preview: f32,
    /// The file list gets no narrower while the preview is open.
    pub list_min_width: f32,
    /// The preview column between them, when open: its first and its smallest width, and the
    /// space around its page.
    pub preview_width: f32,
    pub preview_min_width: f32,
    pub preview_padding: f32,
    pub thumbnail_width: f32,
    /// The widest a page gets when the document fills the window.
    pub preview_page_max_width: f32,
    /// Space at the chat's left and right.
    pub chat_padding_x: f32,
    /// The app icon in an empty chat.
    pub empty_chat_icon: f32,
    /// Space between the two cards (files, chat) and around them.
    pub panel_gap: f32,
    /// Wide enough for a file name; the rest of the bar is for where you are and the packs.
    pub search_width: f32,
    /// File-list column widths, shared by the header and every line.
    pub type_width: f32,
    pub date_width: f32,
    pub size_width: f32,
    /// A list narrower than these gives up that column, so names stay readable.
    pub hide_type_below: f32,
    pub hide_date_below: f32,
    pub hide_size_below: f32,
    /// Space between the file-list columns.
    pub column_gap: f32,
    /// One fixed height for every file-list line, so a long name can never make it taller.
    pub line_height: f32,
    /// A file-list row: the line plus its top and bottom padding.
    pub row_height: f32,
    /// Space inside the file list's card, around the rows.
    pub card_padding_x: f32,
    pub card_padding_y: f32,
    /// How far each folder level moves its lines right.
    pub indent: f32,
    /// Guide lines: how far into the parent's icon the line runs, how far before the
    /// child's icon its turn stops, and the turn's corner radius.
    pub tree_line_x: f32,
    pub tree_turn_gap: f32,
    pub tree_turn_radius: f32,
    /// The group icon inside a type tag.
    pub tag_icon_size: f32,
    /// The bar with the traffic lights, breadcrumbs, search and packs.
    pub top_bar_height: f32,
    /// Corner radius of list lines, inputs and buttons; `radius_lg` is for cards.
    pub radius: f32,
    pub radius_lg: f32,
    /// The background image's strength, 0 (plain canvas) to 1 (full colour), and its film
    /// grain, 0 (none) to 1. Settings can change both while the app runs.
    pub background_colour: f32,
    pub background_grain: f32,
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

/// The background's colour and grain as they are now, 0 to 1: the tokens' values unless
/// the user moved the sliders in Settings (saved in percent).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Appearance {
    pub colour: f32,
    pub grain: f32,
}

impl Global for Appearance {}

impl Appearance {
    pub fn with_saved(self, colour: Option<u8>, grain: Option<u8>) -> Self {
        Appearance {
            colour: colour.map_or(self.colour, from_percent),
            grain: grain.map_or(self.grain, from_percent),
        }
    }
}

pub fn to_percent(value: f32) -> u8 {
    (value * 100.0).round().clamp(0.0, 100.0) as u8
}

fn from_percent(percent: u8) -> f32 {
    f32::from(percent.min(100)) / 100.0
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
        // The window root paints `background`; the workspace draws its image over it.
        theme.background = color(&tokens.colors.canvas);
        // Inputs draw their own border colour; ours keeps them in step with the cards.
        theme.input = color(&tokens.colors.border);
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
    cx.set_global(Appearance {
        colour: tokens.layout.background_colour,
        grain: tokens.layout.background_grain,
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
            &tokens.colors.canvas,
            &tokens.colors.border,
            &tokens.colors.warning,
            &tokens.colors.text,
            &tokens.colors.text_muted,
            &tokens.colors.accent,
            &tokens.colors.hover,
            &tokens.colors.selected,
            &tokens.colors.icon,
            &tokens.colors.tag_fill,
            &tokens.colors.tag_border,
            &tokens.colors.tag_text,
            &tokens.colors.tag_icon_identity,
            &tokens.colors.tag_icon_money,
            &tokens.colors.tag_icon_home,
            &tokens.colors.tag_icon_receipt,
            &tokens.colors.tag_icon_other,
            &tokens.colors.tree_line,
        ] {
            assert!(parse_hex(hex).is_some(), "{hex} is not #RRGGBB");
        }
    }

    #[test]
    fn saved_slider_values_replace_the_tokens_values() {
        let tokens = Appearance {
            colour: 0.62,
            grain: 0.17,
        };
        assert_eq!(tokens.with_saved(None, None), tokens);
        let saved = tokens.with_saved(Some(40), Some(0));
        assert_eq!(saved.colour, 0.4);
        assert_eq!(saved.grain, 0.0);
        assert_eq!(to_percent(0.617), 62);
        assert_eq!(to_percent(1.5), 100);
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
