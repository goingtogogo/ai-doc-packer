//! A fake agent reply, cut into tokens, for the GPUI spike's streaming markdown panel.
//!
//! Kept free of GPUI types so it can be unit-tested without opening a window. There is no
//! network and no model: the "reply" is a fixed synthetic markdown text, played back one
//! token at a time so the panel behaves like it would under a real streamed response.

/// Synthetic reply. It mixes the markdown the real agent panel will need (heading, list,
/// bold, inline code, a code block, a table) so the spike exercises all of them while
/// streaming. No real names or documents.
pub const FAKE_REPLY: &str = "## Plan: UK visa pack

I found **6 of 8** required documents in your folders.

1. Passport — valid until `2031-04-30`
2. Bank statements — 3 of 6 months found
3. Payslips — missing *March*

| Item | Status |
|---|---|
| Passport | ok |
| Bank statements | partial |

```text
Visa pack/
  01_passport.pdf
  02_bank_statement_2026-09.pdf
```

Press ⌘↩ to apply the plan — files are copied, never moved.
";

/// Splits `text` into tokens shaped roughly like a model's output: each token is a run of
/// non-whitespace followed by the whitespace after it. Joining the tokens gives back `text`
/// exactly, so the streamed result matches what a single full update would show.
pub fn tokenize(text: &str) -> Vec<&str> {
    let mut tokens = Vec::new();
    let mut start = 0;
    let mut in_whitespace = false;
    // char_indices gives byte offsets on char boundaries, so slices never cut a
    // multi-byte character such as "—" or "⌘" in half.
    for (i, ch) in text.char_indices() {
        if ch.is_whitespace() {
            in_whitespace = true;
        } else if in_whitespace {
            // A word starts after whitespace: close the previous token here.
            tokens.push(&text[start..i]);
            start = i;
            in_whitespace = false;
        }
    }
    if start < text.len() {
        tokens.push(&text[start..]);
    }
    tokens
}

/// A queue of tokens handed out one by one, like a stream the UI pulls from.
/// More text can be queued while earlier text is still being handed out; it comes after it.
pub struct FakeStream {
    tokens: Vec<String>,
    next: usize,
}

impl FakeStream {
    pub fn new(text: &str) -> Self {
        Self {
            tokens: tokenize(text).into_iter().map(str::to_owned).collect(),
            next: 0,
        }
    }

    /// Queues `text` after everything not yet handed out. A reply sent while another is still
    /// streaming must not cut in: a half-sent code fence or table would swallow it.
    pub fn push_text(&mut self, text: &str) {
        self.tokens
            .extend(tokenize(text).into_iter().map(str::to_owned));
    }

    /// The next token, or `None` once everything queued has been sent.
    pub fn next_token(&mut self) -> Option<String> {
        let token = self.tokens.get(self.next)?.clone();
        self.next += 1;
        Some(token)
    }
}

/// Environment variable that makes every fake reply play several times in a row. At the
/// normal pace one reply streams for only ~2 s, too short for the owner's manual check to
/// scroll or send a prompt mid-stream. Repeating keeps the real per-token pace.
pub const REPEAT_ENV: &str = "AIDM_STREAM_REPEAT";

/// Cap on repeats, so a typo such as `5000` can't queue minutes of text.
const MAX_REPEAT: usize = 20;

/// How many times to play the fake reply, from the value of `REPEAT_ENV` if it is set.
/// Missing, unreadable or zero gives 1 (normal); large values are capped at `MAX_REPEAT`.
pub fn repeat_count(value: Option<&str>) -> usize {
    match value.and_then(|v| v.trim().parse::<usize>().ok()) {
        Some(n) if n >= 1 => n.min(MAX_REPEAT),
        _ => 1,
    }
}

/// The fake reply played `repeat` times back to back. Each copy ends with a newline and
/// closes its own code fence, so copies never run into each other's markdown blocks.
pub fn fake_reply(repeat: usize) -> String {
    FAKE_REPLY.repeat(repeat.max(1))
}

/// The text added to the panel when the user sends `prompt`: their message as a quote, then
/// the fake reply (`repeat` times). Returns `None` for a blank prompt so Enter on an empty
/// box does nothing.
pub fn reply_to(prompt: &str, repeat: usize) -> Option<String> {
    let prompt = prompt.trim();
    if prompt.is_empty() {
        return None;
    }
    // A blank line before and after keeps the quote a separate markdown block from what
    // came before and from the reply.
    Some(format!("\n\n> {prompt}\n\n{}", fake_reply(repeat)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_join_back_to_the_original() {
        assert_eq!(tokenize(FAKE_REPLY).concat(), FAKE_REPLY);
        let tricky = "  leading spaces\n\n\ttabs and trailing  ";
        assert_eq!(tokenize(tricky).concat(), tricky);
    }

    #[test]
    fn reply_is_split_into_many_non_empty_tokens() {
        let tokens = tokenize(FAKE_REPLY);
        assert!(tokens.len() > 20, "only {} tokens", tokens.len());
        assert!(tokens.iter().all(|t| !t.is_empty()));
    }

    #[test]
    fn each_token_is_a_word_then_its_whitespace() {
        assert_eq!(
            tokenize("Hello  world\nok"),
            vec!["Hello  ", "world\n", "ok"]
        );
    }

    #[test]
    fn multi_byte_characters_stay_whole() {
        let text = "Press ⌘↩ — done";
        let tokens = tokenize(text);
        assert_eq!(tokens, vec!["Press ", "⌘↩ ", "— ", "done"]);
    }

    #[test]
    fn empty_text_has_no_tokens() {
        assert!(tokenize("").is_empty());
    }

    #[test]
    fn stream_hands_out_every_token_then_stops() {
        let mut stream = FakeStream::new("a b c");
        let mut out = String::new();
        while let Some(token) = stream.next_token() {
            out.push_str(&token);
        }
        assert_eq!(out, "a b c");
        // Stays finished.
        assert_eq!(stream.next_token(), None);
    }

    #[test]
    fn text_pushed_mid_stream_comes_after_the_rest() {
        let first = "```text\ncode\n```\n";
        let mut stream = FakeStream::new(first);
        let mut out = stream.next_token().expect("first token");
        stream.push_text("x y");
        while let Some(token) = stream.next_token() {
            out.push_str(&token);
        }
        assert_eq!(out, format!("{first}x y"));
    }

    #[test]
    fn stream_restarts_after_running_dry() {
        let mut stream = FakeStream::new("a");
        assert_eq!(stream.next_token().as_deref(), Some("a"));
        assert_eq!(stream.next_token(), None);
        stream.push_text("b");
        assert_eq!(stream.next_token().as_deref(), Some("b"));
    }

    #[test]
    fn blank_prompt_gets_no_reply() {
        assert_eq!(reply_to("", 1), None);
        assert_eq!(reply_to("   \n", 3), None);
    }

    #[test]
    fn reply_quotes_the_prompt_then_answers() {
        let text = reply_to("  build my visa pack ", 1).expect("non-blank prompt");
        assert!(text.starts_with("\n\n> build my visa pack\n\n"));
        assert!(text.ends_with(FAKE_REPLY));
    }

    #[test]
    fn repeat_count_defaults_to_one_and_is_capped() {
        assert_eq!(repeat_count(None), 1);
        assert_eq!(repeat_count(Some("")), 1);
        assert_eq!(repeat_count(Some("abc")), 1);
        assert_eq!(repeat_count(Some("0")), 1);
        assert_eq!(repeat_count(Some("-3")), 1);
        assert_eq!(repeat_count(Some(" 5 ")), 5);
        assert_eq!(repeat_count(Some("5000")), MAX_REPEAT);
    }

    #[test]
    fn repeated_reply_is_whole_copies_back_to_back() {
        assert_eq!(fake_reply(1), FAKE_REPLY);
        assert_eq!(fake_reply(0), FAKE_REPLY);
        let three = fake_reply(3);
        assert_eq!(three, format!("{FAKE_REPLY}{FAKE_REPLY}{FAKE_REPLY}"));
        // Each copy closes its code fence, so the fence markers stay paired.
        assert_eq!(three.matches("```").count() % 2, 0);
        let reply = reply_to("hi", 3).expect("non-blank prompt");
        assert!(reply.ends_with(&three));
    }
}
