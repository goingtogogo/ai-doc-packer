//! Apply (⌘↩) and Undo (⌘Z) of the Plan card's files, each on a background thread.

use std::path::PathBuf;

use gpui_kit::{AppContext as _, Context, PathPromptOptions};

use crate::agent_panel::{AgentPanel, Ending, FileNote};
use crate::apply_flow::{ApplyOutcome, UndoOutcome, apply_saved_plan, undo_operation};
use crate::user_actions::error_text;

impl AgentPanel {
    /// ⌘↩: asks for a folder, then copies the Plan card's files into it on a background
    /// thread. The root has checked that no index run is going.
    pub fn apply(&mut self, db_path: PathBuf, cx: &mut Context<Self>) {
        if self.running || self.file_busy {
            return self.show_notice("Please wait for the current step to finish.", cx);
        }
        let Some(card) = self.card() else {
            return self.show_notice("Nothing to apply yet. Please ask for a pack first.", cx);
        };
        let plan_id = card.plan_id;
        let pack = card.pack.clone();
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Copy here".into()),
        });
        self.file_busy = true;
        self._file_op = cx.spawn(async move |this, cx| {
            let target = match chosen.await {
                Ok(Ok(Some(mut paths))) if !paths.is_empty() => paths.swap_remove(0),
                Ok(Err(err)) => {
                    let message = format!("Cannot open the folder dialog: {err:#}");
                    let _ = this.update(cx, |panel, cx| {
                        panel.file_busy = false;
                        panel.show_message(&message, cx);
                    });
                    return;
                }
                // The user closed the dialog: nothing to do.
                _ => {
                    let _ = this.update(cx, |panel, cx| {
                        panel.file_busy = false;
                        cx.notify();
                    });
                    return;
                }
            };
            let outcome = cx
                .background_spawn(
                    async move { apply_saved_plan(&db_path, plan_id, &pack, &target) },
                )
                .await;
            let _ = this.update(cx, |panel, cx| panel.applied(outcome, cx));
        });
        cx.notify();
    }

    fn applied(&mut self, outcome: ApplyOutcome, cx: &mut Context<Self>) {
        self.file_busy = false;
        // A part-way apply has an id too: Undo removes what it copied.
        if outcome.operation_id.is_some() {
            self.last_operation = outcome.operation_id;
        }
        self.file_note = Some(FileNote {
            lines: outcome.lines,
            failed: outcome.failed,
        });
        self.scroll.scroll_to_bottom();
        cx.notify();
    }

    /// Removes the copies of apply `operation`, where they are unchanged: ⌘Z passes
    /// `None` for this session's last apply; a confirmed agent proposal passes its id.
    pub fn undo(&mut self, db_path: PathBuf, operation: Option<i64>, cx: &mut Context<Self>) {
        if self.running || self.file_busy {
            return self.show_notice("Please wait for the current step to finish.", cx);
        }
        let Some(operation_id) = operation.or(self.last_operation) else {
            self.file_note = Some(FileNote {
                lines: vec!["Nothing to undo: no apply in this session.".to_string()],
                failed: false,
            });
            cx.notify();
            return;
        };
        // The offer is answered: it goes, whatever the undo finds. ⌘Z leaves it alone.
        if operation.is_some()
            && let Some(Ending::Replied(reply)) = &mut self.ending
        {
            reply.undo = None;
        }
        self.file_busy = true;
        let work = cx.background_spawn(async move { undo_operation(&db_path, operation_id) });
        self._file_op = cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |panel, cx| panel.undone(operation_id, result, cx));
        });
        cx.notify();
    }

    fn undone(
        &mut self,
        operation_id: i64,
        result: anyhow::Result<UndoOutcome>,
        cx: &mut Context<Self>,
    ) {
        self.file_busy = false;
        self.file_note = Some(match result {
            Ok(outcome) => {
                self.last_operation =
                    next_undo(self.last_operation, operation_id, outcome.retry_possible);
                FileNote {
                    lines: outcome.lines,
                    failed: false,
                }
            }
            Err(err) => FileNote {
                lines: vec![format!("Undo failed: {}", error_text(&err))],
                failed: true,
            },
        });
        self.scroll.scroll_to_bottom();
        cx.notify();
    }
}

/// The apply ⌘Z acts on after an undo of `undone`: the same one again if some of its files
/// may still go, also when the undo came from the chat.
fn next_undo(last: Option<i64>, undone: i64, retry_possible: bool) -> Option<i64> {
    if retry_possible {
        last.or(Some(undone))
    } else {
        last.filter(|last| *last != undone)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn undo_again_works_after_an_undo_from_the_chat() {
        assert_eq!(next_undo(None, 4, true), Some(4));
        assert_eq!(next_undo(Some(4), 4, true), Some(4));
        assert_eq!(next_undo(Some(4), 4, false), None);
        // An apply of this session keeps its place.
        assert_eq!(next_undo(Some(7), 4, true), Some(7));
        assert_eq!(next_undo(Some(7), 4, false), Some(7));
    }
}
