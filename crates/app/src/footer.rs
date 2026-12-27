//! What the footer says: one short message at a time, and the whole story on hover.

/// The longest texts that can be read at a glance, in characters.
pub const DONE_LIMIT: usize = 45;
#[cfg(test)]
pub const PROBLEM_LIMIT: usize = 80;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FooterMessage {
    /// What the footer shows.
    pub short: String,
    /// What it shows on hover: names, reasons and what to do.
    pub full: String,
    /// Something went wrong or was kept.
    pub is_problem: bool,
}

impl FooterMessage {
    pub fn done(short: impl Into<String>, full: impl Into<String>) -> FooterMessage {
        FooterMessage {
            short: short.into(),
            full: full.into(),
            is_problem: false,
        }
    }

    pub fn problem(short: impl Into<String>, full: impl Into<String>) -> FooterMessage {
        FooterMessage {
            is_problem: true,
            ..FooterMessage::done(short, full)
        }
    }

    /// Several at once: the first one shows, or the first problem. All are on hover.
    pub fn join(messages: Vec<FooterMessage>) -> Option<FooterMessage> {
        let shown = messages.iter().find(|message| message.is_problem);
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
}

impl Footer {
    pub fn add(&mut self, message: FooterMessage) {
        self.messages
            .retain(|old| old.is_problem && *old != message);
        self.messages.push(message);
    }

    /// The user starts something new, so what was said before is over.
    pub fn clear(&mut self) {
        self.messages.clear();
    }

    /// The newest problem; a success shows only if there is none.
    pub fn text(&self) -> &str {
        self.shown_first().next().map_or("", |first| &first.short)
    }

    /// All there is to tell, the message that shows first.
    pub fn hover(&self) -> String {
        let full: Vec<&str> = self.shown_first().map(|one| one.full.as_str()).collect();
        full.join("\n")
    }

    fn shown_first(&self) -> impl Iterator<Item = &FooterMessage> {
        let newest_first = || self.messages.iter().rev();
        let problems = newest_first().filter(|message| message.is_problem);
        problems.chain(newest_first().filter(|message| !message.is_problem))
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
    fn joined_messages_show_the_problem_and_keep_every_full_text() {
        let joined = FooterMessage::join(vec![done("Added"), problem("Not read")]).unwrap();
        assert!(joined.is_problem);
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
