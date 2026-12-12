//! Subagents and background commands: status chip, rail children and `/tasks`.
use super::{clipped_title, safe_label, App, Focus, RailRow};
use crate::theme;
use crossterm::event::{KeyCode, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    layout::{Position, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph},
    Frame,
};
use serde_json::Value;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use unicode_width::UnicodeWidthStr;

const MAX_ROWS: usize = 64;
/// A busy session must not push every other session out of the rail.
const MAX_RAIL_TASKS: usize = 5;
const CLOCK_INTERVAL: Duration = Duration::from_secs(1);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Task {
    pub(super) id: String,
    parent: Option<String>,
    depth: usize,
    kind: String,
    title: String,
    agent_type: String,
    activity: String,
    summary: String,
    status: String,
    started_at: u64,
    ended_at: Option<u64>,
    tokens: Option<u64>,
    accepts_messages: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct TaskList {
    pub(super) running: usize,
    omitted: usize,
    tasks: Vec<Task>,
}

#[derive(Debug)]
pub(super) struct TaskPicker {
    session_id: String,
    /// Selection follows the task, not its position: rows move as work ends.
    selected: Option<String>,
    armed: Option<String>,
    stopping: Option<String>,
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |elapsed| elapsed.as_millis() as u64)
}

fn elapsed(from: u64, to: u64) -> String {
    let seconds = to.saturating_sub(from) / 1000;
    match seconds {
        0..=59 => format!("{seconds}s"),
        60..=3599 => format!("{}m {:02}s", seconds / 60, seconds % 60),
        _ => format!("{}h {:02}m", seconds / 3600, seconds / 60 % 60),
    }
}

/// Largest unit only. The rail has no room for more.
fn short_elapsed(from: u64, to: u64) -> String {
    let seconds = to.saturating_sub(from) / 1000;
    match seconds { 0..=59 => format!("{seconds}s"), 60..=3599 => format!("{}m", seconds / 60), _ => format!("{}h", seconds / 3600) }
}

impl Task {
    fn from_value(row: &Value) -> Option<Self> {
        let id = |key: &str| row[key].as_str().filter(|id| !id.is_empty() && id.len() <= 128
            && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))).map(str::to_owned);
        let text = |key: &str| safe_label(row[key].as_str().unwrap_or("")).trim().to_owned();
        let title = text("title");
        Some(Self {
            id: id("id")?, parent: id("parent_id"), depth: 0, kind: text("kind"),
            title: if title.is_empty() { "Untitled task".into() } else { title },
            agent_type: text("agent_type"), activity: text("activity"), summary: text("summary"),
            status: text("status"), started_at: row["started_at"].as_u64()?,
            ended_at: row["ended_at"].as_u64(), tokens: row["total_tokens"].as_u64(),
            accepts_messages: row["accepts_messages"] == true,
        })
    }

    pub(super) fn running(&self) -> bool { self.status == "running" }

    fn glyph(&self) -> &'static str {
        match self.kind.as_str() { "agent" => "◆", "shell" => "$", "workflow" => "»", _ => "•" }
    }

    /// What a task's own tab needs: title, whether it is a subagent, whether
    /// that takes messages, and whether it still runs.
    pub(super) fn view_facts(&self) -> (String, bool, bool, bool) {
        (self.title.clone(), self.kind == "agent", self.accepts_messages, self.running())
    }

    pub(super) fn facts_now(&self) -> String { self.facts(now_ms()) }

    fn time(&self, now: u64) -> String { elapsed(self.started_at, self.ended_at.unwrap_or(now)) }

    fn facts(&self, now: u64) -> String {
        let kind = if self.agent_type.is_empty() { self.kind.clone() } else { format!("{} {}", self.agent_type, self.kind) };
        let mut facts = format!("{kind} · {} {}", self.status, self.time(now));
        if let Some(tokens) = self.tokens {
            facts.push_str(&if tokens >= 1000 { format!(" · {:.1}k tokens", tokens as f64 / 1000.0) }
                else { format!(" · {tokens} tokens") });
        }
        facts
    }
}

impl TaskList {
    /// Running tasks first with children below their parent, then finished
    /// tasks, newest first.
    fn from_value(value: &Value) -> Option<Self> {
        let rows: Vec<Task> = value["tasks"].as_array()?.iter().take(MAX_ROWS).filter_map(Task::from_value).collect();
        let (running, mut finished): (Vec<_>, Vec<_>) = rows.into_iter().partition(Task::running);
        finished.sort_by_key(|task| std::cmp::Reverse(task.ended_at));
        let mut tasks: Vec<Task> = Vec::with_capacity(running.len() + finished.len());
        let is_root = |task: &Task| task.parent.as_ref().is_none_or(|parent|
            parent == &task.id || !running.iter().any(|other| &other.id == parent));
        let mut stack: Vec<(usize, &Task)> = running.iter().rev().filter(|task| is_root(task)).map(|task| (0, task)).collect();
        while let Some((depth, task)) = stack.pop() {
            if tasks.iter().any(|placed| placed.id == task.id) { continue; }
            tasks.push(Task { depth, ..task.clone() });
            stack.extend(running.iter().rev().filter(|child| child.parent.as_ref() == Some(&task.id))
                .map(|child| ((depth + 1).min(3), child)));
        }
        // A parent cycle has no root. Still show its members.
        for task in &running {
            if !tasks.iter().any(|placed| placed.id == task.id) { tasks.push(task.clone()); }
        }
        tasks.extend(finished);
        Some(Self {
            running: value["running"].as_u64().unwrap_or(running.len() as u64) as usize,
            omitted: value["omitted"].as_u64().unwrap_or(0) as usize, tasks,
        })
    }
}

impl App {
    /// Hello and status carry the same snapshot, or null when the engine has none.
    pub(super) fn sync_tasks(&mut self, id: &str, status: &Value) {
        match status.get("background_tasks") {
            Some(Value::Null) => self.forget_tasks(id),
            Some(tasks) => { self.apply_tasks(id, tasks); }
            None => {}
        }
    }

    /// Replace one session's tasks. Remote sessions keep theirs on the host.
    pub(super) fn apply_tasks(&mut self, id: &str, value: &Value) -> bool {
        if crate::remote_client::valid_target(id) || !self.sessions.iter().any(|session| session.id == id) { return false; }
        let Some(list) = TaskList::from_value(value) else { return false; };
        if self.background_tasks.get(id) == Some(&list) { return false; }
        if let Some(picker) = self.task_picker.as_mut().filter(|picker| picker.session_id == id) {
            let live = |task: &Option<String>| task.as_ref().is_some_and(|task|
                list.tasks.iter().any(|row| &row.id == task && row.running()));
            if !live(&picker.armed) { picker.armed = None; }
            if !live(&picker.stopping) { picker.stopping = None; }
        }
        self.background_tasks.insert(id.to_owned(), list);
        true
    }

    pub(super) fn forget_tasks(&mut self, id: &str) {
        self.background_tasks.remove(id);
        if self.task_picker.as_ref().is_some_and(|picker| picker.session_id == id) { self.task_picker = None; }
    }

    pub(super) fn listed_task(&self, session: &str, task: &str) -> Option<&Task> {
        self.background_tasks.get(session)?.tasks.iter().find(|row| row.id == task)
    }

    /// A task's own tab counts the tasks of the session it belongs to.
    pub(super) fn running_tasks(&self, id: &str) -> usize {
        self.background_tasks.get(self.tab_session(id)).map_or(0, |list| list.running)
    }

    /// The count for the status line below the prompt, while anything runs.
    pub(super) fn running_tasks_label(&self, id: &str) -> Option<String> {
        match self.running_tasks(id) {
            0 => None,
            1 => Some("1 task running".into()),
            count => Some(format!("{count} tasks running")),
        }
    }

    /// Elapsed times change once a second. A task can run for hours, so do not
    /// redraw at spinner speed.
    pub(super) fn tick_tasks(&mut self, now: Instant) -> bool {
        if !self.background_tasks.values().any(|list| list.running > 0)
            || now.saturating_duration_since(self.tasks_drawn_at) < CLOCK_INTERVAL { return false; }
        self.tasks_drawn_at = now;
        true
    }

    /// Put running tasks below the session that owns them.
    pub(super) fn with_rail_tasks(&self, rows: Vec<RailRow>) -> Vec<RailRow> {
        let mut expanded = Vec::with_capacity(rows.len());
        for row in rows {
            let session = match &row {
                RailRow::Session(index) | RailRow::Pane { active: index, .. } => Some(*index),
                _ => None,
            };
            expanded.push(row);
            let Some(session) = session else { continue; };
            let id = &self.sessions[session].id;
            let Some(list) = self.background_tasks.get(id).filter(|_| !self.offline_ids.contains(id)) else { continue; };
            let visible = if list.running > MAX_RAIL_TASKS { MAX_RAIL_TASKS - 1 } else { MAX_RAIL_TASKS };
            expanded.extend(list.tasks.iter().enumerate().filter(|(_, task)| task.running()).take(visible)
                .map(|(task, _)| RailRow::Task { session, task }));
            if list.running > visible { expanded.push(RailRow::MoreTasks { session, hidden: list.running - visible }); }
        }
        expanded
    }

    /// The task a rail row stands for, or None for the "more" row.
    pub(super) fn rail_task(&self, session: usize, task: usize) -> Option<&Task> {
        self.background_tasks.get(&self.sessions.get(session)?.id)?.tasks.get(task)
    }

    /// Column of a task's branch: one level below its session's title marker.
    /// In a window with several tabs, also below the other tabs.
    fn rail_task_column(&self, id: &str) -> usize {
        let icons = self.preferences.on("nerd_font");
        let fleet = self.fleet_rail_prefix(id);
        if !fleet.is_empty() { return fleet.len() - fleet.trim_start().len() + 4; }
        let tabs = self.groups.iter().any(|group| group.session_tabs().count() > 1 && group.tabs.iter().any(|tab| tab == id));
        match (tabs, icons) { (false, _) => 4, (true, true) => 6, (true, false) => 8 }
    }

    /// `below` holds the rail rows after this one.
    pub(super) fn rail_task_line(&self, row: &RailRow, below: &[RailRow], width: usize) -> Line<'static> {
        let muted = Style::default().fg(theme::MUTED);
        let depth = |row: &RailRow| match row {
            RailRow::Task { session, task } => self.rail_task(*session, *task).map(|task| task.depth),
            RailRow::MoreTasks { .. } => Some(0),
            _ => None,
        };
        let own = depth(row).unwrap_or(0);
        let last = below.iter().map_while(depth).find(|depth| *depth <= own) != Some(own);
        let branch = if last { "└ " } else { "├ " };
        match row {
            RailRow::MoreTasks { session, hidden } => Line::styled(
                format!("{}{branch}+{hidden} more", " ".repeat(self.rail_task_column(&self.sessions[*session].id))), muted),
            RailRow::Task { session, task } => {
                let Some(task) = self.rail_task(*session, *task) else { return Line::default(); };
                let column = self.rail_task_column(&self.sessions[*session].id) + task.depth.min(2) * 2;
                let prefix = format!("{}{branch}", " ".repeat(column));
                let time = format!(" {}", short_elapsed(task.started_at, now_ms()));
                let room = width.saturating_sub(prefix.width() + 2);
                // The title matters more than the time when the rail is narrow.
                let timed = task.title.width() + time.width() <= room || room >= 16 + time.width();
                let room = if timed { room - time.width() } else { room };
                Line::from(vec![
                    Span::styled(prefix, muted),
                    Span::styled(format!("{} ", task.glyph()), Style::default().fg(theme::ACCENT)),
                    Span::styled(clipped_title(&task.title, room).0, Style::default().fg(theme::SECONDARY)),
                    Span::styled(if timed { time } else { String::new() }, muted),
                ])
            }
            _ => Line::default(),
        }
    }

    pub(super) fn open_tasks(&mut self, group: usize, task: Option<String>) {
        let Some(id) = self.groups.get(group).and_then(|group| group.active_id()).map(|id| self.tab_session(id).to_owned()) else {
            self.notice = "Select a live session to inspect its tasks".into();
            return;
        };
        if self.pane_remote(group) {
            self.notice = "Background tasks are available on the session host".into();
            return;
        }
        if self.offline_ids.contains(&id) {
            self.notice = "Archived sessions have no background tasks".into();
            return;
        }
        self.active_group = group;
        self.chip_info = None;
        self.memory_manager = None;
        self.retire_operations();
        let selected = task.or_else(|| self.background_tasks.get(&id)
            .and_then(|list| list.tasks.first()).map(|task| task.id.clone()));
        self.task_picker = Some(TaskPicker { session_id: id, selected, armed: None, stopping: None });
        if self.active_chooser_rect().is_none() {
            self.task_picker = None;
            self.notice = "Enlarge active pane to inspect background tasks".into();
        }
    }

    fn picked_tasks(&self) -> &[Task] {
        self.task_picker.as_ref().and_then(|picker| self.background_tasks.get(&picker.session_id))
            .map_or(&[], |list| &list.tasks)
    }

    fn picked_index(&self) -> usize {
        let selected = self.task_picker.as_ref().and_then(|picker| picker.selected.as_ref());
        self.picked_tasks().iter().position(|task| Some(&task.id) == selected).unwrap_or(0)
    }

    fn pick_task(&mut self, index: usize) {
        let id = self.picked_tasks().get(index).map(|task| task.id.clone());
        if let Some(picker) = self.task_picker.as_mut() {
            if picker.selected != id { picker.armed = None; }
            picker.selected = id;
        }
    }

    /// Header, rows, one detail line and the border.
    pub(super) fn task_picker_height(&self) -> u16 { (self.picked_tasks().len() + 4).clamp(6, 16) as u16 }

    fn task_rows(menu: Rect) -> usize { usize::from(menu.height.saturating_sub(4)).max(1) }

    pub(super) fn tasks_key(&mut self, key: KeyEvent) -> bool {
        let (index, count) = (self.picked_index(), self.picked_tasks().len());
        let armed = self.task_picker.as_mut().and_then(|picker| picker.armed.take());
        match key.code {
            // Esc first withdraws a pending stop, then closes the list.
            KeyCode::Esc if armed.is_some() => {}
            KeyCode::Esc => self.task_picker = None,
            KeyCode::Up => self.pick_task(index.saturating_sub(1)),
            KeyCode::Down => self.pick_task((index + 1).min(count.saturating_sub(1))),
            KeyCode::Home => self.pick_task(0),
            KeyCode::End => self.pick_task(count.saturating_sub(1)),
            KeyCode::Char('x' | 'X') | KeyCode::Delete => self.stop_picked_task(armed),
            KeyCode::Enter => self.view_picked_task(),
            _ => return false,
        }
        true
    }

    fn view_picked_task(&mut self) {
        let Some(task) = self.picked_tasks().get(self.picked_index()).map(|task| task.id.clone()) else { return; };
        let Some(session) = self.task_picker.as_ref().map(|picker| picker.session_id.clone()) else { return; };
        self.open_task_view(&session, &task);
    }

    /// Stopping discards an agent's unfinished work, so ask for X twice.
    fn stop_picked_task(&mut self, armed: Option<String>) {
        let Some(task) = self.picked_tasks().get(self.picked_index()).filter(|task| task.running()).cloned() else {
            self.notice = "Select a running task to stop it".into();
            return;
        };
        let Some(picker) = self.task_picker.as_mut() else { return; };
        if picker.stopping.is_some() { return; }
        if armed.as_ref() != Some(&task.id) {
            picker.armed = Some(task.id.clone());
            picker.selected = Some(task.id);
            return;
        }
        picker.stopping = Some(task.id.clone());
        self.pending_queue_commands.push(crate::bridge::WorkerCommand::StopTask(picker.session_id.clone(), task.id));
    }

    pub(super) fn stop_task_reply(&mut self, frame: &Value) -> bool {
        let (Some(id), Some(task)) = (frame["session_id"].as_str(), frame["task_id"].as_str()) else { return false; };
        // Success needs no message: the daemon's next snapshot shows the result.
        if frame["ok"] != true {
            self.notice = format!("Task not stopped · {}", safe_label(frame["error"].as_str().unwrap_or("daemon refused")));
        }
        if let Some(picker) = self.task_picker.as_mut().filter(|picker| picker.session_id == id) {
            if picker.stopping.as_deref() == Some(task) { picker.stopping = None; }
        }
        true
    }

    pub(super) fn tasks_mouse(&mut self, mouse: MouseEvent) -> bool {
        let Some(menu) = self.active_chooser_rect() else { return false; };
        let index = self.picked_index();
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) if !menu.contains(Position::new(mouse.column, mouse.row)) =>
                self.task_picker = None,
            MouseEventKind::Down(MouseButton::Left) => if self.task_row_at(menu, mouse.row).is_some() {
                self.hover_task(menu, mouse.row);
                self.view_picked_task();
            },
            MouseEventKind::ScrollUp => self.pick_task(index.saturating_sub(1)),
            MouseEventKind::ScrollDown => self.pick_task((index + 1).min(self.picked_tasks().len().saturating_sub(1))),
            _ => return false,
        }
        true
    }

    fn task_row_at(&self, menu: Rect, row: u16) -> Option<usize> {
        let first = menu.y + 2;
        let visible = Self::task_rows(menu);
        if row < first || usize::from(row - first) >= visible { return None; }
        let index = super::chooser_visible_start(&self.chooser_view_start, self.picked_index(), visible) + usize::from(row - first);
        (index < self.picked_tasks().len()).then_some(index)
    }

    pub(super) fn hover_task(&mut self, menu: Rect, row: u16) -> bool {
        let Some(index) = self.task_row_at(menu, row).filter(|index| *index != self.picked_index()) else { return false; };
        self.pick_task(index);
        true
    }

    pub(super) fn draw_task_picker(&self, frame: &mut Frame, area: Rect) {
        let Some(picker) = &self.task_picker else { return; };
        let list = self.background_tasks.get(&picker.session_id);
        let (tasks, selected, now) = (self.picked_tasks(), self.picked_index(), now_ms());
        let width = usize::from(area.width.saturating_sub(3));
        let name = |id: &Option<String>| tasks.iter().find(|task| Some(&task.id) == id.as_ref()).map(|task| task.title.clone());
        let header = if let Some(title) = name(&picker.stopping) { format!(" Stopping {title}…") }
            else if let Some(title) = name(&picker.armed) { format!(" Press X again to stop {title} · Esc keep it running") }
            else if list.is_none() { " This session does not report background tasks · Esc close".into() }
            else if tasks.is_empty() { " No background tasks in this session · Esc close".into() }
            else { " Enter open · X stop selected · ↑↓ select · Esc close".into() };
        let header_style = if picker.armed.is_some() { Style::default().fg(theme::WARNING).add_modifier(Modifier::BOLD) }
            else { Style::default() };
        let mut lines = vec![Line::styled(clipped_title(&header, width).0, header_style)];
        let visible = Self::task_rows(area);
        let start = super::chooser_visible_start(&self.chooser_view_start, selected, visible);
        for (index, task) in tasks.iter().enumerate().skip(start).take(visible) {
            let facts = task.facts(now);
            let lead = format!(" {} {}{} ", if index == selected { '›' } else { ' ' }, "  ".repeat(task.depth), task.glyph());
            // Keep the title readable and drop the facts first when space is short.
            let room = width.saturating_sub(lead.width());
            let title = clipped_title(&task.title, if room >= facts.width() + 15 { room - facts.width() - 3 } else { room }).0;
            let mut text = format!("{lead}{title}");
            if room >= facts.width() + 15 { text.push_str(&format!(" · {facts}")); }
            let padding = usize::from(area.width.saturating_sub(2)).saturating_sub(text.width());
            let style = if index == selected { super::chooser_row_style(true) }
                else if task.running() { Style::default().fg(theme::TEXT) }
                else { Style::default().fg(theme::MUTED) };
            lines.push(Line::styled(format!("{text}{}", " ".repeat(padding)), style));
        }
        if let Some(task) = tasks.get(selected) {
            while lines.len() < visible + 1 { lines.push(Line::default()); }
            let detail = if task.running() { &task.activity } else { &task.summary };
            let detail = if detail.is_empty() { task.facts(now) } else { detail.clone() };
            lines.push(Line::styled(clipped_title(&format!("   {detail}"), width).0, Style::default().fg(theme::SECONDARY)));
        }
        let running = list.map_or(0, |list| list.running);
        let hidden = list.filter(|list| list.omitted > 0).map(|list| format!(" · {} not shown", list.omitted)).unwrap_or_default();
        frame.render_widget(Paragraph::new(lines).block(Block::default()
            .title(format!(" Background tasks · {running} running{hidden} "))
            .borders(Borders::ALL).border_style(Style::default().fg(theme::ACCENT))
            .style(Style::default().fg(theme::SECONDARY).bg(theme::RAISED))), area);
        super::render::draw_menu_scrollbar(frame, area, tasks.len(), visible, start);
    }

    /// Open the session a rail row belongs to, then the task's own tab. The
    /// "more" row opens the task list.
    pub(super) fn open_rail_task(&mut self, session: usize, task: Option<usize>) {
        let task = task.and_then(|task| self.rail_task(session, task)).map(|task| task.id.clone());
        self.rail_selected = self.rail_order().iter().position(|visible| *visible == session).unwrap_or(0);
        let id = self.sessions[session].id.clone();
        self.open_selected();
        if self.groups[self.active_group].active_id() == Some(id.as_str()) {
            self.focus = Focus::Prompt;
            match task {
                Some(task) => self.open_task_view(&id, &task),
                None => self.open_tasks(self.active_group, None),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{DaemonUpdate, Session};
    use super::*;
    use crate::bridge::WorkerCommand;
    use crossterm::event::{Event, KeyModifiers};
    use ratatui::{backend::TestBackend, Terminal};
    use serde_json::json;

    const WIDTH: u16 = 120;
    const HEIGHT: u16 = 34;

    fn app(sessions: &[&str]) -> App {
        let mut app = App::default();
        app.preferences.set_for_test("nerd_font", "0");
        app.handle(Event::Resize(WIDTH, HEIGHT));
        app.sidebar_auto = false;
        app.rail_visible = true;
        for id in sessions {
            app.apply_update(DaemonUpdate::Upsert(Session { id: (*id).into(), title: format!("Title {id}"),
                collection: "Work".into(), transcript: String::new(), status: "Ready".into() }));
        }
        app.groups[0].tabs = vec![sessions[0].into()];
        app
    }

    fn event(app: &mut App, id: &str, kind: &str, data: Value) -> bool {
        app.apply_daemon_frame(&json!({"type":"event","session_id":id,"event":{"type":kind,"data":data}}))
    }

    fn task(id: &str, parent: Option<&str>, kind: &str, title: &str, status: &str) -> Value {
        let now = now_ms();
        json!({"id":id,"parent_id":parent,"kind":kind,"title":title,"agent_type":if kind == "agent" { "Explore" } else { "" },
            "activity":"Running cargo test","summary":if status == "running" { "" } else { "All checks passed" },
            "status":status,"background":true,"started_at":now - 125_000,
            "ended_at":if status == "running" { Value::Null } else { json!(now - 5_000) },
            "total_tokens":12_340,"tool_uses":4})
    }

    fn snapshot(tasks: Vec<Value>) -> Value {
        let running = tasks.iter().filter(|task| task["status"] == "running").count();
        json!({"running":running,"omitted":0,"tasks":tasks})
    }

    fn painted(app: &App) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(WIDTH, HEIGHT)).unwrap();
        terminal.draw(|frame| app.draw(frame)).unwrap();
        let buffer = terminal.backend().buffer();
        (0..HEIGHT).map(|y| (0..WIDTH).map(|x| buffer[(x, y)].symbol()).collect()).collect()
    }

    /// The text inside the sessions rail, without its border.
    fn rail(app: &App) -> Vec<String> {
        let rail = app.layout(app.size).rail.unwrap();
        painted(app)[usize::from(rail.y + 1)..usize::from(rail.bottom() - 1)].iter()
            .map(|line| line.chars().skip(usize::from(rail.x + 1)).take(usize::from(rail.width - 2)).collect::<String>().trim_end().to_owned())
            .collect()
    }

    fn click(app: &mut App, column: u16, row: u16) {
        app.handle(Event::Mouse(MouseEvent { kind: MouseEventKind::Down(MouseButton::Left), column, row, modifiers: KeyModifiers::NONE }));
    }

    fn key(app: &mut App, code: KeyCode) { app.handle(Event::Key(KeyEvent::new(code, KeyModifiers::NONE))); }

    fn tasks_chip(app: &App) -> Option<String> {
        app.chips(0).into_iter().find(|(kind, _)| *kind == "tasks").map(|(_, label)| label)
    }

    #[test]
    fn running_work_shows_a_status_pill_that_opens_the_task_list() {
        let mut app = app(&["s"]);
        assert_eq!(tasks_chip(&app), None);
        assert!(event(&mut app, "s", "background_tasks", snapshot(vec![
            task("a1", None, "agent", "Map the parser", "running"), task("b1", None, "shell", "cargo test", "running")])));
        assert_eq!(app.chips(0)[0], ("tasks", "Tasks 2".into()), "first, so narrow panes keep it visible");
        let lines = painted(&app);
        let (row, line) = lines.iter().enumerate().find(|(_, line)| line.contains(" Tasks 2 ")).expect("painted pill");
        assert!(row > usize::from(HEIGHT) - 8, "the pill belongs to the status row above the prompt");
        app.input = "unsent draft".into();
        let column = line[..line.find("Tasks 2").unwrap()].chars().count() as u16;
        click(&mut app, column, row as u16);
        assert!(app.task_picker.is_some());
        assert_eq!(app.input, "unsent draft");
        let screen = painted(&app).join("\n");
        for text in ["Background tasks · 2 running", "Map the parser · Explore agent · running 2m 05s · 12.3k tokens", "Running cargo test"] {
            assert!(screen.contains(text), "missing {text:?} in\n{screen}");
        }
        // The pill goes when the work ends. The list keeps the results.
        event(&mut app, "s", "background_tasks", snapshot(vec![task("a1", None, "agent", "Map the parser", "completed")]));
        assert_eq!(tasks_chip(&app), None);
        let screen = painted(&app).join("\n");
        assert!(screen.contains("completed 2m 00s") && screen.contains("All checks passed"), "{screen}");
    }

    #[test]
    fn scrolling_the_chips_never_hides_the_running_tasks() {
        let mut app = app(&["s"]);
        event(&mut app, "s", "background_tasks", snapshot(vec![task("a1", None, "agent", "Job", "running")]));
        let all = app.chips(0).len();
        let mut seen = std::collections::HashSet::new();
        for _ in 0..all * 2 {
            let window = app.chip_window(0, 40);
            assert_eq!(window[0], ("tasks", "Tasks 1".into()));
            assert_eq!(window.last().unwrap().0, "more");
            assert_eq!(window.iter().filter(|chip| chip.0 == "tasks").count(), 1);
            seen.extend(window.iter().map(|chip| chip.0));
            app.chip_offsets[0] += 1;
        }
        assert_eq!(seen.len(), all + 1, "every other chip still comes round");
    }

    #[test]
    fn status_line_below_the_prompt_counts_running_tasks() {
        let mut app = app(&["s", "t"]);
        // The bottom row of the pane, below the prompt box.
        let status = |app: &App| painted(app)[usize::from(app.layout(app.size).body.bottom()) - 1].clone();
        let running = |count: usize| snapshot((0..count).map(|index|
            task(&format!("a{index}"), None, "agent", "Job", "running")).collect());
        assert!(!status(&app).contains("running"), "{}", status(&app));
        event(&mut app, "s", "background_tasks", running(1));
        assert!(status(&app).contains(" 1 task running · "), "{}", status(&app));
        // A notice longer than the pane must not hide the count.
        app.notice = "A long notice ".repeat(20);
        event(&mut app, "s", "background_tasks", running(12));
        assert!(status(&app).contains(" 12 tasks running · A long notice"), "{}", status(&app));
        // Tasks of a session in no pane stay out of this pane's line.
        event(&mut app, "s", "background_tasks", running(0));
        event(&mut app, "t", "background_tasks", running(3));
        assert!(!status(&app).contains("running"), "{}", status(&app));
    }

    #[test]
    fn rail_shows_running_tasks_below_the_session_that_owns_them() {
        let mut app = app(&["s", "t"]);
        let order = app.rail_order();
        event(&mut app, "s", "background_tasks", snapshot(vec![
            task("a1", None, "agent", "Map code", "running"), task("b1", None, "shell", "cargo test", "running"),
            task("a2", Some("a1"), "agent", "Read docs", "running"), task("z", None, "shell", "old", "completed")]));
        assert_eq!(rail(&app)[..6], ["  Work", "▸ [T] Title s", "    ├ ◆ Map code 2m", "      └ ◆ Read docs 2m",
            "    └ $ cargo test 2m", "  Title t"]);
        assert_eq!(app.rail_order(), order, "tasks must not change which sessions the keyboard selects");
        // A click opens the owning session and that task's tab.
        event(&mut app, "t", "background_tasks", snapshot(vec![
            task("c1", None, "agent", "First", "running"), task("c2", None, "agent", "Second", "running")]));
        let row = app.rail_rows().iter().position(|row| matches!(row, RailRow::Task { session: 1, task: 1 })).unwrap();
        let area = app.layout(app.size).rail.unwrap();
        click(&mut app, area.x + 8, area.y + 1 + row as u16);
        assert_eq!(app.groups[app.active_group].active_id(), Some("task:t:c2"));
        assert!(app.task_picker.is_none());
    }

    #[test]
    fn busy_sessions_leave_room_for_other_sessions_in_the_rail() {
        let mut app = app(&["s", "t"]);
        let tasks = |count: usize| snapshot((0..count).map(|index| task(&format!("a{index}"), None, "agent", &format!("Job {index}"), "running")).collect());
        let shown = |app: &App| app.rail_rows().iter().filter(|row| matches!(row, RailRow::Task { .. })).count();
        event(&mut app, "s", "background_tasks", tasks(5));
        assert_eq!(shown(&app), 5);
        event(&mut app, "s", "background_tasks", tasks(9));
        assert_eq!(shown(&app), 4);
        assert!(rail(&app).iter().any(|line| line == "    └ +5 more"), "{:?}", rail(&app));
        assert_eq!(tasks_chip(&app).as_deref(), Some("Tasks 9"));
        // Selecting a session low in a short rail brings its tasks along.
        app.rail_selected = 0;
        let rows = app.rail_rows();
        assert_eq!(app.rail_view_start(Rect::new(0, 0, 25, 6), &rows), 1, "the selected row itself must stay visible");
        app.offline_ids.insert("s".into());
        assert_eq!(shown(&app), 0, "an archived session runs nothing");
    }

    #[test]
    fn stopping_asks_twice_and_follows_the_selected_task() {
        let mut app = app(&["s"]);
        let running = |id: &str| task(id, None, "agent", id, "running");
        event(&mut app, "s", "background_tasks", snapshot(vec![running("a1"), running("a2")]));
        // "/task" completes to "/tasks" like any prefix, and also runs as typed
        // once the suggestions are closed.
        for (command, enters) in [("/tasks", 1), ("/task", 2), ("/task ", 1)] {
            app.task_picker = None;
            for ch in command.chars() { key(&mut app, KeyCode::Char(ch)); }
            for _ in 0..enters { key(&mut app, KeyCode::Enter); }
            assert!(app.task_picker.is_some(), "{command}: {}", app.notice);
            assert!(app.input.is_empty());
        }
        key(&mut app, KeyCode::Down);
        key(&mut app, KeyCode::Char('x'));
        assert!(app.pending_queue_commands.is_empty(), "one key must not discard an agent's work");
        assert!(painted(&app).join("\n").contains("Press X again to stop a2"));
        // Esc withdraws the request and keeps the list open.
        key(&mut app, KeyCode::Esc);
        assert!(app.task_picker.as_ref().is_some_and(|picker| picker.armed.is_none()));
        key(&mut app, KeyCode::Char('x'));
        // a1 ends and the rows move. The armed task is still a2.
        event(&mut app, "s", "background_tasks", snapshot(vec![running("a2"), task("a1", None, "agent", "a1", "completed")]));
        key(&mut app, KeyCode::Char('x'));
        assert!(matches!(app.pending_queue_commands.pop(), Some(WorkerCommand::StopTask(session, id)) if session == "s" && id == "a2"));
        key(&mut app, KeyCode::Char('x'));
        key(&mut app, KeyCode::Char('x'));
        assert!(app.pending_queue_commands.is_empty(), "one request at a time");
        app.apply_daemon_frame(&json!({"type":"stop_task_reply","session_id":"s","task_id":"a2","ok":false,"error":"Claude did not answer"}));
        assert!(app.notice.contains("Claude did not answer"));
        assert!(app.task_picker.as_ref().unwrap().stopping.is_none());
        // A finished task has nothing to stop.
        key(&mut app, KeyCode::End);
        key(&mut app, KeyCode::Char('x'));
        key(&mut app, KeyCode::Char('x'));
        assert!(app.pending_queue_commands.is_empty());
        key(&mut app, KeyCode::Esc);
        assert!(app.task_picker.is_none());
    }

    #[test]
    fn task_state_follows_the_daemon_and_ends_with_the_session() {
        let work = || snapshot(vec![task("a1", None, "agent", "Job", "running")]);
        for end in ["session_done", "client_notice", "null"] {
            let mut app = app(&["s"]);
            // Attaching restores tasks from the hello.
            app.apply_daemon_frame(&json!({"type":"hello","session_id":"s","engine":"claude","cwd":"/work","background_tasks":work()}));
            assert_eq!(app.running_tasks("s"), 1);
            // An older daemon omits the field. That says nothing about tasks.
            app.apply_daemon_frame(&json!({"type":"telemetry_status","session_id":"s","status":{}}));
            assert_eq!(app.running_tasks("s"), 1);
            app.open_tasks(0, None);
            match end {
                "session_done" => { event(&mut app, "s", end, json!({})); }
                "client_notice" => { app.apply_daemon_frame(&json!({"type":end,"session_id":"s","message":"gone"})); }
                _ => { app.apply_daemon_frame(&json!({"type":"telemetry_status","session_id":"s","status":{"background_tasks":null}})); }
            }
            assert_eq!(app.running_tasks("s"), 0, "{end}");
            assert!(app.task_picker.is_none(), "{end}");
        }
        let mut app = app(&["s"]);
        assert!(!event(&mut app, "unknown", "background_tasks", work()));
        assert!(!event(&mut app, "s", "background_tasks", json!({"tasks":"broken"})));
        assert!(app.background_tasks.is_empty());
    }

    #[test]
    fn elapsed_time_redraws_once_a_second_and_only_while_work_runs() {
        let mut app = app(&["s"]);
        let start = app.tasks_drawn_at;
        assert!(!app.tick_tasks(start + Duration::from_secs(5)));
        event(&mut app, "s", "background_tasks", snapshot(vec![task("a1", None, "agent", "Job", "running")]));
        assert!(app.tick_tasks(start + Duration::from_secs(5)));
        assert!(!app.tick_tasks(start + Duration::from_millis(5_900)));
        assert!(app.tick_tasks(start + Duration::from_secs(6)));
    }

    #[test]
    fn transcript_explains_turns_the_engine_started() {
        let mut app = app(&["s"]);
        let finished = json!({"title":"Map the parser","kind":"agent","status":"completed"});
        event(&mut app, "s", "turn_started", json!({"provider_started":true,"task":finished}));
        assert!(app.session_activity["s"].0, "the session is busy during the follow-up");
        event(&mut app, "s", "text_delta", json!({"text":"The map is ready."}));
        event(&mut app, "s", "turn_done", json!({"is_error":false}));
        event(&mut app, "s", "provider_turn_refused", json!({"task":null}));
        let transcript = &app.sessions[0].transcript;
        assert!(transcript.contains("Continued after background work · Map the parser (completed)"), "{transcript}");
        assert!(transcript.contains("Follow-up stopped: background work finished, but"), "{transcript}");
        assert!(!transcript.contains("**You:**"));
    }

    #[test]
    fn transcript_says_which_request_doxa_denied_and_why() {
        let mut app = app(&["s"]);
        event(&mut app, "s", "needs_input_refused", json!({"id":"r","tool_name":"Write","reason":"it is too large to review"}));
        assert!(app.sessions[0].transcript.contains("Request denied by DOXA: Write · it is too large to review"), "{}", app.sessions[0].transcript);
        assert!(app.input_requests.is_empty());
    }

    #[test]
    fn hostile_rows_cannot_draw_outside_their_line_or_loop() {
        let mut app = app(&["s"]);
        let mut escape = task("a1", Some("a2"), "agent", "Line\u{1b}[2J\nbreak", "running");
        escape["activity"] = json!("\u{202e}reversed");
        event(&mut app, "s", "background_tasks", snapshot(vec![
            escape, task("a2", Some("a1"), "agent", "Cycle", "running"), task("bad id", None, "agent", "Skipped", "running")]));
        assert_eq!(app.background_tasks["s"].tasks.len(), 2);
        app.open_tasks(0, None);
        let screen = painted(&app).join("\n");
        assert!(!screen.contains('\u{1b}') && !screen.contains('\u{202e}'));
        assert!(screen.contains("Cycle") && !screen.contains("Skipped"));
    }
}
