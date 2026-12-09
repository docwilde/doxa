//! Selectable operations popup. Authentication runs on a worker and only
//! filtered public progress is retained in this menu, never in transcripts.
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{Frame, layout::{Constraint, Layout, Position, Rect}, style::Style};
use super::menu_sheet::{self as sheet, Sheet};
use crate::theme;
use std::cell::Cell;
use super::{credential_editor::{self, Editor}, unsafe_input_char};
use doxa_vendors::Vendor;
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, atomic::{AtomicBool, Ordering}};

#[derive(Clone)]
enum Action { Report, Store(bool), Plugins(bool), Auth(crate::operations::AuthRequest), Reload, Skip,
    Maintenance(&'static str, bool), MeshOpen, MeshStop, CredentialEdit(Vendor), CredentialRemove(Vendor), Preference(&'static str), DockerReport, DockerGuide }

pub struct Menu {
    kind: String,
    rows: Vec<(String, Action)>,
    selected: usize,
    messages: Vec<String>,
    worker: Option<Receiver<(bool, String)>>,
    worker_thread: Option<std::thread::JoinHandle<()>>,
    closed: bool,
    step: usize,
    setup_direct: bool,
    setup_details: bool,
    setup_scroll: Cell<usize>,
    setup_row_start: Cell<usize>,
    docker_status: String,
    editing: Option<&'static str>,
    input: String,
    scroll: usize,
    cancel: Option<Arc<AtomicBool>>,
    requested: bool,
    engine: Option<String>,
    restart_ready: bool,
    restart_complete: Option<Arc<AtomicBool>>,
    mesh: Option<crate::mesh_control::WindowHandle>,
    mesh_revision: u64,
    plugins_changed: bool,
    secret: Option<Editor>,
    credentials_changed: Vec<Vendor>,
    /// Public sign-in link from the running login, copied only on request.
    auth_link: Option<String>,
    copy_request: Option<String>,
    /// Claude's paste prompt is open: the masked code typed so far, and the
    /// channel that hands a submitted code to the login worker.
    code_prompt: bool,
    code_input: String,
    codes: Option<mpsc::Sender<String>>,
}
impl Menu {
    pub fn new(kind: &str) -> Self {
        let mut menu = Self { kind: kind.into(), rows: Vec::new(), selected: 0, messages: Vec::new(), worker: None, closed: false, step: 0,
            setup_direct: false, setup_details: false, setup_scroll: Cell::new(0),
            setup_row_start: Cell::new(0), docker_status: String::new(), editing: None, input: String::new(), scroll: 0, cancel: None, requested: false,
            engine: None, restart_ready: false, restart_complete: None, mesh: None, mesh_revision: 0, worker_thread: None, plugins_changed: false, secret: None, credentials_changed: Vec::new(),
            auth_link: None, copy_request: None, code_prompt: false, code_input: String::new(), codes: None };
        menu.prepare(); menu
    }
    pub fn docker_setup() -> Self {
        let mut menu = Self::new("setup");
        menu.step = 3;
        menu.setup_direct = true;
        menu.prepare();
        menu
    }
    /// Parsing/selection is pure. The UI calls start_requested only after the
    /// popup fits above the prompt, so a hidden popup cannot start authentication.
    pub fn with_auth_args(kind: &str, arguments: &str) -> Result<Self, String> {
        let request = crate::operations::parse_auth_request(kind, arguments).map_err(|error| error.to_string())?;
        let mut menu = Self::new(kind);
        if let Some(request) = request {
            menu.selected = menu.rows.iter().position(|(_, action)| matches!(action, Action::Auth(candidate) if *candidate == request))
                .ok_or("Unsupported authentication choice")?;
            menu.requested = true;
        }
        Ok(menu)
    }
    pub fn with_plugin_report(reload: bool) -> Self {
        let mut menu = Self::new(if reload { "reload-plugins" } else { "plugins" });
        menu.rows[0].1 = if reload { Action::Reload } else { Action::Report };
        menu.requested = true;
        menu
    }
    pub fn maintenance(kind: &str, engine: Option<String>, restart: bool) -> Self {
        let mut menu = Self::new(kind); menu.engine = engine;
        if kind == "doctor" { menu.requested = true; }
        if kind == "update" { menu.rows[0].1 = Action::Maintenance("update", restart); }
        menu
    }
    pub fn mesh(handle: crate::mesh_control::WindowHandle) -> Self {
        let mut menu = Self::new("mesh"); menu.mesh = Some(handle); menu
    }
    pub fn take_plugins_changed(&mut self) -> bool { std::mem::take(&mut self.plugins_changed) }
    pub fn take_credentials_changed(&mut self) -> Vec<Vendor> { std::mem::take(&mut self.credentials_changed) }
    #[cfg(test)]
    pub(super) fn attach_test_worker(&mut self) -> mpsc::Sender<(bool, String)> {
        let (sender, receiver) = mpsc::channel(); self.worker = Some(receiver); sender
    }
    #[cfg(test)]
    pub(super) fn attach_test_codes(&mut self) -> mpsc::Receiver<String> {
        let (sender, receiver) = mpsc::channel(); self.codes = Some(sender); receiver
    }
    /// The sign-in link the user asked to copy with C, taken once.
    pub fn take_copy_request(&mut self) -> Option<String> { self.copy_request.take() }
    pub fn editing_credential(&self) -> bool { self.secret.is_some() }
    pub fn credential_token(&self) -> Option<u64> { self.secret.as_ref().map(|editor| editor.token) }
    pub fn take_restart(&mut self) -> bool { std::mem::take(&mut self.restart_ready) }
    pub fn cancel(&mut self) { self.secret = None; if let Some(cancel) = &self.cancel { cancel.store(true, Ordering::Release); } }
    pub fn start_requested(&mut self) {
        if self.requested && !self.busy() && !self.closed {
            self.requested = false;
            self.apply();
            if matches!(self.kind.as_str(), "plugins" | "reload-plugins") { self.rows[0].1 = Action::Reload; }
        }
    }
    fn prepare(&mut self) {
        self.selected = 0;
        self.setup_row_start.set(0);
        self.rows = match self.kind.as_str() {
            "doctor" => vec![("Refresh health checks".into(), Action::Maintenance("doctor", false))],
            "update" => vec![("Build and install latest main".into(), Action::Maintenance("update", false))],
            "mesh" => vec![("Open graph in browser".into(), Action::MeshOpen), ("Stop mesh server".into(), Action::MeshStop)],
            "login" | "logout" => {
                let action = if self.kind == "login" { "login" } else { "logout" };
                let mut rows = vec![("Claude (Anthropic)".into(), Action::Auth(crate::operations::AuthRequest { provider:"claude", action, device_auth:false })),
                    ((if action == "login" { "Codex (OpenAI) · browser" } else { "Codex (OpenAI)" }).into(), Action::Auth(crate::operations::AuthRequest { provider:"codex", action, device_auth:false }))];
                if action == "login" { rows.push(("Codex (OpenAI) · device code".into(), Action::Auth(crate::operations::AuthRequest { provider:"codex", action, device_auth:true }))); }
                rows
            },
            "setup" => match self.step {
                0 => vec![("Check provider authentication".into(), Action::Report), ("Continue to Memory".into(), Action::Skip)],
                1 => vec![("Create separate DOXA LORE store".into(), Action::Store(false)), ("Share existing Claude LORE store".into(), Action::Store(true)), ("Skip store selection".into(), Action::Skip)],
                2 => vec![("Edit model default".into(), Action::Preference("model")), ("Edit effort default".into(), Action::Preference("effort")), ("Continue to Docker setup".into(), Action::Skip)],
                _ => vec![("Check Docker prerequisites".into(), Action::DockerReport),
                    ("Edit Docker worker image digest".into(), Action::Preference("docker_image")),
                    ("Edit rootless Docker socket".into(), Action::Preference("docker_host")),
                    ("Show rootless Engine and image build steps".into(), Action::DockerGuide),
                    (if self.setup_direct { "Close" } else { "Finish setup" }.into(), Action::Skip)],
            },
            _ => vec![("Refresh discovered Claude plugins".into(), Action::Reload), ("Enable adoption for new sessions".into(), Action::Plugins(true)), ("Disable adoption for new sessions".into(), Action::Plugins(false))],
        };
        if self.is_setup() && self.step == 3 {
            self.docker_status = crate::docker_setup::Prerequisites::inspect().label();
        }
        if self.is_setup() && self.step == 0 {
            for vendor in [Vendor::DeepSeek, Vendor::Glm] {
                self.rows.push((format!("{} API key · {} · edit", credential_editor::label(vendor), credential_editor::status(vendor)), Action::CredentialEdit(vendor)));
                self.rows.push((format!("Remove saved {} API key", credential_editor::label(vendor)), Action::CredentialRemove(vendor)));
            }
        }
    }
    pub fn poll(&mut self) {
        if let Some(mesh) = &self.mesh {
            let state = mesh.snapshot();
            if state.revision != self.mesh_revision {
                self.mesh_revision = state.revision;
                self.messages = vec![state.report];
                if !state.url.is_empty() { self.messages.push(state.url); }
            }
        }
        if let Some(worker) = &self.worker {
            let results = worker.try_iter().collect::<Vec<_>>();
            for (done, message) in results {
                if let Some(link) = crate::operations::auth_progress_link(&message) { self.auth_link = Some(link.to_owned()); }
                if message == crate::operations::AUTH_CODE_PROMPT && !done { self.code_prompt = true; self.code_input.clear(); }
                self.messages.push(message);
                if done {
                    self.auth_link = None;
                    self.code_prompt = false; self.code_input.clear(); self.codes = None;
                    self.plugins_changed |= matches!(self.kind.as_str(), "plugins" | "reload-plugins");
                    self.restart_ready = self.restart_complete.take().is_some_and(|flag| flag.load(Ordering::Acquire));
                    self.worker = None;
                    self.cancel = None;
                    if self.is_setup() && self.step == 0 {
                        self.setup_details = true;
                        self.setup_scroll.set(0);
                    }
                    break;
                }
            }
        }
    }
    pub fn closed(&self) -> bool { self.closed }
    pub fn busy(&self) -> bool { self.worker.is_some() || self.mesh.as_ref().is_some_and(|m| m.snapshot().busy) }
    pub fn lines(&self, width: usize) -> Vec<String> {
        self.lines_with_scroll(width, 21).0
    }
    pub fn lines_with_scroll(&self, width: usize, height: usize) -> (Vec<String>, Option<(usize, usize, usize)>) {
        use unicode_width::UnicodeWidthChar;
        let width = width.max(1);
        let copy = if self.auth_link.is_some() && self.code_input.is_empty() { "C copy link · " } else { "" };
        let mut lines = vec![if self.busy() && self.code_prompt {
            format!("{} · {copy}Enter send code · Esc cancel", self.kind)
        } else if self.busy() && self.auth_link.is_some() {
            format!("{} · C copy link · Esc cancel · PgUp/PgDn", self.kind)
        } else if self.busy() && matches!(self.kind.as_str(), "login" | "logout") {
            format!("{} · Esc cancel · PgUp/PgDn", self.kind)
        } else { format!("{} · Enter · Esc · PgUp/PgDn", self.kind) }];
        if self.busy() { lines.push("Operation running…".into()); }
        else if self.requested { lines.push("Operation requested…".into()); }
        if let Some(editor) = &self.secret {
            lines[0] = "API key · Enter save · Esc cancel".into();
            lines.push(format!("{} API key: {}", credential_editor::label(editor.vendor), editor.mask()));
            lines.push(format!("{} Save API key", if self.selected == 0 { "›" } else { " " }));
            lines.push(format!("{} Cancel editing", if self.selected == 1 { "›" } else { " " }));
        }
        else if let Some(key) = self.editing { lines.push(format!("{key}: {}", self.input)); }
        else { lines.extend(self.rows.iter().enumerate().map(|(i, (label, _))| format!("{} {label}", if i == self.selected { "›" } else { " " }))); }
        let mut report = Vec::new();
        for source in self.messages.iter().flat_map(|s| s.lines()) {
            let mut line = String::new(); let mut cells = 0;
            for ch in source.chars() {
                let next = ch.width().unwrap_or(0);
                if cells + next > width && !line.is_empty() { report.push(std::mem::take(&mut line)); cells = 0; }
                line.push(ch); cells += next;
            }
            report.push(line);
        }
        // The code field stays on screen below the scrolling report.
        let field = (self.busy() && self.code_prompt).then(|| format!("Code: {}", if self.code_input.is_empty() { "(paste here)".into() }
            else { format!("{} ({} characters, hidden)", "•".repeat(self.code_input.chars().count().min(12)), self.code_input.chars().count()) }));
        let room = height.saturating_sub(2).saturating_sub(lines.len()).saturating_sub(usize::from(field.is_some()));
        let end = report.len().saturating_sub(self.scroll.min(report.len().saturating_sub(room)));
        let start = end.saturating_sub(room);
        lines.extend(report[start..end].iter().cloned());
        lines.extend(field);
        let scrollbar = (room > 0 && report.len() > room).then_some((report.len(), room, start));
        (lines, scrollbar)
    }
    pub(super) fn is_setup(&self) -> bool { self.kind == "setup" }

    fn setup_rows(&self, area: Rect) -> Rect {
        let body = Sheet::new(area).body;
        if self.secret.is_some() {
            return Rect::new(body.x, body.y + 1, body.width, body.height.saturating_sub(1).min(2));
        }
        Rect::new(body.x, body.y, body.width, body.height.saturating_sub(1).max(u16::from(body.height > 0)))
    }

    fn setup_start(&self, rows: Rect) -> usize {
        sheet::window(&self.setup_row_start, self.selected, self.rows.len(), usize::from(rows.height))
    }

    pub(super) fn draw_setup(&self, frame: &mut Frame<'_>, area: Rect) {
        let view = Sheet::new(area);
        let step = ["Accounts", "Memory", "Defaults", "Docker"][self.step];
        view.draw(frame, if self.setup_direct { "Docker Setup" } else { "Setup" });
        let heading = if self.setup_direct { "Prerequisites and configuration".into() }
            else { format!("{} of 4  ·  {step}", self.step + 1) };
        sheet::line(frame, view.heading, &format!(" {heading}"), Style::default().fg(theme::ACCENT));
        let editing = self.editing.is_some() || self.secret.is_some();
        let footer = if editing { " Enter save   Esc cancel edit" }
            else if self.setup_details { " ↑↓ / PgUp/PgDn scroll   Esc back" }
            else if self.busy() { " Checking…   Esc close" }
            else if !self.setup_direct && self.step > 0 { " Enter   D details   ← back   Esc close" }
            else { " Enter   D details   Esc close" };
        sheet::line(frame, view.footer, footer, Style::default().fg(theme::MUTED));

        if self.setup_details {
            let lines = self.messages.iter().flat_map(|text| text.lines().map(str::to_owned)).collect::<Vec<_>>();
            sheet::scroll_text(frame, view.body, &lines, &self.setup_scroll);
            return;
        }

        let rows = self.setup_rows(area);
        let style = Style::default().fg(theme::SECONDARY);
        if let Some(editor) = &self.secret {
            sheet::line(frame, Rect::new(view.body.x, view.body.y, view.body.width, 1),
                &format!(" {} API key: {}", credential_editor::label(editor.vendor), editor.mask()), style);
            for (index, label) in ["Save API key", "Cancel editing"].iter().enumerate().take(usize::from(rows.height)) {
                let selected = self.selected == index;
                sheet::line(frame, Rect::new(rows.x, rows.y + index as u16, rows.width, 1),
                    &format!(" {} {label}", if selected { '›' } else { ' ' }), sheet::selected_style(selected));
            }
            return;
        }
        if let Some(key) = self.editing {
            let label = match key {
                "docker_image" => "Docker worker image digest",
                "docker_host" => "Rootless Docker socket",
                "model" => "Default model",
                _ => "Default effort",
            };
            let [title, value, result] = Layout::vertical([Constraint::Length(1), Constraint::Length(1), Constraint::Fill(1)]).areas(view.body);
            sheet::line(frame, title, &format!(" {label}"), style);
            sheet::edit_line(frame, value, &self.input);
            if let Some(message) = self.messages.last() {
                sheet::scroll_text(frame, result, &[message.clone()], &self.setup_scroll);
            }
            return;
        }

        let start = self.setup_start(rows);
        for (offset, (index, (label, _))) in self.rows.iter().enumerate().skip(start).take(usize::from(rows.height)).enumerate() {
            let selected = self.selected == index;
            sheet::line(frame, Rect::new(rows.x, rows.y + offset as u16, rows.width.saturating_sub(1), 1),
                &format!(" {} {label}", if selected { '›' } else { ' ' }), sheet::selected_style(selected));
        }
        sheet::scrollbar(frame, rows, self.rows.len(), usize::from(rows.height), start);
        let status_y = (rows.y + (self.rows.len() as u16).min(rows.height)).min(view.body.bottom());
        let status = Rect::new(rows.x, status_y, rows.width, view.body.bottom().saturating_sub(status_y));
        let lines = if self.step == 3 { vec![self.docker_status.clone()] }
            else if self.busy() { vec!["Checking provider authentication…".into()] }
            else { self.messages.last().map(|message| message.lines().take(2).map(str::to_owned).collect()).unwrap_or_default() };
        sheet::scroll_text(frame, status, &lines, &Cell::new(0));
    }

    pub(super) fn setup_pointer(&mut self, area: Rect, point: Position, click: bool) {
        if self.busy() || self.editing.is_some() || self.setup_details { return; }
        let rows = self.setup_rows(area);
        if !rows.contains(point) { return; }
        let offset = usize::from(point.y - rows.y);
        let index = if self.secret.is_some() { offset } else { self.setup_start(rows) + offset };
        if index < if self.secret.is_some() { 2 } else { self.rows.len() } {
            self.selected = index;
            if click { self.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)); }
        }
    }

    pub fn choice_at(&self, row: usize) -> bool { !self.busy() && !self.requested && self.editing.is_none() && if self.secret.is_some() { matches!(row, 2|3) } else { row > 0 && row <= self.rows.len() } }
    pub fn hover(&mut self, row: usize) { if self.choice_at(row) { self.selected = row - if self.secret.is_some() { 2 } else { 1 }; } }
    pub fn paste(&mut self, text: &str) -> bool {
        if self.busy() && self.code_prompt {
            let code = text.trim();
            if crate::operations::valid_auth_code(code) && self.code_input.len() + code.len() <= 2048 { self.code_input.push_str(code); }
            else { self.messages.push("Paste the single line your browser shows; spaces and line breaks are not part of the code".into()); }
            return true;
        }
        if self.editing.is_some() {
            let value = text.trim();
            if value.chars().any(unsafe_input_char) || self.input.len() + value.len() > 4096 {
                self.messages = vec!["Paste a single value of at most 4096 bytes".into()];
                self.setup_scroll.set(0);
            } else {
                self.input.push_str(value);
            }
            return true;
        }
        let Some(editor) = &mut self.secret else { return false; };
        if !editor.append(text) { self.messages.push("API key must be a single line of at most 4096 printable ASCII characters".into()); }
        true
    }
    fn finish_secret(&mut self, save: bool) {
        if let Some(editor) = self.secret.take() {
            if save {
                match doxa_vendors::credentials::save(editor.vendor, editor.value()) {
                    Ok(()) => { self.credentials_changed.push(editor.vendor); self.messages.push(format!("{} API key saved", credential_editor::label(editor.vendor))); }
                    Err(_) => self.messages.push("API key was not saved; check key format and private credential-file ownership".into()),
                }
            }
        }
        self.prepare();
    }
    pub fn key(&mut self, key: KeyEvent) {
        if self.secret.is_some() {
            match key.code {
                KeyCode::Esc => self.finish_secret(false),
                KeyCode::Backspace => self.secret.as_mut().unwrap().backspace(),
                KeyCode::Char(c) if !key.modifiers.intersects(crossterm::event::KeyModifiers::CONTROL | crossterm::event::KeyModifiers::ALT) => {
                    let mut bytes = [0;4]; self.paste(c.encode_utf8(&mut bytes));
                }
                KeyCode::Up => self.selected = 0,
                KeyCode::Down => self.selected = 1,
                KeyCode::Enter => self.finish_secret(self.selected == 0),
                _ => {},
            }
            return;
        }
        if self.is_setup() {
            if self.setup_details {
                let scroll = self.setup_scroll.get();
                match key.code {
                    KeyCode::Esc | KeyCode::Left | KeyCode::Char('d' | 'D') => self.setup_details = false,
                    KeyCode::Up => self.setup_scroll.set(scroll.saturating_sub(1)),
                    KeyCode::Down => self.setup_scroll.set(scroll.saturating_add(1)),
                    KeyCode::PageUp => self.setup_scroll.set(scroll.saturating_sub(8)),
                    KeyCode::PageDown => self.setup_scroll.set(scroll.saturating_add(8)),
                    _ => {}
                }
                return;
            }
            if key.code == KeyCode::Esc && self.editing.take().is_some() {
                self.input.clear();
                return;
            }
            if !self.busy() && self.editing.is_none() {
                match key.code {
                    KeyCode::Left if self.step > 0 && !self.setup_direct => {
                        self.step -= 1;
                        self.messages.clear();
                        self.prepare();
                        return;
                    }
                    KeyCode::Char('d' | 'D') if self.step == 3 || !self.messages.is_empty() => {
                        if self.step == 3 {
                            self.docker_status = crate::docker_setup::Prerequisites::inspect().label();
                            self.messages = vec![crate::operations::setup_docker_report()];
                        }
                        self.setup_details = true;
                        self.setup_scroll.set(0);
                        return;
                    }
                    _ => {}
                }
            }
        }
        if key.code == KeyCode::Esc {
            self.cancel();
            self.closed = true; return;
        }
        if key.code == KeyCode::PageUp { self.scroll = self.scroll.saturating_add(8); return; }
        if key.code == KeyCode::PageDown { self.scroll = self.scroll.saturating_sub(8); return; }
        let plain = !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        // C copies the link until a code is being entered; then every
        // printable key belongs to the code.
        if matches!(key.code, KeyCode::Char('c' | 'C')) && plain && self.editing.is_none() && self.code_input.is_empty() {
            if let Some(link) = &self.auth_link { self.copy_request = Some(link.clone()); return; }
        }
        if self.busy() && self.code_prompt {
            match key.code {
                KeyCode::Char(c) if plain && c.is_ascii_graphic() && self.code_input.len() < 2048 => self.code_input.push(c),
                KeyCode::Backspace => { self.code_input.pop(); }
                KeyCode::Enter if crate::operations::valid_auth_code(&self.code_input) => {
                    let code = std::mem::take(&mut self.code_input);
                    if self.codes.as_ref().is_some_and(|codes| codes.send(code).is_ok()) { self.code_prompt = false; }
                    else { self.messages.push("Sign-in is no longer waiting for a code".into()); }
                }
                _ => {}
            }
            return;
        }
        if self.busy() || self.requested { return; }
        if let Some(field) = self.editing {
            match key.code {
                KeyCode::Char(c) if !unsafe_input_char(c)
                    && !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                    && self.input.len() + c.len_utf8() <= 4096 => self.input.push(c),
                KeyCode::Backspace => { self.input.pop(); }
                KeyCode::Enter => {
                    let result = if field.starts_with("docker_") { crate::operations::setup_docker_setting(field, &self.input) }
                        else { crate::operations::setup_default(field, Some(&self.input)) };
                    let saved = result.is_ok();
                    self.messages = vec![result.unwrap_or_else(|e| e.to_string())];
                    self.setup_scroll.set(0);
                    if saved {
                        self.editing = None;
                        self.input.clear();
                        if self.step == 3 {
                            self.docker_status = crate::docker_setup::Prerequisites::inspect().label();
                        }
                    }
                }
                _ => {}
            }
            return;
        }
        match key.code {
            KeyCode::Up => self.selected = self.selected.saturating_sub(1),
            KeyCode::Down => self.selected = (self.selected + 1).min(self.rows.len().saturating_sub(1)),
            KeyCode::Enter => self.apply(),
            _ => {}
        }
    }
    fn apply(&mut self) {
        self.scroll = 0;
        let action = self.rows[self.selected].1.clone();
        match action {
            Action::Preference(field) => {
                self.editing = Some(field);
                self.input.clear();
                self.messages.clear();
                return;
            }
            Action::DockerGuide | Action::DockerReport => {
                self.docker_status = crate::docker_setup::Prerequisites::inspect().label();
                self.messages = vec![if matches!(action, Action::DockerReport) {
                    crate::operations::setup_docker_report()
                } else { crate::operations::setup_docker_guide() }];
                self.setup_details = true;
                self.setup_scroll.set(0);
                return;
            }
            Action::CredentialEdit(vendor) => { self.secret = Some(Editor::new(vendor)); self.selected = 0; return; }
            Action::CredentialRemove(vendor) => {
                match doxa_vendors::credentials::remove(vendor) {
                    Ok(()) => { self.credentials_changed.push(vendor); self.messages.push(format!("Saved {} API key removed", credential_editor::label(vendor))); }
                    Err(_) => self.messages.push("Saved API key was not removed; check private credential-file ownership".into()),
                }
                self.prepare(); return;
            }
            _ => {},
        }
        if let Action::Maintenance(kind, restart) = action {
            let (sender, receiver) = mpsc::channel(); self.worker = Some(receiver);
            let cancel = Arc::new(AtomicBool::new(false)); self.cancel = Some(cancel.clone());
            let engine = self.engine.clone();
            let complete = Arc::new(AtomicBool::new(false)); self.restart_complete = Some(complete.clone());
            self.messages = vec![if kind == "update" { "Building and installing latest main…" } else { "Checking dependencies…" }.into()];
            self.worker_thread = Some(std::thread::spawn(move || {
                let result = crate::maintenance::run(kind, engine.as_deref(), &cancel);
                complete.store(result.is_ok() && restart, Ordering::Release);
                let _ = sender.send((true, result.unwrap_or_else(|e| e.to_string())));
            })); return;
        }
        if matches!(action, Action::MeshOpen | Action::MeshStop) {
            if let Some(mesh) = &self.mesh { if matches!(action, Action::MeshOpen) { mesh.open(); } else { mesh.stop(); } }
            return;
        }
        if let Action::Auth(request) = action {
            let (sender, receiver) = mpsc::channel(); self.worker = Some(receiver);
            let cancel = Arc::new(AtomicBool::new(false)); self.cancel = Some(cancel.clone());
            let (codes, code_receiver) = mpsc::channel(); self.codes = Some(codes);
            self.worker_thread = Some(std::thread::spawn(move || {
                let result = crate::operations::auth_action_request_with_codes(request, |message| { let _ = sender.send((false, message)); }, &cancel, Some(&code_receiver));
                let _ = sender.send((true, result.unwrap_or_else(|error| error.to_string())));
            })); return;
        }
        if matches!(action, Action::Report | Action::Reload) && !(self.kind == "setup" && self.step >= 2) {
            let setup = self.kind == "setup";
            let reload = matches!(action, Action::Reload);
            let (sender, receiver) = mpsc::channel(); self.worker = Some(receiver);
            self.worker_thread = Some(std::thread::spawn(move || {
                let result = if setup {
                    crate::operations::auth_status(None).map(|status| format!(
                        "{status}\n\nUse /login to sign in to Claude or Codex. Return to Accounts to edit DeepSeek or GLM API keys."
                    ))
                } else {
                    crate::operations::plugins_bridge(reload)
                };
                let _ = sender.send((true, result.unwrap_or_else(|e| e.to_string())));
            }));
            if setup { self.messages.clear(); }
            return;
        }
        let result = match action {
            Action::Store(shared) => crate::operations::setup_choose_store(shared),
            Action::Plugins(on) => crate::operations::plugins_change(on),
            Action::Report => if self.kind == "setup" { crate::operations::setup_report() } else { crate::operations::plugins_report() },
            Action::Reload => crate::operations::plugins_reload(),
            Action::Skip => Ok("Skipped".into()),
            Action::Auth(_) => unreachable!(),
            Action::Maintenance(_, _) | Action::MeshOpen | Action::MeshStop | Action::CredentialEdit(_) | Action::CredentialRemove(_) | Action::Preference(_) | Action::DockerReport | Action::DockerGuide => unreachable!(),
        };
        let success = result.is_ok(); self.plugins_changed |= success && matches!(self.kind.as_str(), "plugins" | "reload-plugins"); self.messages.push(result.unwrap_or_else(|e| e.to_string()));
        if self.kind == "setup" && success {
            if self.step >= 3 {
                self.closed = true;
            } else {
                self.messages.clear();
                self.step += 1;
                self.prepare();
            }
        }
    }
}

impl Drop for Menu {
    fn drop(&mut self) { self.cancel(); if let Some(worker) = self.worker_thread.take() { let _ = worker.join(); } }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn setup_keeps_docker_details_and_field_edits_local() {
        let mut menu = Menu::docker_setup();
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(40, 10)).unwrap();
        let paint = |menu: &Menu, terminal: &mut ratatui::Terminal<ratatui::backend::TestBackend>| {
            terminal.draw(|frame| menu.draw_setup(frame, frame.area())).unwrap();
            terminal.backend().buffer().content().iter().map(|cell| cell.symbol()).collect::<String>()
        };
        assert!(paint(&menu, &mut terminal).contains("Check Docker prerequisites"));
        menu.key(key(KeyCode::Enter));
        assert!(paint(&menu, &mut terminal).contains("Docker prerequisites"));
        assert!(menu.setup_details);
        menu.key(key(KeyCode::PageDown));
        assert!(!paint(&menu, &mut terminal).contains("Docker prerequisites"));
        menu.key(key(KeyCode::Esc));
        assert!(!menu.closed() && !menu.setup_details);
        menu.key(key(KeyCode::Down));
        menu.key(key(KeyCode::Enter));
        assert!(menu.paste("sha256:example\n"));
        assert!(paint(&menu, &mut terminal).contains("sha256:example▏"));
        menu.key(key(KeyCode::Esc));
        assert_eq!(menu.editing, None);
        assert!(menu.input.is_empty() && !menu.closed());
        menu.key(key(KeyCode::Esc));
        assert!(menu.closed());
    }

    #[test]
    fn setup_checks_authentication_on_the_accounts_step() {
        let mut menu = Menu::new("setup");
        let (sender, worker) = mpsc::channel();
        menu.worker = Some(worker);
        sender.send((true, "Claude authenticated".into())).unwrap();
        menu.poll();
        assert_eq!(menu.step, 0);
        assert!(menu.setup_details);
        menu.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        menu.selected = 1;
        menu.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(menu.step, 1);
        assert!(!menu.rows.iter().any(|(_, action)| matches!(action, Action::CredentialEdit(_))));
        menu.key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
        assert_eq!(menu.step, 0);
    }

    #[test]
    fn setup_docker_stage_has_reviewable_actions_and_does_not_finish_with_defaults() {
        let mut menu=Menu::new("setup");
        menu.step=2; menu.prepare();
        menu.selected=2; menu.key(KeyEvent::new(KeyCode::Enter,crossterm::event::KeyModifiers::NONE));
        assert_eq!(menu.step,3); assert!(!menu.closed() && !menu.busy());
        let lines=menu.lines(140).join("\n");
        for label in ["Check Docker prerequisites","Edit Docker worker image digest","Edit rootless Docker socket","Show rootless Engine and image build steps"] { assert!(lines.contains(label)); }
        menu.selected=1; menu.key(KeyEvent::new(KeyCode::Enter,crossterm::event::KeyModifiers::NONE));
        assert_eq!(menu.editing,Some("docker_image"));
        assert!(!menu.closed() && !menu.busy());
    }
    #[test]
    fn maintenance_menu_keeps_update_reviewable_until_enter() {
        let doctor = Menu::maintenance("doctor", Some("codex".into()), false);
        assert!(doctor.requested); assert!(!doctor.busy());
        let update = Menu::maintenance("update", None, true);
        assert!(!update.requested && !update.busy());
        assert!(matches!(update.rows[0].1, Action::Maintenance("update", true)));
    }
    #[test]
    fn plugin_commands_queue_the_correct_initial_operation_without_side_effects() {
        let report = Menu::with_plugin_report(false);
        assert!(report.requested && !report.busy());
        assert!(matches!(report.rows[0].1, Action::Report));
        assert!(!report.choice_at(1));
        let reload = Menu::with_plugin_report(true);
        assert!(reload.requested && !reload.busy());
        assert!(matches!(reload.rows[0].1, Action::Reload));
        assert!(matches!(reload.rows[1].1, Action::Plugins(true)));
        assert!(matches!(reload.rows[2].1, Action::Plugins(false)));
    }
    #[test]
    fn explicit_auth_argument_selection_is_pure_until_popup_is_visible() {
        let browser = Menu::with_auth_args("login", "claude").unwrap();
        assert_eq!(browser.selected, 0); assert!(browser.requested); assert!(!browser.busy());
        let device = Menu::with_auth_args("login", "codex --device-auth").unwrap();
        assert_eq!(device.selected, 2); assert!(device.requested); assert!(!device.busy());
        assert!(device.lines(80).iter().any(|line| line.contains("device code")));
        let chooser = Menu::with_auth_args("logout", "").unwrap();
        assert!(!chooser.requested); assert!(!chooser.busy());
        assert!(Menu::with_auth_args("login", "claude --device-auth").is_err());
        assert!(Menu::with_auth_args("logout", "codex --device-auth").is_err());
        assert!(Menu::with_auth_args("login", "codex --with-api-key").is_err());
    }
    #[test]
    fn public_progress_wraps_without_truncation_and_reports_scroll() {
        let mut menu = Menu::new("plugins");
        menu.messages.push("abcdefghijklmnopqrstuvwxyz".into());
        assert_eq!(menu.lines(8).iter().skip(4).cloned().collect::<String>(), "abcdefghijklmnopqrstuvwxyz");
        menu.messages.push((0..30).map(|n| format!("line {n}")).collect::<Vec<_>>().join("\n"));
        let latest = menu.lines(80);
        menu.key(KeyEvent::new(KeyCode::PageUp, crossterm::event::KeyModifiers::NONE));
        assert_ne!(menu.lines(80), latest);
    }
    #[test]
    fn running_login_copies_its_exact_sign_in_link_on_c_only() {
        let url = "https://claude.ai/oauth/authorize?SYNTHETIC-opaque-request-id-for-tests-0000000";
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        let mut menu = Menu::new("login");
        let (sender, receiver) = mpsc::channel(); menu.worker = Some(receiver);
        menu.key(key(KeyCode::Char('c')));
        assert_eq!(menu.take_copy_request(), None, "no link yet");
        sender.send((false, format!("{}\n{url}", crate::operations::AUTH_LINK_HEADING))).unwrap();
        menu.poll();
        let lines = menu.lines(120);
        assert!(lines[0].contains("C copy link"), "{lines:?}");
        assert!(lines.iter().any(|line| line == url), "link stands alone on its own row: {lines:?}");
        menu.key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        assert_eq!(menu.take_copy_request(), None, "Ctrl+C is not the copy key");
        menu.key(key(KeyCode::Char('c')));
        assert_eq!(menu.take_copy_request().as_deref(), Some(url));
        assert_eq!(menu.take_copy_request(), None, "a request is taken once");
        menu.key(key(KeyCode::Char('C')));
        assert_eq!(menu.take_copy_request().as_deref(), Some(url));
        sender.send((true, "Claude (Anthropic) login completed".into())).unwrap();
        menu.poll();
        assert!(!menu.busy());
        menu.key(key(KeyCode::Char('c')));
        assert_eq!(menu.take_copy_request(), None, "a finished login drops its link");
        assert!(!menu.lines(120)[0].contains("C copy link"));
    }
    #[test]
    fn claude_code_prompt_takes_a_masked_code_and_hands_it_to_the_login() {
        let url = "https://claude.ai/oauth/authorize?SYNTHETIC-opaque-request-id-for-tests-0000000";
        let code = "cSYNTHETIC-code#state";
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        let mut menu = Menu::new("login");
        let progress = menu.attach_test_worker();
        let codes = menu.attach_test_codes();
        progress.send((false, format!("{}\n{url}", crate::operations::AUTH_LINK_HEADING))).unwrap();
        progress.send((false, crate::operations::AUTH_CODE_PROMPT.into())).unwrap();
        menu.poll();
        let lines = menu.lines(120);
        assert!(lines[0].contains("C copy link") && lines[0].contains("Enter send code"), "{lines:?}");
        assert_eq!(lines.last().map(String::as_str), Some("Code: (paste here)"));
        menu.key(key(KeyCode::Char('c')));
        assert_eq!(menu.take_copy_request().as_deref(), Some(url), "an empty field leaves C as the copy key");
        assert!(menu.paste(&format!("  {code}\n")));
        assert!(!menu.lines(120)[0].contains("C copy link"));
        menu.key(key(KeyCode::Char('c')));
        assert_eq!(menu.take_copy_request(), None, "once a code is entered, C is part of it");
        menu.key(key(KeyCode::Backspace));
        assert!(!menu.lines(120).join("\n").contains("SYNTHETIC-code"), "the code is never shown");
        assert!(menu.lines(120).last().unwrap().contains(&format!("({} characters, hidden)", code.len())));
        assert!(codes.try_recv().is_err(), "nothing is sent before Enter");
        menu.key(key(KeyCode::Enter));
        assert_eq!(codes.try_recv().as_deref(), Ok(code));
        assert!(!menu.lines(120).iter().any(|line| line.starts_with("Code:")), "the field closes once sent");
        assert!(!menu.paste("second paste"), "a closed prompt does not swallow pastes");
        progress.send((true, "Claude (Anthropic) login completed".into())).unwrap();
        menu.poll();
        assert!(!menu.busy());
    }
    #[test]
    fn closing_menu_cancels_private_auth_worker() {
        let cancel = Arc::new(AtomicBool::new(false));
        let mut menu = Menu::new("login"); menu.cancel = Some(cancel.clone());
        menu.key(KeyEvent::new(KeyCode::Esc, crossterm::event::KeyModifiers::NONE));
        assert!(cancel.load(Ordering::Acquire)); assert!(menu.closed());
    }
    #[test]
    fn login_menu_requires_explicit_provider_and_never_runs_on_open() {
        let mut menu = Menu::new("login");
        menu.poll(); menu.hover(1);
        assert!(!menu.busy());
        assert!(!menu.choice_at(0)); assert!(menu.choice_at(1)); assert!(!menu.choice_at(99));
        assert!(menu.lines(80).iter().any(|l| l.contains("Claude")));
        menu.key(KeyEvent::new(KeyCode::Down, crossterm::event::KeyModifiers::NONE));
        assert_eq!(menu.selected, 1);
        menu.key(KeyEvent::new(KeyCode::Esc, crossterm::event::KeyModifiers::NONE));
        assert!(menu.closed());
    }
}
