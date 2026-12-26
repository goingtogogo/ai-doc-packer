//! The search box over the pages: ⌘F opens it, Enter and ⇧Enter go through the matches, Esc
//! closes it.

use doc_packer_core::preview::MAX_MATCHES;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, h_flex};
use gpui_kit::{
    App, Context, Div, Entity, Focusable as _, ParentElement as _, Styled as _, Window, div, point,
    px,
};

use super::state::{Content, is_pdf};
use super::texts::{Count, Texts};
use super::{Preview, offset};
use crate::theme::tokens;
use crate::ui::hint;

impl Preview {
    /// ⌘F. Only a PDF has text to look through.
    pub fn open_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let shown = self.state.shown();
        let can_search = shown.is_some_and(|shown| {
            is_pdf(&shown.details.path) && !matches!(shown.content, Content::Failed(_))
        });
        if !can_search {
            return;
        }
        if !self.state.texts().is_searching() {
            self.state.change_texts(Texts::open_search);
            self.search_input
                .update(cx, |input, cx| input.set_value("", window, cx));
        }
        self.search_input
            .update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    /// True if the search box was open. The page gets the keyboard if the box had it.
    pub fn close_search(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let typing = self.is_typing_search(window, cx);
        let was_open = self.state.texts().is_searching();
        if was_open {
            self.state.change_texts(Texts::close_search);
            if typing {
                self.focus.focus(window, cx);
            }
            cx.notify();
        }
        was_open
    }

    /// The box closes by itself when its file goes away or can't be shown any more.
    pub(super) fn take_keyboard_from_closed_search(&self, window: &mut Window, cx: &mut App) {
        let input = self.search_input.read(cx).focus_handle(cx);
        if input.is_focused(window) && !self.state.texts().is_searching() {
            self.focus.focus(window, cx);
        }
    }

    /// The search box or a form box has the keyboard, so the keys are for it.
    pub fn is_typing(&self, window: &Window, cx: &App) -> bool {
        self.is_typing_search(window, cx) || self.is_filling_in(window, cx)
    }

    fn is_typing_search(&self, window: &Window, cx: &App) -> bool {
        let input = self.search_input.read(cx);
        self.state.texts().is_searching() && input.focus_handle(cx).is_focused(window)
    }

    pub(super) fn on_search_event(
        &mut self,
        input: &Entity<InputState>,
        event: &InputEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Change => {
                let words = input.read(cx).value();
                let pages = self.pages.as_ref();
                let page = pages.map_or(0, |p| p.on_screen(offset(&self.scroll).1).start);
                self.state
                    .change_texts(|texts| texts.search_for(&words, page));
            }
            InputEvent::PressEnter { shift, .. } => {
                self.state.change_texts(|texts| texts.step(!shift));
                self.show_new_match();
            }
            _ => return,
        }
        cx.notify();
    }

    /// Scrolls to the current match if it is a new one.
    pub(super) fn show_new_match(&mut self) {
        let Some(pages) = &self.pages else { return };
        if let Some((page, area)) = self.state.match_to_show() {
            let area = area.turned(self.turns);
            let (x, y) = pages.reveal(page, area, offset(&self.scroll));
            self.scroll.set_offset(point(px(x), px(y)));
        }
    }

    pub(super) fn render_search_box(&self, cx: &mut Context<Self>) -> Option<Div> {
        let pages = self.state.sizes().map(|sizes| sizes.len());
        let count = match self.state.texts().count(pages)? {
            Count::NothingTyped => None,
            Count::Searching => Some("Searching…".to_string()),
            Count::NoMatches => Some("No matches".to_string()),
            Count::Matches(number, all) => Some(format!("{number} of {all}")),
            Count::FirstMatches(number) => {
                Some(format!("{number} of the first {MAX_MATCHES} matches"))
            }
        };
        let count = count.map(|count| hint(count, cx).flex_shrink_0());
        Some(
            h_flex()
                .flex_shrink_0()
                .gap_2()
                .px(px(tokens().layout.preview_padding))
                .py_2()
                .border_b_1()
                .border_color(cx.theme().border)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(Input::new(&self.search_input)),
                )
                .children(count),
        )
    }
}
