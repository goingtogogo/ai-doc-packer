//! Clicking a file's type tag opens the list of document types; picking one saves it
//! (#156). Classify never replaces a type picked here.

use std::path::PathBuf;
use std::rc::Rc;

use doc_packer_core::types::DocType;
use gpui_kit::component::menu::{DropdownMenu, PopupMenu, PopupMenuItem};
use gpui_kit::component::{ActiveTheme as _, Selectable};
use gpui_kit::{
    App, Div, ElementId, InteractiveElement, Interactivity, IntoElement, RenderOnce, SharedString,
    Stateful, StyleRefinement, Styled, Window, prelude::FluentBuilder as _,
};

use crate::rows::type_label;

/// What picking a type from the menu does.
pub type PickHandler = Rc<dyn Fn(&DocType, &mut Window, &mut App)>;

/// What a tag needs to open its menu: its file, the type it shows now, and what to do on
/// a pick.
pub struct TagPick {
    pub file: PathBuf,
    pub current: DocType,
    pub on_pick: PickHandler,
}

impl TagPick {
    /// The menu keeps its state under this id. From the file, not the line: after a reload
    /// a line can hold another file, and an open menu must still act on its own.
    pub fn element_id(&self) -> ElementId {
        SharedString::from(format!("type-tag:{}", self.file.display())).into()
    }
}

/// The tag, made something a dropdown menu can open from. Give it `TagPick::element_id`.
#[derive(IntoElement)]
pub struct TagTrigger {
    base: Stateful<Div>,
    open: bool,
}

impl TagTrigger {
    pub fn new(base: Stateful<Div>) -> Self {
        TagTrigger { base, open: false }
    }
}

impl Selectable for TagTrigger {
    fn selected(mut self, selected: bool) -> Self {
        self.open = selected;
        self
    }

    fn is_selected(&self) -> bool {
        self.open
    }
}

impl Styled for TagTrigger {
    fn style(&mut self) -> &mut StyleRefinement {
        self.base.style()
    }
}

impl InteractiveElement for TagTrigger {
    fn interactivity(&mut self) -> &mut Interactivity {
        self.base.interactivity()
    }
}

impl DropdownMenu for TagTrigger {}

impl RenderOnce for TagTrigger {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let ring = cx.theme().ring;
        self.base
            .cursor_pointer()
            .when(self.open, |tag| tag.border_color(ring))
    }
}

/// Every known type, the current one ticked.
pub fn type_menu(mut menu: PopupMenu, pick: &TagPick) -> PopupMenu {
    for doc_type in DocType::ALL {
        let on_pick = pick.on_pick.clone();
        menu = menu.item(
            PopupMenuItem::new(type_label(doc_type))
                .checked(doc_type == pick.current)
                .on_click(move |_, window, cx| on_pick(&doc_type, window, cx)),
        );
    }
    menu
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pick(file: &str) -> TagPick {
        TagPick {
            file: file.into(),
            current: DocType::Passport,
            on_pick: Rc::new(|_, _, _| {}),
        }
    }

    #[test]
    fn the_menu_id_follows_the_file_not_the_line() {
        assert_eq!(pick("/d/a.pdf").element_id(), pick("/d/a.pdf").element_id());
        assert_ne!(pick("/d/a.pdf").element_id(), pick("/d/b.pdf").element_id());
    }
}
