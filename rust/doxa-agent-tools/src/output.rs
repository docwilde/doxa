//! Sanitized output decoding, ANSI stripping, secret scrubbing, and bounded truncation.

use crate::{RawShellOutput, ScrubFn, ToolOutcome};
use serde_json::json;

pub const DEFAULT_SHELL_OUTPUT_BYTES: usize = 32 * 1024;
pub const MAX_DETAIL_BYTES: usize = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CleanedText {
    pub text: String,
    pub binary: bool,
    pub truncated: bool,
}

/// Strip ANSI CSI (`\x1b[...`) and OSC (`\x1b]...(\x07|\x1b\\)`) sequences and
/// control characters other than `\n` and `\t`, normalizing `\r\n` and `\r` to `\n`.
pub fn strip_ansi_and_control(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\x1b' => match chars.peek().copied() {
                Some('[') => {
                    chars.next();
                    while let Some(&next) = chars.peek() {
                        if ('\x40'..='\x7e').contains(&next) {
                            chars.next();
                            break;
                        }
                        if ('\x20'..='\x3f').contains(&next) {
                            chars.next();
                        } else {
                            break;
                        }
                    }
                }
                Some(']') => {
                    chars.next();
                    while let Some(next) = chars.next() {
                        if next == '\x07' {
                            break;
                        }
                        if next == '\x1b' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                _ => {}
            },
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push('\n');
            }
            '\n' | '\t' => out.push(ch),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

pub(crate) fn floor_char_boundary(s: &str, idx: usize) -> usize {
    let mut i = idx.min(s.len());
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

fn ceil_char_boundary(s: &str, idx: usize) -> usize {
    let mut i = idx.min(s.len());
    while i < s.len() && !s.is_char_boundary(i) {
        i += 1;
    }
    i
}

/// Truncate `text` to at most `max_bytes` on valid UTF-8 char boundaries,
/// preserving ~60% head and ~40% tail around a byte-omission marker.
pub(crate) fn truncate_middle_utf8(text: &str, max_bytes: usize) -> (String, bool) {
    if text.len() <= max_bytes {
        return (text.to_owned(), false);
    }
    if max_bytes == 0 {
        return (String::new(), true);
    }
    let max_marker_len = format!("\n...[truncated {} bytes]...\n", text.len()).len();
    if max_bytes <= max_marker_len {
        let end = floor_char_boundary(text, max_bytes);
        return (text[..end].to_owned(), true);
    }
    let budget = max_bytes - max_marker_len;
    let head_budget = (budget * 60) / 100;
    let tail_budget = budget - head_budget;
    let head_end = floor_char_boundary(text, head_budget);
    let tail_start = ceil_char_boundary(text, text.len().saturating_sub(tail_budget));
    let tail_start = tail_start.max(head_end);
    let omitted = tail_start - head_end;
    let marker = format!("\n...[truncated {omitted} bytes]...\n");
    let mut out = String::with_capacity(head_end + marker.len() + (text.len() - tail_start));
    out.push_str(&text[..head_end]);
    out.push_str(&marker);
    out.push_str(&text[tail_start..]);
    (out, true)
}

/// Decode bytes as lossy UTF-8, strip ANSI/controls, scrub secrets BEFORE any
/// truncation, and bound output length within `max_bytes`.
pub fn clean_bytes_and_scrub(
    raw: &[u8],
    max_bytes: usize,
    scrub: ScrubFn<'_>,
) -> Result<CleanedText, ()> {
    if raw.contains(&0) {
        return Ok(CleanedText {
            text: "[binary output omitted]".into(),
            binary: true,
            truncated: false,
        });
    }
    let decoded = String::from_utf8_lossy(raw);
    let stripped = strip_ansi_and_control(&decoded);
    let scrubbed = scrub(&stripped)?;
    let (text, truncated) = truncate_middle_utf8(&scrubbed, max_bytes);
    Ok(CleanedText {
        text,
        binary: false,
        truncated,
    })
}

fn format_shell_detail(stdout: &str, stderr: &str) -> Option<String> {
    let combined = match (stdout.is_empty(), stderr.is_empty()) {
        (true, true) => return None,
        (false, true) => stdout.to_owned(),
        (true, false) => format!("[stderr]\n{stderr}"),
        (false, false) => format!("{stdout}\n[stderr]\n{stderr}"),
    };
    let (bounded, _) = truncate_middle_utf8(&combined, MAX_DETAIL_BYTES);
    Some(bounded)
}

/// Clean and scrub raw shell output streams and format a bounded `ToolOutcome`.
pub fn format_shell_outcome(raw: RawShellOutput, scrub: ScrubFn<'_>) -> Result<ToolOutcome, ()> {
    let stdout = clean_bytes_and_scrub(&raw.stdout, DEFAULT_SHELL_OUTPUT_BYTES, scrub)?;
    let stderr = clean_bytes_and_scrub(&raw.stderr, DEFAULT_SHELL_OUTPUT_BYTES, scrub)?;
    let truncated = raw.truncated || stdout.truncated || stderr.truncated;
    let is_error = raw.exit_code != Some(0) || raw.timed_out || raw.cancelled;
    let failure_category = if !is_error {
        None
    } else if raw.timed_out {
        Some("shell_timeout")
    } else if raw.cancelled {
        Some("shell_cancelled")
    } else {
        Some("shell_failed")
    };
    let summary = if raw.timed_out {
        "Shell command timed out".to_owned()
    } else if raw.cancelled {
        "Shell command cancelled".to_owned()
    } else if is_error {
        match raw.exit_code {
            Some(code) => format!("Shell command failed (exit {code})"),
            None => "Shell command failed (terminated by signal)".to_owned(),
        }
    } else {
        let total_bytes = stdout.text.len() + stderr.text.len();
        format!("Shell command succeeded ({total_bytes} bytes)")
    };
    let detail = format_shell_detail(&stdout.text, &stderr.text);
    Ok(ToolOutcome {
        is_error,
        summary,
        body: json!({
            "exit_code": raw.exit_code,
            "timed_out": raw.timed_out,
            "cancelled": raw.cancelled,
            "truncated": truncated,
            "stdout": stdout.text,
            "stderr": stderr.text,
        }),
        detail,
        failure_category,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_ansi_csi_osc_and_control_characters() {
        let input = "\x1b[31mred\x1b[0m\t\x1b[?25lok\x1b]0;title\x07!\x1b]8;;https://example.invalid\x1b\\link\x1b]8;;\x1b\\\r\nnext\rline\x07\x08\x1fend\u{0085}";
        let cleaned = strip_ansi_and_control(input);
        assert_eq!(cleaned, "red\tok!link\nnext\nlineend");
    }

    #[test]
    fn binary_input_returns_omitted_without_calling_scrub() {
        let calls = std::sync::atomic::AtomicUsize::new(0);
        let scrub = |text: &str| {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(text.to_owned())
        };
        let cleaned = clean_bytes_and_scrub(b"abc\0def", 1024, &scrub).unwrap();
        assert_eq!(
            cleaned,
            CleanedText {
                text: "[binary output omitted]".into(),
                binary: true,
                truncated: false,
            }
        );
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    #[test]
    fn scrub_failure_fails_closed() {
        let scrub = |_: &str| Err(());
        assert!(clean_bytes_and_scrub(b"hello", 1024, &scrub).is_err());
    }

    #[test]
    fn secret_spanning_truncation_boundary_is_scrubbed_before_truncation() {
        let secret = "sk-secret-value-across-cut-boundary-123456";
        let prefix = "A".repeat(45);
        let suffix = "B".repeat(200);
        let payload = format!("{prefix}{secret}{suffix}");
        let scrub = |text: &str| Ok(text.replace(secret, "***"));
        let cleaned = clean_bytes_and_scrub(payload.as_bytes(), 110, &scrub).unwrap();
        assert!(cleaned.truncated);
        assert!(!cleaned.binary);
        assert!(cleaned.text.len() <= 110);
        assert!(!cleaned.text.contains("sk-secret"));
        assert!(!cleaned.text.contains("boundary-123456"));
        assert!(cleaned.text.contains("...[truncated "));
        assert!(cleaned.text.contains("***"));
    }

    #[test]
    fn multibyte_utf8_truncation_stays_valid_and_within_budget() {
        let text = "🦀".repeat(120);
        let scrub = |t: &str| Ok(t.to_owned());
        let cleaned = clean_bytes_and_scrub(text.as_bytes(), 100, &scrub).unwrap();
        assert!(cleaned.truncated);
        assert!(cleaned.text.len() <= 100);
        assert!(cleaned.text.contains("...[truncated "));
        assert!(cleaned.text.starts_with('🦀'));
        assert!(cleaned.text.ends_with('🦀'));
    }

    #[test]
    fn format_shell_outcome_sets_categories_and_bounds_detail() {
        let ok_scrub = |t: &str| Ok(t.replace("SECRET", "***"));
        let success = format_shell_outcome(
            RawShellOutput {
                exit_code: Some(0),
                timed_out: false,
                cancelled: false,
                stdout: b"hello SECRET\n".to_vec(),
                stderr: Vec::new(),
                truncated: false,
            },
            &ok_scrub,
        )
        .unwrap();
        assert!(!success.is_error);
        assert_eq!(success.failure_category, None);
        assert_eq!(success.body["stdout"], "hello ***\n");
        assert_eq!(success.detail.as_deref(), Some("hello ***\n"));

        let timeout = format_shell_outcome(
            RawShellOutput {
                exit_code: None,
                timed_out: true,
                cancelled: false,
                stdout: b"x".repeat(40 * 1024),
                stderr: b"y".repeat(40 * 1024),
                truncated: false,
            },
            &ok_scrub,
        )
        .unwrap();
        assert!(timeout.is_error);
        assert_eq!(timeout.failure_category, Some("shell_timeout"));
        assert_eq!(timeout.body["truncated"], true);
        assert!(timeout.detail.as_ref().unwrap().len() <= MAX_DETAIL_BYTES);

        let cancelled = format_shell_outcome(
            RawShellOutput {
                exit_code: None,
                timed_out: false,
                cancelled: true,
                stdout: Vec::new(),
                stderr: b"aborted".to_vec(),
                truncated: false,
            },
            &ok_scrub,
        )
        .unwrap();
        assert!(cancelled.is_error);
        assert_eq!(cancelled.failure_category, Some("shell_cancelled"));

        let failed = format_shell_outcome(
            RawShellOutput {
                exit_code: Some(2),
                timed_out: false,
                cancelled: false,
                stdout: Vec::new(),
                stderr: b"bad".to_vec(),
                truncated: false,
            },
            &ok_scrub,
        )
        .unwrap();
        assert!(failed.is_error);
        assert_eq!(failed.failure_category, Some("shell_failed"));
    }
}
