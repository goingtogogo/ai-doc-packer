//! What the footer says: one short message at a time, and the whole story on hover.

/// The longest texts that can be read at a glance, in characters.
pub const DONE_LIMIT: usize = 45;
#[cfg(test)]
pub const PROBLEM_LIMIT: usize = 80;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Done,
    /// The app was busy when the user asked for something, so nothing was done.
    Wait,
    Problem,
    /// Files are left somewhere the user may not expect, and nothing else will tell them again.
    KeptFile,
    /// Files got no label. Over once the user saves a key.
    NotLabelled,
    /// Over once the settings are saved.
    SettingsNotSaved,
    /// The chat's "Open" found no file. Over once it opens one.
    NotOpened,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FooterMessage {
    /// What the footer shows.
    pub short: String,
    /// What it shows on hover: names, reasons and what to do.
    pub full: String,
    pub kind: Kind,
}

impl FooterMessage {
    pub fn new(kind: Kind, short: impl Into<String>, full: impl Into<String>) -> FooterMessage {
        FooterMessage {
            short: short.into(),
            full: full.into(),
            kind,
        }
    }

    pub fn done(short: impl Into<String>, full: impl Into<String>) -> FooterMessage {
        FooterMessage::new(Kind::Done, short, full)
    }

    pub fn problem(short: impl Into<String>, full: impl Into<String>) -> FooterMessage {
        FooterMessage::new(Kind::Problem, short, full)
    }

    pub fn is_problem(&self) -> bool {
        !matches!(self.kind, Kind::Done | Kind::Wait)
    }

    /// Several at once: the first one shows, or the first problem. All are on hover.
    pub fn join(messages: Vec<FooterMessage>) -> Option<FooterMessage> {
        let shown = messages.iter().find(|message| message.is_problem());
        let mut joined = shown.or(messages.first())?.clone();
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

/// What there is to tell since the user last did something.
#[derive(Debug, Default)]
pub struct Footer {
    /// Every problem, then the newest message if that is not one. Oldest first.
    messages: Vec<FooterMessage>,
    /// The full texts about kept files from before that. Only on hover.
    kept_files: Vec<String>,
}

impl Footer {
    pub fn add(&mut self, message: FooterMessage) {
        self.messages
            .retain(|old| old.is_problem() && *old != message);
        self.kept_files.retain(|old| *old != message.full);
        self.messages.push(message);
    }

    /// The user starts something new with their files, so what was said before is over. Where
    /// a kept file is stays on hover.
    pub fn clear(&mut self) {
        for message in self.messages.drain(..) {
            if message.kind == Kind::KeptFile {
                self.kept_files.push(message.full);
            }
        }
    }

    /// Drops the messages of this kind, which are over now. False if there are none.
    pub fn forget(&mut self, kind: Kind) -> bool {
        let before = self.messages.len();
        self.messages.retain(|message| message.kind != kind);
        self.messages.len() < before
    }

    /// The newest problem. A success shows only if there is none; the answer to a click that
    /// came too early shows at once, until the app is free again.
    pub fn text(&self) -> &str {
        self.shown_first().next().map_or("", |first| &first.short)
    }

    /// All there is to tell, the message that shows first.
    pub fn hover(&self) -> String {
        let now = self.shown_first().map(|message| message.full.as_str());
        let before = self.kept_files.iter().rev().map(String::as_str);
        now.chain(before).collect::<Vec<_>>().join("\n")
    }

    fn shown_first(&self) -> impl Iterator<Item = &FooterMessage> {
        let mut messages: Vec<&FooterMessage> = self.messages.iter().rev().collect();
        // A stable sort, so each group stays newest first.
        messages.sort_by_key(|message| match message.kind {
            Kind::Wait => 0,
            Kind::Done => 2,
            _ => 1,
        });
        messages.into_iter()
    }
}

/// Fails if the footer could not show `message` at a glance.
#[cfg(test)]
pub fn assert_short(message: &FooterMessage) {
    let limit = if message.is_problem() {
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
        FooterMessage::done(text, format!("{text} in full"))
    }

    fn problem(text: &str) -> FooterMessage {
        FooterMessage::problem(text, format!("{text} in full"))
    }

    #[test]
    fn a_later_success_never_hides_a_problem() {
        let mut footer = Footer::default();
        footer.add(problem("Not copied"));
        footer.add(done("Copied to visa"));
        assert_eq!(footer.text(), "Not copied");
        assert_eq!(footer.hover(), "Not copied in full\nCopied to visa in full");
    }

    #[test]
    fn the_newest_problem_shows_and_older_ones_stay_on_hover() {
        let mut footer = Footer::default();
        footer.add(problem("First"));
        footer.add(problem("Second"));
        assert_eq!(footer.text(), "Second");
        assert_eq!(footer.hover(), "Second in full\nFirst in full");

        // The same one again, as from a disk that still can't be read.
        footer.add(problem("First"));
        assert_eq!(footer.hover(), "First in full\nSecond in full");
    }

    #[test]
    fn a_new_success_replaces_the_old_one_and_a_new_start_clears_all() {
        let mut footer = Footer::default();
        assert_eq!((footer.text(), footer.hover().as_str()), ("", ""));
        footer.add(done("Copied to visa"));
        footer.add(done("Renamed"));
        assert_eq!(footer.text(), "Renamed");
        assert_eq!(footer.hover(), "Renamed in full");

        footer.add(problem("Not moved"));
        footer.clear();
        footer.add(done("Moved to visa"));
        assert_eq!(footer.text(), "Moved to visa");
        assert_eq!(footer.hover(), "Moved to visa in full");
    }

    #[test]
    fn where_a_kept_file_is_stays_on_hover_after_the_next_action() {
        let mut footer = Footer::default();
        let kept = FooterMessage::new(Kind::KeptFile, "Kept", "It is in /docs/.part");
        footer.add(kept.clone());
        footer.clear();
        footer.add(done("Renamed"));
        assert_eq!(footer.text(), "Renamed");
        assert_eq!(footer.hover(), "Renamed in full\nIt is in /docs/.part");
        footer.clear();
        assert_eq!(footer.hover(), "It is in /docs/.part");
        footer.add(kept);
        assert_eq!(footer.hover(), "It is in /docs/.part");
    }

    #[test]
    fn a_click_that_came_too_early_is_answered_and_the_problem_comes_back() {
        let mut footer = Footer::default();
        footer.add(problem("Not copied"));
        footer.add(FooterMessage::new(Kind::Wait, "Busy", "Busy in full"));
        assert_eq!(footer.text(), "Busy");
        assert_eq!(footer.hover(), "Busy in full\nNot copied in full");
        assert!(footer.forget(Kind::Wait));
        assert!(!footer.forget(Kind::Wait));
        assert_eq!(footer.text(), "Not copied");
    }

    #[test]
    fn joined_messages_show_the_problem_and_keep_every_full_text() {
        let joined = FooterMessage::join(vec![done("Added"), problem("Not read")]).unwrap();
        assert!(joined.is_problem());
        assert_eq!(joined.short, "Not read");
        assert_eq!(joined.full, "Added in full\nNot read in full");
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
