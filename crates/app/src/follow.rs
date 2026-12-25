//! Decides when to compare the folders with the index, and when new files may be labelled.
//! Plain data with the time passed in, so tests need no clock, disk or window.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use crate::indexer::FilesToLabel;

/// How long the folders must be quiet before new files are labelled.
pub const SETTLE: Duration = Duration::from_secs(2);

/// Up to this many new files are labelled without asking.
pub const LABEL_LIMIT: usize = 20;

/// What to do at one tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// Nothing left to do until the next change on disk.
    Idle,
    /// Something is left, but not now.
    Wait,
    /// Compare the folders with the index.
    Check,
}

/// Files are kept as content hashes: a moved file is not new, an edited one is.
#[derive(Debug, Default)]
pub struct Follower {
    /// The disk changed since the last check.
    dirty: bool,
    checking: bool,
    last_change: Option<Instant>,
    /// Found by the watcher, waiting for the folders to settle.
    new_files: HashSet<String>,
    /// More than [`LABEL_LIMIT`]: waiting for the user's yes.
    asked: HashSet<String>,
    /// The user said "Not now".
    declined: HashSet<String>,
    /// The user said yes, added their folder, or they were few enough: if a run is cancelled,
    /// a later one may still send them. Lost on quit, so what is left then is asked about.
    agreed: HashSet<String>,
}

impl Follower {
    pub fn disk_changed(&mut self) {
        self.dirty = true;
    }

    /// `busy`: something else uses the index, so this waits.
    pub fn step(&self, now: Instant, busy: bool) -> Step {
        if busy || self.checking {
            Step::Wait
        } else if self.dirty || self.batch_ready(now) {
            Step::Check
        } else if self.new_files.is_empty() {
            Step::Idle
        } else {
            Step::Wait
        }
    }

    pub fn check_started(&mut self) {
        self.dirty = false;
        self.checking = true;
    }

    pub fn check_ended(&mut self) {
        self.checking = false;
    }

    /// The check failed. Not tried again until the next change, or it would fail in a loop.
    /// An open question stays, and the limit still holds for the files dropped here.
    pub fn check_failed(&mut self) {
        self.checking = false;
        self.new_files.clear();
    }

    /// The check found a difference, so the wait starts again.
    pub fn found_difference(&mut self, now: Instant) {
        self.last_change = Some(now);
    }

    /// The index has caught up with the disk and found `new_files`.
    pub fn add_new_files(&mut self, new_files: HashSet<String>, now: Instant) {
        self.last_change = Some(now);
        self.new_files.extend(new_files);
    }

    /// True once there are new files and the disk has been quiet for [`SETTLE`].
    pub fn batch_ready(&self, now: Instant) -> bool {
        let settled = self
            .last_change
            .is_none_or(|at| now.duration_since(at) >= SETTLE);
        !self.dirty && settled && !self.new_files.is_empty()
    }

    /// The index matches the disk: may the unlabelled files be looked at now?
    pub fn may_decide(&self, now: Instant) -> bool {
        self.new_files.is_empty() || self.batch_ready(now)
    }

    /// Ends the batch. `unlabelled` is every indexed file with no label. Returns what to
    /// label now; the rest, if it needs a yes, is in [`Self::question`].
    pub fn take_batch(&mut self, unlabelled: &HashSet<String>) -> Option<HashSet<String>> {
        self.asked.retain(|hash| unlabelled.contains(hash));
        self.declined.retain(|hash| unlabelled.contains(hash));
        let mut batch = std::mem::take(&mut self.new_files);
        batch.retain(|hash| unlabelled.contains(hash) && !self.declined.contains(hash));

        // Left by an earlier session or a cancelled run: never sent from here, only asked about.
        let left_over: HashSet<String> = unlabelled
            .iter()
            .filter(|hash| {
                !batch.contains(*hash)
                    && !self.declined.contains(*hash)
                    && !self.agreed.contains(*hash)
            })
            .cloned()
            .collect();
        if left_over.len() > LABEL_LIMIT {
            self.asked.extend(left_over);
        }

        if batch.is_empty() {
            None
        } else if batch.len() > LABEL_LIMIT || !self.asked.is_empty() {
            self.asked.extend(batch);
            None
        } else {
            self.agreed.extend(batch.iter().cloned());
            Some(batch)
        }
    }

    /// Forgets the batch: it can't be sent now.
    pub fn drop_batch(&mut self) {
        self.new_files.clear();
    }

    /// The user added the folder these files are in.
    pub fn agree(&mut self, files: HashSet<String>) {
        self.agreed.extend(files);
    }

    /// How many files the footer asks about, if it asks.
    pub fn question(&self) -> Option<usize> {
        (!self.asked.is_empty()).then_some(self.asked.len())
    }

    /// The user said yes: these may be labelled.
    pub fn accept(&mut self) -> HashSet<String> {
        let files = std::mem::take(&mut self.asked);
        self.agree(files.clone());
        files
    }

    /// The user said "Not now".
    pub fn decline(&mut self) {
        self.declined.extend(self.asked.drain());
    }

    /// A chat message works without the declined files, so the question comes back with it.
    pub fn ask_declined_again(&mut self) {
        self.asked.extend(self.declined.drain());
    }

    /// What a run may send that is not itself a yes: a chat message, a folder added, a key saved.
    pub fn within_limit(&self) -> FilesToLabel {
        FilesToLabel::WithinLimit {
            held: self.asked.union(&self.declined).cloned().collect(),
            agreed: self.agreed.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hashes(range: std::ops::Range<usize>) -> HashSet<String> {
        range.map(|n| format!("hash-{n}")).collect()
    }

    /// One change on disk, checked and indexed, that brought `files`.
    fn change(follower: &mut Follower, files: HashSet<String>, now: Instant) {
        follower.disk_changed();
        assert_eq!(follower.step(now, false), Step::Check);
        follower.check_started();
        follower.check_ended();
        follower.found_difference(now);
        follower.add_new_files(files, now);
    }

    #[test]
    fn a_burst_becomes_one_batch_once_the_folders_are_quiet() {
        let start = Instant::now();
        let mut follower = Follower::default();
        assert_eq!(follower.step(start, false), Step::Idle);
        for n in 0..5 {
            let now = start + Duration::from_secs(n);
            change(&mut follower, hashes(n as usize..n as usize + 1), now);
            assert_eq!(follower.step(now, false), Step::Wait);
        }

        let last = start + Duration::from_secs(4);
        let almost = last + SETTLE - Duration::from_millis(1);
        assert_eq!(follower.step(almost, false), Step::Wait);
        assert_eq!(follower.step(last + SETTLE, false), Step::Check);
        assert_eq!(follower.take_batch(&hashes(0..5)), Some(hashes(0..5)));
        assert_eq!(follower.step(last + SETTLE, false), Step::Idle);
    }

    #[test]
    fn nothing_starts_while_the_index_is_in_use() {
        let now = Instant::now();
        let mut follower = Follower::default();
        follower.disk_changed();
        assert_eq!(follower.step(now, true), Step::Wait);
        assert_eq!(follower.step(now, false), Step::Check);
        follower.check_started();
        assert_eq!(follower.step(now, false), Step::Wait);
    }

    /// A question about `files`, dropped in as one batch.
    fn asked_about(files: HashSet<String>) -> Follower {
        let mut follower = Follower::default();
        follower.add_new_files(files.clone(), Instant::now());
        assert_eq!(follower.take_batch(&files), None);
        assert_eq!(follower.question(), Some(files.len()));
        follower
    }

    fn held(follower: &Follower) -> HashSet<String> {
        match follower.within_limit() {
            FilesToLabel::WithinLimit { held, .. } => held,
            FilesToLabel::Only(_) => panic!("expected WithinLimit"),
        }
    }

    #[test]
    fn the_limit_itself_is_labelled_and_one_more_asks() {
        let mut follower = Follower::default();
        let at_limit = hashes(0..LABEL_LIMIT);
        follower.add_new_files(at_limit.clone(), Instant::now());
        assert_eq!(follower.take_batch(&at_limit), Some(at_limit));
        assert_eq!(follower.question(), None);

        let above = hashes(0..LABEL_LIMIT + 1);
        let mut follower = asked_about(above.clone());
        assert_eq!(held(&follower), above);
        assert_eq!(follower.accept(), above);
        assert_eq!(follower.question(), None);
        // Cancelled halfway, what is left is still agreed to and not asked about again.
        assert_eq!(follower.take_batch(&above), None);
        assert_eq!(follower.question(), None);
    }

    #[test]
    fn a_chat_message_brings_a_declined_question_back() {
        let above = hashes(0..LABEL_LIMIT + 1);
        let mut follower = asked_about(above.clone());
        follower.decline();
        assert_eq!(follower.take_batch(&above), None);
        assert_eq!(follower.question(), None);
        assert_eq!(held(&follower), above);
        follower.ask_declined_again();
        assert_eq!(follower.question(), Some(LABEL_LIMIT + 1));
        assert_eq!(held(&follower), above);
    }

    #[test]
    fn a_second_large_batch_adds_to_the_open_question() {
        let mut follower = asked_about(hashes(0..300));
        follower.decline();
        change(&mut follower, hashes(300..325), Instant::now());
        // A message sent before the folders settle brings the declined ones back.
        follower.ask_declined_again();

        assert_eq!(follower.take_batch(&hashes(0..325)), None);
        assert_eq!(follower.question(), Some(325));
        assert_eq!(held(&follower), hashes(0..325));
    }

    #[test]
    fn a_few_files_join_an_open_question_and_deleted_ones_leave_it() {
        let mut follower = asked_about(hashes(0..30));
        change(&mut follower, hashes(30..35), Instant::now());
        // 25 of the first 30 were deleted: 10 are left, and they still need the yes.
        assert_eq!(follower.take_batch(&hashes(25..35)), None);
        assert_eq!(follower.question(), Some(10));
    }

    #[test]
    fn a_failed_check_or_an_index_run_that_never_ends_keeps_the_question() {
        let mut follower = asked_about(hashes(0..300));
        follower.disk_changed();
        follower.check_started();
        follower.check_failed();
        assert_eq!(follower.question(), Some(300));
        assert_eq!(follower.step(Instant::now(), false), Step::Idle);

        // A difference was found, then the index run was cancelled or failed: no new files come.
        follower.disk_changed();
        follower.check_started();
        follower.check_ended();
        follower.found_difference(Instant::now());
        assert_eq!(follower.question(), Some(300));
        assert_eq!(held(&follower), hashes(0..300));
    }

    #[test]
    fn after_a_restart_many_unlabelled_files_are_asked_about_and_a_few_are_not_sent() {
        let mut follower = Follower::default();
        assert_eq!(follower.take_batch(&hashes(0..LABEL_LIMIT)), None);
        assert_eq!(follower.question(), None);
        assert_eq!(follower.take_batch(&hashes(0..LABEL_LIMIT + 1)), None);
        assert_eq!(follower.question(), Some(LABEL_LIMIT + 1));
    }
}
