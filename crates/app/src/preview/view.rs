//! Drawing the column: the strip with the file's name and type, then the page or a message.

use doc_packer_core::preview::PreviewError;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme as _, IconName, Sizable as _, h_flex, v_flex};
use gpui_kit::{
    AnyElement, App, ClickEvent, Context, Div, ElementId, FontWeight, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, Window, div, img, px,
};

use super::state::{Details, Picture};
use super::{Preview, PreviewEvent};
use crate::keymap::PREVIEW_BUTTONS_CONTEXT;
use crate::theme::{color, tokens};
use crate::ui::hint;

const NOTHING_SELECTED: &str = "Select a file to preview it";
const LOCKED: &str = "This PDF needs a password";
const CANT_SHOW: &str = "Can't show this file";

/// Height over width of A4: the empty page before we know the real one.
const A4: f32 = 1.414;
const BORDER: f32 = 1.0;

/// The page's width on screen: the column less its padding, its border and the page's own.
/// An expanded page stops growing at a width that is still easy to read.
pub fn page_width(column_width: f32, expanded: bool) -> f32 {
    let layout = &tokens().layout;
    let width = (column_width - 2.0 * (layout.preview_padding + BORDER + BORDER)).max(1.0);
    if expanded {
        width.min(layout.preview_page_max_width)
    } else {
        width
    }
}

impl Render for Preview {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let shown = self.state.shown();
        let body = match shown {
            None => message(NOTHING_SELECTED, cx).into_any_element(),
            Some(shown) => match &shown.picture {
                Picture::Drawing => page(self.page_width, A4, cx)
                    .children(self.rested.then(|| message("Loading…", cx)))
                    .into_any_element(),
                Picture::Ready(picture) => {
                    let size = picture.size(0);
                    let shape = size.height.0 as f32 / size.width.0 as f32;
                    page(self.page_width, shape, cx)
                        .child(img(picture.clone()).size_full())
                        .into_any_element()
                }
                Picture::Failed(err) => failed(*err, cx),
            },
        };
        // One id per file, so each file starts at its top.
        let id = match shown {
            Some(shown) => shown.details.path.to_string_lossy().into_owned(),
            None => String::new(),
        };
        v_flex()
            .size_full()
            .bg(color(&tokens().colors.background))
            .border_1()
            .border_color(cx.theme().border)
            .rounded(cx.theme().radius_lg)
            .overflow_hidden()
            .child(strip(
                shown.map(|shown| &shown.details),
                self.is_expanded(),
                cx,
            ))
            .child(
                v_flex()
                    .id(ElementId::Name(SharedString::from(id)))
                    .flex_1()
                    .min_h_0()
                    .p(px(tokens().layout.preview_padding))
                    .overflow_y_scroll()
                    .items_center()
                    .child(body),
            )
    }
}

/// The file's name and the expand and close buttons, with its type under them.
fn strip(details: Option<&Details>, expanded: bool, cx: &mut Context<Preview>) -> Div {
    let expand = Button::new("expand-preview")
        .ghost()
        .small()
        .icon(if expanded {
            IconName::Minimize
        } else {
            IconName::Maximize
        })
        .on_click(cx.listener(|_, _, _, cx| cx.emit(PreviewEvent::ToggleExpanded)));
    let close = Button::new("close-preview")
        .ghost()
        .small()
        .icon(IconName::Close)
        .on_click(cx.listener(|_, event: &ClickEvent, _, cx| {
            cx.emit(PreviewEvent::Close {
                by_keyboard: event.is_keyboard(),
            })
        }));
    let name = details.map(|details| {
        let full = details.name.clone();
        div()
            .id("preview-name")
            .truncate()
            .font_weight(FontWeight(tokens().font.heading_weight))
            .tooltip(move |window, cx| Tooltip::new(full.clone()).build(window, cx))
            .child(details.name.clone())
    });
    let doc_type = details.map(|details| {
        let dot = div().size_1p5().rounded_full().bg(cx.theme().warning);
        h_flex()
            .gap_1p5()
            .child(hint(details.doc_type.clone(), cx))
            .children(details.unsure.then_some(dot))
    });
    v_flex()
        .key_context(PREVIEW_BUTTONS_CONTEXT)
        .flex_shrink_0()
        .px(px(tokens().layout.preview_padding))
        .py_2()
        .border_b_1()
        .border_color(cx.theme().border)
        .child(
            h_flex()
                .gap_2()
                .child(div().flex_1().min_w_0().children(name))
                .child(h_flex().flex_shrink_0().child(expand).child(close)),
        )
        .children(doc_type)
}

/// A white page with a thin edge, `shape` times as tall as it is wide.
fn page(width: f32, shape: f32, cx: &App) -> Div {
    v_flex()
        .flex_shrink_0()
        .w(px(width + 2.0 * BORDER))
        .h(px(width * shape + 2.0 * BORDER))
        .border_1()
        .border_color(cx.theme().border)
}

/// Words in the middle of the space.
fn message(text: &'static str, cx: &App) -> Div {
    v_flex()
        .flex_1()
        .items_center()
        .justify_center()
        .gap_3()
        .child(hint(text, cx))
}

fn failed(err: PreviewError, cx: &mut Context<Preview>) -> AnyElement {
    let text = match err {
        PreviewError::Locked => LOCKED,
        PreviewError::CantShow => CANT_SHOW,
    };
    message(text, cx)
        .key_context(PREVIEW_BUTTONS_CONTEXT)
        .child(
            Button::new("open-in-quick-look")
                .label("Open in Quick Look")
                .on_click(cx.listener(|preview, _, _, cx| {
                    if let Some(path) = preview.state.path() {
                        cx.emit(PreviewEvent::OpenInQuickLook(path.to_path_buf()));
                    }
                })),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_fills_its_column_but_stops_growing_when_expanded() {
        assert_eq!(page_width(360.0, false), 332.0);
        assert_eq!(page_width(1200.0, false), 1172.0);
        assert_eq!(page_width(1200.0, true), 900.0);
        assert_eq!(page_width(700.0, true), 672.0);
    }
}
