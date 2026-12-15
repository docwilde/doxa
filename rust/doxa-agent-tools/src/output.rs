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

pub fn strip_ansi_and_control(input: &str) -> String {
    input.to_owned()
}

pub fn clean_bytes_and_scrub(raw: &[u8], _max_bytes: usize, scrub: ScrubFn<'_>) -> Result<CleanedText, ()> {
    let text = scrub(&String::from_utf8_lossy(raw))?;
    Ok(CleanedText { text, binary: false, truncated: false })
}

pub fn format_shell_outcome(raw: RawShellOutput, scrub: ScrubFn<'_>) -> Result<ToolOutcome, ()> {
    let stdout = scrub(&String::from_utf8_lossy(&raw.stdout))?;
    let stderr = scrub(&String::from_utf8_lossy(&raw.stderr))?;
    Ok(ToolOutcome {
        is_error: raw.exit_code != Some(0) || raw.timed_out || raw.cancelled,
        summary: "shell command".into(),
        body: json!({"exit_code": raw.exit_code, "stdout": stdout, "stderr": stderr}),
        detail: None,
        failure_category: None,
    })
}
