//! Drawing the column: the strip with the file's name and type, then the pages or a message,
//! then the bar.

use doc_packer_core::preview::PreviewError;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{
    ActiveTheme as _, ElementExt as _, IconName, Sizable as _, h_flex, v_flex,
};
use gpui_kit::{
    App, Context, Div, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    PinchEvent, Render, StatefulInteractiveElement as _, Styled as _, Window, div, px,
};

use super::pages::EDGE;
use super::state::{Content, Details};
use super::{Preview, PreviewEvent};
use crate::keymap::{CopyText, PREVIEW_BUTTONS_CONTEXT, PREVIEW_CONTEXT, PREVIEW_TYPING_CONTEXT};
use crate::theme::{color, tokens};
use crate::ui::hint;

const NOTHING_SELECTED: &str = "Select a file to preview it";
const LOCKED: &str = "This PDF needs a password";
const CANT_SHOW: &str = "Can't show this file";

/// Height over width of A4: the empty page before we know the real one.
const A4: f32 = 1.414;

impl Render for Preview {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Scrolling only draws the view again, so this is where new pages are noticed.
        self.scale = window.scale_factor();
        self.draw_what_is_on_screen(cx);
        self.take_keyboard_from_closed_search(window, cx);
        self.close_box_without_form(window, cx);

        let shown = self.state.shown();
        let content = shown.map(|shown| &shown.content);
        let inside = match (content, &self.pages) {
            (None, _) => message(NOTHING_SELECTED, cx).into_any_element(),
            (Some(Content::Failed(err)), _) => failed(*err, cx).into_any_element(),
            (Some(Content::Pages(_)), Some(pages)) => h_flex()
                .size_full()
                .children(
                    self.thumbs
                        .as_ref()
                        .map(|thumbs| self.render_thumbs(thumbs, cx)),
                )
                .child(self.render_pages(pages, cx))
                .into_any_element(),
            _ => self.empty_page(cx).into_any_element(),
        };
        let has_pages = matches!(content, Some(Content::Pages(_) | Content::Opening));
        let bar = has_pages.then(|| self.render_bar(cx));
        let search = self.render_search_box(cx);
        let form_bar = self.render_form_bar(cx);
        let typing = self.is_typing(window, cx);
        let view = cx.entity();
        let body = v_flex()
            .id("preview-body")
            .relative()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .on_pinch(
                cx.listener(|preview, event: &PinchEvent, _, cx| preview.pinched(event.delta, cx)),
            )
            // GPUI ignores a redraw asked for while it lays out, so this waits until after.
            .on_prepaint(move |bounds, window, cx| {
                window.defer(cx, move |_, cx| {
                    view.update(cx, |preview, cx| preview.measured(bounds.size, cx))
                })
            })
            .on_drag_move(cx.listener(Self::text_dragged))
            .child(inside);
        v_flex()
            .key_context(if typing {
                PREVIEW_TYPING_CONTEXT
            } else {
                PREVIEW_CONTEXT
            })
            .track_focus(&self.focus)
            .on_action(cx.listener(|preview, _: &CopyText, _, cx| preview.copy_text(cx)))
            .size_full()
            .bg(color(&tokens().colors.background))
            .border_1()
            .border_color(cx.theme().border)
            .rounded(cx.theme().radius_lg)
            .overflow_hidden()
            .child(strip(shown.map(|shown| &shown.details), self.expanded, cx))
            .children(search)
            .child(body)
            .children(form_bar)
            .children(bar)
    }
}

impl Preview {
    /// Shows until the file is open, where its first page will be.
    fn empty_page(&self, cx: &App) -> Div {
        let path = self.state.path();
        let width = path.map_or(0.0, |path| self.fit(path));
        let view = path.map_or(0.0, |path| self.view_size(path).width);
        let page = v_flex()
            .debug_selector(|| "empty-page".into())
            .flex_shrink_0()
            .w(px(width + 2.0 * EDGE))
            .h(px(width * A4 + 2.0 * EDGE))
            .border_1()
            .border_color(cx.theme().border)
            .children(self.rested.then(|| loading(cx)));
        let beside_thumbs = v_flex()
            .w(px(view))
            .items_center()
            .p(px(tokens().layout.preview_padding))
            .child(page);
        h_flex().justify_end().child(beside_thumbs)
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
        .on_click(cx.listener(|_, _, _, cx| cx.emit(PreviewEvent::Close)));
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

/// Words in the middle of the space.
fn message(text: &'static str, cx: &App) -> Div {
    v_flex()
        .flex_1()
        .items_center()
        .justify_center()
        .gap_3()
        .child(hint(text, cx))
}

pub fn loading(cx: &App) -> Div {
    message("Loading…", cx)
}

pub fn cant_show(cx: &mut Context<Preview>) -> Div {
    failed(PreviewError::CantShow, cx)
}

fn failed(err: PreviewError, cx: &mut Context<Preview>) -> Div {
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
}
