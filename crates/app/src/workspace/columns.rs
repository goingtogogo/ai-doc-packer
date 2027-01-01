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
    /// `side_open`: the chat or Settings shows. `wanted` is the width the user gave the
    /// preview; it gets less in a narrow window.
    pub fn fit(window: f32, mode: Mode, side_open: bool, wanted: f32, layout: &Layout) -> Columns {
        let gap = layout.panel_gap;
        let chat = side_open.then_some(layout.chat_width);
        // What the chat leaves for the other columns, with a gap on both sides of them.
        let beside_chat = window - chat_width(side_open, layout) - 2.0 * gap;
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
                let most = widest_preview(window, side_open, layout);
                if most < layout.preview_min_width {
                    // No room for both: the preview takes the list's place.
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
pub fn dragged_preview(x: f32, window: f32, side_open: bool, layout: &Layout) -> f32 {
    let right_edge = window - chat_width(side_open, layout) - layout.panel_gap;
    let most = widest_preview(window, side_open, layout).max(layout.preview_min_width);
    (right_edge - x).clamp(layout.preview_min_width, most)
}

/// The preview's width when the list is at its narrowest.
fn widest_preview(window: f32, side_open: bool, layout: &Layout) -> f32 {
    window - chat_width(side_open, layout) - layout.list_min_width - 3.0 * layout.panel_gap
}

/// The gap before the chat is then the one at the window's edge, so only the width goes.
fn chat_width(side_open: bool, layout: &Layout) -> f32 {
    if side_open { layout.chat_width } else { 0.0 }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::tokens;

    /// With the chat open.
    fn fit(window: f32, mode: Mode, wanted: f32) -> Columns {
        Columns::fit(window, mode, true, wanted, &tokens().layout)
    }

    fn fit_without_chat(window: f32, mode: Mode, wanted: f32) -> Columns {
        Columns::fit(window, mode, false, wanted, &tokens().layout)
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
    fn with_the_chat_closed_the_list_and_the_preview_fill_the_window() {
        let closed = fit_without_chat(1040.0, Mode::Closed, 360.0);
        assert_eq!(closed.list, Some(1040.0 - 2.0 * 12.0));
        assert_eq!((closed.preview, closed.chat), (None, None));

        let open = fit_without_chat(1040.0, Mode::Open, 360.0);
        assert_eq!(open.list, Some(1040.0 - 360.0 - 3.0 * 12.0));
        assert_eq!((open.preview, open.chat), (Some(360.0), None));

        // The narrowest window for both, and one pixel less.
        let narrowest = fit_without_chat(576.0, Mode::Open, 360.0);
        assert_eq!(narrowest.list, Some(240.0));
        assert_eq!(narrowest.preview, Some(300.0));
        let small = fit_without_chat(575.0, Mode::Open, 360.0);
        assert_eq!(small.list, None);
        assert_eq!(small.preview, Some(575.0 - 2.0 * 12.0));
    }

    #[test]
    fn expanded_hides_the_list_and_the_chat() {
        let columns = fit(1340.0, Mode::Expanded, 360.0);
        assert_eq!((columns.list, columns.chat), (None, None));
        assert_eq!(columns.preview, Some(1340.0 - 2.0 * 12.0));
    }

    #[test]
    fn dragging_keeps_the_preview_and_the_list_wide_enough() {
        let dragged = |x| dragged_preview(x, 1340.0, true, &tokens().layout);
        let right_edge = 1340.0 - 350.0 - 12.0;
        assert_eq!(dragged(right_edge - 420.0), 420.0);
        assert_eq!(dragged(right_edge), 300.0);
        let widest = dragged(0.0);
        assert_eq!(widest, 1340.0 - 350.0 - 240.0 - 3.0 * 12.0);
        assert_eq!(fit(1340.0, Mode::Open, widest).list, Some(240.0));

        let alone = |x| dragged_preview(x, 1040.0, false, &tokens().layout);
        assert_eq!(alone(1040.0 - 12.0 - 420.0), 420.0);
        assert_eq!(alone(0.0), 1040.0 - 240.0 - 3.0 * 12.0);
    }
}
