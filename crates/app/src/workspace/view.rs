//! Drawing the window: the two sides, the status line and the model bar, and the
//! window-wide key actions.

use gpui_kit::component::button::Button;
use gpui_kit::component::{ActiveTheme as _, h_flex, v_flex};
use gpui_kit::{
    App, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _, Pixels, Render,
    RenderOnce, Styled as _, Window, div, px,
};

use crate::agent_panel::AgentPanel;
use crate::file_list::FileList;
use crate::keymap::{
    AddFolder, ApplyPlan, CloseSettings, FocusAgentInput, ToggleSettings, UndoApply,
};
use crate::library::Library;
use crate::workspace::{FileOp, Workspace};

/// The chat panel keeps one width, whatever it shows; the file list takes the rest.
const CHAT_WIDTH: Pixels = px(420.0);

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Time from `main` to the first frame being drawn (spec §6 budget 500 ms).
        if let Some(started) = self.started.take() {
            window.on_next_frame(move |_, _| {
                eprintln!("first frame after {} ms", started.elapsed().as_millis());
            });
        }

        let right = if self.settings_open {
            self.settings.clone().into_any_element()
        } else {
            self.panel.clone().into_any_element()
        };

        v_flex()
            .size_full()
            // On the root, so these work whether the list or a text box has focus.
            .on_action(cx.listener(|this, _: &FocusAgentInput, window, cx| {
                this.focus_agent_input(window, cx)
            }))
            .on_action(cx.listener(|this, _: &AddFolder, _, cx| this.add_folder(cx)))
            .on_action(
                cx.listener(|this, _: &ToggleSettings, window, cx| {
                    this.toggle_settings(window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &CloseSettings, window, cx| this.close_settings(window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &ApplyPlan, _, cx| this.request_file_op(FileOp::Apply, cx)),
            )
            .on_action(cx.listener(|this, _: &UndoApply, _, cx| {
                this.request_file_op(FileOp::Undo(None), cx)
            }))
            .child(
                h_flex()
                    .flex_1()
                    .w_full()
                    .min_h_0()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .child(self.file_list.clone())
                            .child(StatusLine {
                                library: self.library.clone(),
                                file_list: self.file_list.clone(),
                                panel: self.panel.clone(),
                            }),
                    )
                    .child(
                        div()
                            .w(CHAT_WIDTH)
                            .flex_shrink_0()
                            .h_full()
                            .overflow_hidden()
                            .child(right),
                    ),
            )
            .child(ModelBar {
                panel: self.panel.clone(),
            })
    }
}

/// The line under the list: progress and Cancel while indexing or classifying, otherwise
/// counts.
#[derive(IntoElement)]
struct StatusLine {
    library: Entity<Library>,
    file_list: Entity<FileList>,
    /// Holds the first-run notice a classify run may wait for.
    panel: Entity<AgentPanel>,
}

impl RenderOnce for StatusLine {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let line = h_flex().gap_2().px_2().py_1().text_sm();
        let library = self.library.read(cx);
        if let Some(job) = library.job() {
            // The run stops before its next file, which can take a moment on a large one.
            if job.stop_requested() {
                return line.child("Cancelling…");
            }
            let (walking, done, total) = job.progress();
            let text = if job.classifying {
                let waiting = self.panel.read(cx).notice_waiting();
                classify_progress_text(waiting, done, total)
            } else {
                progress_text(walking, done, total)
            };
            let library = self.library.clone();
            return line.child(div().flex_1().child(text)).child(
                Button::new("cancel-index")
                    .label("Cancel")
                    .on_click(move |_, _, cx| {
                        library.update(cx, |library, cx| library.cancel_index(cx))
                    }),
            );
        }

        let (matching, total) = self.file_list.read(cx).counts();
        line.child(div().child(count_text(matching, total)))
            .child(
                div()
                    .flex_1()
                    .truncate()
                    .child(library.status().to_string()),
            )
            .child(
                div()
                    .text_color(cx.theme().muted_foreground)
                    .child("⌘O add folder · / filter · ⌘↩ apply · ⌘Z undo · ⌘, settings"),
            )
    }
}

/// The bottom bar (spec §6): model in use, fallback indicator, session cost and the
/// last request's latency. Metadata only, never document text or names.
#[derive(IntoElement)]
struct ModelBar {
    panel: Entity<AgentPanel>,
}

impl RenderOnce for ModelBar {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let panel = self.panel.read(cx);
        let stats = panel.meter_stats();
        let mut text = crate::meter::status_text(&stats);
        if panel.is_offline() {
            text = format!("Offline (nothing sent or spent) · {text}");
        }
        let color = if stats.fallback {
            cx.theme().warning
        } else {
            cx.theme().muted_foreground
        };
        h_flex()
            .w_full()
            .px_2()
            .py_1()
            .text_sm()
            .border_t_1()
            .border_color(cx.theme().border)
            .text_color(color)
            .child(text)
    }
}

fn progress_text(walking: bool, done: usize, total: usize) -> String {
    if walking || total == 0 {
        format!("Indexing… looking for documents ({total} found)")
    } else {
        format!("Indexing… {done} of {total} files")
    }
}

fn classify_progress_text(waiting: bool, done: usize, total: usize) -> String {
    if waiting {
        "Waiting for your OK in the chat panel".to_string()
    } else if total == 0 {
        "Classifying… looking for new documents".to_string()
    } else {
        format!("Classifying… {done} of {total} documents")
    }
}

fn count_text(matching: usize, total: usize) -> String {
    if matching == total {
        format!("{total} files")
    } else {
        format!("{matching} of {total} files")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_says_files_found_until_the_walk_ends() {
        assert_eq!(
            progress_text(true, 0, 7),
            "Indexing… looking for documents (7 found)"
        );
        assert_eq!(
            progress_text(false, 0, 0),
            "Indexing… looking for documents (0 found)"
        );
        assert_eq!(progress_text(false, 3, 7), "Indexing… 3 of 7 files");
    }

    #[test]
    fn classify_progress_asks_for_the_notice_while_it_waits() {
        assert_eq!(
            classify_progress_text(true, 0, 5),
            "Waiting for your OK in the chat panel"
        );
    }

    #[test]
    fn classify_progress_counts_documents_once_it_knows_how_many() {
        assert_eq!(
            classify_progress_text(false, 0, 0),
            "Classifying… looking for new documents"
        );
        assert_eq!(
            classify_progress_text(false, 2, 5),
            "Classifying… 2 of 5 documents"
        );
    }

    #[test]
    fn counts_show_the_filter_only_when_it_hides_rows() {
        assert_eq!(count_text(12, 12), "12 files");
        assert_eq!(count_text(3, 12), "3 of 12 files");
    }
}
