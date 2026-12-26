//! What lies over a page's picture: the selected text, the search matches and the links.

use doc_packer_core::preview::{Area, Link, LinkTarget, Spot};
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::{
    AppContext as _, Bounds, ClickEvent, ClipboardItem, Context, Div, DragMoveEvent, Empty,
    InteractiveElement as _, IntoElement, MouseButton, MouseDownEvent, ParentElement as _, Pixels,
    Point, PromptButton, PromptLevel, Stateful, StatefulInteractiveElement as _, Styled as _,
    Window, canvas, div, fill, outline, point, relative, size,
};

use super::{Preview, offset};
use crate::theme::{color, tokens};

/// What a drag over a page carries.
pub(super) struct TextDrag;

impl Preview {
    /// Adds the marks, the links and the mouse to a page.
    pub(super) fn with_text(
        &self,
        sheet: Stateful<Div>,
        page: usize,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let links = self.state.texts().links(page);
        let links = links.iter().enumerate();
        let links = links.map(|(ix, link)| self.render_link(ix, link, cx));
        let links: Vec<_> = links.collect();
        sheet
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |preview, event, _, cx| preview.page_pressed(page, event, cx)),
            )
            .on_drag(TextDrag, |_, _, _, cx| cx.new(|_| Empty))
            .child(self.render_marks(page, cx))
            .children(links)
    }

    fn page_pressed(&mut self, page: usize, event: &MouseDownEvent, cx: &mut Context<Self>) {
        let Some(spot) = self.spot_under(page, event.position) else {
            return;
        };
        self.state.change_texts(|texts| {
            texts.press(page, spot);
            if event.click_count == 2 {
                texts.select_word();
            }
        });
        self.wait_for_rest(cx);
        cx.notify();
    }

    /// The mouse may be anywhere in the window; the selection stays on the page it started on.
    pub(super) fn text_dragged(
        &mut self,
        event: &DragMoveEvent<TextDrag>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let page = self.state.texts().start_page();
        let to = page.and_then(|page| self.spot_under(page, event.event.position));
        if let Some(to) = to {
            self.state.change_texts(|texts| texts.drag_to(to));
            // The file is kept open for the next step until the mouse rests.
            self.wait_for_rest(cx);
        }
    }

    /// The place on `page` nearest to a point of the window, on the page as it is upright.
    fn spot_under(&self, page: usize, at: Point<Pixels>) -> Option<Spot> {
        let at = at - self.pages_origin.get();
        let at = (f32::from(at.x), f32::from(at.y));
        let pages = self.pages.as_ref()?;
        let spot = pages.spot_at(page, at, offset(&self.scroll));
        Some(spot.turned(4 - self.turns))
    }

    /// ⌘C on the page.
    pub(super) fn copy_text(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = self.state.texts().selected_text() {
            cx.write_to_clipboard(ClipboardItem::new_string(text.to_string()));
        }
    }

    /// Painted in one go, as a page can have hundreds of matches.
    fn render_marks(&self, page: usize, cx: &Context<Self>) -> impl IntoElement + use<> {
        let marks = self.state.texts().marks(page);
        let turns = self.turns;
        let selected = color(&tokens().colors.accent).opacity(0.25);
        let found = cx.theme().warning;
        let paint = move |bounds: Bounds<Pixels>, _: (), window: &mut Window, _: &mut _| {
            let place = |area: &Area| place_in(bounds, area.turned(turns));
            for (ix, lines) in marks.matches.iter().enumerate() {
                for area in lines {
                    window.paint_quad(fill(place(area), found.opacity(0.35)));
                    if marks.current == Some(ix) {
                        window.paint_quad(outline(place(area), found, Default::default()));
                    }
                }
            }
            for area in &marks.selected {
                window.paint_quad(fill(place(area), selected));
            }
        };
        canvas(|_, _, _| (), paint).absolute().inset_0()
    }

    fn render_link(&self, ix: usize, link: &Link, cx: &mut Context<Self>) -> Stateful<Div> {
        let area = link.area.turned(self.turns);
        let address = address(&link.target);
        let target = link.target.clone();
        div()
            .id(("link", ix))
            .debug_selector(|| format!("link-{ix}"))
            .absolute()
            .left(relative(area.left as f32))
            .top(relative(area.top as f32))
            .w(relative(area.width as f32))
            .h(relative(area.height as f32))
            .cursor_pointer()
            .tooltip(move |window, cx| Tooltip::new(address.clone()).build(window, cx))
            .on_click(cx.listener(move |preview, _: &ClickEvent, window, cx| {
                preview.follow_link(&target, window, cx)
            }))
    }

    /// A page of this file opens at once. A web or email address leaves the app, so the user
    /// is asked first and sees all of it.
    fn follow_link(&mut self, target: &LinkTarget, window: &mut Window, cx: &mut Context<Self>) {
        let address = match target {
            LinkTarget::Page(page) => return self.go_to_page(*page, cx),
            LinkTarget::Address(address) => address.clone(),
        };
        let question = if address.to_lowercase().starts_with("mailto:") {
            "Open this email address in your mail app?"
        } else {
            "Open this link in your browser?"
        };
        let answers = [PromptButton::ok("Open"), PromptButton::cancel("Cancel")];
        let answer = window.prompt(PromptLevel::Info, question, Some(&address), &answers, cx);
        cx.spawn(async move |_, cx| {
            if answer.await == Ok(0) {
                cx.update(|cx| cx.open_url(&address));
            }
        })
        .detach();
    }
}

/// What a link shows under the pointer.
fn address(target: &LinkTarget) -> String {
    match target {
        LinkTarget::Page(page) => format!("Page {}", page + 1),
        LinkTarget::Address(address) => address.clone(),
    }
}

/// An area of the page as a box in the window.
fn place_in(page: Bounds<Pixels>, area: Area) -> Bounds<Pixels> {
    let (width, height) = (page.size.width, page.size.height);
    let corner = point(width * area.left as f32, height * area.top as f32);
    Bounds::new(
        page.origin + corner,
        size(width * area.width as f32, height * area.height as f32),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::px;

    #[test]
    fn a_link_shows_its_whole_address_or_its_page() {
        let web = "https://example.com/a?b=1#c".to_string();
        assert_eq!(address(&LinkTarget::Address(web.clone())), web);
        assert_eq!(address(&LinkTarget::Page(0)), "Page 1");
    }

    #[test]
    fn an_area_is_placed_inside_its_page() {
        let page = Bounds::new(point(px(10.0), px(20.0)), size(px(200.0), px(400.0)));
        let area = Area {
            left: 0.5,
            top: 0.25,
            width: 0.1,
            height: 0.05,
        };
        let placed = Bounds::new(point(px(110.0), px(120.0)), size(px(20.0), px(20.0)));
        assert_eq!(place_in(page, area), placed);
    }
}
