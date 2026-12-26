//! How wide each of the window's columns is (docs/specs/preview.md, section 4).

use crate::theme::Layout;

/// What the preview column is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Closed,
    Open,
    /// The document fills the window.
    Expanded,
}

/// Each column's width; `None` when it is hidden.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Columns {
    pub list: Option<f32>,
    pub preview: Option<f32>,
    pub chat: Option<f32>,
}

impl Columns {
    /// `wanted` is the width the user gave the preview; it gets less in a narrow window.
    pub fn fit(window: f32, mode: Mode, wanted: f32, layout: &Layout) -> Columns {
        let gap = layout.panel_gap;
        let chat = Some(layout.chat_width);
        // What the chat leaves for the other columns, with the gap before each.
        let beside_chat = window - layout.chat_width - 2.0 * gap;
        match mode {
            Mode::Closed => Columns {
                list: Some(beside_chat),
                preview: None,
                chat,
            },
            Mode::Expanded => Columns {
                list: None,
                preview: Some(window - 2.0 * gap),
                chat: None,
            },
            Mode::Open => {
                let most = widest_preview(window, layout);
                if most < layout.preview_min_width {
                    // No room for three: the preview takes the list's place.
                    return Columns {
                        list: None,
                        preview: Some(beside_chat),
                        chat,
                    };
                }
                let preview = wanted.clamp(layout.preview_min_width, most);
                Columns {
                    list: Some(beside_chat - gap - preview),
                    preview: Some(preview),
                    chat,
                }
            }
        }
    }
}

/// The preview's width when the pointer drags its left edge to `x`.
pub fn dragged_preview(x: f32, window: f32, layout: &Layout) -> f32 {
    let right_edge = window - layout.chat_width - layout.panel_gap;
    let most = widest_preview(window, layout).max(layout.preview_min_width);
    (right_edge - x).clamp(layout.preview_min_width, most)
}

/// The preview's width when the list is at its narrowest.
fn widest_preview(window: f32, layout: &Layout) -> f32 {
    window - layout.chat_width - layout.list_min_width - 3.0 * layout.panel_gap
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::tokens;

    fn fit(window: f32, mode: Mode, wanted: f32) -> Columns {
        Columns::fit(window, mode, wanted, &tokens().layout)
    }

    #[test]
    fn the_columns_and_their_gaps_fill_the_window() {
        let columns = fit(1340.0, Mode::Open, 360.0);
        assert_eq!(columns.preview, Some(360.0));
        assert_eq!(columns.chat, Some(350.0));
        assert_eq!(columns.list, Some(1340.0 - 360.0 - 350.0 - 3.0 * 12.0));

        let closed = fit(1040.0, Mode::Closed, 360.0);
        assert_eq!(closed.list, Some(1040.0 - 350.0 - 2.0 * 12.0));
        assert_eq!(closed.preview, None);
    }

    #[test]
    fn a_narrow_window_shrinks_the_list_then_the_preview_then_hides_the_list() {
        assert_eq!(fit(986.0, Mode::Open, 360.0).list, Some(240.0));
        let narrowest = fit(926.0, Mode::Open, 360.0);
        assert_eq!(narrowest.list, Some(240.0));
        assert_eq!(narrowest.preview, Some(300.0));

        let small = fit(925.0, Mode::Open, 360.0);
        assert_eq!(small.list, None);
        assert_eq!(small.preview, Some(925.0 - 350.0 - 2.0 * 12.0));
        assert_eq!(small.chat, Some(350.0));
    }

    #[test]
    fn expanded_hides_the_list_and_the_chat() {
        let columns = fit(1340.0, Mode::Expanded, 360.0);
        assert_eq!((columns.list, columns.chat), (None, None));
        assert_eq!(columns.preview, Some(1340.0 - 2.0 * 12.0));
    }

    #[test]
    fn dragging_keeps_the_preview_and_the_list_wide_enough() {
        let dragged = |x| dragged_preview(x, 1340.0, &tokens().layout);
        let right_edge = 1340.0 - 350.0 - 12.0;
        assert_eq!(dragged(right_edge - 420.0), 420.0);
        assert_eq!(dragged(right_edge), 300.0);
        let widest = dragged(0.0);
        assert_eq!(widest, 1340.0 - 350.0 - 240.0 - 3.0 * 12.0);
        assert_eq!(fit(1340.0, Mode::Open, widest).list, Some(240.0));
    }
}
