//! Bounded, session-local tool activity for the terminal detail view.
//!
//! The daemon sends already scrubbed display events. This layer also strips
//! terminal controls and bounds retained text; it never writes tool input or
//! results to disk. A replayed call/result updates its existing card by ID.

use std::collections::{HashMap, VecDeque};

use ratatui::style::Color;
use serde_json::Value;

use crate::{markdown, theme};

const MAX_CARDS_PER_SESSION: usize = 64;
const MAX_SESSIONS: usize = 64;
const MAX_DETAIL_CHARS: usize = 256 * 1024;

#[derive(Clone, PartialEq, Eq)]
pub(super) struct ToolCard {
    pub id: String,
    pub name: String,
    pub input: Option<String>,
    pub result: Option<String>,
    pub failed: bool,
    pub duration_ms: Option<u64>,
    pub parent_id: Option<String>,
    result_detail_started: bool,
}

impl std::fmt::Debug for ToolCard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToolCard")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("input_chars", &self.input.as_ref().map(|text| text.chars().count()))
            .field("result_chars", &self.result.as_ref().map(|text| text.chars().count()))
            .field("failed", &self.failed)
            .finish()
    }
}

/// How a call ended. Every view of a call uses the same word and colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Outcome { Running, Succeeded, Failed }

impl Outcome {
    pub fn label(self) -> &'static str {
        match self { Self::Running => "running", Self::Succeeded => "finished", Self::Failed => "failed" }
    }
    pub fn color(self) -> Color {
        match self { Self::Running => theme::SECONDARY, Self::Succeeded => theme::SUCCESS, Self::Failed => theme::ERROR }
    }
}

impl ToolCard {
    pub fn outcome(&self) -> Outcome {
        match (&self.result, self.failed) {
            (None, _) => Outcome::Running,
            (Some(_), true) => Outcome::Failed,
            (Some(_), false) => Outcome::Succeeded,
        }
    }
    pub fn status(&self) -> String {
        let label = self.outcome().label();
        match (&self.result, self.duration_ms) {
            (Some(_), Some(ms)) => format!("{label} · {ms} ms"),
            _ => label.into(),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct ToolCards {
    by_session: HashMap<String, Vec<ToolCard>>,
    recent: VecDeque<String>,
}

impl ToolCards {
    pub fn for_session(&self, session_id: &str) -> &[ToolCard] {
        self.by_session
            .get(session_id)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// Records Python DOXA's common Claude, Codex, and vendor tool event shape.
    /// Malformed IDs cannot create unbounded or unmatchable cards.
    pub fn record(&mut self, session_id: &str, kind: &str, data: &Value) -> bool {
        if !matches!(kind, "tool_call" | "tool_result" | "tool_result_detail") || session_id.is_empty() {
            return false;
        }
        let Some(id) = data
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty() && id.len() <= 200 && !id.chars().any(char::is_control))
        else {
            return false;
        };
        if !self.by_session.contains_key(session_id) && self.by_session.len() >= MAX_SESSIONS {
            if let Some(oldest) = self.recent.pop_front() { self.by_session.remove(&oldest); }
        }
        self.recent.retain(|id| id != session_id);
        self.recent.push_back(session_id.to_owned());
        let cards = self.by_session.entry(session_id.to_owned()).or_default();
        let index = cards.iter().position(|card| card.id == id);
        if index.is_none() {
            if cards.len() == MAX_CARDS_PER_SESSION {
                cards.remove(0);
            }
            cards.push(ToolCard {
                id: id.to_owned(),
                name: "Tool".into(),
                input: None,
                result: None,
                failed: false,
                duration_ms: None,
                parent_id: None,
                result_detail_started: false,
            });
        }
        let selected = index.unwrap_or(cards.len() - 1);
        let card = &mut cards[selected];
        if let Some(name) = data
            .get("name")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            card.name = clean_label(name, 120);
        }
        if let Some(parent) = data
            .get("parent_id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            card.parent_id = Some(clean_label(parent, 120));
        }
        if matches!(kind, "tool_call" | "tool_result") {
            if let Some(input) = data.get("input").filter(|value| !value.is_null()) {
                let display = if let Some(text) = input.as_str() {
                    text.to_owned()
                } else {
                    serde_json::to_string_pretty(input).unwrap_or_default()
                };
                card.input = Some(clean(&display, MAX_DETAIL_CHARS));
            }
        }
        match kind {
            "tool_call" => {}
            "tool_result" => {
                card.result_detail_started = false;
                card.result = Some(clean(
                    data.get("result_summary")
                        .and_then(Value::as_str)
                        .unwrap_or("(no summary)"),
                    MAX_DETAIL_CHARS,
                ));
                card.failed = data.get("is_error").and_then(Value::as_bool) == Some(true);
                card.duration_ms = data.get("duration_ms").and_then(Value::as_u64);
            }
            "tool_result_detail" => {
                if let Some(chunk) = data.get("text").and_then(Value::as_str) {
                    if !card.result_detail_started {
                        card.result = Some(String::new());
                        card.result_detail_started = true;
                    }
                    let result = card.result.get_or_insert_with(String::new);
                    let remaining = MAX_DETAIL_CHARS.saturating_sub(result.chars().count());
                    result.extend(markdown::sanitize(chunk).chars().take(remaining));
                    if chunk.chars().count() > remaining && !result.ends_with("[Tool detail display limit reached]") {
                        result.push_str("\n[Tool detail display limit reached]");
                    }
                }
            }
            _ => unreachable!(),
        }
        true
    }
}

fn clean(value: &str, limit: usize) -> String {
    let sanitized = markdown::sanitize(value);
    let mut chars = sanitized.chars();
    let mut result: String = chars.by_ref().take(limit).collect();
    if chars.next().is_some() {
        result.push('…');
    }
    result
}

fn clean_label(value: &str, limit: usize) -> String {
    clean(value, limit).replace(['\n', '\r'], " ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completed_provider_request_updates_one_existing_tool_card() {
        let mut cards = ToolCards::default();
        cards.record("s", "tool_call", &json!({"id":"web","name":"web_search",
            "input":{"details":"Request details not yet reported by Codex"}}));
        cards.record("s", "tool_result", &json!({"id":"web","name":"web_search",
            "input":{"queries":["weather today"]},"result_summary":"Provider does not expose result content",
            "duration_ms":12}));
        assert_eq!(cards.for_session("s").len(),1);
        let card = &cards.for_session("s")[0];
        assert!(card.input.as_deref().unwrap().contains("weather today"));
        assert!(!card.input.as_deref().unwrap().contains("not yet"));
        assert_eq!(card.status(),"finished · 12 ms");
    }
    use serde_json::json;

    #[test]
    fn matches_replayed_calls_and_out_of_order_results_by_id() {
        let mut cards = ToolCards::default();
        assert!(cards.record(
            "s",
            "tool_result",
            &json!({"id":"one", "name":"Read",
            "result_summary":"done", "duration_ms":12})
        ));
        assert!(cards.record(
            "s",
            "tool_call",
            &json!({"id":"one", "name":"Read",
            "input":{"file_path":"a.rs"}})
        ));
        assert!(cards.record(
            "s",
            "tool_result",
            &json!({"id":"one", "name":"Read",
            "result_summary":"done", "duration_ms":12})
        ));
        assert_eq!(cards.for_session("s").len(), 1);
        let card = &cards.for_session("s")[0];
        assert!(card.input.as_ref().unwrap().contains("a.rs"));
        assert_eq!(card.result.as_deref(), Some("done"));
        assert_eq!(card.status(), "finished · 12 ms");
    }

    #[test]
    fn later_sessions_receive_cards_without_expanding_the_session_budget() {
        let mut cards = ToolCards::default();
        for index in 0..=MAX_SESSIONS {
            assert!(cards.record(&format!("s{index}"),"tool_call",&json!({"id":"call","name":"Read"})));
        }
        assert_eq!(cards.by_session.len(),MAX_SESSIONS);
        assert!(cards.for_session("s0").is_empty());
        assert_eq!(cards.for_session(&format!("s{MAX_SESSIONS}")).len(),1);
        // Activity renews an existing owner; re-entering an evicted owner can
        // retain new result detail while another idle owner is evicted.
        cards.record("s1","tool_result",&json!({"id":"call","result_summary":"done"}));
        cards.record("s0","tool_result_detail",&json!({"id":"call","text":"latest"}));
        assert_eq!(cards.for_session("s0")[0].result.as_deref(),Some("latest"));
        assert_eq!(cards.for_session("s1")[0].result.as_deref(),Some("done"));
        assert!(cards.for_session("s2").is_empty());
        assert_eq!(cards.by_session.len(),MAX_SESSIONS);
    }

    #[test]
    fn session_isolation_and_bounded_retention() {
        let mut cards = ToolCards::default();
        for i in 0..70 {
            assert!(cards.record(
                "a",
                "tool_call",
                &json!({"id":i.to_string(), "name":"Tool"})
            ));
        }
        cards.record("b", "tool_call", &json!({"id":"other", "name":"Other"}));
        assert_eq!(cards.for_session("a").len(), MAX_CARDS_PER_SESSION);
        assert_eq!(cards.for_session("a")[0].id, "6");
        assert_eq!(cards.for_session("b").len(), 1);
    }

    #[test]
    fn strips_terminal_controls_and_limits_detail() {
        let mut cards = ToolCards::default();
        cards.record(
            "s",
            "tool_call",
            &json!({"id":"one", "name":"\u{1b}[31mRead",
            "input":"secret\u{1b}[2J".repeat(1000)}),
        );
        let card = &cards.for_session("s")[0];
        assert!(!card.name.contains('\u{1b}'));
        assert!(!card.input.as_ref().unwrap().contains('\u{1b}'));
        assert!(card.input.as_ref().unwrap().chars().count() <= MAX_DETAIL_CHARS + 1);
        assert!(!cards.record("s", "tool_call", &json!({"id":"\n", "name":"bad"})));
    }
}
