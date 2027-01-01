//! Following the disk: the folder watcher wakes this, it asks the [`Follower`] what to do,
//! and the library does it. It lives here because only the root knows if the chat is busy.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use async_channel::Receiver;
use gpui_kit::{AppContext as _, Context, Task};

use crate::follow::Step;
use crate::footer::{Cause, FooterMessage};
use crate::indexer::{DiskCheck, FilesToLabel, check_disk};
use crate::library::folders_failure;
use crate::settings::ModelChoice;
use crate::user_actions::{failure, is_busy};
use crate::watch;
use crate::workspace::Workspace;

/// Wait after a change before looking, so a burst is one check; also the pace of retries.
const TICK: Duration = Duration::from_millis(300);

pub(super) fn not_watched(err: &anyhow::Error) -> FooterMessage {
    let what = "New files may not show up";
    failure(Cause::Watching, what, "restart the app", err)
}

impl Workspace {
    /// Runs for as long as the window is open. Asleep until the watcher says something changed.
    pub(super) fn follow_disk(changed: Receiver<()>, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            while changed.recv().await.is_ok() {
                let mut dirty = true;
                loop {
                    cx.background_executor().timer(TICK).await;
                    dirty |= changed.try_recv().is_ok();
                    let step = this.update(cx, |workspace, cx| workspace.follow_step(dirty, cx));
                    dirty = false;
                    match step {
                        Ok(Step::Idle) => break,
                        Ok(_) => {}
                        // The window was closed.
                        Err(_) => return,
                    }
                }
            }
        })
    }

    /// Watches the folders now in the settings, then checks them once: at start, after the
    /// folder list changes, and when the user comes back to the app (after sleep, or with
    /// a drive plugged in again).
    pub(super) fn watch_folders(&mut self, cx: &mut Context<Self>) {
        let library = self.library.read(cx);
        let folders = library.settings().folders.clone();
        if folders.is_empty() {
            self.watcher = None;
            // One that is still starting would watch a folder that was taken off the list.
            self._watch = Task::ready(());
            self.end_message(Cause::Watching, cx);
            // The last folder may have just been removed, with a question about its files.
            let _ = self.changed.try_send(());
            return;
        }
        let own_dirs = library.own_dirs();
        let changed = self.changed.clone();
        let work = cx.background_spawn(async move { watch::watch(&folders, own_dirs, changed) });
        self._watch = cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |workspace, cx| {
                match result {
                    Ok(watcher) => {
                        let old = workspace.watcher.replace(watcher);
                        workspace.end_message(Cause::Watching, cx);
                        // Stopping one waits for its thread, so not on the UI thread.
                        cx.background_spawn(async move { drop(old) }).detach();
                    }
                    Err(err) => workspace.show(not_watched(&err), cx),
                }
                // Whatever changed before the watcher was up.
                let _ = workspace.changed.try_send(());
            });
        });
    }

    fn follow_step(&mut self, dirty: bool, cx: &mut Context<Self>) -> Step {
        if dirty {
            self.follower.disk_changed();
        }
        let step = self.follower.step(Instant::now(), self.index_in_use(cx));
        if step == Step::Check {
            self.check_disk(cx);
        }
        step
    }

    /// Like `index_busy`, but says nothing: the user did not ask for this run.
    pub(super) fn index_in_use(&self, cx: &Context<Self>) -> bool {
        self.library.read(cx).is_busy() || self.panel.read(cx).is_busy()
    }

    pub(super) fn check_disk(&mut self, cx: &mut Context<Self>) {
        let library = self.library.read(cx);
        let Some(db) = library.db_path() else { return };
        let folders = library.settings().folders.clone();
        self.follower.check_started();
        let mut dropped = library.dropped().to_vec();
        let work = cx.background_spawn(async move {
            dropped.retain(|file| !file.exists());
            (check_disk(&db, &folders), dropped)
        });
        self._check = cx.spawn(async move |this, cx| {
            let (result, gone) = work.await;
            let _ = this.update(cx, |workspace, cx| {
                workspace
                    .library
                    .update(cx, |library, _| library.forget_dropped(&gone));
                workspace.disk_checked(result, cx)
            });
        });
    }

    pub(super) fn disk_checked(
        &mut self,
        result: anyhow::Result<DiskCheck>,
        cx: &mut Context<Self>,
    ) {
        let check = match result {
            Ok(check) => check,
            // The user started nothing, so this only looks again until the index is free.
            Err(err) if is_busy(&err) => {
                self.follower.check_ended();
                return self.follower.disk_changed();
            }
            Err(err) => {
                self.follower.check_failed();
                return self.show(folders_failure(&err), cx);
            }
        };
        self.follower.check_ended();
        self.agree_to_added_files(&check.unlabelled, cx);
        // A download from iCloud changes nothing in the index, so the preview looks again.
        self.preview
            .update(cx, |preview, cx| preview.look_again(cx));
        let now = Instant::now();
        if self.index_in_use(cx) {
            // Started during the check, so the answer may be out of date.
            self.follower.disk_changed();
        } else if !check.matches {
            self.follower.found_difference(now);
            self.library
                .update(cx, |library, cx| library.start_sync(cx));
        } else {
            self.end_message(Cause::FoldersRead, cx);
            if self.follower.may_decide(now) {
                self.label_batch(check.unlabelled, cx);
            }
        }
        self.label_after_onboarding(cx);
        cx.notify();
    }

    /// Labels the new files, or lets the footer ask first when there are many.
    fn label_batch(&mut self, unlabelled: HashSet<String>, cx: &mut Context<Self>) {
        // No AI chosen, or not agreed to sending yet: a file dropped in Finder must not open
        // the notice.
        if !self.may_send(cx) {
            return self.follower.drop_batch();
        }
        if let Some(files) = self.follower.take_batch(&unlabelled) {
            self.label_new_files(files, cx);
        }
    }

    pub(super) fn may_send(&self, cx: &Context<Self>) -> bool {
        let settings = self.library.read(cx).settings();
        let Some(model) = settings.chosen_model() else {
            return false;
        };
        // Offline, or with the model on this Mac, nothing leaves it: nothing to agree to.
        settings.provider_notice_acknowledged
            || model == ModelChoice::ThisMac
            || self.panel.read(cx).offline_note().is_some()
    }

    fn label_new_files(&mut self, files: HashSet<String>, cx: &mut Context<Self>) {
        let library = self.library.clone();
        self.classify_unlabelled(&library, FilesToLabel::Only(files), cx);
    }

    /// "Label" under the list.
    pub(super) fn accept_labelling(&mut self, cx: &mut Context<Self>) {
        // Says why and keeps the question.
        if self.index_busy(cx) {
            return;
        }
        let files = self.follower.accept();
        self.label_new_files(files, cx);
    }

    /// "Not now" under the list.
    pub(super) fn decline_labelling(&mut self, cx: &mut Context<Self>) {
        self.follower.decline();
        cx.notify();
    }
}
