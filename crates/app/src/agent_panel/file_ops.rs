//! Apply (⌘↩), Export as PDF and Undo (⌘Z) of the Plan card's files, each on a background
//! thread.

use std::path::PathBuf;

use gpui_kit::{AppContext as _, Context, PathPromptOptions};

use crate::agent_panel::{AgentPanel, Ending, FileNote, PanelEvent};
use crate::apply_flow::{
    ApplyOutcome, UndoOutcome, apply_saved_plan, export_saved_plan, undo_operation,
};
use crate::user_actions::error_text;

/// What to make of the Plan card's files in the folder the user picks.
#[derive(Clone, Copy)]
pub enum PlanOutput {
    /// Numbered copies and a README.
    Copies,
    OnePdf,
}

impl AgentPanel {
    /// Asks for a folder, then writes the Plan card's files into it on a background thread.
    /// The root has checked that no index run is going.
    pub fn save_plan(&mut self, output: PlanOutput, db_path: PathBuf, cx: &mut Context<Self>) {
        if self.running || self.file_busy {
            return self.show_notice("Please wait for the current step to finish.", cx);
        }
        let Some(card) = self.card() else {
            return self.show_notice("There is no pack yet. Please ask for one first.", cx);
        };
        let plan_id = card.plan_id;
        let pack = card.pack.clone();
        let prompt = match output {
            PlanOutput::Copies => "Copy here",
            PlanOutput::OnePdf => "Save PDF here",
        };
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(prompt.into()),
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
                .background_spawn(async move {
                    match output {
                        PlanOutput::Copies => apply_saved_plan(&db_path, plan_id, &pack, &target),
                        PlanOutput::OnePdf => export_saved_plan(&db_path, plan_id, &pack, &target),
                    }
                })
                .await;
            let _ = this.update(cx, |panel, cx| panel.applied(outcome, cx));
        });
        cx.notify();
    }

    fn applied(&mut self, outcome: ApplyOutcome, cx: &mut Context<Self>) {
        self.file_busy = false;
        // A part-way apply has an id too: Undo removes what it copied.
        self.operations.extend(outcome.operation_id);
        let note = FileNote {
            lines: outcome.lines,
            failed: outcome.failed,
        };
        self.show_file_note(note, cx);
    }

    /// As if an Apply or Export had just ended.
    #[cfg(test)]
    pub fn pretend_applied(&mut self, cx: &mut Context<Self>) {
        let outcome = ApplyOutcome {
            operation_id: None,
            lines: vec!["Copied 2 files".to_string()],
            failed: false,
        };
        self.applied(outcome, cx);
    }

    fn show_file_note(&mut self, note: FileNote, cx: &mut Context<Self>) {
        self.file_note = Some(note);
        self.scroll.scroll_to_bottom();
        cx.emit(PanelEvent::NeedsUser);
        cx.notify();
    }

    /// Removes the copies of apply `operation`, where they are unchanged: ⌘Z passes
    /// `None` for this session's last apply or export; a confirmed agent proposal passes its id.
    pub fn undo(&mut self, db_path: PathBuf, operation: Option<i64>, cx: &mut Context<Self>) {
        if self.running || self.file_busy {
            return self.show_notice("Please wait for the current step to finish.", cx);
        }
        let Some(operation_id) = operation.or(self.last_apply()) else {
            let note = FileNote {
                lines: vec!["Nothing to undo: no apply or export in this session.".to_string()],
                failed: false,
            };
            return self.show_file_note(note, cx);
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
        let note = match result {
            Ok(outcome) => {
                after_undo(&mut self.operations, operation_id, outcome.retry_possible);
                FileNote {
                    lines: outcome.lines,
                    failed: false,
                }
            }
            Err(err) => FileNote {
                lines: vec![format!("Undo failed: {}", error_text(&err))],
                failed: true,
            },
        };
        self.show_file_note(note, cx);
    }
}

/// The applies and exports ⌘Z still acts on after an undo of `undone`: that one stays while
/// some of its files may still go, also when the undo came from the chat.
fn after_undo(operations: &mut Vec<i64>, undone: i64, retry_possible: bool) {
    if !retry_possible {
        operations.retain(|id| *id != undone);
    } else if operations.is_empty() {
        operations.push(undone);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn undo_again_works_after_an_undo_from_the_chat() {
        let after = |mut operations: Vec<i64>, undone, retry_possible| {
            after_undo(&mut operations, undone, retry_possible);
            operations
        };
        assert_eq!(after(vec![], 4, true), [4]);
        assert_eq!(after(vec![4], 4, true), [4]);
        assert!(after(vec![4], 4, false).is_empty());
        // The other applies and exports of this session keep their place.
        assert_eq!(after(vec![7], 4, true), [7]);
        assert_eq!(after(vec![4, 7], 7, false), [4]);
    }
}
