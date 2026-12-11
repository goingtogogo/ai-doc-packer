//! Stateless parts of a reply: the cited files, the undo offer and the Plan card. Each is
//! built per frame from plain data and keeps nothing.

use aidm_core::verify::ItemStatus;
use gpui_kit::component::button::Button;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, h_flex, v_flex};
use gpui_kit::{App, IntoElement, ParentElement as _, RenderOnce, Styled as _, Window, div};

use crate::pipeline::FileLink;
use crate::plan_card::PlanCard;
use crate::ui::{ClickHandler, hint, notice_box};

/// The files an answer cites, each to open or show in Finder.
#[derive(IntoElement)]
pub struct FileLinks {
    pub links: Vec<FileLink>,
}

impl RenderOnce for FileLinks {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let mut column = v_flex().gap_1();
        for (ix, link) in self.links.into_iter().enumerate() {
            let open = link.path.clone();
            let reveal = link.path;
            column = column.child(
                h_flex()
                    .gap_2()
                    .text_sm()
                    .child(div().flex_1().truncate().child(link.name))
                    .child(
                        Button::new(("open-file", ix))
                            .label("Open")
                            .on_click(move |_, _, cx| cx.open_with_system(&open)),
                    )
                    .child(
                        Button::new(("reveal-file", ix))
                            .label("Show in Finder")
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
                "Undo the last apply? It removes the {} copies it made that are unchanged. \
                 Nothing is removed until you click.",
                self.files
            ))
            .child(
                h_flex().gap_2().child(
                    Button::new("confirm-undo")
                        .label("Undo apply")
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
        let mut list = v_flex()
            .gap_3()
            .p_3()
            .border_1()
            .border_color(theme.border)
            .rounded_md()
            .child(div().text_lg().child(format!("Plan: {}", card.pack.name)));
        if let Some(warning) = &card.warning {
            list = list.child(
                div()
                    .text_sm()
                    .text_color(theme.warning)
                    .child(format!("⚠ {warning}")),
            );
        }
        for item in &card.items {
            let status_color = match item.status {
                ItemStatus::Ok => theme.success,
                ItemStatus::Problem => theme.warning,
                ItemStatus::Missing => theme.danger,
            };
            let mut row = v_flex().gap_1().child(
                h_flex()
                    .gap_2()
                    .child(
                        div()
                            .w_16()
                            .text_color(status_color)
                            .child(item.status.as_str()),
                    )
                    .child(div().flex_1().child(item.label.clone())),
            );
            // A missing item is one line: its status and label say it all.
            if item.status != ItemStatus::Missing {
                let files = if item.files.is_empty() {
                    "no file".to_string()
                } else {
                    item.files.join(", ")
                };
                row = row.child(div().pl_16().text_sm().child(files));
            }
            if let Some(rationale) = &item.rationale {
                row = row.child(hint(rationale.clone(), cx).pl_16());
            }
            if let Some(reason) = &item.reason {
                row = row.child(
                    div()
                        .pl_16()
                        .text_sm()
                        .text_color(status_color)
                        .child(format!("⚠ {reason}")),
                );
            }
            list = list.child(row);
        }
        list.child(hint(copy_line(card.file_count()), cx))
    }
}

/// Says up front how many files Apply copies, so its report holds no surprise.
fn copy_line(count: usize) -> String {
    match count {
        0 => "Apply has no files to copy.".to_string(),
        1 => "Apply copies this 1 file and a README.txt checklist.".to_string(),
        n => format!("Apply copies these {n} files and a README.txt checklist."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_copy_line_counts_the_files() {
        assert_eq!(copy_line(0), "Apply has no files to copy.");
        assert!(copy_line(1).contains("this 1 file"));
        assert!(copy_line(4).contains("these 4 files"));
    }
}
