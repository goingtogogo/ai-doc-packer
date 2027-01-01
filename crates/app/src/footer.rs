//! What the footer says: one short message at a time, and the whole story on hover.

/// The longest texts that can be read at a glance, in characters.
pub const DONE_LIMIT: usize = 45;
#[cfg(test)]
pub const PROBLEM_LIMIT: usize = 80;

/// What a message is about. It stays until this is over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cause {
    /// The user asked for something while the app worked. Over once the app is free.
    Busy,
    /// A move, copy, rename, save or undo. Over once the user starts the next one.
    FileAction,
    /// Files are left somewhere the user may not expect. Kept until they quit, as nothing else
    /// tells them again.
    KeptFile,
    /// Files with no label. Over once every file has one, or a key is saved.
    Labelling,
    /// The chat's "Open" found no file. Over once it opens one, or the user asks again.
    NotOpened,
    /// Over with the next folder added or removed.
    FolderList,
    /// Over once a check or read of the folders works.
    FoldersRead,
    /// Items in the folders that can't be read. Over once all of them can.
    UnreadableItems,
    /// Over once the file list can be read.
    ListRead,
    /// Over once the folders are watched.
    Watching,
    /// Over once the settings are saved.
    Settings,
    /// Over only with a restart.
    DataFolder,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FooterMessage {
    pub cause: Cause,
    pub is_problem: bool,
    /// What the footer shows.
    pub short: String,
    /// What it shows on hover: names, reasons and what to do.
    pub full: String,
}

impl FooterMessage {
    pub fn done(cause: Cause, short: impl Into<String>, full: impl Into<String>) -> FooterMessage {
        FooterMessage {
            cause,
            is_problem: false,
            short: short.into(),
            full: full.into(),
        }
    }

    pub fn problem(
        cause: Cause,
        short: impl Into<String>,
        full: impl Into<String>,
    ) -> FooterMessage {
        FooterMessage {
            is_problem: true,
            ..FooterMessage::done(cause, short, full)
        }
    }

    /// The answer to a click that can't work until the app is free.
    pub fn busy(short: impl Into<String>, full: impl Into<String>) -> FooterMessage {
        FooterMessage::done(Cause::Busy, short, full)
    }

    fn is_success(&self) -> bool {
        !self.is_problem && self.cause != Cause::Busy
    }

    /// Several at once about one cause: the first one shows. All are on hover.
    pub fn join(messages: Vec<FooterMessage>) -> Option<FooterMessage> {
        let mut joined = messages.first()?.clone();
        let full: Vec<String> = messages.into_iter().map(|message| message.full).collect();
        joined.full = full.join("\n");
        Some(joined)
    }
}

/// `text`, or `shorter` if a long folder name makes `text` too long.
pub fn fit(text: String, shorter: impl Into<String>) -> String {
    if text.chars().count() <= DONE_LIMIT {
        text
    } else {
        shorter.into()
    }
}

/// One message for each cause, and the newest success. Only file actions and kept files can
/// have several problems: files dropped one after the other, and every kept file.
#[derive(Debug, Default)]
pub struct Footer {
    /// Oldest first.
    messages: Vec<FooterMessage>,
    /// About kept files from before the user's last action, oldest first. They show only when
    /// there is nothing else to say.
    seen_kept_files: Vec<FooterMessage>,
}

impl Footer {
    /// Anything new replaces the last success, and a problem the last one with its cause. A busy
    /// answer replaces nothing else, as it goes again by itself.
    pub fn add(&mut self, message: FooterMessage) {
        let may_have_several = matches!(message.cause, Cause::FileAction | Cause::KeptFile);
        self.messages.retain(|old| {
            let same_cause = old.cause == message.cause;
            if message.cause == Cause::Busy {
                !same_cause
            } else if old.is_success() {
                false
            } else if message.is_success() || may_have_several {
                *old != message
            } else {
                !same_cause
            }
        });
        self.seen_kept_files.retain(|old| *old != message);
        self.messages.push(message);
    }

    /// The user starts something new, so what was said about the last one of its kind is over.
    pub fn start(&mut self, cause: Cause) {
        self.end(cause);
        for message in std::mem::take(&mut self.messages) {
            if message.cause == Cause::KeptFile {
                self.seen_kept_files.push(message);
            } else if !message.is_success() {
                self.messages.push(message);
            }
        }
    }

    /// This is over. False if there was no message about it.
    pub fn end(&mut self, cause: Cause) -> bool {
        let before = self.messages.len();
        self.messages.retain(|message| message.cause != cause);
        self.messages.len() < before
    }

    /// The user ran into this problem again: it shows as the newest one.
    pub fn show_again(&mut self, cause: Cause) {
        if let Some(at) = self.messages.iter().position(|old| old.cause == cause) {
            let message = self.messages.remove(at);
            self.messages.push(message);
        }
    }

    /// A click is waiting for an answer that the app is busy.
    pub fn is_busy(&self) -> bool {
        self.has(Cause::Busy)
    }

    pub fn has(&self, cause: Cause) -> bool {
        self.messages.iter().any(|message| message.cause == cause)
    }

    /// The answer to a click that came too early, else the newest problem, else the newest
    /// success, else where the last kept file is.
    pub fn text(&self) -> &str {
        let newest = |shows: fn(&FooterMessage) -> bool| {
            let mut messages = self.messages.iter().rev();
            messages.find(|message| shows(message))
        };
        newest(|message| message.cause == Cause::Busy)
            .or_else(|| newest(|message| message.is_problem))
            .or_else(|| newest(FooterMessage::is_success))
            .or(self.seen_kept_files.last())
            .map_or("", |message| &message.short)
    }

    /// All there is to tell. The way to a kept file comes early, as a very long text may not
    /// fit on the screen.
    pub fn hover(&self) -> String {
        let mut messages: Vec<&FooterMessage> = self.messages.iter().rev().collect();
        messages.extend(self.seen_kept_files.iter().rev());
        // A stable sort, so each group stays newest first.
        messages.sort_by_key(|message| match message.cause {
            Cause::Busy => 0,
            Cause::KeptFile => 1,
            _ if message.is_problem => 2,
            _ => 3,
        });
        let full: Vec<&str> = messages.iter().map(|message| &*message.full).collect();
        full.join("\n")
    }
}

/// Fails if the footer could not show `message` at a glance.
#[cfg(test)]
pub fn assert_short(message: &FooterMessage) {
    let limit = if message.is_problem {
        PROBLEM_LIMIT
    } else {
        DONE_LIMIT
    };
    let short = &message.short;
    let length = short.chars().count();
    assert!(length <= limit, "{length} characters: {short}");
    assert!(!short.is_empty() && !message.full.is_empty());
    for bad in ["·", "…", "\n"] {
        assert!(!short.contains(bad), "{short}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn done(text: &str) -> FooterMessage {
        FooterMessage::done(Cause::FileAction, text, format!("{text} in full"))
    }

    fn problem(cause: Cause, text: &str) -> FooterMessage {
        FooterMessage::problem(cause, text, format!("{text} in full"))
    }

    #[test]
    fn a_later_success_never_hides_a_problem() {
        let mut footer = Footer::default();
        footer.add(problem(Cause::FileAction, "Not copied"));
        footer.add(done("Copied to visa"));
        assert_eq!(footer.text(), "Not copied");
        assert_eq!(footer.hover(), "Not copied in full\nCopied to visa in full");
    }

    #[test]
    fn a_problem_is_replaced_only_by_a_newer_one_with_its_cause() {
        let mut footer = Footer::default();
        footer.add(problem(Cause::Labelling, "3 not labelled"));
        footer.add(problem(Cause::Watching, "Not watched"));
        footer.add(problem(Cause::Labelling, "1 not labelled"));
        assert_eq!(footer.text(), "1 not labelled");
        assert_eq!(
            footer.hover(),
            "1 not labelled in full\nNot watched in full"
        );

        // Two drops, one after the other: both must be told.
        footer.add(problem(Cause::FileAction, "a not copied"));
        footer.add(problem(Cause::FileAction, "b not copied"));
        assert!(footer.hover().starts_with("b not copied in full\na not"));
    }

    #[test]
    fn a_new_start_ends_only_its_own_problems_and_the_last_success() {
        let mut footer = Footer::default();
        assert_eq!((footer.text(), footer.hover().as_str()), ("", ""));
        footer.add(problem(Cause::Watching, "Not watched"));
        footer.add(problem(Cause::FileAction, "Not moved"));
        footer.add(done("Copied to visa"));
        footer.start(Cause::FileAction);
        assert_eq!(footer.text(), "Not watched");
        assert_eq!(footer.hover(), "Not watched in full");

        assert!(footer.end(Cause::Watching));
        assert!(!footer.end(Cause::Watching));
        assert_eq!(footer.text(), "");
        footer.add(done("Copied to visa"));
        footer.add(done("Renamed"));
        assert_eq!(footer.hover(), "Renamed in full");
    }

    #[test]
    fn a_kept_file_shows_again_when_there_is_nothing_else_to_say() {
        let mut footer = Footer::default();
        let kept = problem(Cause::KeptFile, "Kept");
        footer.add(kept.clone());
        footer.start(Cause::FileAction);
        footer.add(done("Renamed"));
        assert_eq!(footer.text(), "Renamed");
        assert_eq!(footer.hover(), "Kept in full\nRenamed in full");
        footer.start(Cause::FileAction);
        assert_eq!(footer.text(), "Kept");
        footer.add(kept);
        assert_eq!(footer.hover(), "Kept in full", "told once");
    }

    #[test]
    fn the_way_to_a_kept_file_comes_before_other_problems() {
        let mut footer = Footer::default();
        footer.add(problem(Cause::KeptFile, "Kept"));
        footer.add(problem(Cause::FileAction, "Not copied"));
        assert_eq!(footer.text(), "Not copied");
        assert_eq!(footer.hover(), "Kept in full\nNot copied in full");
    }

    #[test]
    fn a_click_that_came_too_early_is_answered_and_the_problem_comes_back() {
        let mut footer = Footer::default();
        footer.add(problem(Cause::FileAction, "Not copied"));
        footer.add(FooterMessage::busy("Busy", "Busy in full"));
        assert_eq!(footer.text(), "Busy");
        assert_eq!(footer.hover(), "Busy in full\nNot copied in full");
        // Something else ends meanwhile: the click still has its answer.
        footer.add(done("Renamed"));
        assert!(footer.is_busy());
        assert_eq!(footer.text(), "Busy");
        assert!(footer.end(Cause::Busy));
        assert_eq!(footer.text(), "Not copied");

        footer.start(Cause::FileAction);
        footer.add(done("Moved to visa"));
        footer.add(FooterMessage::busy("Busy", "Busy in full"));
        footer.end(Cause::Busy);
        assert_eq!(footer.text(), "Moved to visa");
    }

    #[test]
    fn joined_messages_keep_every_full_text() {
        let joined = FooterMessage::join(vec![done("Added"), done("Skipped")]).unwrap();
        assert_eq!(joined.short, "Added");
        assert_eq!(joined.full, "Added in full\nSkipped in full");
        assert_eq!(FooterMessage::join(Vec::new()), None);
    }

    #[test]
    fn a_long_folder_name_is_left_out() {
        let copied = |folder: &str| fit(format!("Copied to {folder}"), "Copied");
        assert_eq!(copied("visa"), "Copied to visa");
        assert_eq!(copied(&"é".repeat(35)).chars().count(), 45);
        assert_eq!(copied(&"é".repeat(36)), "Copied");
    }
}
