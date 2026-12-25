//! Apply (⌘↩), Export as PDF and Undo (⌘Z) of the Plan card's files, each on a background
//! thread.

use std::path::PathBuf;

use gpui_kit::{AppContext as _, Context, PathPromptOptions};

use crate::agent_panel::{AgentPanel, Ending, FileNote};
use crate::apply_flow::{
    ApplyOutcome, UndoOutcome, apply_saved_plan, export_saved_plan, undo_operation,
};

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
        self.file_note = Some(FileNote {
            lines: outcome.lines,
            failed: outcome.failed,
        });
        self.scroll.scroll_to_bottom();
        cx.notify();
    }

    /// Removes the copies of apply `operation`, where they are unchanged: ⌘Z passes
    /// `None` for this session's last apply or export; a confirmed agent proposal passes its id.
    pub fn undo(&mut self, db_path: PathBuf, operation: Option<i64>, cx: &mut Context<Self>) {
        if self.running || self.file_busy {
            return self.show_notice("Please wait for the current step to finish.", cx);
        }
        let Some(operation_id) = operation.or(self.last_apply()) else {
            self.file_note = Some(FileNote {
                lines: vec!["Nothing to undo: no apply or export in this session.".to_string()],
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
                // Kept files that only failed to delete can be retried with Undo again;
                // the other kept files stay kept on every try.
                if !outcome.retry_possible {
                    self.operations.retain(|id| *id != operation_id);
                }
                FileNote {
                    lines: outcome.lines,
                    failed: false,
                }
            }
            Err(err) => FileNote {
                lines: vec![format!("Undo failed: {err:#}")],
                failed: true,
            },
        });
        self.scroll.scroll_to_bottom();
        cx.notify();
    }
}
