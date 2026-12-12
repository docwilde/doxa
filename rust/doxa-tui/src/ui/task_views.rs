//! A tab for one background task: its output while it runs, and the ways to
//! reach it. A command can be stopped. A subagent also takes messages.
//!
//! The tab's ID is no session ID, so session code passes it by. It sits beside
//! the session that owns the task, follows it to another pane and closes with
//! it. It is never saved with the layout.
use super::{App, Focus, Session, MAX_PENDING_PROMPTS};
use crate::bridge::WorkerCommand;
use crate::transport::TranscriptSnapshot;
use serde_json::Value;
use std::time::{Duration, Instant};

const PREFIX: &str = "task:";
const POLL: Duration = Duration::from_secs(1);
/// After a refusal or a lost connection.
const RETRY: Duration = Duration::from_secs(5);
const MAX_OUTPUT: usize = 256 * 1024;
const MAX_ROWS: usize = 2000;

/// A colon never occurs in a session ID.
pub(crate) fn is_task_tab(id: &str) -> bool { id.starts_with(PREFIX) }

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct TaskView {
    pub(super) session: String,
    pub(super) task: String,
    /// What the tab shows, in the transcript's own format.
    pub(super) transcript: String,
    title: String,
    agent: bool,
    accepts_messages: bool,
    running: bool,
    after: u64,
    rows: Vec<Value>,
    output: String,
    gap: bool,
    asked: bool,
    due: Option<Instant>,
    settled: bool,
    problem: Option<String>,
    stop_armed: bool,
}

/// Plain text from terminal output: no escape sequences, and a line rewritten
/// with carriage returns (a progress bar) only in its last state.
fn plain(raw: &str) -> String {
    let mut text = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\u{1b}' => match chars.next() {
                Some('[') => { for ch in chars.by_ref() { if ('\u{40}'..='\u{7e}').contains(&ch) { break; } } }
                Some(']' | 'P' | '_' | '^') => while let Some(ch) = chars.next() {
                    if ch == '\u{7}' { break; }
                    if ch == '\u{1b}' { chars.next_if_eq(&'\\'); break; }
                },
                Some('(' | ')' | '#') => { chars.next(); }
                _ => {}
            },
            '\r' if chars.peek() == Some(&'\n') => {}
            // Nothing after the return yet: the line still stands as it is.
            '\r' if chars.peek().is_none() => {}
            '\r' => text.truncate(text.rfind('\n').map_or(0, |end| end + 1)),
            '\u{8}' => { if !text.ends_with('\n') { text.pop(); } }
            ch => text.push(ch),
        }
    }
    crate::markdown::sanitize(&text)
}

/// A code block whose fence no line of the text can close.
fn fenced(text: &str) -> String {
    let longest = text.lines().map(|line| line.trim_start().chars().take_while(|ch| *ch == '`').count()).max().unwrap_or(0);
    let fence = "`".repeat(longest.max(2) + 1);
    format!("{fence}text\n{}\n{fence}", text.trim_end_matches('\n'))
}

impl TaskView {
    fn new(session: &str, task: &str) -> Self {
        Self { session: session.into(), task: task.into(), transcript: String::new(), title: String::new(), agent: false,
            accepts_messages: false, running: true, after: 0, rows: Vec::new(), output: String::new(), gap: false,
            asked: false, due: None, settled: false, problem: None, stop_armed: false }
    }

    pub(super) fn takes_messages(&self) -> bool { self.agent && self.accepts_messages && self.running }

    fn render(&mut self) {
        let gap = if self.gap { "*Earlier output is not shown.*\n\n" } else { "" };
        self.transcript = if self.agent {
            let mut bytes = Vec::new();
            for row in &self.rows {
                bytes.extend(row.to_string().into_bytes());
                bytes.push(b'\n');
            }
            format!("{gap}{}", crate::history::render(&TranscriptSnapshot { bytes, ..TranscriptSnapshot::default() }))
        } else {
            let text = plain(&self.output);
            if text.trim().is_empty() { String::new() } else { format!("{gap}{}", fenced(&text)) }
        };
    }

    /// Returns whether anything new arrived.
    fn take(&mut self, reply: &Value) -> bool {
        let next = reply["next"].as_u64().unwrap_or(self.after);
        let news = next != self.after;
        if next < self.after { self.output.clear(); self.gap = false; }
        self.gap |= reply["skipped"] == true && self.after > 0 || reply["skipped"] == true && self.output.is_empty() && self.rows.is_empty();
        if let Some(rows) = reply["rows"].as_array() {
            self.rows.extend(rows.iter().cloned());
            if self.rows.len() > MAX_ROWS { self.rows.drain(..self.rows.len() - MAX_ROWS); self.gap = true; }
        }
        if let Some(text) = reply["text"].as_str() {
            self.output.push_str(text);
            if self.output.len() > MAX_OUTPUT {
                let mut cut = self.output.len() - MAX_OUTPUT;
                while !self.output.is_char_boundary(cut) { cut += 1; }
                cut += self.output[cut..].find('\n').map_or(0, |line| line + 1);
                self.output.drain(..cut);
                self.gap = true;
            }
        }
        self.after = next;
        if news { self.render(); }
        news
    }
}

impl App {
    pub(super) fn task_view(&self, id: &str) -> Option<&TaskView> { self.task_views.get(id) }

    /// The session whose state belongs beside this tab: itself, or the owner
    /// of the task it shows.
    pub(super) fn tab_session<'a>(&'a self, id: &'a str) -> &'a str {
        self.task_views.get(id).map_or(id, |view| view.session.as_str())
    }

    pub(crate) fn saved_tab_for<'a>(&'a self, id: &'a str) -> &'a str { self.tab_session(id) }

    pub(super) fn active_task_tab(&self) -> Option<String> {
        self.groups.get(self.active_group)?.active_id().filter(|id| self.task_views.contains_key(*id)).map(str::to_owned)
    }

    /// Open a task's tab next to its session, or go to the one already open.
    pub(super) fn open_task_view(&mut self, session: &str, task: &str) {
        let id = format!("{PREFIX}{session}:{task}");
        let Some(group) = self.groups.iter().position(|group| group.tabs.iter().any(|tab| tab == session)) else {
            self.notice = "Open the session to see its tasks".into();
            return;
        };
        self.task_picker = None;
        self.active_group = group;
        let position = match self.groups[group].tabs.iter().position(|tab| *tab == id) {
            Some(position) => position,
            None => {
                let owner = self.groups[group].tabs.iter().position(|tab| tab == session).unwrap_or(0);
                // After the session's other task tabs, in the order opened.
                let position = owner + 1 + self.groups[group].tabs[owner + 1..].iter()
                    .take_while(|tab| self.tab_session(tab) == session).count();
                self.task_views.insert(id.clone(), TaskView::new(session, task));
                self.groups[group].tabs.insert(position, id.clone());
                position
            }
        };
        self.groups[group].active = position;
        self.groups[group].scroll = 0;
        self.focus = Focus::Prompt;
        self.refresh_task_view(&id);
    }

    /// Take title and state from the session's task list.
    fn refresh_task_view(&mut self, id: &str) -> bool {
        let Some(view) = self.task_views.get(id) else { return false; };
        let before = view.clone();
        let known = self.listed_task(&view.session, &view.task).map(|task| task.view_facts());
        // The list went with the session's Claude process, or it dropped the
        // task from its history. Either way nothing more will come.
        let connected = self.background_tasks.contains_key(&view.session);
        let view = self.task_views.get_mut(id).expect("present above");
        match known {
            Some((title, agent, accepts, running)) => {
                // A message can wake a finished agent.
                if running && !view.running { view.settled = false; view.due = None; }
                (view.title, view.agent, view.accepts_messages, view.running) = (title, agent, accepts, running);
            }
            None if connected => { view.running = false; view.settled = true; }
            None => {}
        }
        let moot = !view.running && std::mem::replace(&mut view.stop_armed, false);
        let changed = *view != before;
        if moot && self.notice.starts_with("Select Stop again") { self.notice.clear(); }
        changed
    }

    /// Keep the tabs in step with their sessions, and ask for news about the
    /// tasks on screen. A hidden tab catches up when it is shown again.
    pub(super) fn poll_task_views(&mut self, now: Instant) -> bool {
        if self.task_views.is_empty() { return false; }
        let mut changed = false;
        for group in &mut self.groups {
            let active = group.tabs.get(group.active).cloned();
            let orphans: Vec<_> = group.tabs.iter().filter(|tab| self.task_views.get(*tab)
                .is_some_and(|view| !group.tabs.contains(&view.session))).cloned().collect();
            if orphans.is_empty() { continue; }
            group.tabs.retain(|tab| !orphans.contains(tab));
            group.active = active.and_then(|id| group.tabs.iter().position(|tab| *tab == id))
                .unwrap_or_else(|| group.active.min(group.tabs.len().saturating_sub(1)));
            changed = true;
        }
        let groups = &self.groups;
        self.task_views.retain(|id, _| groups.iter().any(|group| group.tabs.contains(id)));
        let ids: Vec<_> = self.task_views.keys().cloned().collect();
        for id in ids {
            changed |= self.refresh_task_view(&id);
            let shown = self.groups.iter().any(|group| group.active_id() == Some(id.as_str()));
            let Some(view) = self.task_views.get_mut(&id) else { continue; };
            if !shown || view.asked || view.settled || view.due.is_some_and(|due| now < due) { continue; }
            view.asked = true;
            self.pending_queue_commands.push(WorkerCommand::TaskOutput(view.session.clone(), view.task.clone(), view.after));
        }
        changed
    }

    pub(super) fn task_output_reply(&mut self, frame: &Value) -> bool {
        let (Some(session), Some(task)) = (frame["session_id"].as_str(), frame["task_id"].as_str()) else { return false; };
        let Some(view) = self.task_views.get_mut(&format!("{PREFIX}{session}:{task}")) else { return false; };
        view.asked = false;
        let now = Instant::now();
        if frame["ok"] != true {
            let reason = super::safe_label(frame["error"].as_str().unwrap_or("daemon refused"));
            let reason = if reason.contains("get_task_output") {
                "this version of Claude Code cannot show a command's output".into()
            } else { reason };
            view.settled = !view.running;
            view.due = Some(now + RETRY);
            let changed = view.problem.as_ref() != Some(&reason);
            view.problem = Some(reason);
            return changed;
        }
        let cleared = view.problem.take().is_some();
        let news = view.take(&frame["output"]);
        // Read once more after the end, so the last lines are not lost.
        if frame["output"]["running"] == false && !news { view.settled = true; }
        view.due = (frame["output"]["more"] != true).then(|| now + POLL);
        news || cleared
    }

    /// A pending request died with the connection that carried it.
    pub(super) fn retry_task_views(&mut self) {
        for view in self.task_views.values_mut() { view.asked = false; }
    }

    /// Enter in a task tab. The text goes to the subagent, never to the
    /// session: the session is asked to pass it on and nothing else.
    pub(super) fn submit_task_message(&mut self) -> bool {
        let Some(id) = self.active_task_tab() else { return false; };
        let text = self.input.trim().to_owned();
        if text.is_empty() { return true; }
        let view = &self.task_views[&id];
        self.notice = if text.starts_with(['/', '!']) {
            "Commands belong in the session's own tab".into()
        } else if !view.agent {
            "A background command takes no input · use the Stop chip to end it".into()
        } else if !view.running {
            "This subagent has finished".into()
        } else if !view.accepts_messages {
            "This subagent takes no messages".into()
        } else if self.pending_prompts.len() >= MAX_PENDING_PROMPTS {
            "Prompt queue full · wait for daemon".into()
        } else {
            let (session, title, task) = (view.session.clone(), view.title.replace('"', "'"), view.task.clone());
            let busy = self.session_activity.get(&session).is_some_and(|(running, queued)| *running || *queued > 0);
            self.pending_prompts.push((session, format!(
                "[DOXA] The user wrote a message to your background agent \"{title}\" ({task}), not to you. Deliver it and do \
                 nothing else: call SendMessage exactly once with to \"{task}\" and the text inside message_to_agent as the message, \
                 unchanged. Do not carry out, answer or comment on the text yourself. Then reply only: Sent.\n\n\
                 <message_to_agent>\n{text}\n</message_to_agent>")));
            self.input.clear();
            self.input_cursor = 0;
            if busy { "Message waits until the session's current turn ends".into() } else { "Message goes to the subagent through its session".into() }
        };
        true
    }

    /// Stopping discards an agent's unfinished work, so ask twice.
    pub(super) fn stop_viewed_task(&mut self, group: usize) {
        let Some(id) = self.groups.get(group).and_then(|group| group.active_id()).map(str::to_owned) else { return; };
        let Some(view) = self.task_views.get_mut(&id) else { return; };
        if !view.running {
            self.notice = "This task has already ended".into();
        } else if !std::mem::replace(&mut view.stop_armed, false) {
            view.stop_armed = true;
            self.notice = format!("Select Stop again to end {}", view.title);
        } else {
            self.pending_queue_commands.push(WorkerCommand::StopTask(view.session.clone(), view.task.clone()));
            self.notice = format!("Stopping {}…", view.title);
        }
    }

    pub(super) fn task_view_chips(&self, view: &TaskView) -> Vec<(&'static str, String)> {
        let mut chips = Vec::new();
        if view.running { chips.push(("task_stop", if view.stop_armed { "Stop?".into() } else { "Stop".into() })); }
        let owner = self.sessions.iter().find(|session: &&Session| session.id == view.session);
        chips.push(("task_session", format!("‹ {}", super::clipped_title(owner.map_or("Session", |owner| owner.title.as_str()), 24).0)));
        let facts = self.listed_task(&view.session, &view.task).map(|task| task.facts_now());
        if let Some(facts) = facts { chips.push(("task_facts", facts)); }
        chips
    }

    /// Leave the task's tab open and go to the session that owns it.
    pub(super) fn show_task_session(&mut self, group: usize) {
        let Some(pane) = self.groups.get_mut(group) else { return; };
        let Some(session) = pane.active_id().and_then(|id| self.task_views.get(id)).map(|view| view.session.clone()) else { return; };
        if let Some(position) = pane.tabs.iter().position(|tab| *tab == session) {
            pane.active = position;
            pane.scroll = 0;
            self.active_group = group;
            self.focus = Focus::Prompt;
        }
    }

    /// Close the active tab if it shows a task. The task goes on.
    pub(super) fn close_task_tab(&mut self) -> bool {
        let Some(id) = self.active_task_tab() else { return false; };
        let session = self.task_views[&id].session.clone();
        let pane = &mut self.groups[self.active_group];
        pane.tabs.retain(|tab| *tab != id);
        pane.active = pane.tabs.iter().position(|tab| *tab == session)
            .unwrap_or_else(|| pane.active.min(pane.tabs.len().saturating_sub(1)));
        pane.scroll = 0;
        let running = self.task_views.remove(&id).is_some_and(|view| view.running);
        self.input_drafts.retain(|(_, tab), _| *tab != id);
        self.notice = if running { "Task tab closed · the task keeps running".into() } else { "Task tab closed".into() };
        self.focus = Focus::Prompt;
        true
    }

    /// Take a session's task tabs out of a pane, in order.
    pub(super) fn lift_task_tabs(&mut self, group: usize, session: &str) -> Vec<String> {
        let (lifted, kept) = std::mem::take(&mut self.groups[group].tabs).into_iter()
            .partition(|tab| self.task_views.get(tab).is_some_and(|view| view.session == session));
        self.groups[group].tabs = kept;
        lifted
    }

    pub(super) fn task_tab_title(view: &TaskView) -> String {
        let title = super::clipped_title(if view.title.is_empty() { "Task" } else { &view.title }, 28).0;
        format!("{} {title}", if view.agent { '◆' } else { '$' })
    }

    /// The line below the output: why it stopped coming, or that none came yet.
    pub(super) fn task_note(view: &TaskView) -> Option<String> {
        if let Some(problem) = &view.problem { return Some(format!("Output unavailable · {problem}")); }
        if !view.transcript.trim().is_empty() { return None; }
        Some(if !view.running { "No output." }
            else if view.agent { "The subagent has not reported anything yet…" }
            else { "Waiting for output…" }.into())
    }

    pub(super) fn task_status(view: &TaskView) -> &'static str {
        if !view.running { "Ended" } else if view.problem.is_some() { "Output unavailable" } else { "Live" }
    }

    pub(super) fn task_prompt_title(view: &TaskView, focused: bool) -> &'static str {
        match (view.takes_messages(), focused) {
            (true, true) => " Message to this subagent ● ",
            (true, false) => " Message to this subagent ",
            _ if view.agent && !view.running => " Subagent finished · read-only ",
            _ => " Read-only ",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{DaemonUpdate, PaneGroup};
    use super::*;
    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    use ratatui::{backend::TestBackend, Terminal};
    use serde_json::json;

    const WIDTH: u16 = 130;
    const HEIGHT: u16 = 34;

    fn app(sessions: &[&str]) -> App {
        let mut app = App::default();
        app.preferences.set_for_test("nerd_font", "0");
        app.handle(Event::Resize(WIDTH, HEIGHT));
        app.sidebar_auto = false;
        app.rail_visible = true;
        for id in sessions {
            app.apply_update(DaemonUpdate::Upsert(Session { id: (*id).into(), title: format!("Title {id}"),
                collection: "Work".into(), transcript: format!("Talk of {id}"), status: "Ready".into() }));
        }
        app.groups[0].tabs = sessions.iter().map(|id| (*id).to_owned()).collect();
        app
    }
    fn tasks(app: &mut App, session: &str, rows: &[(&str, &str, &str)]) {
        let running = rows.iter().filter(|row| row.2 == "running").count();
        let rows: Vec<_> = rows.iter().map(|(id, kind, status)| json!({"id":id,"kind":kind,"title":format!("Job {id}"),
            "status":status,"started_at":1,"ended_at":if *status == "running" { Value::Null } else { json!(2) },
            "accepts_messages":*kind == "agent"})).collect();
        app.apply_daemon_frame(&json!({"type":"event","session_id":session,"event":{"type":"background_tasks",
            "data":{"running":running,"omitted":0,"tasks":rows}}}));
    }
    /// The request the app makes now, if any.
    fn asked(app: &mut App) -> Option<(String, String, u64)> {
        app.poll_task_views(Instant::now() + Duration::from_secs(60));
        let found = app.pending_queue_commands.iter().find_map(|command| match command {
            WorkerCommand::TaskOutput(session, task, after) => Some((session.clone(), task.clone(), *after)), _ => None });
        app.pending_queue_commands.clear();
        found
    }
    fn answer(app: &mut App, task: &str, output: Value) -> bool {
        app.apply_daemon_frame(&json!({"type":"task_output_reply","session_id":"s","task_id":task,"ok":true,"output":output}))
    }
    fn screen(app: &App) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(WIDTH, HEIGHT)).unwrap();
        terminal.draw(|frame| app.draw(frame)).unwrap();
        let buffer = terminal.backend().buffer();
        (0..HEIGHT).map(|y| (0..WIDTH).map(|x| buffer[(x, y)].symbol()).collect()).collect()
    }
    fn shows(app: &App, text: &str) -> bool { screen(app).iter().any(|line| line.contains(text)) }
    fn key(app: &mut App, code: KeyCode) { app.handle(Event::Key(KeyEvent::new(code, KeyModifiers::NONE))); }
    fn type_text(app: &mut App, text: &str) { for ch in text.chars() { key(app, KeyCode::Char(ch)); } }
    fn click(app: &mut App, text: &str) {
        let (row, line) = screen(app).into_iter().enumerate().find(|(_, line)| line.contains(text)).unwrap_or_else(|| panic!("{text} on screen"));
        let column = line[..line.find(text).unwrap()].chars().count() as u16 + 1;
        app.handle(Event::Mouse(MouseEvent { kind: MouseEventKind::Down(MouseButton::Left), column, row: row as u16, modifiers: KeyModifiers::NONE }));
    }

    #[test]
    fn selecting_a_command_opens_a_tab_that_follows_its_output() {
        let mut app = app(&["s", "t"]);
        tasks(&mut app, "s", &[("b1", "shell", "running")]);
        click(&mut app, "$ Job b1");
        assert_eq!(app.groups[0].tabs, ["s", "task:s:b1", "t"], "next to the session it belongs to");
        assert!(app.task_picker.is_none() && shows(&app, "Waiting for output") && shows(&app, "Read-only"));
        assert_eq!(asked(&mut app), Some(("s".into(), "b1".into(), 0)));
        assert_eq!(asked(&mut app), None, "one request at a time");
        assert!(answer(&mut app, "b1", json!({"text":"tick 1\n\u{1b}[32mtick 2\u{1b}[0m\n","next":14,"skipped":false,"running":true})));
        assert!(shows(&app, "tick 1") && shows(&app, "tick 2") && !shows(&app, "[32m"), "{:#?}", screen(&app));
        assert_eq!(asked(&mut app), Some(("s".into(), "b1".into(), 14)), "only the news");
        answer(&mut app, "b1", json!({"text":"tick 3\n","next":21,"skipped":false,"running":true}));
        assert!(shows(&app, "tick 1") && shows(&app, "tick 3"));
        // The end: one more read for the last lines, then silence.
        tasks(&mut app, "s", &[("b1", "shell", "completed")]);
        assert!(asked(&mut app).is_some());
        answer(&mut app, "b1", json!({"text":"done\n","next":26,"skipped":false,"running":false}));
        assert!(asked(&mut app).is_some());
        answer(&mut app, "b1", json!({"text":"","next":26,"skipped":false,"running":false}));
        assert_eq!(asked(&mut app), None);
        assert!(shows(&app, "done") && shows(&app, " Ended"));
    }

    #[test]
    fn a_subagent_tab_reads_like_a_conversation_and_takes_messages() {
        let mut app = app(&["s"]);
        tasks(&mut app, "s", &[("a1", "agent", "running")]);
        app.open_task_view("s", "a1");
        assert!(asked(&mut app).is_some());
        answer(&mut app, "a1", json!({"rows":[{"type":"user","message":{"role":"user","content":"Map the parser"}},
            {"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Reading it now."},
                {"type":"tool_use","id":"t1","name":"Bash","input":{"command":"cargo test"}}]}}],
            "next":2,"skipped":false,"more":false,"running":true}));
        // The keyboard unfolds its tool calls as in a session's tab.
        app.focus = Focus::Transcript;
        screen(&app);
        key(&mut app, KeyCode::Enter);
        assert!(shows(&app, "Bash · running"), "{:#?}", screen(&app));
        app.focus = Focus::Prompt;
        for text in ["Map the parser", "Reading it now.", "Bash", "Message to this subagent"] { assert!(shows(&app, text), "{text}\n{:#?}", screen(&app)); }
        type_text(&mut app, "Also check the lexer");
        key(&mut app, KeyCode::Enter);
        let (session, prompt) = app.pending_prompts.pop().unwrap();
        assert_eq!(session, "s", "the session passes it on");
        assert!(prompt.contains("to \"a1\"") && prompt.contains("not to you") && prompt.contains("<message_to_agent>\nAlso check the lexer\n</message_to_agent>"), "{prompt}");
        assert!(app.input.is_empty());
        // Nothing typed here may reach the session as a request of its own.
        for (text, notice) in [("/clear", "session's own tab"), ("!rm -rf x", "session's own tab")] {
            type_text(&mut app, text);
            key(&mut app, KeyCode::Enter);
            assert!(app.notice.contains(notice), "{}", app.notice);
            assert!(app.pending_prompts.is_empty() && app.local_shell_jobs.is_empty());
            assert_eq!(app.input, text, "kept for the right tab");
            app.input.clear();
            app.input_cursor = 0;
        }
        tasks(&mut app, "s", &[("a1", "agent", "completed")]);
        app.poll_task_views(Instant::now());
        type_text(&mut app, "too late");
        key(&mut app, KeyCode::Enter);
        assert!(app.pending_prompts.is_empty() && app.notice.contains("finished") && app.input == "too late");
        // A message through the session can wake it again.
        tasks(&mut app, "s", &[("a1", "agent", "running")]);
        assert!(asked(&mut app).is_some());
    }

    #[test]
    fn a_command_tab_cannot_send_and_stops_only_on_the_second_press() {
        let mut app = app(&["s"]);
        tasks(&mut app, "s", &[("b1", "shell", "running")]);
        app.open_task_view("s", "b1");
        app.poll_task_views(Instant::now());
        app.pending_queue_commands.clear();
        type_text(&mut app, "hello");
        key(&mut app, KeyCode::Enter);
        assert!(app.pending_prompts.is_empty() && app.notice.contains("takes no input"), "{}", app.notice);
        click(&mut app, " Stop ");
        assert!(app.pending_queue_commands.is_empty() && shows(&app, "Stop?"));
        click(&mut app, " Stop? ");
        assert!(matches!(app.pending_queue_commands.pop(), Some(WorkerCommand::StopTask(session, task)) if session == "s" && task == "b1"));
        click(&mut app, "‹ Title s");
        assert_eq!(app.groups[0].active_id(), Some("s"));
        assert!(app.groups[0].tabs.contains(&"task:s:b1".to_owned()));
    }

    #[test]
    fn task_tabs_live_and_die_with_their_session_and_are_never_saved() {
        let mut app = app(&["s", "t"]);
        tasks(&mut app, "s", &[("b1", "shell", "running"), ("a1", "agent", "running")]);
        let saved = crate::ui_state::LayoutSignature::capture(&app);
        app.open_task_view("s", "b1");
        app.open_task_view("s", "a1");
        app.open_task_view("s", "b1");
        assert_eq!(app.groups[0].tabs, ["s", "task:s:b1", "task:s:a1", "t"], "opening twice goes to the same tab");
        app.groups[0].active = 0;
        assert!(crate::ui_state::LayoutSignature::capture(&app) == saved, "a task tab is not part of the layout");
        // Moving the session takes its task tabs along.
        app.groups[1] = PaneGroup { tabs: Vec::new(), active: 0, scroll: 0 };
        assert!(app.move_active_tab(1));
        assert_eq!((app.groups[0].tabs.clone(), app.groups[1].tabs.clone()),
            (vec!["t".to_owned()], vec!["s".to_owned(), "task:s:b1".into(), "task:s:a1".into()]));
        // Closing a task tab goes back to the session and leaves the task alone.
        app.groups[1].active = 1;
        app.detach_active_tab();
        assert_eq!((app.groups[1].tabs.len(), app.groups[1].active), (2, 0));
        assert!(app.detached_this_run.is_empty() && app.pending_queue_commands.is_empty() && app.notice.contains("keeps running"));
        // Closing the session closes the rest.
        app.detach_active_tab();
        app.poll_task_views(Instant::now());
        assert!(app.task_views.is_empty() && app.groups.iter().all(|group| !group.tabs.iter().any(|tab| is_task_tab(tab))));
        assert_eq!(app.detached_this_run, ["s"]);
    }

    #[test]
    fn only_tasks_on_screen_are_read_and_failures_say_why() {
        let mut app = app(&["s"]);
        tasks(&mut app, "s", &[("b1", "shell", "running")]);
        app.open_task_view("s", "b1");
        app.groups[0].active = 0;
        assert_eq!(asked(&mut app), None, "a hidden tab costs nothing");
        app.groups[0].active = 1;
        assert!(asked(&mut app).is_some());
        app.apply_daemon_frame(&json!({"type":"task_output_reply","session_id":"s","task_id":"b1","ok":false,
            "error":"Claude refused setting or control request: Unsupported control request subtype: get_task_output"}));
        assert!(shows(&app, "Output unavailable · this version of Claude Code cannot show"), "{:#?}", screen(&app));
        app.poll_task_views(Instant::now());
        assert!(app.pending_queue_commands.is_empty(), "no hammering after a refusal");
        assert!(asked(&mut app).is_some());
        answer(&mut app, "b1", json!({"text":"fine\n","next":5,"skipped":false,"running":true}));
        assert!(shows(&app, "fine") && !shows(&app, "unavailable"));
        // The session's Claude process ended and its tasks with it.
        tasks(&mut app, "s", &[]);
        assert_eq!(asked(&mut app), None);
        assert!(shows(&app, "fine") && shows(&app, " Ended"), "what was read stays readable");
    }

    #[test]
    fn terminal_output_becomes_safe_plain_text() {
        for (raw, text) in [
            ("a\r\nb\r\n", "a\nb\n"),
            ("10%\r50%\r100%\ndone", "100%\ndone"),
            ("10%\r", "10%"),
            ("\u{1b}[1;31mred\u{1b}[0m \u{1b}]0;title\u{7}x \u{1b}]8;;http://e\u{1b}\\link", "red x link"),
            ("ab\u{8}c", "ac"),
            ("cut \u{1b}[3", "cut "),
        ] { assert_eq!(plain(raw), text, "{raw:?}"); }
        assert_eq!(fenced("plain\n"), "```text\nplain\n```");
        assert_eq!(fenced("```\ninner\n```"), "````text\n```\ninner\n```\n````");
        let mut view = TaskView::new("s", "b1");
        for _ in 0..40 { view.after = 1; view.take(&json!({"text":format!("{}\n", "é".repeat(5000)),"next":2})); }
        assert!(view.output.len() <= MAX_OUTPUT && view.gap && view.transcript.starts_with("*Earlier output"));
    }
}
