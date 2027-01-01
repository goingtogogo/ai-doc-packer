//! The conversation of one app session (spec §6): the markdown the panel shows, and the
//! history sent with each new question. Nothing is kept after quit.

use std::collections::HashMap;

use doc_packer_core::agent::tools::{
    CHANGE_PACK, CHECK_PACK, CLASSIFY_DOCUMENT, PROPOSE_PACK, READ_DOCUMENT, SEARCH_DOCUMENTS,
    UNDO_LAST_APPLY,
};
use doc_packer_core::agent::{ChatTurn, shown_text};

use crate::pipeline::{Event, Reply};

/// Shown in place of the agent's partial text when its run fails or is stopped.
pub const NO_REPLY_NOTE: &str = "*No answer.*\n\n";

/// The panel's text, kept so a failed run can take back what the agent had written: half
/// a plan reads like a plan.
#[derive(Debug, Default)]
pub struct Transcript {
    text: String,
    /// Where the agent's reply to the newest message starts, once it has started.
    reply_start: Option<usize>,
    /// The reply's step blocks, kept when its text is taken back.
    steps: String,
    /// The agent's words since its last step, as it wrote them, and where they start.
    answer: String,
    answer_start: usize,
    /// The agent's latest text that may be half an id or a date ("[d4", "2032-05"):
    /// shown once the next piece completes it, so `shown_text` sees it whole.
    held: String,
    /// File names by document id, for `shown_text`; the run sends them first.
    names: HashMap<String, String>,
}

impl Transcript {
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Adds the user's message. Returns the text added.
    pub fn user(&mut self, message: &str) -> String {
        let added = format!("**You:** {message}\n\n");
        self.text.push_str(&added);
        self.reply_start = None;
        added
    }

    /// Adds a note that is not the agent's (replay mode, the classify summary).
    pub fn note(&mut self, note: &str) -> String {
        self.text.push_str(note);
        note.to_string()
    }

    /// Adds what the run streamed. Returns the text added, if any. The agent's text is
    /// shown as `shown_text` writes it: file names for `[d3]` ids, dates like the file list.
    pub fn apply(&mut self, event: &Event) -> Option<String> {
        if matches!(event, Event::Text(_) | Event::Tool(_)) && self.reply_start.is_none() {
            self.reply_start = Some(self.text.len());
            self.steps.clear();
            self.start_answer();
        }
        let added = match event {
            Event::Text(text) => {
                self.answer.push_str(text);
                self.held.push_str(text);
                let rest = self.held.split_off(ready_len(&self.held));
                let ready = std::mem::replace(&mut self.held, rest);
                shown_text(&ready, &self.names)
            }
            Event::FileNames(names) => {
                self.names = names.clone();
                return None;
            }
            Event::Note(note) => self.release() + note,
            // A step block of its own (see `tool_step`), drawn apart from the agent's words.
            Event::Tool(name) => {
                let (kind, label) = tool_step(name);
                let step = format!("\n\n> [!{kind}]\n> {label}\n\n");
                self.steps.push_str(&step);
                let added = self.release() + &step;
                self.text.push_str(&added);
                self.start_answer();
                return Some(added);
            }
            Event::TakeBack => {
                self.take_back();
                return None;
            }
            Event::Status(_) | Event::Progress { .. } => return None,
        };
        self.text.push_str(&added);
        Some(added)
    }

    /// Ends the reply with a gap before the next message. `answer` is its checked text: it
    /// replaces what the model streamed if they differ.
    pub fn end_reply(&mut self, answer: &str) {
        if self.reply_start.is_none() {
            self.start_answer();
        }
        let released = self.release();
        self.text.push_str(&released);
        // Empty when the rules made the plan: then there is no other text to show.
        if !answer.trim().is_empty() && answer.trim() != self.answer.trim() {
            self.text.truncate(self.answer_start);
            self.text.push_str(&shown_text(answer, &self.names));
        }
        self.text.push_str("\n\n");
        self.reply_start = None;
    }

    fn start_answer(&mut self) {
        self.answer.clear();
        self.answer_start = self.text.len();
    }

    /// Hides the reply's text so far and keeps its steps: a corrected answer follows.
    fn take_back(&mut self) {
        if let Some(at) = self.reply_start {
            self.text.truncate(at);
            self.text.push_str(&self.steps);
            self.held.clear();
            self.start_answer();
        }
    }

    /// The held text, as shown: nothing more is coming to complete it.
    fn release(&mut self) -> String {
        shown_text(&std::mem::take(&mut self.held), &self.names)
    }

    /// For a run that ended with no reply: cuts the agent's text back and says so. False
    /// (and no change) if the agent had not started.
    pub fn end_without_reply(&mut self) -> bool {
        let Some(at) = self.reply_start.take() else {
            return false;
        };
        self.text.truncate(at);
        self.held.clear();
        self.text.push_str(NO_REPLY_NOTE);
        true
    }
}

/// How much of `text` can be shown now: all but the start of an id ("[d4, d") and the
/// digits, dashes and spaces at the end, which the next piece may turn into an id or a date.
fn ready_len(text: &str) -> usize {
    let id_chars = |c: char| c == 'd' || c == ',' || c.is_ascii_digit() || c.is_whitespace();
    let open = match text.rfind('[') {
        Some(at) if text[at + 1..].chars().all(id_chars) => at,
        _ => text.len(),
    };
    text[..open]
        .trim_end_matches(|c: char| c.is_ascii_digit() || c == '-' || c.is_whitespace())
        .len()
}

/// The kinds of step, each drawn with its own icon (`agent_panel::view::chat_markdown`).
pub const STEP_KINDS: [&str; 7] = [
    "search", "read", "classify", "check", "plan", "undo", "tool",
];

/// A tool call as the chat shows it: its kind of step and what it reads as.
pub fn tool_step(name: &str) -> (&'static str, String) {
    let (kind, label) = match name {
        SEARCH_DOCUMENTS => ("search", "Searching your documents"),
        READ_DOCUMENT => ("read", "Reading a document"),
        CLASSIFY_DOCUMENT => ("classify", "Classifying a document again"),
        CHECK_PACK => ("check", "Checking the pack's rules"),
        PROPOSE_PACK => ("plan", "Proposing a plan"),
        CHANGE_PACK => ("plan", "Changing the plan"),
        UNDO_LAST_APPLY => ("undo", "Proposing an undo"),
        other => return ("tool", format!("Using `{other}`")),
    };
    (kind, label.to_string())
}

/// The exchange as the next question's history. The plan itself goes with the question
/// (`RunInput::plan`), so only its being there is said, when the rules wrote no text.
pub fn history_turn(message: &str, reply: &Reply) -> ChatTurn {
    let text = reply.text.trim();
    let assistant = if text.is_empty() && reply.card.is_some() {
        "The plan is on your screen."
    } else {
        text
    };
    ChatTurn {
        user: message.to_string(),
        assistant: assistant.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plan_card::PlanCard;
    use doc_packer_core::packs::parse_pack;

    #[test]
    fn tool_calls_show_as_steps_between_the_text() {
        let mut transcript = Transcript::default();
        transcript.user("When does my passport expire?");
        transcript.apply(&Event::Tool(SEARCH_DOCUMENTS.to_string()));
        transcript.apply(&Event::Text("It expires on 2030-01-01.".to_string()));
        transcript.end_reply("It expires on 2030-01-01.");
        assert_eq!(
            transcript.text(),
            "**You:** When does my passport expire?\n\n\n\n> [!search]\n> Searching your documents\n\n\
             It expires on Jan 1, 2030.\n\n"
        );
        assert_eq!(
            tool_step("delete_all"),
            ("tool", "Using `delete_all`".to_string())
        );
        for name in [
            SEARCH_DOCUMENTS,
            READ_DOCUMENT,
            CLASSIFY_DOCUMENT,
            CHECK_PACK,
            PROPOSE_PACK,
            UNDO_LAST_APPLY,
        ] {
            assert!(STEP_KINDS.contains(&tool_step(name).0), "{name}");
        }
    }

    #[test]
    fn an_answer_names_files_for_ids_and_writes_dates_like_the_file_list_even_when_split() {
        let answer = "Your passport ([d42]) expires on 2032-05-31. The old one is in [d41], \
                      issued 2012-06-01.";
        let names = HashMap::from([
            ("d41".to_string(), "old-passport.pdf".to_string()),
            ("d42".to_string(), "passport.pdf".to_string()),
        ]);
        // Split everywhere, so ids and dates arrive in pieces as they stream.
        for size in 1..12 {
            let mut transcript = Transcript::default();
            assert_eq!(transcript.apply(&Event::FileNames(names.clone())), None);
            let mut shown = String::new();
            let chars: Vec<char> = answer.chars().collect();
            for piece in chars.chunks(size) {
                let text = piece.iter().collect();
                shown.push_str(&transcript.apply(&Event::Text(text)).unwrap());
            }
            transcript.end_reply(answer);
            assert!(transcript.text().starts_with(&shown));
            assert_eq!(
                transcript.text(),
                "Your passport (passport.pdf) expires on May 31, 2032. The old one is in \
                 old-passport.pdf, issued Jun 1, 2012.\n\n",
                "pieces of {size}"
            );
        }
    }

    #[test]
    fn a_bracket_that_starts_no_id_is_shown_at_once() {
        let mut transcript = Transcript::default();
        let shown = transcript.apply(&Event::Text("See [below".to_string()));
        assert_eq!(shown.as_deref(), Some("See [below"));
        let held = transcript.apply(&Event::Text("; it is [d".to_string()));
        assert_eq!(held.as_deref(), Some("; it is"));
    }

    #[test]
    fn a_corrected_answer_replaces_the_wrong_one_and_the_steps_stay() {
        let mut transcript = Transcript::default();
        transcript.user("When does my passport expire?");
        transcript.apply(&Event::Tool(SEARCH_DOCUMENTS.to_string()));
        transcript.apply(&Event::Text("It expires on 2026-01-01.".to_string()));
        transcript.apply(&Event::TakeBack);
        assert!(!transcript.text().contains("2026"), "{}", transcript.text());

        // Wrong again: the checked text is shown, not the streamed one.
        transcript.apply(&Event::Text("It expires on 2026-01-01.".to_string()));
        transcript.end_reply("Your documents say: expires 1 January 2030.");
        assert_eq!(
            transcript.text(),
            "**You:** When does my passport expire?\n\n\n\n> [!search]\n> Searching your documents\n\n\
             Your documents say: expires 1 January 2030.\n\n"
        );
    }

    #[test]
    fn a_failed_reply_is_taken_back_and_earlier_messages_stay() {
        let mut transcript = Transcript::default();
        transcript.user("first");
        transcript.apply(&Event::Text("An answer.".to_string()));
        transcript.end_reply("An answer.");
        transcript.user("second");
        transcript.apply(&Event::Note(
            "Classified 1 of 1 new documents.\n\n".to_string(),
        ));
        transcript.apply(&Event::Text("Half a pl".to_string()));

        assert!(transcript.end_without_reply());

        let shown = transcript.text();
        assert!(shown.contains("An answer."), "{shown}");
        assert!(!shown.contains("Half a pl"), "{shown}");
        assert!(shown.contains("Classified 1 of 1"), "{shown}");
        assert!(shown.ends_with(NO_REPLY_NOTE), "{shown}");
        // Nothing streamed since: nothing to take back.
        assert!(!transcript.end_without_reply());
    }

    fn card(pack_yaml: &str, warning: Option<&str>) -> PlanCard {
        PlanCard {
            plan_id: 1,
            pack: parse_pack(pack_yaml).unwrap(),
            as_of: "2026-12-10".parse().unwrap(),
            items: Vec::new(),
            warning: warning.map(str::to_string),
        }
    }

    #[test]
    fn the_history_says_that_a_plan_without_text_was_shown() {
        let yaml = "id: rental\nname: Rental\nrequirements:\n  - id: p\n    label: P\n    \
                    doc_types: [passport]\n    count: 1\n    rules: []\n";
        let turn = |text: &str| {
            let reply = Reply {
                text: text.to_string(),
                card: Some(card(yaml, None)),
                links: Vec::new(),
                undo: None,
                plan: None,
            };
            history_turn("Build my rental pack", &reply)
        };
        assert_eq!(turn("The pack is ready. ").user, "Build my rental pack");
        assert_eq!(turn("The pack is ready. ").assistant, "The pack is ready.");
        assert_eq!(turn("").assistant, "The plan is on your screen.");
    }
}
