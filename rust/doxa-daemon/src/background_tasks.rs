//! Track the subagents and background commands Claude Code reports.
//!
//! The CLI reports tasks in `system` frames, which keep arriving after the turn
//! that started them has ended. This book turns them into one bounded snapshot
//! that clients can replace wholesale.
use doxa_lore::stream::StreamScrubber;
use serde_json::{json, Value};
use std::{collections::VecDeque, io};

const MAX_RUNNING: usize = 24;
const MAX_FINISHED: usize = 10;
const MAX_TITLE: usize = 160;
const MAX_SUMMARY: usize = 240;

/// One subagent's log, one text in it, and one reply. A reply must fit a
/// protocol frame with room for JSON escapes.
const MAX_LOG: usize = 256 * 1024;
const MAX_LOG_TEXT: usize = 8 * 1024;
const MAX_LOG_REPLY: usize = 40 * 1024;
/// What is kept of one command's output, and one reply about it.
const MAX_OUTPUT: usize = 64 * 1024;
const MAX_OUTPUT_REPLY: usize = 8 * 1024;

/// What a subagent was told and did, as message records a client can render
/// like a conversation. Rows are numbered, so a client asks for news only.
#[derive(Clone, Debug, Default)]
struct TaskLog { rows: VecDeque<(Value, usize)>, next: u64, bytes: usize }

impl TaskLog {
    fn push(&mut self, role: &str, content: Value) {
        let row = json!({"type":role,"message":{"role":role,"content":content}});
        let size = row.to_string().len();
        self.rows.push_back((row, size));
        self.next += 1;
        self.bytes += size;
        while self.bytes > MAX_LOG && self.rows.len() > 1 {
            if let Some((_, size)) = self.rows.pop_front() { self.bytes -= size; }
        }
    }

    fn since(&self, after: u64) -> Value {
        let first = self.next - self.rows.len() as u64;
        let start = after.clamp(first, self.next);
        let (mut rows, mut bytes) = (Vec::new(), 0);
        for (row, size) in self.rows.iter().skip((start - first) as usize) {
            if !rows.is_empty() && bytes + size > MAX_LOG_REPLY { break; }
            bytes += size;
            rows.push(row.clone());
        }
        let next = start + rows.len() as u64;
        json!({"rows":rows,"next":next,"skipped":after < first,"more":next < self.next})
    }
}

/// A command's output as clients may see it. Claude returns the last 8 KiB of
/// the raw text. A secret can be printed across two reads, so one scrubber reads
/// the whole output, and clients count positions in the text it has released.
#[derive(Default)]
struct CommandOutput {
    scrubber: StreamScrubber,
    /// Raw bytes read so far.
    raw: u64,
    /// The next text may begin inside a word or a key block.
    cut: bool,
    released: String,
    /// Released bytes that are no longer kept.
    dropped: u64,
    /// Where text is missing.
    gap: Option<u64>,
}

impl CommandOutput {
    fn end(&self) -> u64 { self.dropped + self.released.len() as u64 }

    fn lose(&mut self) {
        self.scrubber = StreamScrubber::default();
        self.cut = true;
        self.gap = Some(self.end());
    }

    fn read(&mut self, value: &Value, finished: bool, scrub: &dyn Fn(&str) -> Option<String>) -> Result<(), String> {
        let output = value["output"].as_str().ok_or("Claude returned no output")?;
        let total = value["total_bytes"].as_u64().unwrap_or(output.len() as u64);
        let first = total.saturating_sub(output.len() as u64);
        // An output that shrank was replaced. Start over.
        if total < self.raw { *self = Self::default(); }
        if first > self.raw { self.lose(); }
        let mut start = self.raw.saturating_sub(first) as usize;
        while !output.is_char_boundary(start) { start += 1; }
        let mut text = &output[start..];
        self.raw = total;
        if self.cut {
            text = after_cut(text);
            self.cut = text.is_empty();
        }
        let mut scrub = |text: &str| scrub(text).ok_or_else(|| io::Error::other("scrub failed"));
        let clean = self.scrubber.push(text, &mut scrub).and_then(|mut clean| {
            if finished { clean.push_str(&self.scrubber.finish(&mut scrub)?); }
            Ok(clean)
        });
        let Ok(clean) = clean else {
            self.lose();
            return Err("Task output could not be scrubbed".into());
        };
        self.released.push_str(&clean);
        if self.released.len() > MAX_OUTPUT {
            let mut excess = self.released.len() - MAX_OUTPUT;
            while !self.released.is_char_boundary(excess) { excess += 1; }
            self.released.drain(..excess);
            self.dropped += excess as u64;
        }
        Ok(())
    }

    fn since(&self, after: u64) -> Value {
        let after = if after > self.end() { 0 } else { after };
        let mut start = after.saturating_sub(self.dropped) as usize;
        while !self.released.is_char_boundary(start) { start += 1; }
        let mut end = self.released.len().min(start + MAX_OUTPUT_REPLY);
        while !self.released.is_char_boundary(end) { end -= 1; }
        let next = self.dropped + end as u64;
        json!({"text":&self.released[start..end],"next":next,"more":next < self.end(),
            "skipped":after < self.dropped || self.gap.is_some_and(|gap| (after..=next).contains(&gap))})
    }
}

/// Text that begins at an unknown place, without a first part that may be the
/// rest of a secret: a half word, or a key block whose beginning is missing.
fn after_cut(text: &str) -> &str {
    let text = text.find(char::is_whitespace).map_or("", |end| &text[end..]).trim_start();
    match text.find("-----END ") {
        Some(end) if !text[..end].contains("-----BEGIN ") =>
            text[end..].split_once('\n').map_or("", |(_, rest)| rest),
        _ => text,
    }
}

/// How urgently a changed snapshot should reach clients.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Change { None, Progress, State }

struct Task {
    id: String,
    parent: Option<String>,
    kind: &'static str,
    title: String,
    agent_type: String,
    activity: String,
    summary: String,
    status: &'static str,
    background: bool,
    started_at: u64,
    ended_at: Option<u64>,
    tokens: Option<u64>,
    tool_uses: Option<u64>,
    /// The call that started a subagent. Its own messages carry this ID.
    call: Option<String>,
    accepts_messages: bool,
    log: TaskLog,
    output: CommandOutput,
}

#[derive(Default)]
pub(crate) struct TaskBook { tasks: Vec<Task> }

/// CLI task IDs go back to the CLI in a stop request, so accept only plain IDs.
pub(crate) fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 128
        && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

fn task_id(value: &Value) -> Option<String> {
    value.as_str().filter(|id| valid_id(id)).map(str::to_owned)
}

fn kind(task_type: &str) -> &'static str {
    match task_type {
        "local_agent" | "remote_agent" | "in_process_teammate" => "agent",
        "local_bash" => "shell",
        "local_workflow" => "workflow",
        _ => "task",
    }
}

/// Scrub the first `limit` bytes of a text. A secret that reaches past the cut
/// is left out: its remaining half would not be recognized.
fn scrub_start(raw: &str, limit: usize, scrub: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    if raw.len() <= limit { return scrub(raw); }
    let mut end = limit;
    while !raw.is_char_boundary(end) { end -= 1; }
    StreamScrubber::default().push(&raw[..end], |text| scrub(text).ok_or_else(|| io::Error::other("scrub failed"))).ok()
}

/// Scrub one text and cut it on a character boundary, keeping its lines.
fn excerpt(raw: &str, scrub: &dyn Fn(&str) -> Option<String>) -> String {
    const LIMIT: usize = 4 * MAX_LOG_TEXT;
    let Some(clean) = scrub_start(raw, LIMIT, scrub) else { return "[unavailable]".into(); };
    if raw.len() <= LIMIT && clean.len() <= MAX_LOG_TEXT { return clean; }
    let mut end = clean.len().min(MAX_LOG_TEXT);
    while !clean.is_char_boundary(end) { end -= 1; }
    format!("{}\n[cut at {} KiB]", &clean[..end], MAX_LOG_TEXT / 1024)
}

/// Scrub, flatten to one line and cut on a character boundary.
fn label(value: &Value, limit: usize, scrub: &dyn Fn(&str) -> Option<String>) -> String {
    let Some(raw) = value.as_str().filter(|text| !text.trim().is_empty()) else { return String::new(); };
    let Some(clean) = scrub_start(raw, 4096, scrub) else { return "[unavailable]".into(); };
    let line = clean.split_whitespace().collect::<Vec<_>>().join(" ")
        .chars().filter(|character| !character.is_control()).collect::<String>();
    if line.len() <= limit { return line; }
    let mut end = limit - '…'.len_utf8();
    while !line.is_char_boundary(end) { end -= 1; }
    format!("{}…", &line[..end])
}

impl TaskBook {
    pub(crate) fn observe(&mut self, frame: &Value, now: u64, scrub: &dyn Fn(&str) -> Option<String>) -> Change {
        let change = match frame["subtype"].as_str() {
            Some("task_started") => self.started(frame, now, scrub),
            Some("task_progress") => self.progress(frame, scrub),
            Some("task_updated") => self.updated(frame, now),
            Some("task_notification") => self.notified(frame, now, scrub),
            Some("background_tasks_changed") => self.listed(&frame["tasks"], now, scrub),
            _ => Change::None,
        };
        if change == Change::State { self.trim(); }
        change
    }

    fn find(&mut self, id: &Value) -> Option<&mut Task> {
        let id = id.as_str()?;
        self.tasks.iter_mut().find(|task| task.id == id)
    }

    fn started(&mut self, frame: &Value, now: u64, scrub: &dyn Fn(&str) -> Option<String>) -> Change {
        let Some(id) = task_id(&frame["task_id"]) else { return Change::None; };
        let kind = kind(frame["task_type"].as_str().unwrap_or(""));
        let background = frame["is_backgrounded"] != false;
        // The tool card already shows a command the turn is waiting for.
        if kind == "shell" && !background { return Change::None; }
        let task = Task {
            id, kind, background,
            parent: task_id(&frame["parent_task_id"]),
            title: label(&frame["description"], MAX_TITLE, scrub),
            agent_type: label(&frame["subagent_type"], 64, scrub),
            activity: String::new(), summary: String::new(),
            status: "running", started_at: now, ended_at: None, tokens: None, tool_uses: None,
            call: task_id(&frame["tool_use_id"]), accepts_messages: frame["accepts_messages"] == true,
            log: TaskLog::default(), output: CommandOutput::default(),
        };
        let id = task.id.clone();
        // A continued agent reuses its ID, so a start always replaces the row.
        // Its log goes on.
        match self.tasks.iter_mut().find(|old| old.id == task.id) {
            Some(old) => {
                let started_at = if old.status == "running" { old.started_at } else { now };
                let (log, output) = (std::mem::take(&mut old.log), std::mem::take(&mut old.output));
                *old = Task { started_at, log, output, ..task };
            }
            None => self.tasks.push(task),
        }
        if let (Some(prompt), Some(task)) = (frame["prompt"].as_str(), self.tasks.iter_mut().find(|task| task.id == id)) {
            if task.log.next == 0 { task.log.push("user", json!(excerpt(prompt, scrub))); }
        }
        Change::State
    }

    fn progress(&mut self, frame: &Value, scrub: &dyn Fn(&str) -> Option<String>) -> Change {
        let Some(task) = self.find(&frame["task_id"]).filter(|task| task.status == "running") else {
            return Change::None;
        };
        let activity = label(&frame["description"], MAX_TITLE, scrub);
        let changed = activity != task.activity;
        task.activity = activity;
        task.count(&frame["usage"]);
        if changed { Change::Progress } else { Change::None }
    }

    fn updated(&mut self, frame: &Value, now: u64) -> Change {
        let patch = &frame["patch"];
        let Some(task) = self.find(&frame["task_id"]) else { return Change::None; };
        let mut change = Change::None;
        if patch["is_backgrounded"] == true && !task.background {
            task.background = true;
            change = Change::State;
        }
        let status = match patch["status"].as_str() {
            Some("completed") => "completed",
            Some("failed") => "failed",
            Some("killed" | "stopped") => "stopped",
            _ => return change,
        };
        task.finish(status, now);
        Change::State
    }

    fn notified(&mut self, frame: &Value, now: u64, scrub: &dyn Fn(&str) -> Option<String>) -> Change {
        let summary = label(&frame["summary"], MAX_SUMMARY, scrub);
        let Some(task) = self.find(&frame["task_id"]) else { return Change::None; };
        task.finish(match frame["status"].as_str() {
            Some("completed") => "completed",
            Some("failed") => "failed",
            Some("stopped" | "killed") => "stopped",
            _ => "ended",
        }, now);
        task.summary = summary;
        task.count(&frame["usage"]);
        Change::State
    }

    /// The CLI's full list of live background work. It settles tasks whose own
    /// end frame was lost and picks up foreground work moved to the background.
    fn listed(&mut self, rows: &Value, now: u64, scrub: &dyn Fn(&str) -> Option<String>) -> Change {
        let Some(rows) = rows.as_array() else { return Change::None; };
        let mut change = Change::None;
        for row in rows.iter().take(256) {
            let Some(id) = task_id(&row["task_id"]) else { continue; };
            match self.tasks.iter_mut().find(|task| task.id == id) {
                Some(task) if task.status == "running" => {
                    if !task.background { task.background = true; change = Change::State; }
                }
                // A late list must not revive a task that already reported its end.
                Some(_) => {}
                None => {
                    self.tasks.push(Task {
                        id, kind: kind(row["task_type"].as_str().unwrap_or("")), background: true,
                        parent: task_id(&row["parent_task_id"]),
                        title: label(&row["description"], MAX_TITLE, scrub),
                        agent_type: label(&row["subagent_type"], 64, scrub),
                        activity: String::new(), summary: String::new(), status: "running",
                        started_at: row["start_time"].as_u64().filter(|start| *start <= now).unwrap_or(now),
                        ended_at: None, tokens: None, tool_uses: None, call: None,
                        accepts_messages: row["accepts_messages"] == true, log: TaskLog::default(),
                        output: CommandOutput::default(),
                    });
                    change = Change::State;
                }
            }
        }
        for task in &mut self.tasks {
            if task.status == "running" && task.background
                && !rows.iter().any(|row| row["task_id"].as_str() == Some(&task.id)) {
                task.finish("ended", now);
                change = Change::State;
            }
        }
        change
    }

    /// Keep what a subagent says and does, and what it is sent. `frame` is an
    /// `assistant` or `user` message of any conversation in this CLI.
    pub(crate) fn log(&mut self, frame: &Value, scrub: &dyn Fn(&str) -> Option<String>) {
        let Some(blocks) = frame["message"]["content"].as_array() else { return; };
        let Some(call) = frame["parent_tool_use_id"].as_str() else {
            // Claude's own messages to an agent are not repeated in its stream.
            for block in blocks.iter().filter(|block| block["type"] == "tool_use" && block["name"] == "SendMessage") {
                let (Some(to), Some(text)) = (block["input"]["to"].as_str(), block["input"]["message"].as_str()) else { continue; };
                if let Some(task) = self.tasks.iter_mut().find(|task| task.kind == "agent" && task.id == to) {
                    task.log.push("user", json!(excerpt(text, scrub)));
                }
            }
            return;
        };
        let Some(task) = self.tasks.iter_mut().find(|task| task.call.as_deref() == Some(call)) else { return; };
        let role = if frame["type"] == "assistant" { "assistant" } else { "user" };
        let content: Vec<_> = blocks.iter().filter_map(|block| match block["type"].as_str()? {
            "text" => Some(json!({"type":"text","text":excerpt(block["text"].as_str()?, scrub)})),
            "tool_use" => {
                let input = match &block["input"] {
                    Value::Object(fields) => fields.iter().take(32).map(|(key, value)| (key.clone(), match value {
                        Value::String(text) => json!(excerpt(text, scrub)),
                        Value::Number(_) | Value::Bool(_) | Value::Null => value.clone(),
                        value => json!(excerpt(&value.to_string(), scrub)),
                    })).collect::<serde_json::Map<_, _>>(),
                    _ => Default::default(),
                };
                Some(json!({"type":"tool_use","id":block["id"],"name":block["name"],"input":input}))
            }
            "tool_result" => {
                let text = match &block["content"] {
                    Value::String(text) => text.clone(),
                    Value::Array(parts) => parts.iter().filter_map(|part| match part["type"].as_str()? {
                        "text" => part["text"].as_str().map(str::to_owned),
                        "image" => Some("[image]".into()),
                        _ => None,
                    }).collect::<Vec<_>>().join("\n"),
                    _ => String::new(),
                };
                Some(json!({"type":"tool_result","tool_use_id":block["tool_use_id"],
                    "is_error":block["is_error"] == true,"content":excerpt(&text, scrub)}))
            }
            _ => None,
        }).collect();
        if !content.is_empty() { task.log.push(role, json!(content)); }
    }

    /// A subagent's log from row `after`. None for any other kind of task: the
    /// CLI keeps those outputs itself.
    pub(crate) fn agent_output(&self, id: &str, after: u64) -> Option<Value> {
        let task = self.tasks.iter().find(|task| task.id == id && task.kind == "agent")?;
        let mut reply = task.log.since(after);
        reply["running"] = json!(task.status == "running");
        Some(reply)
    }

    /// A command's output from position `after`. `value` is Claude's reply.
    pub(crate) fn command_output(&mut self, id: &str, value: &Value, after: u64, scrub: &dyn Fn(&str) -> Option<String>) -> Result<Value, String> {
        let task = self.tasks.iter_mut().find(|task| task.id == id).ok_or("Claude no longer keeps this task")?;
        let running = task.status == "running";
        task.output.read(value, !running, scrub)?;
        let mut reply = task.output.since(after);
        reply["running"] = json!(running);
        Ok(reply)
    }

    /// Whether a task is known, and whether it still runs.
    pub(crate) fn state(&self, id: &str) -> Option<bool> {
        self.tasks.iter().find(|task| task.id == id).map(|task| task.status == "running")
    }

    /// Work the turn was waiting for cannot outlive it. Children of a
    /// background agent can, so follow each row up to its root first.
    pub(crate) fn turn_ended(&mut self, now: u64) -> Change {
        let ended: Vec<String> = self.tasks.iter()
            .filter(|task| task.status == "running" && !self.in_background(task))
            .map(|task| task.id.clone()).collect();
        for task in &mut self.tasks {
            if ended.contains(&task.id) { task.finish("ended", now); }
        }
        if ended.is_empty() { return Change::None; }
        self.trim();
        Change::State
    }

    fn in_background(&self, task: &Task) -> bool {
        let mut current = task;
        for _ in 0..=self.tasks.len() {
            if current.background { return true; }
            let Some(parent) = current.parent.as_deref()
                .and_then(|id| self.tasks.iter().find(|task| task.id == id)) else { return false; };
            current = parent;
        }
        false
    }

    /// The task that ended last, to explain the turn Claude starts about it.
    pub(crate) fn latest_end(&self) -> Option<Value> {
        self.tasks.iter().filter(|task| task.ended_at.is_some()).max_by_key(|task| task.ended_at)
            .map(|task| json!({"title":task.title,"kind":task.kind,"status":task.status}))
    }

    pub(crate) fn any_running(&self) -> bool { self.tasks.iter().any(|task| task.status == "running") }

    /// The CLI process is gone and its tasks with it.
    pub(crate) fn clear(&mut self) -> Change {
        if self.tasks.is_empty() { return Change::None; }
        self.tasks.clear();
        Change::State
    }

    fn trim(&mut self) {
        let finished = self.tasks.iter().filter(|task| task.status != "running").count();
        let mut excess = finished.saturating_sub(MAX_FINISHED);
        if excess == 0 { return; }
        let mut ends: Vec<_> = self.tasks.iter().filter_map(|task| task.ended_at).collect();
        ends.sort_unstable();
        let cutoff = ends[excess - 1];
        self.tasks.retain(|task| {
            let drop = excess > 0 && task.ended_at.is_some_and(|end| end <= cutoff);
            if drop { excess -= 1; }
            !drop
        });
    }

    pub(crate) fn snapshot(&self) -> Value {
        let running = self.tasks.iter().filter(|task| task.status == "running").count();
        let mut shown = 0;
        let tasks: Vec<_> = self.tasks.iter().filter(|task| {
            if task.status != "running" { return true; }
            shown += 1;
            shown <= MAX_RUNNING
        }).map(Task::row).collect();
        json!({"running":running,"omitted":running.saturating_sub(MAX_RUNNING),"tasks":tasks})
    }
}

impl Task {
    fn finish(&mut self, status: &'static str, now: u64) {
        // The first end time is the real one; a later frame may refine the status.
        self.ended_at.get_or_insert(now);
        if self.status == "running" || self.status == "ended" { self.status = status; }
        self.activity.clear();
    }

    fn count(&mut self, usage: &Value) {
        if let Some(tokens) = usage["total_tokens"].as_u64() { self.tokens = Some(tokens); }
        if let Some(uses) = usage["tool_uses"].as_u64() { self.tool_uses = Some(uses); }
    }

    fn row(&self) -> Value {
        json!({"id":self.id,"parent_id":self.parent,"kind":self.kind,"title":self.title,
            "agent_type":self.agent_type,"activity":self.activity,"summary":self.summary,
            "status":self.status,"background":self.background,"started_at":self.started_at,
            "ended_at":self.ended_at,"total_tokens":self.tokens,"tool_uses":self.tool_uses,
            "accepts_messages":self.accepts_messages})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keep(text: &str) -> Option<String> { Some(text.to_owned()) }
    fn start(id: &str, kind: &str, background: bool, parent: Option<&str>) -> Value {
        json!({"type":"system","subtype":"task_started","task_id":id,"task_type":kind,
            "description":format!("title {id}"),"is_backgrounded":background,"parent_task_id":parent})
    }
    fn status(book: &TaskBook, id: &str) -> Option<String> {
        book.snapshot()["tasks"].as_array().unwrap().iter()
            .find(|row| row["id"] == id).map(|row| row["status"].as_str().unwrap().to_owned())
    }

    fn said(call: Option<&str>, kind: &str, content: Value) -> Value {
        json!({"type":kind,"parent_tool_use_id":call,"message":{"role":kind,"content":content}})
    }
    fn agent_with_log() -> TaskBook {
        let mut book = TaskBook::default();
        book.observe(&json!({"subtype":"task_started","task_id":"a1","task_type":"local_agent","tool_use_id":"call-1",
            "is_backgrounded":true,"accepts_messages":true,"description":"Map","prompt":"Map the parser"}), 1, &keep);
        book
    }

    #[test]
    fn a_subagent_log_holds_what_it_was_told_and_did_and_nothing_else() {
        let mut book = agent_with_log();
        book.log(&said(Some("call-1"), "assistant", json!([{"type":"thinking","thinking":"private"},
            {"type":"tool_use","id":"t1","name":"Bash","input":{"command":"cargo test"}}])), &keep);
        book.log(&said(Some("call-1"), "user", json!([{"type":"tool_result","tool_use_id":"t1",
            "content":[{"type":"text","text":"1 failed"},{"type":"image"}],"is_error":true}])), &keep);
        book.log(&said(Some("other"), "assistant", json!([{"type":"text","text":"another agent"}])), &keep);
        book.log(&said(None, "assistant", json!([{"type":"text","text":"the session itself"},
            {"type":"tool_use","name":"SendMessage","input":{"to":"a1","message":"Also check the lexer"}},
            {"type":"tool_use","name":"SendMessage","input":{"to":"unknown","message":"lost"}}])), &keep);
        let reply = book.agent_output("a1", 0).unwrap();
        assert_eq!(reply["rows"], json!([
            {"type":"user","message":{"role":"user","content":"Map the parser"}},
            {"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"cargo test"}}]}},
            {"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","is_error":true,"content":"1 failed\n[image]"}]}},
            {"type":"user","message":{"role":"user","content":"Also check the lexer"}}]));
        assert_eq!((reply["next"].as_u64(), reply["skipped"].as_bool(), reply["more"].as_bool(), reply["running"].as_bool()),
            (Some(4), Some(false), Some(false), Some(true)));
        assert_eq!(book.agent_output("a1", 3).unwrap()["rows"].as_array().unwrap().len(), 1, "only the news");
        assert_eq!(book.agent_output("a1", 4).unwrap()["rows"], json!([]));
        assert!(book.agent_output("nope", 0).is_none());
        assert_eq!(book.snapshot()["tasks"][0]["accepts_messages"], true);
        // A message wakes a finished agent under its old ID. Its log goes on.
        book.observe(&json!({"subtype":"task_notification","task_id":"a1","status":"completed"}), 5, &keep);
        assert_eq!(book.agent_output("a1", 4).unwrap()["running"], false);
        book.observe(&json!({"subtype":"task_started","task_id":"a1","task_type":"local_agent","tool_use_id":"call-2","prompt":"Map the parser"}), 6, &keep);
        book.log(&said(Some("call-2"), "assistant", json!([{"type":"text","text":"back again"}])), &keep);
        assert_eq!(book.agent_output("a1", 4).unwrap()["rows"][0]["message"]["content"][0]["text"], "back again");
    }

    #[test]
    fn a_long_subagent_log_stays_bounded_scrubbed_and_within_one_frame() {
        let mut book = agent_with_log();
        let scrub = |text: &str| Some(text.replace("hunter2", "[REDACTED]"));
        for index in 0..60 {
            let text = format!("{index} hunter2 {}", "\u{1}é".repeat(6000));
            book.log(&said(Some("call-1"), "assistant", json!([{"type":"text","text":text}])), &scrub);
        }
        assert!(book.tasks[0].log.bytes <= MAX_LOG);
        let (mut after, mut seen, mut replies) = (0, 0, 0);
        loop {
            let reply = book.agent_output("a1", after).unwrap();
            assert_eq!(reply["skipped"], replies == 0, "the oldest rows are gone, and the reply says so");
            assert!(!reply.to_string().contains("hunter2"));
            assert!(doxa_protocol::encode_line(&json!({"type":"reply","id":1,"ok":true,"data":reply}),
                doxa_protocol::Direction::ServerToClient).is_ok());
            seen += reply["rows"].as_array().unwrap().len();
            (after, replies) = (reply["next"].as_u64().unwrap(), replies + 1);
            if reply["more"] != true { break; }
        }
        assert_eq!((after, seen), (61, book.tasks[0].log.rows.len()));
        assert!(book.agent_output("a1", 999).unwrap()["rows"].as_array().unwrap().is_empty());
    }

    fn command() -> TaskBook {
        let mut book = TaskBook::default();
        book.observe(&start("b1", "local_bash", true, None), 1, &keep);
        book
    }
    fn tail(output: &str, total: u64) -> Value { json!({"output":output,"total_bytes":total}) }

    #[test]
    fn command_output_continues_where_the_client_stopped() {
        let mut book = command();
        let mut read = |value: &Value, after| book.command_output("b1", value, after, &keep).unwrap();
        assert_eq!(read(&tail("tick 1\ntick 2\n", 14), 0),
            json!({"text":"tick 1\ntick 2\n","next":14,"skipped":false,"more":false,"running":true}));
        assert_eq!(read(&tail("tick 1\ntick 2\n", 14), 7)["text"], "tick 2\n", "a second client has its own position");
        assert_eq!(read(&tail("tick 1\ntick 2\n", 14), 14)["text"], "");
        let late = read(&tail("half a line\nlater\n", 9000), 14);
        assert_eq!((late["text"].as_str(), late["next"].as_u64(), late["skipped"].as_bool()),
            (Some("a line\nlater\n"), Some(27), Some(true)), "missed a stretch");
        assert_eq!(read(&tail("later\nend\n", 9004), 27)["skipped"], false);
        let replaced = read(&tail("new\n", 4), 31);
        assert_eq!((replaced["text"].as_str(), replaced["next"].as_u64()), (Some("new\n"), Some(4)), "a replaced output starts over");
        assert_eq!(read(&tail("new\néé ", 9), 5)["text"], "é ", "never half a character");
        // 100 KB in parts of 8 KB: every reply fits, and the oldest text goes.
        let mut raw = String::from("new\néé ");
        while raw.len() < 100_000 {
            raw.push_str(&"0123456 ".repeat(1000));
            read(&tail(&raw[raw.len().saturating_sub(8 * 1024)..], raw.len() as u64), 0);
        }
        let mut seen = 0;
        let mut after = 0;
        loop {
            let reply = read(&tail(&raw[raw.len().saturating_sub(8 * 1024)..], raw.len() as u64), after);
            seen += reply["text"].as_str().unwrap().len();
            assert_eq!(reply["skipped"], after == 0);
            after = reply["next"].as_u64().unwrap();
            if reply["more"] != true { break; }
        }
        assert_eq!((seen, after), (MAX_OUTPUT, raw.len() as u64));
        assert!(book.command_output("b1", &json!({}), 0, &keep).is_err());
        assert!(book.command_output("gone", &tail("x", 1), 0, &keep).is_err());
        assert!(command().command_output("b1", &tail("x ", 2), 0, &|_| None).is_err(), "unscrubbed output is withheld");
    }

    #[test]
    fn no_way_of_reading_a_command_shows_a_secret_it_printed() {
        let key = format!("-----BEGIN PRIVATE KEY-----\n{}-----END PRIVATE KEY-----", "c2VjcmV0c2VjcmV0c2VjcmV0\n".repeat(6));
        // Stands in for LORE: whole secrets only, as its patterns need.
        let scrub = |text: &str| {
            let mut text = text.replace("opaque-account-key", "***").replace("password='two words'", "password='***'");
            while let Some(start) = text.find("-----BEGIN PRIVATE KEY-----") {
                let end = text[start..].find("-----END PRIVATE KEY-----").map_or(text.len(), |end| start + end + 25);
                text.replace_range(start..end, "[key]");
            }
            Some(text)
        };
        let raw = format!("start\ntoken opaque-account-key ok\npassword='two words'\n{key}\nend of output");
        let secret = |text: &str| ["opaque", "account-key", "words'", "c2VjcmV0"].iter().any(|part| text.contains(part));
        // Claude's reply after every byte, and after every ninth.
        for step in [1, 9] {
            let mut book = command();
            let (mut after, mut shown) = (0, String::new());
            for end in (1..raw.len()).step_by(step).chain([raw.len()]) {
                if end == raw.len() { book.observe(&json!({"subtype":"task_notification","task_id":"b1","status":"completed"}), 5, &keep); }
                let reply = book.command_output("b1", &tail(&raw[..end], end as u64), after, &scrub).unwrap();
                shown.push_str(reply["text"].as_str().unwrap());
                after = reply["next"].as_u64().unwrap();
            }
            assert_eq!(shown, "start\ntoken *** ok\npassword='***'\n[key]\nend of output");
            for after in 0..=shown.len() as u64 {
                let reply = book.command_output("b1", &tail(&raw, raw.len() as u64), after, &scrub).unwrap();
                assert!(!secret(reply["text"].as_str().unwrap()), "{reply}");
            }
        }
        // The first reply begins anywhere in a longer output.
        for start in 1..raw.len() {
            let mut book = command();
            let reply = book.command_output("b1", &tail(&raw[start..], raw.len() as u64 + 9000), 0, &scrub).unwrap();
            let text = reply["text"].as_str().unwrap();
            assert!(!text.contains("opaque") && !text.contains("account-key") && !text.contains("c2VjcmV0"), "{start}: {text}");
            assert_eq!(reply["skipped"], true);
        }
    }

    #[test]
    fn a_secret_across_the_cut_of_a_long_text_is_left_out() {
        let scrub = |text: &str| Some(text.replace("opaque-account-key", "***"));
        for before in 4096 - 20..4096 {
            let raw = format!("{}{} opaque-account-key {}", "word ".repeat(before / 5), "x".repeat(before % 5), "tail ".repeat(8000));
            assert!(!scrub_start(&raw, 4096, &scrub).unwrap().contains("opaque"), "{before}");
        }
        let raw = format!("{}opaque-account-key {}", "word ".repeat(6552), "tail ".repeat(8000));
        assert!(!excerpt(&raw, &scrub).contains("opaque"));
        assert!(excerpt(&raw, &scrub).ends_with("[cut at 8 KiB]"));
        assert_eq!(scrub_start("short opaque-account-key", 4096, &scrub).unwrap(), "short ***");
    }

    /// Frame order and fields recorded from Claude Code 2.1.346.
    #[test]
    fn recorded_agent_lifecycle_reports_activity_usage_and_result() {
        let mut book = TaskBook::default();
        let listed = json!({"subtype":"background_tasks_changed","tasks":[{"task_id":"a79c","task_type":"local_agent",
            "subagent_type":"general-purpose","description":"Background probe","start_time":100}]});
        assert_eq!(book.observe(&listed, 101, &keep), Change::State);
        assert_eq!(book.observe(&json!({"subtype":"task_started","task_id":"a79c","description":"Background probe",
            "subagent_type":"general-purpose","is_backgrounded":true,"task_type":"local_agent"}), 102, &keep), Change::State);
        let progress = json!({"subtype":"task_progress","task_id":"a79c","description":"Running Sleep",
            "usage":{"total_tokens":5429,"tool_uses":1}});
        assert_eq!(book.observe(&progress, 103, &keep), Change::Progress);
        assert_eq!(book.observe(&progress, 104, &keep), Change::None, "unchanged activity is not republished");
        let row = book.snapshot()["tasks"][0].clone();
        assert_eq!((row["activity"].as_str(), row["total_tokens"].as_u64(), row["started_at"].as_u64()),
            (Some("Running Sleep"), Some(5429), Some(100)));
        book.observe(&json!({"subtype":"task_updated","task_id":"a79c","patch":{"status":"completed"}}), 200, &keep);
        book.observe(&json!({"subtype":"task_notification","task_id":"a79c","status":"completed","summary":"PROBE OK"}), 201, &keep);
        book.observe(&json!({"subtype":"background_tasks_changed","tasks":[]}), 202, &keep);
        let snapshot = book.snapshot();
        assert_eq!(snapshot["running"], 0);
        assert_eq!(snapshot["tasks"].as_array().unwrap().len(), 1);
        assert_eq!((snapshot["tasks"][0]["status"].as_str(), snapshot["tasks"][0]["summary"].as_str(),
            snapshot["tasks"][0]["ended_at"].as_u64()), (Some("completed"), Some("PROBE OK"), Some(200)));
    }

    #[test]
    fn foreground_commands_stay_out_until_they_move_to_the_background() {
        let mut book = TaskBook::default();
        assert_eq!(book.observe(&start("b1", "local_bash", false, None), 1, &keep), Change::None);
        assert!(book.snapshot()["tasks"].as_array().unwrap().is_empty());
        book.observe(&json!({"subtype":"background_tasks_changed","tasks":[
            {"task_id":"b1","task_type":"local_bash","description":"build"}]}), 2, &keep);
        assert_eq!(status(&book, "b1").as_deref(), Some("running"));
    }

    #[test]
    fn a_turn_end_settles_foreground_agents_but_not_background_descendants() {
        let mut book = TaskBook::default();
        book.observe(&start("front", "local_agent", false, None), 1, &keep);
        book.observe(&start("back", "local_agent", true, None), 1, &keep);
        book.observe(&start("child", "local_agent", false, Some("back")), 1, &keep);
        assert_eq!(book.turn_ended(5), Change::State);
        assert_eq!(status(&book, "front").as_deref(), Some("ended"));
        assert_eq!(status(&book, "back").as_deref(), Some("running"));
        assert_eq!(status(&book, "child").as_deref(), Some("running"));
        assert_eq!(book.turn_ended(6), Change::None);
    }

    #[test]
    fn a_lost_end_frame_is_settled_by_the_next_list_and_refined_by_a_late_one() {
        let mut book = TaskBook::default();
        book.observe(&start("b1", "local_bash", true, None), 1, &keep);
        book.observe(&json!({"subtype":"background_tasks_changed","tasks":[]}), 2, &keep);
        assert_eq!(status(&book, "b1").as_deref(), Some("ended"));
        book.observe(&json!({"subtype":"task_notification","task_id":"b1","status":"failed","summary":"exit 1"}), 3, &keep);
        assert_eq!(status(&book, "b1").as_deref(), Some("failed"));
        assert_eq!(book.observe(&json!({"subtype":"background_tasks_changed","tasks":[
            {"task_id":"b1","task_type":"local_bash"}]}), 4, &keep), Change::None, "a late list cannot revive a task");
    }

    #[test]
    fn a_continued_agent_runs_again_under_its_original_id() {
        let mut book = TaskBook::default();
        book.observe(&start("a1", "local_agent", true, None), 1, &keep);
        book.observe(&json!({"subtype":"task_notification","task_id":"a1","status":"completed"}), 2, &keep);
        book.observe(&start("a1", "local_agent", true, None), 9, &keep);
        let row = book.snapshot()["tasks"][0].clone();
        assert_eq!((row["status"].as_str(), row["started_at"].as_u64(), row["ended_at"].is_null()),
            (Some("running"), Some(9), true));
    }

    #[test]
    fn snapshots_are_bounded_scrubbed_and_refuse_unsafe_ids() {
        let mut book = TaskBook::default();
        let scrub = |text: &str| Some(text.replace("sk-secret", "[redacted]"));
        for index in 0..60 {
            let mut frame = start(&format!("t{index}"), "local_agent", true, None);
            frame["description"] = json!(format!("sk-secret\n{}", "ü".repeat(4000)));
            book.observe(&frame, index, &scrub);
        }
        for index in 0..30 {
            book.observe(&json!({"subtype":"task_notification","task_id":format!("t{index}"),
                "status":"completed","summary":"é".repeat(4000)}), 100 + index, &scrub);
        }
        let snapshot = book.snapshot();
        assert_eq!((snapshot["running"].as_u64(), snapshot["omitted"].as_u64()), (Some(30), Some(6)));
        assert_eq!(snapshot["tasks"].as_array().unwrap().len(), MAX_RUNNING + MAX_FINISHED);
        assert!(snapshot.to_string().len() < 32 * 1024, "{}", snapshot.to_string().len());
        assert!(!snapshot.to_string().contains("sk-secret"));
        assert!(status(&book, "t29").is_some() && status(&book, "t0").is_none(), "the oldest finished rows go first");
        for id in ["", "../x", "a b", "a\u{1b}"] {
            assert_eq!(book.observe(&start(id, "local_agent", true, None), 1, &scrub), Change::None);
        }
        let mut failed = TaskBook::default();
        failed.observe(&start("x", "local_agent", true, None), 1, &|_| None);
        assert_eq!(failed.snapshot()["tasks"][0]["title"], "[unavailable]");
    }
}
