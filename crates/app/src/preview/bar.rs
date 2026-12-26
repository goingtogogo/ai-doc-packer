//! The bar under the page: thumbnails and page count on the left, zoom on the right.

use gpui_kit::assets::IconName as AssetIcon;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, IconName, Sizable as _, h_flex};
use gpui_kit::{Context, Div, InteractiveElement as _, ParentElement as _, Styled as _, px};

use super::pages::{can_zoom_in, can_zoom_out};
use super::state::is_pdf;
use super::{Preview, Zoom, offset};
use crate::keymap::PREVIEW_BUTTONS_CONTEXT;
use crate::theme::tokens;
use crate::ui::hint;

impl Preview {
    pub(super) fn render_bar(&self, cx: &mut Context<Self>) -> Div {
        // A photo is one page, so it has no count and no thumbnails.
        let is_pdf = self.state.path().is_some_and(is_pdf);
        let thumbs = is_pdf.then(|| {
            Button::new("thumbnails")
                .ghost()
                .small()
                .icon(AssetIcon::LayoutPanelLeft)
                .tooltip(if self.thumbs_open {
                    "Hide page thumbnails"
                } else {
                    "Show page thumbnails"
                })
                .on_click(cx.listener(|preview, _, _, cx| preview.toggle_thumbs(cx)))
        });
        let count = self.pages.as_ref().filter(|_| is_pdf).map(|pages| {
            let page = pages.in_the_middle(offset(&self.scroll).1) + 1;
            hint(format!("{page} / {}", pages.count()), cx)
        });
        h_flex()
            .key_context(PREVIEW_BUTTONS_CONTEXT)
            .flex_shrink_0()
            .justify_between()
            .px(px(tokens().layout.preview_padding))
            .py_1()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(h_flex().gap_1p5().children(thumbs).children(count))
            .child(
                h_flex()
                    .child(
                        Button::new("zoom-out")
                            .ghost()
                            .small()
                            .icon(IconName::Minus)
                            .disabled(!can_zoom_out(self.zoom))
                            .on_click(cx.listener(|preview, _, _, cx| preview.zoom(Zoom::Out, cx))),
                    )
                    .child(
                        Button::new("zoom-reset")
                            .ghost()
                            .small()
                            .label(format!("{}%", self.zoom.round()))
                            .on_click(
                                cx.listener(|preview, _, _, cx| preview.zoom(Zoom::Reset, cx)),
                            ),
                    )
                    .child(
                        Button::new("zoom-in")
                            .ghost()
                            .small()
                            .icon(IconName::Plus)
                            .disabled(!can_zoom_in(self.zoom))
                            .on_click(cx.listener(|preview, _, _, cx| preview.zoom(Zoom::In, cx))),
                    ),
            )
    }
}
