//! Fragment framing for canonical scrubbing. This recognizes lexical boundaries,
//! not credential types: LORE remains the single owner of secret matchers.
use std::{collections::VecDeque, io};

const MAX_UNIT: usize = 8192;
const MAX_CONTEXT: usize = 2 * MAX_UNIT;
const MAX_PUSH: usize = 65536;

/// A word this long is shown in parts. The last bytes wait for the next part, so
/// a credential that starts near the cut is still seen whole.
const HELD: usize = 512;
/// A blank line this far into an open span settles it. The length exceeds every
/// minimum LORE sets for a quoted value.
const PARAGRAPH: usize = 32;

#[derive(Default)]
pub struct StreamScrubber {
    pending: String,
    quote: Option<char>,
    escaped: bool,
    pem: bool,
    /// Length of `pending` right after the quote or key marker that is open.
    opened: usize,
    /// The open span is secret and was shown as redacted. Drop the rest of it.
    hidden: bool,
    whitespace: usize,
    context: VecDeque<String>,
    context_bytes: usize,
    clean_context: String,
    failed: bool,
}
impl StreamScrubber {
    fn refuse<T>(&mut self) -> io::Result<T> {
        self.failed = true;
        self.pending.clear();
        self.context.clear();
        self.clean_context.clear();
        Err(io::Error::other("stream scrubbing failed"))
    }
    /// Emits complete lexical units immediately, retaining at most one unfinished
    /// word, quoted span or PEM block. Calls the supplied canonical scrubber on a
    /// bounded recent window, never on the accumulated turn. Only a scrubber that
    /// fails, or an oversized `text`, is an error: no prose can end a session.
    pub fn push(
        &mut self,
        text: &str,
        mut scrub: impl FnMut(&str) -> io::Result<String>,
    ) -> io::Result<String> {
        if self.failed || text.len() > MAX_PUSH {
            return self.refuse();
        }
        let mut output = String::new();
        let mut units = Vec::new();
        for c in text.chars() {
            self.take(c, &mut units);
            let paragraph = (self.quote.is_some() || self.pem)
                && self.pending.len() >= self.opened + PARAGRAPH
                && self.pending.ends_with("\n\n");
            if !self.hidden && (paragraph || self.pending.len() > MAX_UNIT) {
                output.push_str(&self.emit(std::mem::take(&mut units), &mut scrub)?);
                output.push_str(&self.settle(false, &mut scrub)?);
            }
        }
        output.push_str(&self.emit(units, &mut scrub)?);
        Ok(output)
    }
    /// Flush only at a genuine turn end or after emitting a visible lexical
    /// separator. Provider content-block stops are not lexical boundaries.
    pub fn finish(
        &mut self,
        mut scrub: impl FnMut(&str) -> io::Result<String>,
    ) -> io::Result<String> {
        if self.failed {
            return self.refuse();
        }
        if self.hidden {
            self.pending.clear();
            self.close();
            return Ok(String::new());
        }
        self.settle(true, &mut scrub)
    }
    /// Scrub a complete text exactly as a stream of it would be shown. This also
    /// hides a secret behind a quote that never closes, which the canonical
    /// scrubber alone leaves in place.
    pub fn complete(
        mut text: &str,
        mut scrub: impl FnMut(&str) -> io::Result<String>,
    ) -> io::Result<String> {
        let mut stream = Self::default();
        let mut output = String::new();
        while !text.is_empty() {
            let mut end = text.len().min(MAX_PUSH);
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            output.push_str(&stream.push(&text[..end], &mut scrub)?);
            text = &text[end..];
        }
        output.push_str(&stream.finish(&mut scrub)?);
        Ok(output)
    }
    /// Add one character, and move `pending` to `units` once it is complete.
    fn take(&mut self, c: char, units: &mut Vec<String>) {
        let span = self.quote.is_some() || self.pem;
        let prior = self.pending.chars().next_back();
        let mut opens = false;
        // `'90s and password='long secret'`: a quote behind `=` or `:` ends one
        // span and may begin the value that counts, so it does both.
        let mut again = false;
        if let Some(quote) = self.quote {
            if self.escaped {
                self.escaped = false;
            } else if c == '\\' {
                self.escaped = true;
            } else if c == quote {
                again = !self.hidden && !self.pem && self.pending.trim_end().ends_with(['=', ':']);
                if !again {
                    self.quote = None;
                }
            }
        } else if !self.pem
            && !self.hidden
            && matches!(c, '\'' | '"')
            && prior.is_none_or(|p| p.is_whitespace() || "=:([{,".contains(p))
        {
            self.quote = Some(c);
            opens = true;
        }
        if !self.pem && !self.hidden && c.is_whitespace() && self.pending.ends_with("-----BEGIN") {
            self.pem = true;
            opens = true;
        }
        self.pending.push(c);
        if opens && !span {
            self.opened = self.pending.len();
        }
        let key_ends =
            self.pem && self.pending.contains("-----END ") && self.pending.ends_with("-----");
        if key_ends {
            self.pem = false;
        }
        if self.hidden {
            let word = !span && !c.is_whitespace();
            if self.quote.is_some() || self.pem || word {
                // Only the end of a key block is searched for in here.
                if self.pending.len() > MAX_UNIT {
                    let mut cut = self.pending.len() - HELD;
                    while !self.pending.is_char_boundary(cut) {
                        cut += 1;
                    }
                    self.pending.drain(..cut);
                }
                return;
            }
            self.pending.clear();
            self.close();
            if span {
                return;
            }
            self.pending.push(c);
        }
        if key_ends || again || !self.pem && self.quote.is_none() && c.is_whitespace() {
            self.whitespace = if self.pending.trim().is_empty() {
                self.whitespace + c.len_utf8()
            } else {
                c.len_utf8()
            };
            // Endless white space would push a label out of the context that
            // its value is recognized by.
            if self.whitespace > MAX_UNIT {
                self.whitespace = MAX_UNIT;
                self.pending.clear();
            } else {
                units.push(std::mem::take(&mut self.pending));
            }
            self.opened = 0;
        }
    }
    fn close(&mut self) {
        self.quote = None;
        self.escaped = false;
        self.pem = false;
        self.hidden = false;
        self.opened = 0;
    }
    fn scrubbed(
        &mut self,
        tail: &str,
        scrub: &mut impl FnMut(&str) -> io::Result<String>,
    ) -> io::Result<String> {
        let mut input = self.context.iter().cloned().collect::<String>();
        input.push_str(&self.pending);
        input.push_str(tail);
        scrub(&input).or_else(|_| self.refuse())
    }
    /// Decide about what is pending although its end has not come: the text is
    /// over (`end`), a paragraph ended, or it outgrew `MAX_UNIT`.
    ///
    /// LORE recognizes a quoted value or a key block only when it is closed.
    /// So close it for the check. If that hides something, the span is secret
    /// and stays hidden up to its real end. If not, the quote or marker was
    /// ordinary text, as in `T: 'static` or the '90s: read on right behind it.
    fn settle(
        &mut self,
        end: bool,
        scrub: &mut impl FnMut(&str) -> io::Result<String>,
    ) -> io::Result<String> {
        let mut output = String::new();
        while self.quote.is_some() || self.pem {
            let mut close = String::new();
            if self.pem {
                close.push_str("\n-----END KEY-----");
            } else if self.escaped {
                close.push('\\');
            }
            close.extend(self.quote);
            let open = self.scrubbed("", scrub)?;
            let key = !self.pem || key_header(&self.pending);
            if key && self.scrubbed(&close, scrub)? != open + &close {
                self.pending.push_str(&close);
                let unit = std::mem::take(&mut self.pending);
                output.push_str(&self.emit(vec![unit], scrub)?);
                if end {
                    self.close();
                }
                self.hidden = !end;
                return Ok(output);
            }
            let rest = self.pending.split_off(self.opened);
            self.close();
            let mut units = Vec::new();
            // The white space after a key marker completes that word.
            if self.pending.ends_with(char::is_whitespace) {
                units.push(std::mem::take(&mut self.pending));
            }
            for c in rest.chars() {
                self.take(c, &mut units);
            }
            output.push_str(&self.emit(units, scrub)?);
            if !end && self.pending.len() <= MAX_UNIT {
                return Ok(output);
            }
        }
        let mut held = String::new();
        if !end {
            let mut cut = self.pending.len() - HELD;
            while !self.pending.is_char_boundary(cut) {
                cut -= 1;
            }
            held = self.pending[cut..].to_owned();
            // LORE hides the end of this word, so what follows belongs to it.
            self.hidden = !self.scrubbed("", scrub)?.ends_with(&held);
            if self.hidden {
                held.clear();
            } else {
                self.pending.truncate(cut);
            }
        }
        let word = std::mem::replace(&mut self.pending, held);
        if !word.is_empty() {
            output.push_str(&self.emit(vec![word], scrub)?);
        }
        Ok(output)
    }
    fn emit(
        &mut self,
        units: Vec<String>,
        scrub: &mut impl FnMut(&str) -> io::Result<String>,
    ) -> io::Result<String> {
        if units.is_empty() {
            return Ok(String::new());
        }
        let mut input = self.context.iter().cloned().collect::<String>();
        input.extend(units.iter().map(String::as_str));
        let clean = match scrub(&input) {
            Ok(s) => s,
            Err(_) => return self.refuse(),
        };
        let common = self
            .clean_context
            .chars()
            .zip(clean.chars())
            .take_while(|(a, b)| a == b)
            .map(|(c, _)| c.len_utf8())
            .sum::<usize>();
        let output = clean[common..].to_owned();
        for unit in units {
            self.context_bytes += unit.len();
            self.context.push_back(unit);
        }
        let mut trimmed = false;
        while self.context_bytes > MAX_CONTEXT {
            trimmed = true;
            self.context_bytes -= self.context.pop_front().unwrap().len();
        }
        self.clean_context = if trimmed {
            let input = self.context.iter().cloned().collect::<String>();
            match scrub(&input) {
                Ok(s) => s,
                Err(_) => return self.refuse(),
            }
        } else {
            clean
        };
        Ok(output)
    }
}

/// `-----BEGIN PRIVATE KEY-----` and the like. LORE accepts any label, which is
/// too much while the end is missing: a marker and a later rule are not a key.
fn key_header(text: &str) -> bool {
    text.split("-----BEGIN ").skip(1).any(|rest| {
        rest.split_once("-----").is_some_and(|(label, _)| {
            label.contains(|c: char| c.is_ascii_uppercase())
                && label.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b' ')
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn scrub(s: &str) -> io::Result<String> {
        lore_core::scrub::scrub(s).map_err(io::Error::other)
    }
    #[test]
    fn every_split_retains_secrets_until_canonical_redaction() {
        let samples = [
            "sk-abcdefghijklmnopqrstuvwxyz123456",
            "eyJabcdefghijklm.abcdefghijklmnop.qrstuvwxyzabcdef",
            "Bearer abcdefghijklmnopqrstuvwxyz",
            "password  =   'long secret phrase with spaces'",
            "token = \"long secret phrase with \\\"escape\\\"\"",
            "-----BEGIN PRIVATE KEY-----\nfixturePrivateMaterial\n-----END PRIVATE KEY-----",
        ];
        for sample in samples {
            let text = format!("safe prose {sample} trailing prose");
            for split in (0..=text.len()).filter(|i| text.is_char_boundary(*i)) {
                let mut stream = StreamScrubber::default();
                let mut result = stream.push(&text[..split], scrub).unwrap();
                result.push_str(&stream.push(&text[split..], scrub).unwrap());
                result.push_str(&stream.finish(scrub).unwrap());
                assert!(result.contains("[REDACTED:"), "split {split}: {result}");
                for secret in ["abcdefgh", "long secret", "fixturePrivate", "secret phrase"] {
                    assert!(!result.contains(secret), "split {split}: {result}");
                }
            }
            let mut stream = StreamScrubber::default();
            let mut incremental = String::new();
            for c in text.chars() {
                incremental.push_str(&stream.push(&c.to_string(), scrub).unwrap());
                for secret in ["abcdefgh", "long secret", "fixturePrivate", "secret phrase"] {
                    assert!(!incremental.contains(secret));
                }
            }
            incremental.push_str(&stream.finish(scrub).unwrap());
            assert!(incremental.contains("[REDACTED:"));
        }
    }
    #[test]
    fn a_complete_text_is_scrubbed_like_its_stream() {
        let open = "Use password=\"long secret phrase and more";
        assert!(scrub(open).unwrap().contains("long secret"), "LORE alone needs the closing quote");
        assert_eq!(StreamScrubber::complete(open, scrub).unwrap(), "Use password=\"[REDACTED:value]\"");
        let long = format!("{}é{open}", "plain words ".repeat(6000));
        let clean = StreamScrubber::complete(&long, scrub).unwrap();
        assert!(clean.starts_with(&long[..72_000]) && !clean.contains("long secret"));
        assert_eq!(StreamScrubber::complete("", scrub).unwrap(), "");
        assert!(StreamScrubber::complete("text", |_| Err(io::Error::other("down"))).is_err());
    }
    #[test]
    fn prose_is_fluent_and_storage_is_bounded() {
        let mut stream = StreamScrubber::default();
        assert_eq!(
            stream.push("We don't delay café ", scrub).unwrap(),
            "We don't delay café "
        );
        for _ in 0..1000 {
            assert_eq!(
                stream.push("ordinary words ", scrub).unwrap(),
                "ordinary words "
            );
        }
        assert!(stream.context_bytes <= MAX_CONTEXT);
        assert_eq!(stream.push("unfinished", scrub).unwrap(), "");
        assert_eq!(stream.finish(scrub).unwrap(), "unfinished");
    }
    /// The whole text, pushed in one piece, split anywhere and by character.
    fn streamed(text: &str) -> Vec<String> {
        let chars = text.chars().count();
        let mut sizes = vec![chars.max(1)];
        let pieces: &[usize] = if chars < 500 { &[1, 2, 3, 7, 50] } else { &[997, 5000] };
        sizes.extend(pieces.iter().filter(|n| **n < chars));
        sizes
            .into_iter()
            .map(|size| {
                let mut stream = StreamScrubber::default();
                let mut output = String::new();
                let chars = text.chars().collect::<Vec<_>>();
                for piece in chars.chunks(size) {
                    let piece = piece.iter().collect::<String>();
                    output.push_str(&stream.push(&piece, scrub).unwrap());
                }
                output.push_str(&stream.finish(scrub).unwrap());
                assert!(stream.context_bytes <= MAX_CONTEXT + MAX_UNIT);
                // The stream goes on after a tool call.
                output.push_str(&stream.push("next ", scrub).unwrap());
                assert!(output.ends_with("next "), "{output}");
                output.truncate(output.len() - "next ".len());
                output
            })
            .collect()
    }
    #[test]
    fn text_with_an_unclosed_quote_or_marker_is_shown_unchanged() {
        let long = "ordinary words and more of them. ".repeat(400);
        for text in [
            "Add the bound `T: 'static` here.",
            "Use 'static here.",
            "A song from the '90s is fine.",
            "Der Wert ist '90er Jahre.",
            "He said \"stop",
            "a \"b 'c (\"d",
            "print('Name: ', name, 'Age: ', age, \"x=\" + y)",
            "ends in a backslash '\\",
            "The marker -----BEGIN is shown.",
            "A -----BEGIN marker.\n\n-----\n\nand a rule",
            "It starts with -----BEGIN",
            "-----BEGIN is shown.\n-----END is shown.-----",
            "\"-----BEGIN is quoted",
            &format!("a 'quote. {long}"),
            &format!("a -----BEGIN marker. {long}"),
            &format!("a 'quote. \"{long}"),
            &"語".repeat(9000),
        ] {
            for output in streamed(text) {
                assert!(output == text, "{text:.60}: {output:.200}");
            }
        }
        for output in streamed(&format!("a{}b", " ".repeat(3 * MAX_UNIT))) {
            assert_eq!(output.trim_matches(' ').replace(' ', ""), "ab");
        }
    }
    #[test]
    fn an_unclosed_secret_is_hidden_up_to_its_real_end() {
        let words = "long secret phrase ".repeat(700);
        let key = "fixturePrivateMaterial\n".repeat(700);
        for (secret, tail) in [
            ("password='long secret phrase with spaces".to_owned(), ""),
            ("token = \"long secret phrase \\".to_owned(), ""),
            // A stray quote in front does not cover the real one.
            ("the '90s and password='long secret phrase' here".to_owned(), ""),
            ("the '90s and password: 'long secret phrase".to_owned(), ""),
            ("a 'static, then password=\"long secret phrase".to_owned(), ""),
            ("-----BEGIN PRIVATE KEY-----\nfixturePrivateMaterial\nmore".to_owned(), ""),
            ("-----BEGIN PRIVATE KEY-----\nfixturePrivate\n-----END PRIV".to_owned(), ""),
            (format!("password='long secret\n\n{words}' "), "shown again"),
            (format!("password='{words}' "), "shown again"),
            (format!("-----BEGIN PRIVATE KEY-----\n{key}-----END PRIVATE KEY----- "), "shown again"),
            (format!("sk-{} ", "abcdefgh12".repeat(4000)), "shown again"),
        ] {
            for output in streamed(&format!("safe prose {secret}{tail}")) {
                assert!(output.starts_with("safe prose "), "{secret:.60}: {output:.200}");
                assert!(output.ends_with(tail), "{secret:.60}: {output:.200}");
                assert!(output.contains("[REDACTED:"), "{secret:.60}: {output:.200}");
                for part in ["abcdefgh", "long secret", "secret phrase", "fixturePrivate"] {
                    assert!(!output.contains(part), "{secret:.60}: {output:.200}");
                }
            }
        }
    }
    #[test]
    fn a_stray_quote_holds_text_back_only_to_the_end_of_its_paragraph() {
        let mut stream = StreamScrubber::default();
        let text = "Use `T: 'static` for a value that owns its data.\n\n";
        assert_eq!(stream.push(text, scrub).unwrap(), text);
        assert_eq!(stream.push("The next line ", scrub).unwrap(), "The next line ");
        assert!(stream.push("text ", |_| Err(io::Error::other("down"))).is_err());
        assert!(stream.push("text ", scrub).is_err());
    }
}
