//! The boxes of a form over the page's picture: text boxes, tick boxes and choices. What the
//! user fills in stays in memory until they save a filled copy (ADR 0010).

use std::path::PathBuf;
use std::sync::Arc;

use doc_packer_core::preview::{BoxId, BoxKind, FormBox, Value};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::{ActiveTheme as _, Sizable as _, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Div, Entity, FocusHandle, Focusable as _,
    InteractiveElement as _, IntoElement as _, ParentElement as _, Pixels, SharedString, Size,
    Stateful, StatefulInteractiveElement as _, Styled as _, Subscription, Window, div, px, size,
};

use super::form::{ToFill, Values};
use super::{Preview, PreviewEvent};
use crate::keymap::PREVIEW_BUTTONS_CONTEXT;
use crate::theme::{color, tokens};
use crate::ui::hint;

/// A box can be a few points high on screen; the one being typed in is never smaller.
const SMALLEST_LINE: Size<f32> = size(140.0, 28.0);
const SMALLEST_TEXT: Size<f32> = size(200.0, 72.0);
/// 12 point letters on an A4 page, as a share of the page's width.
const LETTERS: f32 = 0.02;

/// The text box the user is in.
pub(super) struct OpenBox {
    id: BoxId,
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

    /// The copy made by this action has these values.
    pub fn form_saved(&mut self, values: Arc<Values>, operation: i64, cx: &mut Context<Self>) {
        self.state.form_saved(values, operation);
        self.file_may_have_changed(cx);
    }

    pub fn form_copy_removed(&mut self, operation: i64, cx: &mut Context<Self>) {
        self.state.form_copy_removed(operation);
        cx.notify();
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
    pub(super) fn is_filling_in(&self, window: &Window, cx: &App) -> bool {
        let open_box = self.open_box.as_ref();
        open_box.is_some_and(|open_box| open_box.text.has_keyboard(window, cx))
    }

    fn open_text_box(&mut self, id: BoxId, window: &mut Window, cx: &mut Context<Self>) {
        self.close_box(window, cx);
        let Some((form_box, newer)) = self.state.form().find(id) else {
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
            Some(Value::Text(newer)) => newer.clone(),
            _ => value.clone(),
        };
        let max_length = max_length.unwrap_or(usize::MAX);
        let (text, typed) = if *many_lines {
            let input = cx.new(|cx| TextareaState::new(window, cx).default_value(value));
            let typed = cx.subscribe_in(&input, window, move |preview, _, event, window, cx| {
                preview.typed_in_box(id, max_length, event, window, cx)
            });
            (BoxText::ManyLines(input), typed)
        } else {
            let input = cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(value)
                    .validate(move |text, _| length(text) <= max_length)
            });
            let typed = cx.subscribe_in(&input, window, move |preview, _, event, window, cx| {
                preview.typed_in_box(id, max_length, event, window, cx)
            });
            (BoxText::OneLine(input), typed)
        };
        text.focus_handle(cx).focus(window, cx);
        self.open_box = Some(OpenBox {
            id,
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
                let mut value = open_box.text.value(cx);
                // A box for one line refuses the letter by itself.
                if length(&value) > max_length
                    && let BoxText::ManyLines(input) = &open_box.text
                {
                    value = shortened(&value, max_length);
                    let value = value.clone();
                    input.update(cx, |input, cx| input.set_value(value, window, cx));
                }
                self.state.fill_in(id, Value::Text(value));
                cx.notify();
            }
            InputEvent::PressEnter { .. } if matches!(open_box.text, BoxText::OneLine(_)) => {
                self.close_box(window, cx);
            }
            _ => {}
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
        let boxes = self.state.form().boxes(page);
        let boxes = boxes.map(|(form_box, newer)| self.render_box(form_box, newer, page_size, cx));
        let boxes: Vec<_> = boxes.collect();
        sheet.children(boxes)
    }

    fn render_box(
        &self,
        form_box: &FormBox,
        newer: Option<&Value>,
        page_size: Size<Pixels>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let id = form_box.id;
        let area = form_box.area.turned(self.turns);
        let (left, top) = (
            page_size.width * area.left as f32,
            page_size.height * area.top as f32,
        );
        let box_size = size(
            page_size.width * area.width as f32,
            page_size.height * area.height as f32,
        );
        let place = div()
            .id(SharedString::from(format!("box-{}-{}", id.page, id.index)))
            .debug_selector(|| format!("box-{}-{}", id.page, id.index))
            .absolute()
            // A press here is not the start of a text selection.
            .block_mouse_except_scroll();
        if let Some(open_box) = self.open_box.as_ref().filter(|open_box| open_box.id == id) {
            let smallest = match open_box.text {
                BoxText::OneLine(_) => SMALLEST_LINE,
                BoxText::ManyLines(_) => SMALLEST_TEXT,
            };
            let open_size = box_size.max(&smallest.map(px)).min(&page_size);
            return place
                .left(left.min(page_size.width - open_size.width))
                .top(top.min(page_size.height - open_size.height))
                .w(open_size.width)
                .h(open_size.height)
                .child(render_open_box(&open_box.text, open_size));
        }
        let accent = color(&tokens().colors.accent);
        // The picture still has the old value, so the new one covers it for a moment.
        let covered = self.state.form().is_newer_than_page(id);
        let place = place
            .left(left)
            .top(top)
            .w(box_size.width)
            .h(box_size.height)
            .bg(accent.opacity(0.08))
            .hover(|style| style.bg(accent.opacity(0.16)))
            .when(covered, |place| {
                let letters = (page_size.width * LETTERS).min(box_size.height * 0.7);
                let value = newer.map(|value| value_text(value, &form_box.kind));
                place
                    .bg(gpui_kit::white())
                    .text_color(gpui_kit::black())
                    .text_size(letters)
                    .line_height(letters * 1.2)
                    .overflow_hidden()
                    .children(value)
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
        let failed = self.state.fill_failed().then(|| {
            hint(
                "The app can't fill in that box, so it is as it was before. Check the rest of the \
                 form before you save a copy.",
                cx,
            )
            .flex_1()
            .min_w_0()
        });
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

fn render_open_box(text: &BoxText, open_size: Size<Pixels>) -> AnyElement {
    match text {
        BoxText::OneLine(input) => Input::new(input)
            .small()
            .h(open_size.height)
            .into_any_element(),
        BoxText::ManyLines(input) => Textarea::new(input).h(open_size.height).into_any_element(),
    }
}

/// Every option of a choice, the current one ticked.
fn choice_menu(
    menu: PopupMenu,
    id: BoxId,
    preview: &Entity<Preview>,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let form = preview.read(cx).state.form();
    let Some((form_box, newer)) = form.find(id) else {
        return menu;
    };
    let BoxKind::Choice { options, chosen } = &form_box.kind else {
        return menu;
    };
    let chosen = match newer {
        Some(Value::Choice(newer)) => Some(*newer),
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
pub fn in_words((form_box, newer): (&FormBox, Option<&Value>)) -> String {
    let kind = &form_box.kind;
    if let Some(newer) = newer {
        return value_text(newer, kind).to_string();
    }
    let value = match kind {
        BoxKind::Text { value, .. } => Value::Text(value.clone()),
        BoxKind::Tick { on, .. } => Value::Tick(*on),
        BoxKind::Choice { chosen, .. } => Value::Choice(chosen.unwrap_or(usize::MAX)),
    };
    value_text(&value, kind).to_string()
}

/// As PDF counts a text's length: an emoji is two.
fn length(text: &str) -> usize {
    text.encode_utf16().count()
}

/// As much of the start of `text` as fits.
fn shortened(text: &str, max_length: usize) -> String {
    let mut left = max_length;
    let fits = |letter: &char| {
        let fits = letter.len_utf16() <= left;
        left -= if fits { letter.len_utf16() } else { left };
        fits
    };
    text.chars().take_while(fits).collect()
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
}
