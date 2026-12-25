//! Decides when to compare the folders with the index, and when new files may be labelled.
//! Plain data with the time passed in, so tests need no clock, disk or window.

use std::collections::HashSet;
use std::time::{Duration, Instant};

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
    /// `new_files` holds files from an open question: ask again, however few are left.
    must_ask: bool,
    /// The user said "Not now".
    declined: HashSet<String>,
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

    /// The check found a difference. The wait starts again, and an open question is taken
    /// back, to be asked with the right number.
    pub fn found_difference(&mut self, now: Instant) {
        self.last_change = Some(now);
        self.must_ask |= !self.asked.is_empty();
        self.new_files.extend(self.asked.drain());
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

    pub fn new_files(&self) -> &HashSet<String> {
        &self.new_files
    }

    /// Ends the batch. `unlabelled` is the part of it that still needs a label. Returns what
    /// to label now; above the limit that is nothing, and [`Self::question`] is set.
    pub fn take_batch(&mut self, unlabelled: HashSet<String>) -> Option<HashSet<String>> {
        let must_ask = self.must_ask || unlabelled.len() > LABEL_LIMIT;
        self.drop_batch();
        if unlabelled.is_empty() {
            None
        } else if must_ask {
            self.asked = unlabelled;
            None
        } else {
            Some(unlabelled)
        }
    }

    /// Forgets the batch: it can't be sent now. A chat message labels it later.
    pub fn drop_batch(&mut self) {
        self.new_files.clear();
        self.must_ask = false;
    }

    /// How many files the footer asks about, if it asks.
    pub fn question(&self) -> Option<usize> {
        (!self.asked.is_empty()).then_some(self.asked.len())
    }

    /// The user said yes: these may be labelled.
    pub fn accept(&mut self) -> HashSet<String> {
        std::mem::take(&mut self.asked)
    }

    /// The user said "Not now".
    pub fn decline(&mut self) {
        self.declined.extend(self.asked.drain());
    }

    /// A chat message works without the declined files, so the question comes back with it.
    pub fn ask_declined_again(&mut self) {
        self.asked.extend(self.declined.drain());
    }

    /// Files a chat message may not send. A few new files still settling may go: the user
    /// may be asking about the scan they just dropped in.
    pub fn held_from_chat(&self) -> HashSet<String> {
        let mut held: HashSet<String> = self.asked.union(&self.declined).cloned().collect();
        if self.must_ask || self.new_files.len() > LABEL_LIMIT {
            held.extend(self.new_files.iter().cloned());
        }
        held
    }

    /// Files no other automatic run may send: not decided yet, or declined.
    pub fn held(&self) -> HashSet<String> {
        let mut held = self.new_files.clone();
        held.extend(self.asked.iter().cloned());
        held.extend(self.declined.iter().cloned());
        held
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
        let batch = follower.new_files().clone();
        assert_eq!(follower.take_batch(batch), Some(hashes(0..5)));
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

    #[test]
    fn the_limit_itself_is_labelled_and_one_more_asks() {
        let mut follower = Follower::default();
        let at_limit = hashes(0..LABEL_LIMIT);
        assert_eq!(follower.take_batch(at_limit.clone()), Some(at_limit));
        assert_eq!(follower.question(), None);

        let above = hashes(0..LABEL_LIMIT + 1);
        assert_eq!(follower.take_batch(above.clone()), None);
        assert_eq!(follower.question(), Some(LABEL_LIMIT + 1));
        assert_eq!(follower.held(), above);
        assert_eq!(follower.accept(), above);
        assert_eq!(follower.question(), None);
    }

    #[test]
    fn declined_files_stay_held_back() {
        let mut follower = Follower::default();
        let above = hashes(0..LABEL_LIMIT + 1);
        follower.take_batch(above.clone());
        follower.decline();
        assert_eq!(follower.question(), None);
        assert_eq!(follower.held(), above);
        assert_eq!(follower.step(Instant::now(), false), Step::Idle);
    }

    #[test]
    fn a_chat_message_brings_a_declined_question_back() {
        let mut follower = Follower::default();
        let above = hashes(0..LABEL_LIMIT + 1);
        follower.take_batch(above.clone());
        assert_eq!(follower.held_from_chat(), above);
        follower.decline();
        assert_eq!(follower.held_from_chat(), above);
        follower.ask_declined_again();
        assert_eq!(follower.question(), Some(LABEL_LIMIT + 1));
        assert_eq!(follower.held_from_chat(), above);
    }

    #[test]
    fn a_chat_message_may_send_a_few_settling_files_but_not_many() {
        let mut follower = Follower::default();
        follower.add_new_files(hashes(0..1), Instant::now());
        assert!(follower.held_from_chat().is_empty());
        follower.add_new_files(hashes(1..LABEL_LIMIT + 1), Instant::now());
        assert_eq!(follower.held_from_chat().len(), LABEL_LIMIT + 1);
    }

    #[test]
    fn a_question_that_shrinks_below_the_limit_still_asks() {
        let mut follower = Follower::default();
        follower.take_batch(hashes(0..LABEL_LIMIT + 1));
        // Most of them were deleted before the user answered.
        follower.found_difference(Instant::now());
        assert_eq!(follower.held_from_chat().len(), LABEL_LIMIT + 1);
        assert_eq!(follower.take_batch(hashes(0..3)), None);
        assert_eq!(follower.question(), Some(3));

        follower.accept();
        assert_eq!(follower.take_batch(hashes(5..6)), Some(hashes(5..6)));
    }

    #[test]
    fn more_files_while_the_question_is_open_ask_again_with_all_of_them() {
        let now = Instant::now();
        let mut follower = Follower::default();
        follower.take_batch(hashes(0..30));
        change(&mut follower, hashes(30..35), now);
        assert_eq!(follower.question(), None);

        let batch = follower.new_files().clone();
        assert_eq!(follower.take_batch(batch), None);
        assert_eq!(follower.question(), Some(35));
    }
}
