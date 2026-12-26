//! The boxes of a form over the page's picture: text boxes, tick boxes and choices. What the
//! user fills in stays in memory until they save a filled copy (ADR 0010).

use std::path::PathBuf;
use std::sync::Arc;

use doc_packer_core::preview::{Area, BoxId, BoxKind, Value, shortened, text_length};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::{ActiveTheme as _, Sizable as _, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, AppContext as _, Context, Div, Entity, FocusHandle, Focusable as _,
    InteractiveElement as _, IntoElement as _, ParentElement as _, Pixels, SharedString, Size,
    Stateful, StatefulInteractiveElement as _, Styled as _, Subscription, Window, div, point, px,
    size,
};

use super::form::{BoxNow, Made, ToFill, Values};
use super::pages::Pages;
use super::{Preview, PreviewEvent, offset};
use crate::keymap::{FORM_BOX_CONTEXT, NextBox, PREVIEW_BUTTONS_CONTEXT, PreviousBox};
use crate::theme::{color, tokens};
use crate::ui::hint;

/// In the column, the footer and the print message. No full stop, as the footer stops there.
pub const TEXT_REFUSED: &str =
    "The text in the red box can't go into the PDF; change it or clear it";

/// A box can be a few points high on screen; the one being typed in is never smaller.
const SMALLEST_LINE: Size<f32> = size(140.0, 28.0);
const SMALLEST_TEXT: Size<f32> = size(200.0, 72.0);
/// 12 point letters on an A4 page, as a share of the page's width.
const LETTERS: f32 = 0.02;

/// The text box the user is in.
pub(super) struct OpenBox {
    id: BoxId,
    /// On its page, before the view is turned.
    area: Area,
    text: BoxText,
    _typed: Subscription,
}

enum BoxText {
    OneLine(Entity<InputState>),
    ManyLines(Entity<TextareaState>),
}

impl BoxText {
    fn value(&self, cx: &App) -> String {
        match self {
            BoxText::OneLine(input) => input.read(cx).value().to_string(),
            BoxText::ManyLines(input) => input.read(cx).value().to_string(),
        }
    }

    /// The caret stays where it is, or goes to the end of a shorter text.
    fn set_value(&self, value: String, window: &mut Window, cx: &mut App) {
        match self {
            BoxText::OneLine(input) => input.update(cx, |input, cx| {
                let at = value.floor_char_boundary(input.cursor());
                input.set_value(value, window, cx);
                input.set_selected_range(at..at, cx);
            }),
            BoxText::ManyLines(input) => input.update(cx, |input, cx| {
                let at = value.floor_char_boundary(input.cursor());
                input.set_value(value, window, cx);
                input.set_selected_range(at..at, cx);
            }),
        }
    }

    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match self {
            BoxText::OneLine(input) => input.read(cx).focus_handle(cx),
            BoxText::ManyLines(input) => input.read(cx).focus_handle(cx),
        }
    }

    /// Also while its right-click menu is open.
    fn has_keyboard(&self, window: &Window, cx: &App) -> bool {
        match self {
            BoxText::OneLine(input) => input.read(cx).has_selection_focus(window, cx),
            BoxText::ManyLines(input) => input.read(cx).has_selection_focus(window, cx),
        }
    }
}

impl Preview {
    pub fn has_unsaved_values(&self) -> bool {
        self.state.form().is_unsaved()
    }

    /// The form's path and what its filled copy is made from. The box the user is in closes.
    pub fn filled_copy(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<(PathBuf, ToFill)> {
        self.close_box(window, cx);
        let to_fill = self.state.to_fill()?;
        Some((to_fill.file.path.clone(), to_fill))
    }

    /// A copy on disk has these values.
    pub fn form_saved(&mut self, values: Arc<Values>, cx: &mut Context<Self>) {
        self.state.form_saved(values);
        self.file_may_have_changed(cx);
    }

    /// The column then says which box is not in the PDF.
    pub fn form_made(&mut self, values: &Arc<Values>, made: Made, cx: &mut Context<Self>) {
        self.state.form_made(values, made);
        cx.notify();
    }

    /// The text of a box is not in the PDF, so a copy must not be saved yet.
    pub fn has_refused_text(&self) -> bool {
        self.state.form().has_refused_text()
    }

    pub fn discard_form(&mut self, cx: &mut Context<Self>) {
        self.open_box = None;
        self.state.discard_form();
        self.file_may_have_changed(cx);
    }

    /// True if the user was in a text box. The page gets the keyboard if the box had it.
    pub fn close_box(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(open_box) = self.open_box.take() else {
            return false;
        };
        if open_box.text.has_keyboard(window, cx) {
            self.focus.focus(window, cx);
        }
        self.state.type_in(None);
        cx.notify();
        true
    }

    /// The box closes by itself when its form goes away or something else gets the keyboard.
    /// Asked on every draw, as GPUI doesn't tell when a click comes from another app.
    pub(super) fn close_box_left_alone(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open_box) = &self.open_box else {
            return;
        };
        let form_is_gone = self.state.form().typing_in() != Some(open_box.id);
        if form_is_gone || !open_box.text.has_keyboard(window, cx) {
            self.close_box(window, cx);
        }
    }

    /// A form box has the keyboard.
    pub fn is_filling_in(&self, window: &Window, cx: &App) -> bool {
        let open_box = self.open_box.as_ref();
        open_box.is_some_and(|open_box| open_box.text.has_keyboard(window, cx))
    }

    fn open_text_box(&mut self, id: BoxId, window: &mut Window, cx: &mut Context<Self>) {
        self.close_box(window, cx);
        let form = self.state.form();
        let Some(BoxNow {
            form_box, newer, ..
        }) = form.find(id)
        else {
            return;
        };
        let BoxKind::Text {
            value,
            many_lines,
            max_length,
        } = &form_box.kind
        else {
            return;
        };
        let value = match newer {
            Some(Value::Text(newer)) => newer,
            _ => value.clone(),
        };
        let max_length = max_length.unwrap_or(usize::MAX);
        let end = value.len();
        let (text, typed) = if *many_lines {
            let input = cx.new(|cx| {
                let mut input = TextareaState::new(window, cx).default_value(value);
                input.set_selected_range(end..end, cx);
                input
            });
            let typed = cx.subscribe_in(&input, window, move |preview, _, event, window, cx| {
                preview.typed_in_box(id, max_length, event, window, cx)
            });
            (BoxText::ManyLines(input), typed)
        } else {
            let input = cx.new(|cx| {
                let mut input = InputState::new(window, cx)
                    .default_value(value)
                    .validate(move |text, _| text_length(text) <= max_length);
                input.set_selected_range(end..end, cx);
                input
            });
            let typed = cx.subscribe_in(&input, window, move |preview, _, event, window, cx| {
                preview.typed_in_box(id, max_length, event, window, cx)
            });
            (BoxText::OneLine(input), typed)
        };
        text.focus_handle(cx).focus(window, cx);
        let area = form_box.area;
        self.open_box = Some(OpenBox {
            id,
            area,
            text,
            _typed: typed,
        });
        self.state.type_in(Some(id));
        cx.notify();
    }

    fn typed_in_box(
        &mut self,
        id: BoxId,
        max_length: usize,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(open_box) = self.open_box.as_ref().filter(|open_box| open_box.id == id) else {
            return;
        };
        match event {
            InputEvent::Change => {
                let typed = open_box.text.value(cx);
                // A box for one line refuses a letter too many by itself.
                let value = shortened(&can_be_filled_in(&typed), max_length);
                if value != typed {
                    open_box.text.set_value(value.clone(), window, cx);
                }
                self.state.fill_in(id, Value::Text(value));
                self.bring_open_box_into_view();
                cx.notify();
            }
            InputEvent::PressEnter { .. } if matches!(open_box.text, BoxText::OneLine(_)) => {
                self.close_box(window, cx);
            }
            _ => {}
        }
    }

    fn bring_open_box_into_view(&mut self) {
        if let (Some(open_box), Some(pages)) = (&self.open_box, &self.pages) {
            let area = open_box.area.turned(self.turns);
            let (x, y) = pages.reveal(open_box.id.page, area, offset(&self.scroll));
            self.scroll.set_offset(point(px(x), px(y)));
        }
    }

    /// Tab, or ⇧Tab for the one before. At the end the box stays open.
    fn go_to_text_box(&mut self, next: bool, window: &mut Window, cx: &mut Context<Self>) {
        let open_box = self.open_box.as_ref();
        let form = self.state.form();
        if let Some(id) = open_box.and_then(|open_box| form.text_box_beside(open_box.id, next)) {
            self.open_text_box(id, window, cx);
            self.bring_open_box_into_view();
        }
    }

    fn fill_in(&mut self, id: BoxId, value: Value, window: &mut Window, cx: &mut Context<Self>) {
        self.close_box(window, cx);
        self.focus.focus(window, cx);
        self.state.fill_in(id, value);
        cx.notify();
    }

    /// Adds the form's boxes to a page that is `page_size` large on screen.
    pub(super) fn with_boxes(
        &self,
        sheet: Stateful<Div>,
        page: usize,
        page_size: Size<Pixels>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let open_box = self.open_box.as_ref().map(|open_box| open_box.id);
        let boxes = self.state.form().boxes(page).into_iter();
        let boxes = boxes.filter(|now| Some(now.form_box.id) != open_box);
        let boxes: Vec<_> = boxes
            .map(|now| self.render_box(&now, page_size, cx))
            .collect();
        sheet.children(boxes)
    }

    /// The text box the user is in. It lies over all pages and not in its own, as GPUI takes the
    /// keyboard from a box it no longer draws, and pages out of view are not drawn.
    pub(super) fn render_open_box(&self, pages: &Pages, cx: &mut Context<Self>) -> Option<Div> {
        let open_box = self.open_box.as_ref()?;
        let (page, page_size) = pages.picture_place(open_box.id.page, offset(&self.scroll));
        let (left, top, box_size) = place_on(page_size, open_box.area.turned(self.turns));
        let smallest = match open_box.text {
            BoxText::OneLine(_) => SMALLEST_LINE,
            BoxText::ManyLines(_) => SMALLEST_TEXT,
        };
        let open_size = box_size.max(&smallest.map(px)).min(&page_size);
        let input = match &open_box.text {
            BoxText::OneLine(input) => Input::new(input)
                .small()
                .h(open_size.height)
                .into_any_element(),
            BoxText::ManyLines(input) => {
                Textarea::new(input).h(open_size.height).into_any_element()
            }
        };
        let id = open_box.id;
        let place = div()
            .key_context(FORM_BOX_CONTEXT)
            .on_action(cx.listener(|preview, _: &NextBox, window, cx| {
                preview.go_to_text_box(true, window, cx)
            }))
            .on_action(cx.listener(|preview, _: &PreviousBox, window, cx| {
                preview.go_to_text_box(false, window, cx)
            }))
            .debug_selector(|| format!("box-{}-{}", id.page, id.index))
            .absolute()
            .block_mouse_except_scroll()
            .left(page.x + left.min(page_size.width - open_size.width))
            .top(page.y + top.min(page_size.height - open_size.height))
            .w(open_size.width)
            .h(open_size.height)
            .child(input);
        Some(place)
    }

    fn render_box(
        &self,
        now: &BoxNow,
        page_size: Size<Pixels>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let BoxNow {
            form_box, newer, ..
        } = now;
        let id = form_box.id;
        let (left, top, box_size) = place_on(page_size, form_box.area.turned(self.turns));
        let place = div()
            .id(SharedString::from(format!("box-{}-{}", id.page, id.index)))
            .debug_selector(|| format!("box-{}-{}", id.page, id.index))
            .absolute()
            // A press here is not the start of a text selection.
            .block_mouse_except_scroll();
        let accent = color(&tokens().colors.accent);
        let place = place
            .left(left)
            .top(top)
            .w(box_size.width)
            .h(box_size.height)
            .bg(accent.opacity(0.08))
            .hover(|style| style.bg(accent.opacity(0.16)))
            .when(now.covers_page, |place| {
                let letters = (page_size.width * LETTERS).min(box_size.height * 0.7);
                let value = newer.as_ref();
                let value = value.map(|value| value_text(value, &form_box.kind));
                place
                    .bg(gpui_kit::white())
                    .text_color(gpui_kit::black())
                    .text_size(letters)
                    .line_height(letters * 1.2)
                    .overflow_hidden()
                    .children(value)
            })
            .when(now.refused, |place| {
                place.border_1().border_color(cx.theme().danger)
            });
        match &form_box.kind {
            BoxKind::Text { .. } => place.cursor_text().on_click(
                cx.listener(move |preview, _, window, cx| preview.open_text_box(id, window, cx)),
            ),
            BoxKind::Tick { on, can_untick } => {
                let on = matches!(newer, Some(Value::Tick(true)))
                    || (*on && !matches!(newer, Some(Value::Tick(false))));
                let can_untick = *can_untick;
                place
                    .cursor_pointer()
                    .on_click(cx.listener(move |preview, _, window, cx| {
                        if !on || can_untick {
                            preview.fill_in(id, Value::Tick(!on), window, cx);
                        }
                    }))
            }
            BoxKind::Choice { .. } => {
                let preview = cx.entity();
                let button = Button::new(SharedString::from(format!(
                    "choice-{}-{}",
                    id.page, id.index
                )))
                .ghost()
                .w(box_size.width)
                .h(box_size.height)
                .dropdown_menu(move |menu, _, cx| choice_menu(menu, id, &preview, cx));
                place.key_context(PREVIEW_BUTTONS_CONTEXT).child(button)
            }
        }
    }

    /// Shows once the user filled in something, until a copy holds it.
    pub(super) fn render_form_bar(&self, cx: &mut Context<Self>) -> Option<Div> {
        let why = if self.has_refused_text() {
            Some(TEXT_REFUSED)
        } else if self.state.went_back() {
            Some(
                "The app can't fill in that box, so it is as it was before. The rest of the form \
                 is kept.",
            )
        } else {
            None
        };
        let failed = why.map(|why| hint(why, cx).flex_1().min_w_0());
        let save = self.has_unsaved_values().then(|| {
            Button::new("save-filled")
                .small()
                .label("Save a filled copy")
                .on_click(cx.listener(|_, _, _, cx| cx.emit(PreviewEvent::SaveFilled)))
        });
        if failed.is_none() && save.is_none() {
            return None;
        }
        let bar = h_flex()
            .key_context(PREVIEW_BUTTONS_CONTEXT)
            .flex_shrink_0()
            .justify_end()
            .gap_2()
            .px(px(tokens().layout.preview_padding))
            .py_1()
            .border_t_1()
            .border_color(cx.theme().border);
        Some(bar.children(failed).children(save))
    }
}

/// Where a part of a page is on it, and how large.
fn place_on(page_size: Size<Pixels>, area: Area) -> (Pixels, Pixels, Size<Pixels>) {
    let across = |share: f64| page_size.width * share as f32;
    let down = |share: f64| page_size.height * share as f32;
    let box_size = size(across(area.width), down(area.height));
    (across(area.left), down(area.top), box_size)
}

/// PDFs can't hold most control characters, such as the page break in text copied from one.
fn can_be_filled_in(typed: &str) -> String {
    let typed = typed.trim_start_matches('\u{FEFF}').replace("\r\n", "\n");
    let is_bad = |letter: char| letter.is_control() && !matches!(letter, '\n' | '\t');
    typed.replace(is_bad, " ")
}

/// Every option of a choice, the current one ticked.
fn choice_menu(
    menu: PopupMenu,
    id: BoxId,
    preview: &Entity<Preview>,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let form = preview.read(cx).state.form();
    let Some(BoxNow {
        form_box, newer, ..
    }) = form.find(id)
    else {
        return menu;
    };
    let BoxKind::Choice { options, chosen } = &form_box.kind else {
        return menu;
    };
    let chosen = match newer {
        Some(Value::Choice(newer)) => Some(newer),
        _ => *chosen,
    };
    let items = options.iter().enumerate().map(|(ix, option)| {
        let preview = preview.clone();
        PopupMenuItem::new(option.clone())
            .checked(chosen == Some(ix))
            .on_click(move |_, window, cx| {
                preview.update(cx, |preview, cx| {
                    preview.fill_in(id, Value::Choice(ix), window, cx)
                })
            })
    });
    items.fold(menu.scrollable(true).max_h(px(300.0)), PopupMenu::item)
}

fn value_text(value: &Value, kind: &BoxKind) -> SharedString {
    match (value, kind) {
        (Value::Text(text), _) => text.clone().into(),
        (Value::Tick(true), _) => "✓".into(),
        (Value::Choice(chosen), BoxKind::Choice { options, .. }) => {
            options.get(*chosen).cloned().unwrap_or_default().into()
        }
        _ => "".into(),
    }
}

#[cfg(test)]
pub fn in_words(now: &BoxNow) -> String {
    let kind = &now.form_box.kind;
    if let Some(newer) = &now.newer {
        return value_text(newer, kind).to_string();
    }
    let value = match kind {
        BoxKind::Text { value, .. } => Value::Text(value.clone()),
        BoxKind::Tick { on, .. } => Value::Tick(*on),
        BoxKind::Choice { chosen, .. } => Value::Choice(chosen.unwrap_or(usize::MAX)),
    };
    value_text(&value, kind).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_is_cut_where_the_form_ends_it() {
        assert_eq!(shortened("abc", 5), "abc");
        assert_eq!(shortened("abcdef", 5), "abcde");
        assert_eq!(shortened("ab\u{1F600}c", 3), "ab");
        assert_eq!(shortened("ab\u{1F600}c", 4), "ab\u{1F600}");
    }

    #[test]
    fn letters_a_pdf_cannot_hold_become_spaces() {
        assert_eq!(can_be_filled_in("\u{FEFF}a\u{c}b\0"), "a b ");
        assert_eq!(can_be_filled_in("Ağa\tЛ\r\nc\n"), "Ağa\tЛ\nc\n");
    }
}
