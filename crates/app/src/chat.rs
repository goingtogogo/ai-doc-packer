//! The conversation of one app session (spec §6): the markdown the panel shows, and the
//! history sent with each new question. Nothing is kept after quit.

use aidm_core::agent::ChatTurn;
use aidm_core::agent::tools::{
    CHECK_PACK, CLASSIFY_DOCUMENT, PROPOSE_PACK, READ_DOCUMENT, SEARCH_DOCUMENTS, UNDO_LAST_APPLY,
};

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

    /// Adds what the run streamed. Returns the text added, if any.
    pub fn apply(&mut self, event: &Event) -> Option<String> {
        let added = match event {
            Event::Note(note) => note.clone(),
            Event::Text(text) => text.clone(),
            // A line of its own, so the steps read as a list between the agent's words.
            Event::Tool(name) => format!("\n\n› *{}*\n\n", tool_label(name)),
            Event::Status(_) | Event::Progress { .. } => return None,
        };
        if matches!(event, Event::Text(_) | Event::Tool(_)) && self.reply_start.is_none() {
            self.reply_start = Some(self.text.len());
        }
        self.text.push_str(&added);
        Some(added)
    }

    /// Ends the reply with a gap before the next message.
    pub fn end_reply(&mut self) {
        self.text.push_str("\n\n");
        self.reply_start = None;
    }

    /// For a run that ended with no reply: cuts the agent's text back and says so. False
    /// (and no change) if the agent had not started.
    pub fn end_without_reply(&mut self) -> bool {
        let Some(at) = self.reply_start.take() else {
            return false;
        };
        self.text.truncate(at);
        self.text.push_str(NO_REPLY_NOTE);
        true
    }
}

/// What a tool call reads as in the chat.
pub fn tool_label(name: &str) -> String {
    let label = match name {
        SEARCH_DOCUMENTS => "Searching your documents",
        READ_DOCUMENT => "Reading a document",
        CLASSIFY_DOCUMENT => "Classifying a document again",
        CHECK_PACK => "Checking the pack's rules",
        PROPOSE_PACK => "Proposing a plan",
        UNDO_LAST_APPLY => "Proposing an undo",
        other => return format!("Using `{other}`"),
    };
    label.to_string()
}

/// The exchange as the next question's history. A Plan card is named by its pack, so a
/// follow-up ("use the newer bank statement") can propose the same pack again.
pub fn history_turn(message: &str, reply: &Reply) -> ChatTurn {
    let mut assistant = reply.text.trim().to_string();
    if let Some(card) = &reply.card {
        let pack = &card.pack;
        let named = if pack.id == aidm_core::packs::CUSTOM_PACK_ID {
            let types: Vec<&str> = pack
                .requirements
                .iter()
                .flat_map(|req| req.doc_types.iter().map(|t| t.as_str()))
                .collect();
            format!("a custom pack with doc_types {}", types.join(", "))
        } else {
            format!("pack_id {}", pack.id)
        };
        let by = if card.warning.is_some() {
            "picked by the rules only"
        } else {
            "proposed"
        };
        assistant.push_str(&format!("\n\n(Plan card shown: {named}, {by}.)"));
    }
    ChatTurn {
        user: message.to_string(),
        assistant: assistant.trim().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plan_card::PlanCard;
    use aidm_core::packs::parse_pack;

    #[test]
    fn tool_calls_show_as_steps_between_the_text() {
        let mut transcript = Transcript::default();
        transcript.user("When does my passport expire?");
        transcript.apply(&Event::Tool(SEARCH_DOCUMENTS.to_string()));
        transcript.apply(&Event::Text("It expires on 2030-01-01.".to_string()));
        transcript.end_reply();
        assert_eq!(
            transcript.text(),
            "**You:** When does my passport expire?\n\n\n\n› *Searching your documents*\n\n\
             It expires on 2030-01-01.\n\n"
        );
        assert_eq!(tool_label("delete_all"), "Using `delete_all`");
    }

    #[test]
    fn a_failed_reply_is_taken_back_and_earlier_messages_stay() {
        let mut transcript = Transcript::default();
        transcript.user("first");
        transcript.apply(&Event::Text("An answer.".to_string()));
        transcript.end_reply();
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
    fn the_history_names_the_pack_of_a_plan_card() {
        let yaml = "id: rental\nname: Rental\nrequirements:\n  - id: p\n    label: P\n    \
                    doc_types: [passport]\n    count: 1\n    rules: []\n";
        let reply = Reply {
            text: "Here is your pack. ".to_string(),
            card: Some(card(yaml, None)),
            links: Vec::new(),
            undo: None,
        };
        let turn = history_turn("Build my rental pack", &reply);
        assert_eq!(turn.user, "Build my rental pack");
        assert_eq!(
            turn.assistant,
            "Here is your pack.\n\n(Plan card shown: pack_id rental, proposed.)"
        );

        let custom = yaml.replace("id: rental", "id: custom");
        let reply = Reply {
            text: String::new(),
            card: Some(card(&custom, Some("no plan"))),
            links: Vec::new(),
            undo: None,
        };
        assert_eq!(
            history_turn("a pack with my passport", &reply).assistant,
            "(Plan card shown: a custom pack with doc_types passport, picked by the rules only.)"
        );
    }
}
