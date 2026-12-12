//! Track the subagents and background commands Claude Code reports.
//!
//! The CLI reports tasks in `system` frames, which keep arriving after the turn
//! that started them has ended. This book turns them into one bounded snapshot
//! that clients can replace wholesale.
use serde_json::{json, Value};

const MAX_RUNNING: usize = 24;
const MAX_FINISHED: usize = 10;
const MAX_TITLE: usize = 160;
const MAX_SUMMARY: usize = 240;

/// How urgently a changed snapshot should reach clients.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Change { None, Progress, State }

#[derive(Clone, Debug)]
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

/// Scrub, flatten to one line and cut on a character boundary.
fn label(value: &Value, limit: usize, scrub: &dyn Fn(&str) -> Option<String>) -> String {
    let Some(raw) = value.as_str().filter(|text| !text.trim().is_empty()) else { return String::new(); };
    let mut end = raw.len().min(4096);
    while !raw.is_char_boundary(end) { end -= 1; }
    let Some(clean) = scrub(&raw[..end]) else { return "[unavailable]".into(); };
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
        };
        // A continued agent reuses its ID, so a start always replaces the row.
        match self.tasks.iter_mut().find(|old| old.id == task.id) {
            Some(old) => {
                let started_at = if old.status == "running" { old.started_at } else { now };
                *old = Task { started_at, ..task };
            }
            None => self.tasks.push(task),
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
                        ended_at: None, tokens: None, tool_uses: None,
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
            "ended_at":self.ended_at,"total_tokens":self.tokens,"tool_uses":self.tool_uses})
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
