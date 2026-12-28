//! Stateless parts of a reply: the cited files, the undo offer and the Plan card. Each is
//! built per frame from plain data and keeps nothing.

use doc_packer_core::verify::ItemStatus;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, h_flex, v_flex,
};
use gpui_kit::{
    App, Entity, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _, RenderOnce,
    StatefulInteractiveElement as _, Styled as _, Window, div,
};

use crate::agent_panel::{AgentPanel, PanelEvent};
use crate::file_kind::FileKind;
use crate::pipeline::FileLink;
use crate::plan_card::PlanCard;
use crate::theme::{color, tokens};
use crate::ui::{ClickHandler, hint, notice_box, wrapping_line};
use crate::user_actions::count_text;

/// The files an answer cites, each a small white card (like the file list's) to open in the
/// preview or show in Finder.
#[derive(IntoElement)]
pub struct FileLinks {
    pub links: Vec<FileLink>,
    pub panel: Entity<AgentPanel>,
}

impl RenderOnce for FileLinks {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let mut column = v_flex().gap_1p5();
        for (ix, link) in self.links.into_iter().enumerate() {
            let panel = self.panel.clone();
            let open = link.path.clone();
            let icon = FileKind::of(&link.path).icon();
            let reveal = link.path;
            column = column.child(
                h_flex()
                    .gap_2()
                    .pl_3()
                    .pr_1()
                    .py_1()
                    .bg(color(&tokens().colors.background))
                    .border_1()
                    .border_color(theme.border)
                    .rounded(theme.radius_lg)
                    .text_sm()
                    .child(
                        Icon::new(icon)
                            .size_4()
                            .flex_shrink_0()
                            .text_color(theme.foreground),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight(tokens().font.heading_weight))
                            .child(link.name),
                    )
                    .child(
                        Button::new(("open-file", ix))
                            .ghost()
                            .small()
                            .label("Open")
                            .on_click(move |_, _, cx| {
                                panel
                                    .update(cx, |_, cx| cx.emit(PanelEvent::OpenFile(open.clone())))
                            }),
                    )
                    .child(
                        Button::new(("reveal-file", ix))
                            .ghost()
                            .small()
                            .icon(IconName::FolderOpen)
                            .tooltip("Show in Finder")
                            .on_click(move |_, _, cx| cx.reveal_path(&reveal)),
                    ),
            );
        }
        column
    }
}

/// The agent proposed an undo: nothing is removed until the user clicks.
#[derive(IntoElement)]
pub struct UndoOffer {
    pub files: usize,
    pub busy: bool,
    pub on_confirm: ClickHandler,
}

impl RenderOnce for UndoOffer {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        notice_box(cx.theme().warning)
            .child(format!(
                "Undo the last apply or export? It removes what it made ({}), if unchanged. \
                 Nothing is removed until you click.",
                count_text(self.files)
            ))
            .child(
                h_flex().gap_2().child(
                    Button::new("confirm-undo")
                        .label("Undo it")
                        .disabled(self.busy)
                        .on_click(self.on_confirm),
                ),
            )
    }
}

/// The Plan card: per requirement its status, the files Apply copies, the model's reason
/// and a problem's reason.
#[derive(IntoElement)]
pub struct PlanCardView {
    pub card: PlanCard,
}

impl RenderOnce for PlanCardView {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let card = self.card;
        let theme = cx.theme();
        // A raised white surface, not a box: the one shadow in the panel.
        let mut list = v_flex()
            .gap_1p5()
            .p_4()
            .bg(theme.background)
            .rounded(theme.radius_lg)
            .shadow_sm()
            .child(
                div()
                    .font_weight(FontWeight(tokens().font.heading_weight))
                    .text_color(theme.foreground)
                    .child(card.pack.name.clone()),
            );
        if let Some(warning) = &card.warning {
            list = list.child(
                h_flex()
                    .gap_2()
                    .items_start()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child(Icon::new(IconName::Info).small().flex_shrink_0().mt_0p5())
                    .child(div().flex_1().min_w_0().child(warning.clone())),
            );
        }
        for (ix, item) in card.items.iter().enumerate() {
            let (icon, color) = match item.status {
                ItemStatus::Ok => (IconName::CircleCheck, theme.success),
                ItemStatus::Problem => (IconName::TriangleAlert, theme.warning),
                ItemStatus::Missing => (IconName::CircleX, theme.danger),
                ItemStatus::NotChecked => (IconName::File, theme.muted_foreground),
            };
            // A file nothing checked is named by its label.
            let detail = match item.status {
                ItemStatus::NotChecked => div().flex_shrink_0().child("not checked"),
                _ => div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(item.files.join(", ")),
            };
            let mut line = h_flex()
                .id(("plan-item", ix))
                .gap_2()
                .child(Icon::new(icon).small().text_color(color).flex_shrink_0())
                .child(div().min_w_0().child(item.label.clone()))
                .child(detail.text_sm().text_color(theme.muted_foreground));
            // The model's reason is on hover: worth having, too long to show for every row.
            if let Some(rationale) = item.rationale.clone() {
                line = line
                    .tooltip(move |window, cx| Tooltip::new(rationale.clone()).build(window, cx));
            }
            list = list.child(line);
            if let Some(reason) = &item.reason {
                list = list.child(
                    wrapping_line(reason.clone(), theme.muted_foreground)
                        .pl_6()
                        .text_sm(),
                );
            }
        }
        list.child(hint(copy_line(card.file_count()), cx))
    }
}

/// Says up front how many files Apply copies, so its report holds no surprise.
fn copy_line(count: usize) -> String {
    match count {
        0 => "Nothing to copy.".to_string(),
        1 => "Apply copies 1 file + a README checklist.".to_string(),
        n => format!("Apply copies {n} files + a README checklist."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_copy_line_counts_the_files() {
        assert_eq!(copy_line(0), "Nothing to copy.");
        assert!(copy_line(1).contains("copies 1 file +"));
        assert!(copy_line(4).contains("copies 4 files +"));
    }
}
