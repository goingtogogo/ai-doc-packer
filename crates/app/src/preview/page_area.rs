//! The scrolling pages, and the thumbnails to their left.

use gpui_kit::component::scroll::{ScrollableElement as _, ScrollbarAxis};
use gpui_kit::component::{ActiveTheme as _, ElementExt as _, h_flex, v_flex, v_virtual_list};
use gpui_kit::{
    AnyElement, Context, Div, InteractiveElement as _, IntoElement as _, ObjectFit,
    ParentElement as _, RenderImage, StatefulInteractiveElement as _, Styled as _,
    StyledImage as _, div, img, px, size,
};

use super::Preview;
use super::pages::{EDGE, Pages};
use super::state::Picture;
use super::view::{cant_show, loading};
use crate::theme::tokens;

/// The thumbnails with the space around them and the line to their right.
pub fn thumbs_pane_width() -> f32 {
    let layout = &tokens().layout;
    layout.thumbnail_width + 2.0 * (EDGE + layout.preview_padding) + EDGE
}

impl Preview {
    pub(super) fn render_pages(&self, pages: &Pages, cx: &mut Context<Self>) -> Div {
        let padding = px(tokens().layout.preview_padding);
        let origin = self.pages_origin.clone();
        div()
            .debug_selector(|| "pages-view".to_string())
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_hidden()
            .on_prepaint(move |bounds, _, _| origin.set(bounds.origin))
            .child(
                v_virtual_list(
                    cx.entity(),
                    "pages",
                    pages.rows.clone(),
                    |preview, range, _, cx| {
                        range
                            .filter_map(|page| preview.render_page(page, cx))
                            .collect()
                    },
                )
                .track_scroll(&self.scroll)
                .p(padding)
                .gap(padding),
            )
            .children(self.render_open_box(pages, cx))
            .scrollbar(&self.scroll, ScrollbarAxis::Both)
    }

    fn render_page(&mut self, page: usize, cx: &mut Context<Self>) -> Option<Div> {
        let pages = self.pages.as_ref()?;
        let row = *pages.rows.get(page)?;
        let width = pages.page_width;
        let width_px = self.to_px(width);
        let inside = match self.state.picture(page, width_px) {
            Picture::Ready(picture) => Some(self.fitted(&picture, width_px)),
            Picture::Drawing => self.rested.then(|| loading(cx).into_any_element()),
            Picture::Failed => Some(cant_show(cx).into_any_element()),
        };
        let sheet = v_flex()
            .id(("page", page))
            .debug_selector(|| format!("page-{page}"))
            .flex_shrink_0()
            .w(px(width + 2.0 * EDGE))
            .h(row.height)
            .border_1()
            .border_color(cx.theme().border)
            .overflow_hidden()
            .children(inside);
        let sheet = self.with_text(sheet, page, cx);
        let page_size = size(px(width), row.height - px(2.0 * EDGE));
        let sheet = self.with_boxes(sheet, page, page_size, cx);
        Some(
            h_flex()
                .flex_shrink_0()
                .w(row.width)
                .h(row.height)
                .justify_center()
                .child(sheet),
        )
    }

    /// A picture drawn for this width goes on screen pixel for pixel, so text stays sharp;
    /// any other one is stretched over the page.
    fn fitted(&self, picture: &std::sync::Arc<RenderImage>, width_px: u32) -> AnyElement {
        let size = picture.size(0);
        let picture = img(picture.clone()).flex_shrink_0();
        if size.width.0 as u32 == width_px {
            picture
                .w(px(size.width.0 as f32 / self.scale))
                .h(px(size.height.0 as f32 / self.scale))
                .into_any_element()
        } else {
            picture
                .size_full()
                .object_fit(ObjectFit::Fill)
                .into_any_element()
        }
    }

    pub(super) fn render_thumbs(&self, thumbs: &Pages, cx: &mut Context<Self>) -> Div {
        let padding = px(tokens().layout.preview_padding);
        div()
            .relative()
            .flex_shrink_0()
            .w(px(thumbs_pane_width()))
            .h_full()
            .border_r_1()
            .border_color(cx.theme().border)
            .child(
                v_virtual_list(
                    cx.entity(),
                    "thumbs",
                    thumbs.rows.clone(),
                    |preview, range, _, cx| {
                        range
                            .filter_map(|page| preview.render_thumb(page, cx))
                            .collect()
                    },
                )
                .track_scroll(&self.thumb_scroll)
                .p(padding)
                .gap(padding),
            )
            .vertical_scrollbar(&self.thumb_scroll)
    }

    fn render_thumb(&mut self, page: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let thumbs = self.thumbs.as_ref()?;
        let row = *thumbs.rows.get(page)?;
        let width_px = self.to_px(thumbs.page_width);
        let picture = match self.state.picture(page, width_px) {
            Picture::Ready(picture) => Some(self.fitted(&picture, width_px)),
            Picture::Drawing | Picture::Failed => None,
        };
        let thumb = div()
            .id(("thumb", page))
            .debug_selector(|| format!("thumb-{page}"))
            .w(row.width)
            .h(row.height)
            .border_1()
            .border_color(cx.theme().border)
            .overflow_hidden()
            .cursor_pointer()
            .on_click(cx.listener(move |preview, _, _, cx| preview.go_to_page(page, cx)))
            .children(picture);
        Some(thumb.into_any_element())
    }
}
