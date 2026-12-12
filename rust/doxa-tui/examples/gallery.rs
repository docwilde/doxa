//! Deterministic gallery frames rendered through the production Ratatui App.
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use doxa_tui::ui::{App, Focus};
use doxa_tui::{history, transport::TranscriptSnapshot};
use doxa_worktrees::RepoStatus;
use ratatui::{backend::{CrosstermBackend, TestBackend}, style::Color, Terminal};
use serde_json::{json, Value};
use unicode_width::UnicodeWidthStr;

fn key(app: &mut App, code: KeyCode, modifiers: KeyModifiers) {
    app.handle(Event::Key(KeyEvent::new(code, modifiers)));
}

fn event(app: &mut App, id: &str, kind: &str, data: Value) {
    app.apply_daemon_frame(&json!({"type":"event","session_id":id,"event":{"type":kind,"data":data}}));
}

fn click_visible_text(app: &mut App, text: &str) {
    click_visible_text_order(app, text, false);
}

fn click_visible_text_order(app: &mut App, text: &str, from_bottom: bool) {
    mouse_visible_text(app,text,from_bottom,MouseEventKind::Down(MouseButton::Left));
}

fn mouse_visible_text(app: &mut App, text: &str, from_bottom: bool, kind: MouseEventKind) {
    let mut terminal = Terminal::new(TestBackend::new(126, 31)).unwrap();
    terminal.draw(|frame| app.draw(frame)).unwrap();
    let label = text.chars().map(|c| c.to_string()).collect::<Vec<_>>();
    // Chips sit below the transcript, which may contain the same target ID.
    let rows = if from_bottom { (0..31).rev().collect::<Vec<_>>() } else { (0..31).collect() };
    let point = rows.into_iter().find_map(|y| (0..=126-label.len() as u16).find_map(|x| {
        label.iter().enumerate().all(|(offset, symbol)|
            terminal.backend().buffer()[(x + offset as u16, y)].symbol() == symbol.as_str())
            .then_some((x, y))
    })).expect("visible fixture control");
    app.handle(Event::Mouse(MouseEvent { kind,
        column: point.0, row: point.1, modifiers: KeyModifiers::NONE }));
}

fn tool_activity(app: &mut App) {
    event(app,"demo-codex-01","tool_call",json!({"id":"tool-1","name":"Read","input":{"path":"src/parser.rs"}}));
    event(app,"demo-codex-01","tool_result",json!({"id":"tool-1","name":"Read","result_summary":"File read successfully","duration_ms":42}));
    event(app,"demo-codex-01","tool_result_detail",json!({"id":"tool-1","text":"pub fn parse(input: &str) -> Result<Node, Error> {\n    check_bounds(input)?;\n    decode(input)\n}"}));
    event(app,"demo-codex-01","tool_call",json!({"id":"tool-2","name":"Edit","input":{"path":"src/parser.rs"}}));
    event(app,"demo-codex-01","tool_result",json!({"id":"tool-2","name":"Edit","result_summary":"Updated 2 hunks","duration_ms":81}));
    event(app,"demo-codex-01","tool_result_detail",json!({"id":"tool-2","text":"Updated src/parser.rs and src/parser_test.rs; bounds and reconnect checks passed."}));
}

fn open_first_tool(app: &mut App) {
    app.focus = Focus::Transcript;
    let mut terminal = Terminal::new(TestBackend::new(126, 31)).unwrap();
    terminal.draw(|frame| app.draw(frame)).unwrap();
    key(app, KeyCode::Enter, KeyModifiers::NONE);
    terminal.draw(|frame| app.draw(frame)).unwrap();
    key(app, KeyCode::Char(']'), KeyModifiers::NONE);
    key(app, KeyCode::Enter, KeyModifiers::NONE);
}

// These are the normalized events emitted for a Codex webSearch whose
// action details first become available on item/completed. The gallery drives
// the production card reducer; it never calls an engine or browser.
fn completed_web_activity(app: &mut App) {
    let input = json!({"action":"search","queries":[
        "Rust parser bounds checks", "Rust reconnect regression tests"
    ]});
    let detail = format!("Web request completed.\nRequest: {}\nPage/search result content is not exposed by Codex in this tool event.",
        serde_json::to_string_pretty(&input).unwrap());
    let summary: String = detail.chars().take(280).collect();
    event(app,"demo-codex-01","tool_call",json!({"id":"web-1","name":"web_search",
        "input":{"details":"Request details not yet reported by Codex"}}));
    event(app,"demo-codex-01","tool_result",json!({"id":"web-1","name":"web_search",
        "input":input,"result_summary":summary,"duration_ms":126,"is_error":false}));
    event(app,"demo-codex-01","tool_result_detail",json!({"id":"web-1","text":detail}));
}

fn fixture() -> App {
    let mut app = App::default();
    app.handle(Event::Resize(126, 31));
    app.rail_width = 23;
    app.apply_daemon_frame(&json!({"type":"hello","session_id":"demo-codex-01","engine":"codex","model":"gpt-6-sol","cwd":"/demo/project","lore_scrub":"ready"}));
    app.apply_daemon_frame(&json!({"type":"hello","session_id":"demo-claude-02","engine":"claude","model":"claude-sonnet-4","cwd":"/demo/project","permission_mode":"default","can_set_permission_mode":true,"lore_scrub":"ready"}));
    app.apply_daemon_frame(&json!({"type":"hello","session_id":"demo-deepseek-03","engine":"deepseek","model":"deepseek-chat","cwd":"/demo/project","lore_scrub":"ready"}));
    for id in ["demo-codex-01", "demo-claude-02", "demo-deepseek-03"] {
        app.set_lore_memory_usage(id, 3471, 8800, 2824, 4500);
    }
    app.groups[0].active = 0;
    app.sessions.iter_mut().for_each(|s| s.title = match s.id.as_str() {
        "demo-codex-01" => "Refactor parser".into(),
        "demo-claude-02" => "Review tests".into(),
        _ => "Write release notes".into(),
    });
    event(&mut app,"demo-codex-01","text_delta",json!({"text":"## Parser update\n\nThe boundary is now explicit. Three checks passed:\n\n- Input stays bounded\n- Errors keep their source\n- Reconnect restores the transcript\n\n| Check | Result |\n| --- | --- |\n| Parse | Passed |\n| Restore | Passed |\n\nRead the [parser guide](https://doc.rust-lang.org/book/ch09-02-recoverable-errors-with-result.html) for the error-handling contract."}));
    event(&mut app,"demo-codex-01","turn_done",json!({"input_tokens":4821,"output_tokens":918,"usage_scope":"session","usage_source":"codex_cli_turn_completed","ctx_percentage":18.0,"session_cost_usd":0.0187}));
    event(&mut app,"demo-claude-02","text_delta",json!({"text":"## Test review\n\nThe new cases cover clipped input and reconnects. One edge case remains in the transport fixture."}));
    event(&mut app,"demo-claude-02","turn_done",json!({"ctx_percentage":9.0,"session_cost_usd":0.0062}));
    app.notice = format!("Rust {} · fixture session", env!("CARGO_PKG_VERSION"));
    app
}

fn scene(name: &str) -> App {
    let mut app = fixture();
    match name {
        "hero" => {
            app.rail_visible = true;
            app.groups[0].tabs = vec!["demo-codex-01".into(), "demo-claude-02".into(), "demo-deepseek-03".into()];
            app.set_repo_status("demo-codex-01", RepoStatus::Repository {
                repo: "project".into(), base: Some("main".into()),
                checked_out: Some("feat".into()), sha: Some("a1b2c3d".into()),
                worktree: Some("feat".into()),
            });
        }
        "triage" | "pane-triage" | "project-label" => {
            app.rail_visible = true;
            app.groups[0].tabs = vec!["demo-codex-01".into(), "demo-claude-02".into(), "demo-deepseek-03".into()];
            for id in ["demo-codex-01", "demo-claude-02", "demo-deepseek-03"] {
                app.set_repo_status(id, RepoStatus::Repository {
                    repo: "project".into(), base: Some("main".into()),
                    checked_out: Some("feat".into()), sha: Some("a1b2c3d".into()),
                    worktree: Some("feat".into()),
                });
                app.set_project_root_fixture(id, "/demo/project".into());
            }
            event(&mut app, "demo-deepseek-03", "needs_input", json!({
                "id":"triage-question", "kind":"ask_user", "title":"Approve release notes",
                "questions":[{"question":"Are these notes ready?", "header":"Review",
                    "options":[{"label":"Approve", "description":"Continue the fixture"},
                               {"label":"Revise", "description":"Keep reviewing"}]}]
            }));
            if name == "project-label" {
                app.set_project_label_fixture("/demo/project".into(), "Client Work".into());
                app.notice = format!("Rust {} · explicit project label · fixture", env!("CARGO_PKG_VERSION"));
            } else if name == "pane-triage" {
                app.notice = format!("Rust {} · pane rail · fixture", env!("CARGO_PKG_VERSION"));
            } else {
                app.notice = format!("Rust {} · hidden tab #3 needs input · fixture", env!("CARGO_PKG_VERSION"));
            }
        }
        "image-preview" => {
            app.groups[0].tabs = vec!["demo-codex-01".into()];
            if let Some(session) = app.sessions.iter_mut().find(|session| session.id == "demo-codex-01") {
                session.transcript.clear();
            }
            let repo = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../..").canonicalize().expect("gallery repository");
            app.apply_daemon_frame(&json!({"type":"hello","session_id":"demo-codex-01",
                "engine":"codex","model":"gpt-6-sol","cwd":repo}));
            app.set_repo_status("demo-codex-01", RepoStatus::Directory { name: "example images".into() });
            let image = repo.join("assets/logo.png")
                .canonicalize().expect("checked-in image fixture");
            event(&mut app, "demo-codex-01", "text_delta", json!({"text":format!(
                "## Image preview\n\nA [local image guide](https://ratatui.rs/) introduces ![DOXA logo](<{}>) inside the same paragraph.\n\nThe alt text, preview, and [following link](https://github.com/ratatui/ratatui) keep their transcript positions.",
                image.display())}));
            app.notice = "Fixture · inline local image · halfblock backend".into();
        }
        "isolation" => {
            app.groups[0].tabs = vec!["demo-codex-01".into()];
            event(&mut app, "demo-codex-01", "isolation_changed", json!({"isolation": {
                "profile":"docker-open", "state":"ready", "engine":"rootless Docker",
                "network":"open egress", "memory_bytes":4294967296_u64,
                "cpus":2, "pids":256, "disk_usage_bytes":1610612736_u64,
                "disk_soft_limit_bytes":21474836480_u64,
                "disk_free_bytes":8589934592_u64,
                "disk_free_floor_bytes":2147483648_u64,
                "image":"doxa-session@sha256:example-fixture",
                "disk_limit":"monitored turn gate", "credential_exposure":"selected provider only"
            }}));
            app.input = "/isolation".into();
            key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
            app.notice = "Fixture · synthetic Docker policy · no container launched".into();
        }
        "repo-picker" => {
            app.groups[0].tabs = vec!["demo-codex-01".into()];
            let cwd = std::env::current_dir().expect("gallery repository directory");
            app.apply_daemon_frame(&json!({"type":"hello","session_id":"demo-codex-01",
                "engine":"codex","model":"gpt-6-sol","cwd":cwd}));
            app.set_repo_status("demo-codex-01", RepoStatus::Directory { name: "doxa".into() });
            let mut terminal = Terminal::new(TestBackend::new(126, 31)).unwrap();
            terminal.draw(|frame| app.draw(frame)).unwrap();
            let label = ["d", "i", "r", " ", "d", "o", "x", "a"];
            let point = (0..31).find_map(|y| (0..=126-label.len() as u16).find_map(|x| {
                label.iter().enumerate().all(|(offset, symbol)|
                    terminal.backend().buffer()[(x + offset as u16, y)].symbol() == *symbol)
                    .then_some((x, y))
            })).expect("visible directory chip");
            app.handle(Event::Mouse(MouseEvent { kind: MouseEventKind::Down(MouseButton::Left),
                column: point.0, row: point.1, modifiers: KeyModifiers::NONE }));
        }
        "claude-session" => {
            app.groups[0].tabs = vec!["demo-codex-01".into()];
            app.input = "/engine".into();
            key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
            key(&mut app, KeyCode::Down, KeyModifiers::NONE);
            key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        }
        "tool-activity" => {
            tool_activity(&mut app);
        }
        "tool-expanded" => {
            app.groups[0].tabs = vec!["demo-codex-01".into()];
            if let Some(session) = app.sessions.iter_mut().find(|session| session.id == "demo-codex-01") {
                session.transcript.clear();
            }
            event(&mut app,"demo-codex-01","text_delta",json!({"text":
                "## Documentation check\n\nCodex reported the completed search action and its two queries."}));
            completed_web_activity(&mut app);
            open_first_tool(&mut app);
            app.notice = "Fixture · completed Codex web request · no browser or provider".into();
        }
        "tool-entries" => {
            app.groups[0].tabs = vec!["demo-codex-01".into()];
            if let Some(session) = app.sessions.iter_mut().find(|session| session.id == "demo-codex-01") {
                session.transcript.clear();
            }
            event(&mut app, "demo-codex-01", "text_delta", json!({"text":
                "## Parser checks\n\nBounds and reconnect checks passed. Open each tool call to inspect its input and result."}));
            tool_activity(&mut app);
            open_first_tool(&mut app);
            app.notice = format!("Rust {} · individual tool entries fixture", env!("CARGO_PKG_VERSION"));
        }
        "restored-tool" => {
            app.groups[0].tabs = vec!["demo-claude-02".into()];
            if let Some(session) = app.sessions.iter_mut().find(|session| session.id == "demo-claude-02") {
                session.transcript.clear();
            }
            let records = [
                json!({"type":"user","message":{"content":"Review the parser after reconnect."}}),
                json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":"restore-1","name":"Read","input":{"path":"src/parser.rs"}}]}}),
                json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"restore-1","content":"pub fn parse(input: &str) -> Result<Node, Error> {\n    check_bounds(input)?;\n    decode(input)\n}\n\nThe remaining boundary case is covered by parser_test.rs."}]}}),
            ];
            let bytes = records.iter().map(Value::to_string).collect::<Vec<_>>().join("\n").into_bytes();
            let markdown = history::render(&TranscriptSnapshot { bytes, earlier_bytes_omitted: false, ..Default::default() });
            event(&mut app, "demo-claude-02", "text_delta", json!({"text":markdown,"snapshot":true}));
            open_first_tool(&mut app);
            app.notice = "Restored session · expanded tool detail".into();
        }
        "processing" => {
            app.groups[0].tabs = vec!["demo-codex-01".into()];
            if let Some(session) = app.sessions.iter_mut().find(|session| session.id == "demo-codex-01") {
                session.transcript.clear();
            }
            event(&mut app,"demo-codex-01","turn_started",json!({"prompt":"Summarize the parser change."}));
            event(&mut app,"demo-codex-01","text_delta",json!({"text":"The parser now checks bounds before decoding."}));
            event(&mut app,"demo-codex-01","turn_done",json!({"is_error":false}));
            event(&mut app,"demo-codex-01","turn_started",json!({"prompt":"What should I test next?"}));
            tool_activity(&mut app);
            event(&mut app,"demo-codex-01","text_delta",json!({"text":"The bounds and reconnect checks pass. I am checking the remaining error paths."}));
        }
        "reasoning" => {
            app.groups[0].tabs = vec!["demo-deepseek-03".into()];
            if let Some(session) = app.sessions.iter_mut().find(|session| session.id == "demo-deepseek-03") {
                session.transcript.clear();
            }
            event(&mut app,"demo-deepseek-03","turn_started",json!({"prompt":"Compare the two parser designs."}));
            event(&mut app,"demo-deepseek-03","reasoning_progress",json!({"approx_tokens":128}));
        }
        "commands" => {
            app.groups[0].tabs = vec!["demo-codex-01".into()];
            for ch in "/mo".chars() { key(&mut app, KeyCode::Char(ch), KeyModifiers::NONE); }
        }
        "help" => {
            app.groups[0].tabs = vec!["demo-codex-01".into()];
            app.input = "/help".into();
            key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        }
        "settings" => {
            app.groups[0].tabs = vec!["demo-codex-01".into()];
            app.input = "/settings".into();
            key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
            // The production title-tab hit path, with no preference writes.
            click_visible_text(&mut app, "Appearance");
            mouse_visible_text(&mut app,"Memory",false,MouseEventKind::Moved);
            app.notice = "Fixture · Appearance selected · Memory hovered · changes are not saved".into();
        }
        "settings-mcp" => {
            app.groups[0].tabs=vec!["demo-deepseek-03".into()];
            app.input="/settings".into();key(&mut app,KeyCode::Enter,KeyModifiers::NONE);
            key(&mut app,KeyCode::Char('0'),KeyModifiers::NONE);
            app.notice="Fixture · MCP off · four search-key editors · no connections or credentials".into();
        }
        "glm-account" => {
            use doxa_vendors::glm_billing::{account_report,Profile,QuotaSnapshot};
            let report=account_report(Some(Profile::ApiResourceBundle),true,false,&QuotaSnapshot::not_checked());
            app.apply_daemon_frame(&json!({"type":"hello","session_id":"demo-glm-04","engine":"glm","model":"glm-5.3-flash","cwd":"/demo/project","billing":report}));
            app.groups[0].tabs=vec!["demo-glm-04".into()];app.groups[0].active=0;
            app.input="/usage".into();key(&mut app,KeyCode::Enter,KeyModifiers::NONE);
            app.notice="Fixture · owner-declared API bundle · cash and remainder unknown · monitor off".into();
        }
        "setup-docker" => {
            app.groups[0].tabs=vec!["demo-codex-01".into()];
            app.input="/setup docker".into();key(&mut app,KeyCode::Enter,KeyModifiers::NONE);
            app.notice="Fixture · Docker setup actions · no Engine/image changes".into();
        }
        "settings-router" => {
            app.groups[0].tabs = vec!["demo-codex-01".into()];
            app.input = "/settings".into();
            key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
            // Stage the Session's first two rows through the real editor. No
            // Ctrl+S save or Ctrl+P account/catalog review is performed.
            key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
            key(&mut app, KeyCode::End, KeyModifiers::NONE);
            key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
            key(&mut app, KeyCode::Down, KeyModifiers::NONE);
            key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
            for ch in "/private/reviewed-router.json".chars() {
                key(&mut app, KeyCode::Char(ch), KeyModifiers::NONE);
            }
            key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
            key(&mut app, KeyCode::Down, KeyModifiers::NONE);
            key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
            key(&mut app, KeyCode::Down, KeyModifiers::NONE);
            key(&mut app, KeyCode::Down, KeyModifiers::NONE);
            key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
            app.notice = "Fixture · staged SubQ Snap Router · not reviewed or saved".into();
        }
        "context" => {
            app.groups[0].tabs = vec!["demo-claude-02".into()];
            app.apply_daemon_frame(&json!({"type":"hello","session_id":"demo-claude-02",
                "engine":"claude","model":"claude-sonnet-4","cwd":"/demo/project",
                "ctx_tokens":42000,"ctx_max_tokens":200000,"ctx_percentage":21}));
            app.input = "/context".into();
            key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
            app.apply_daemon_frame(&json!({"type":"context_detail","session_id":"demo-claude-02","ok":true,
                "detail":{"source":"Synthetic provider context fixture","total_tokens":42000,"max_tokens":200000,
                    "percentage":21,"categories":[{"name":"System","tokens":8000},
                        {"name":"Tools","tokens":12000},{"name":"Conversation","tokens":22000},
                        {"name":"Free space","tokens":158000}]}}));
            app.notice = "Fixture · reported context tokens · LORE character caps stay separate".into();
        }
        "usage-quota" => {
            let id = "demo-claude-02";
            app.groups[0].tabs = vec![id.into()];
            event(&mut app, id, "billing", json!({
                "mode":"subscription", "type":"Max",
                "quota":"5h:42% week:75% opus:55% sonnet:34% included:21% extra:9%",
                "quota_limits":{
                    "five_hour":{"percent":42,"resets_at":1800000000},
                    "seven_day":{"percent":75,"resets_at":1900000000},
                    "seven_day_opus":{"percent":55},
                    "seven_day_sonnet":{"percent":34},
                    "seven_day_overage_included":{"percent":21},
                    "overage":{"percent":9}
                }
            }));
            app.input = "/usage".into();
            key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
            app.notice = "Fixture · synthetic provider quota snapshot · no billing request".into();
        }
        "routing-status" => {
            let id = "demo-router-04";
            app.apply_daemon_frame(&json!({"type":"hello","session_id":id,"engine":"router",
                "model":"auto","can_set_model":true,"cwd":"/demo/project","lore_scrub":"ready"}));
            app.groups[0].tabs = vec![id.into()];
            app.set_lore_memory_usage(id, 3471, 8800, 2824, 4500);
            app.sessions.iter_mut().find(|session| session.id == id).unwrap().title = "Routed parser review".into();
            let routing = json!({"target_id":"ds-fast","engine":"deepseek","model":"deepseek-flash",
                "effort":"none","route_mode":"auto","fallback_reason":null,
                "latency_ms":24,"cost_usd":0.000004,"cost_is_estimate":true});
            event(&mut app,id,"turn_started",json!({"prompt":"Review the parser boundary checks."}));
            event(&mut app,id,"routing_selected",routing.clone());
            event(&mut app,id,"text_delta",json!({"text":
                "## Routed review\n\nThe effective worker checked the boundary cases.\n\n- Auto remains the session's selection\n- The target supplies its model and effort\n- Session cost includes routing and worker calls"}));
            event(&mut app,id,"turn_done",json!({"is_error":false,"routing":routing,
                "session_cost_usd":0.001204,"cost_is_estimate":true}));
            click_visible_text_order(&mut app, "ds-fast", true);
            app.notice = "Fixture · synthetic routing decision and cost · no model calls".into();
        }
        "queued-prompts" => {
            app.groups[0].tabs = vec!["demo-codex-01".into()];
            app.sessions.iter_mut().for_each(|session| session.transcript.clear());
            event(&mut app,"demo-codex-01","turn_started",json!({"prompt":"Compare the parser changes."}));
            event(&mut app,"demo-codex-01","text_delta",json!({"text":
                "## Parser review\n\nBounds checks passed. I am checking reconnect behavior."}));
            event(&mut app,"demo-codex-01","prompt_queued",json!({"id":"q-next",
                "timestamp":"2026-10-11T13:25:00Z",
                "text":"Review **bounds** and **reconnect** checks next.\n\n- Keep the parser API stable\n- Explain remaining errors"}));
            app.notice = "Fixture · queued user prompt · same Markdown and stripe as ordinary prompts".into();
        }
        "background-tasks" | "task-list" => {
            let id = "demo-claude-02";
            app.groups[0].tabs = vec![id.into(), "demo-codex-01".into()];
            app.rail_width = 34;
            app.sessions.iter_mut().for_each(|session| session.transcript.clear());
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64;
            event(&mut app,id,"turn_started",json!({"prompt":"Check the parser in the background and tell me what you find."}));
            event(&mut app,id,"text_delta",json!({"text":
                "Two agents are reading the parser and a test run is going. I will report when they finish."}));
            event(&mut app,id,"turn_done",json!({"is_error":false}));
            event(&mut app,id,"background_tasks",json!({"running":4,"omitted":0,"tasks":[
                {"id":"a1","parent_id":null,"kind":"agent","title":"Map parser errors","agent_type":"Explore",
                    "activity":"Reading src/parser.rs","summary":"","status":"running","background":true,
                    "started_at":now-134_000,"ended_at":null,"total_tokens":18_420,"tool_uses":9},
                {"id":"a2","parent_id":"a1","kind":"agent","title":"Trace callers","agent_type":"Explore",
                    "activity":"Searching for parse(","summary":"","status":"running","background":true,
                    "started_at":now-41_000,"ended_at":null,"total_tokens":6_180,"tool_uses":3},
                {"id":"a3","parent_id":null,"kind":"agent","title":"Review reconnect tests","agent_type":"general-purpose",
                    "activity":"Running cargo test reconnect","summary":"","status":"running","background":true,
                    "started_at":now-97_000,"ended_at":null,"total_tokens":12_900,"tool_uses":6},
                {"id":"b1","parent_id":null,"kind":"shell","title":"cargo test --locked","agent_type":"",
                    "activity":"","summary":"","status":"running","background":true,
                    "started_at":now-88_000,"ended_at":null,"total_tokens":null,"tool_uses":null},
                {"id":"b0","parent_id":null,"kind":"shell","title":"cargo build --locked","agent_type":"",
                    "activity":"","summary":"Build finished without warnings","status":"completed","background":true,
                    "started_at":now-200_000,"ended_at":now-140_000,"total_tokens":null,"tool_uses":null}]}));
            if name == "task-list" {
                app.input = "/tasks".into();
                key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
                key(&mut app, KeyCode::Down, KeyModifiers::NONE);
            }
            app.notice = "Fixture · synthetic subagents and commands · no provider".into();
        }
        "peer-messages" | "peer-expanded" => {
            app.groups[0].tabs = vec!["demo-claude-02".into()];
            app.sessions.iter_mut().for_each(|session| session.transcript.clear());
            event(&mut app,"demo-claude-02","turn_started",json!({"prompt":"Review the parser changes."}));
            event(&mut app,"demo-claude-02","text_delta",json!({"text":"I will check bounds and reconnect behavior."}));
            event(&mut app,"demo-claude-02","turn_done",json!({"is_error":false}));
            let sender = "12345678-1234-1234-1234-123456789abc";
            event(&mut app,"demo-claude-02","peer_message",json!({"from_id":sender,
                "from_title":"Parser reviewer","sent_at":"2026-10-11T13:25:00Z",
                "body":"**Reviewer handoff**\n\nThe boundary checks passed. Please verify reconnect before approving."}));
            event(&mut app,"demo-claude-02","peer_sent",json!({"to":[sender],"failed":[],
                "sent_at":"2026-10-11T13:26:00Z",
                "body":"Received the handoff. I will verify reconnect before approving."}));
            event(&mut app,"demo-claude-02","prompt_queued",json!({"id":"q-peer","peer_started":true,
                "peer_origin":format!("Parser reviewer ({sender})"),
                "peer_origin_data":{"sender_session_id":sender,"sender_title":"Parser reviewer",
                    "message_id":"gallery-peer-queue","sent_at":"2026-10-11T13:25:00Z",
                    "from_repo":"/demo/project","remote_origin":null,"source":"peer_message"},
                "timestamp":"2026-10-11T13:25:00Z",
                "text":"Run the **reconnect review** next.\n\nReport unresolved errors before release."}));
            if name == "peer-expanded" {
                click_visible_text(&mut app, "Peer Parser reviewer");
                click_visible_text(&mut app, "Peer sent from");
            }
            app.notice = "Fixture · peer receipts, sent message and queued task · no message delivery".into();
        }
        "needs-input" => {
            event(&mut app,"demo-codex-01","needs_input",json!({"id":"req-1","kind":"ask_user","title":"Choose migration target","questions":[{"question":"Where should the migration run?","header":"Environment","options":[{"label":"Staging","description":"Validate before release"},{"label":"Production","description":"Apply to live data"}]}]}));
        }
        "permissions" => {
            app.groups[0].tabs = vec!["demo-claude-02".into()];
            key(&mut app, KeyCode::Char('p'), KeyModifiers::ALT);
        }
        "permission-request" => {
            app.groups[0].tabs = vec!["demo-claude-02".into()];
            app.input = "Keep this draft while reviewing the request".into();
            event(&mut app, "demo-claude-02", "needs_input", json!({
                "id":"permission-demo", "kind":"permission",
                "title":"Allow this command?", "tool_name":"Bash",
                "input_summary":"cargo test --locked -p parser",
                "require_full_review":true
            }));
            app.notice = format!("Rust {} · permission request fixture", env!("CARGO_PKG_VERSION"));
        }
        "effort" => {
            app.groups[0].tabs = vec!["demo-deepseek-03".into()];
            app.apply_daemon_frame(&json!({"type":"hello","session_id":"demo-deepseek-03",
                "engine":"deepseek","model":"deepseek-flash","effort":"high","cwd":"/demo/project"}));
            if let Some(session) = app.sessions.iter_mut().find(|session| session.id == "demo-deepseek-03") {
                session.title = "Compare models".into();
            }
            event(&mut app,"demo-deepseek-03","text_delta",json!({"text":
                "## Model options\n\nThe selected model supports reasoning effort controls.\n\n- This session reports high effort\n- Its next turn may use a different level\n- Model choices follow the selected engine"}));
            key(&mut app, KeyCode::Char('f'), KeyModifiers::ALT);
            app.notice = format!("Rust {} · effort fixture", env!("CARGO_PKG_VERSION"));
        }
        "history" => {
            app.show_history_fixture("layout", vec![
                history::OfflineSession { id: "saved-layout-01".into(), project: "doxa".into(),
                    markdown: "**You:** Improve the split layout".into(),
                    search_snippets: vec!["split layout responds to terminal resize".into(),
                        "pane layout keeps each prompt independent".into()], cwd: None },
                history::OfflineSession { id: "saved-layout-02".into(), project: "doxa".into(),
                    markdown: "**You:** Check the rail layout".into(),
                    search_snippets: vec!["rail layout preserves grouped sessions".into()], cwd: None },
            ]);
        }
        "queue" => {
            app.groups[0].tabs = vec!["demo-codex-01".into()];
            app.input = "/queue".into();
            key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
            app.apply_daemon_frame(&json!({"type":"queue_list_reply","session_id":"demo-codex-01",
                "ok":true,"rows":[
                    {"id":"q4","preview":"Review the parser error path after this turn"},
                    {"id":"q7","preview":"Summarize the test failures and proposed fix"}
                ]}));
        }
        "beliefs" | "belief-hover" => {
            app.groups[0].tabs = vec!["demo-codex-01".into()];
            app.sessions.iter_mut().for_each(|session| session.transcript.clear());
            // The fixture uses canonical newest-first order, independent of
            // IDs. An unknown timestamp stays unknown, without an invented date.
            app.show_belief_browser_timed_fixture(0, &[
                (17, "project:parser", "Reconnect preserves the current conversation.", Some("2026-09-27T12:15:00Z")),
                (3, "user", "Prefer concise explanations.", Some("2026-09-26T08:40:00Z")),
                (41, "project:parser", "Run parser checks before release.", None),
            ]);
            app.notice = "Fixture · per-belief decisions · writes disabled".into();
            if name=="belief-hover" {
                let mut terminal=Terminal::new(TestBackend::new(126,31)).unwrap();
                terminal.draw(|frame|app.draw(frame)).unwrap();
                app.show_belief_hover_fixture(17);
            }
        }
        "memory" => {
            app.groups[0].tabs = vec!["demo-codex-01".into()];
            app.show_memory_menu_fixture(0,
                &["Prefer concise explanations.", "Keep test evidence in reports."],
                &["Run parser checks before release.", "Keep reconnect behavior stable."],
                &[]);
        }
        "memory-management" | "memory-change" => {
            app.groups[0].tabs=vec!["demo-codex-01".into()];
            app.sessions.iter_mut().for_each(|session|session.transcript.clear());
            let entries=["Run parser checks before release.", "Keep each pane's draft with its session."];
            let chars=entries.join("\n").chars().count();
            app.set_lore_memory_usage("demo-codex-01",chars as u64,8800,2824,4500);
            app.show_memory_manager_fixture(0,"project",json!({"scope":"project","key":"/demo/project","sha256":"f".repeat(64),"entries":entries,"chars":chars,"cap_chars":8800})).unwrap();
            if name=="memory-change"{
                key(&mut app,KeyCode::Char('e'),KeyModifiers::NONE);
                for _ in entries[0].chars(){key(&mut app,KeyCode::Backspace,KeyModifiers::NONE);}
                for ch in "Run parser checks before every release.".chars(){key(&mut app,KeyCode::Char(ch),KeyModifiers::NONE);}
                key(&mut app,KeyCode::Enter,KeyModifiers::NONE);
            }
            app.notice="Fixture · curated memory · writes disabled".into();
        }
        "fleet-review" | "fleet-dependency" => {
            app.groups[0].tabs=vec!["demo-codex-01".into()];
            app.sessions.iter_mut().for_each(|session|session.transcript.clear());
            app.show_fleet_review_fixture(&json!({"review_version":1,"run_id":"parser-checks","root":"/demo/fleet","cwd":"/demo/project","mode":"supervisor","isolation":"docker-open","workers":2,"sessions":3,"seed":7,"run_budget_usd":6.0,"allow_unbudgeted":false,"approval_policy":"peer","approval_grace_s":30,"dry_run":false,"prompt_sha256":"a".repeat(64),"charter_sha256":"b".repeat(64),"assignments_sha256":"c".repeat(64),"quiescence_timeout_s":1800,"quiescence_grace_s":5,"preflight":"Planned coordinator + 2 workers; budget bounded","independent_review":{"supervisor":{"provider":"jev","model":"jev-1.13.0"},"supervisor_mode":"enforce","message_judge":{"provider":"jev","model":"jev-1.13.0"},"message_mode":"shadow","budget_usd":1.5,"max_calls":20,"interval_s":60,"input_usd_per_million":0.4,"output_usd_per_million":0.8,"risk_threshold":0.7},"slots":[{"index":0,"engine":"codex","model":"gpt-6-sol","role":"supervisor","lore":true},{"index":1,"engine":"claude","model":"claude-sonnet-4","role":"worker","lore":true,"task_sha256":"d".repeat(64),"allowed_paths":["src/parser.rs"],"depends_on":[]},{"index":2,"engine":"codex","model":"gpt-6-sol","role":"worker","lore":true,"task_sha256":"e".repeat(64),"allowed_paths":["src/parser_test.rs"],"depends_on":[1]}]})).unwrap();
            // Drive the same reducer/visibility watermark used by the live menu.
            let mut terminal=Terminal::new(TestBackend::new(126,31)).unwrap();
            terminal.draw(|frame|app.draw(frame)).unwrap();
            key(&mut app,KeyCode::PageDown,KeyModifiers::NONE);
            if name == "fleet-dependency" {
                key(&mut app,KeyCode::PageDown,KeyModifiers::NONE);
                key(&mut app,KeyCode::PageDown,KeyModifiers::NONE);
            }
            app.notice="Fixture · fleet launch review · controller disabled".into();
        }
        "fleet-view" => {
            app.rail_visible=true;
            app.show_fleet_sidebar_fixture("parser-checks","demo-codex-01",&["demo-claude-02","demo-deepseek-03"]);
            app.groups[0].tabs=vec!["demo-codex-01".into()];
            app.sessions.iter_mut().for_each(|session|session.transcript.clear());
            app.show_fleet_view_fixture("parser-checks",&[
                "## Fleet parser-checks · monitoring",
                "Charter: approved",
                "Isolation: docker-open",
                "Sessions: 3",
                "## Slot 0 · coordinator · active",
                "Session: demo-codex-01",
                "## Slot 1 · worker · active",
                "Session: demo-claude-02",
                "## Slot 2 · worker · dependency_waiting",
                "Dependency: Waits for slot 1 and human review",
                "Tests verified: false",
                "## Independent supervision",
                "Independent supervisor: subq:subq-snap-1.2 · enforce",
                "Fast message judge: jev:jev-1.13.0 · shadow",
                "Native controller phase: monitoring",
                "Total budget USD: 6.0",
                "Review allocation USD: 1.5",
                "Approval policy: peer",
                "Approvals asked: 0",
                "Auto approved: 0",
                "Attach a slot: /fleet attach parser-checks <index>",
            ]);
            app.notice="Fixture · recorded fleet view · no live controller".into();
        }
        "fleet-release-review" => {
            app.groups[0].tabs=vec!["demo-codex-01".into()];
            app.sessions.iter_mut().for_each(|session|session.transcript.clear());
            app.show_fleet_dependency_review_fixture(json!({
                "run_id":"parser-checks", "worker_index":1,
                "charter_sha256":"c".repeat(64), "assignment_id":"assignment-parser-1",
                "task_sha256":"t".repeat(64), "checkpoint_id":"checkpoint-parser-1",
                "handoff_id":"handoff-parser-1", "artifact_refs":["src/parser.rs"],
                "readback":{"next_action":"Review parser output and prepare dependent work","assumptions":["The checkpoint names the parser diff"],"open_questions":[]},
                "sender_response":{"agrees":true,"correction":null},"handoff_resolved":true,
                "changed_paths":"src/parser.rs\nsrc/parser_test.rs",
                "last_turn_sha256":"l".repeat(64), "dependent_workers":[2],
                "git_observation_available":true, "tests_verified":false,
            })).unwrap();
            app.notice="Fixture · host evidence · release disabled".into();
        }
        "codegraph" => {
            app.groups[0].tabs=vec!["demo-codex-01".into()];
            app.sessions.iter_mut().for_each(|session|session.transcript.clear());
            app.show_codegraph_fixture(&[
                "modules src/parser.rs · syntax_only",
                "Worktree: /demo/project",
                "Observed: fixture · example source",
                "Coverage: 5 listed · 4 parsed Rust · 1 skipped · 0 unparseable",
                "Syntax only · declarations and call candidates are not resolved Rust bindings",
                "",
                "module · src/parser.rs:3:1 · ast",
                "  file · conventional module file",
                "  target: src/parser/ast.rs",
                "  source SHA-256: a1b2c3d4e5f60718293a4b5c6d7e8f90123456789abcdef0011223344556677",
                "  target SHA-256: 00112233445566778899aabbccddeeff0123456789abcdef0123456789abcdef",
                "",
                "module · src/parser.rs:8:1 · platform",
                "  unknown · conditional module declaration",
                "  target: unknown",
                "  source SHA-256: a1b2c3d4e5f60718293a4b5c6d7e8f90123456789abcdef0011223344556677",
                "",
                "Structural file modules only · cfg branches remain unknown",
            ]);
            key(&mut app, KeyCode::PageDown, KeyModifiers::NONE);
            key(&mut app, KeyCode::PageDown, KeyModifiers::NONE);
            key(&mut app, KeyCode::PageDown, KeyModifiers::NONE);
            key(&mut app, KeyCode::PageDown, KeyModifiers::NONE);
            key(&mut app, KeyCode::Down, KeyModifiers::NONE);
            app.notice="Fixture · read-only code graph · no repository scan".into();
        }
        _ => panic!("unknown scene: {name}"),
    }
    app
}

fn rgb(color: Color) -> [u8; 3] {
    match color {
        Color::Rgb(r,g,b) => [r,g,b],
        Color::Reset => [242,233,221],
        Color::Black => [0,0,0],
        Color::White => [255,255,255],
        _ => [242,233,221],
    }
}

fn welcome(frame: &mut ratatui::Frame) {
    use ratatui::{style::Style,widgets::{Block,Borders,Paragraph}};
    let block=Block::default().borders(Borders::ALL).title(" ΔΟΞΑ · opening view ")
        .style(Style::default().fg(doxa_tui::theme::SECONDARY).bg(doxa_tui::theme::BASE));
    let inner=block.inner(frame.area());
    frame.render_widget(block,frame.area());
    let lines=doxa_tui::welcome::lines(doxa_tui::welcome::State::Ready {engine:Some("claude"),model:Some("opus")},true,inner.width,inner.height);
    frame.render_widget(Paragraph::new(lines).style(Style::default().bg(doxa_tui::theme::BASE)),inner);
}

/// Display the production App in a real terminal. Scene data remains an
/// isolated illustration; no daemon, provider, or owner memory is contacted.
fn terminal_preview(name: &str) -> std::io::Result<()> {
    use crossterm::{cursor::{Hide,Show},event::{DisableMouseCapture,EnableMouseCapture},
        execute,terminal::{disable_raw_mode,enable_raw_mode,EnterAlternateScreen,LeaveAlternateScreen}};
    struct Restore;
    impl Drop for Restore {
        fn drop(&mut self) {
            let _=execute!(std::io::stdout(),LeaveAlternateScreen,DisableMouseCapture,Show);
            let _=disable_raw_mode();
        }
    }
    enable_raw_mode()?;
    let _restore=Restore;
    execute!(std::io::stdout(),EnterAlternateScreen,EnableMouseCapture,Hide)?;
    let mut terminal=Terminal::new(CrosstermBackend::new(std::io::stdout()))?;
    if name == "image-preview" { std::env::set_var("DOXA_IMAGE_MODE","halfblock"); }
    if name == "pane-triage" { std::env::set_var("DOXA_RAIL_ENTRIES","panes"); }
    let mut app=(name!="welcome").then(||scene(name));
    if let Some(app)=app.as_ref().filter(|_|name=="image-preview") { app.configure_terminal_images("halfblock"); }
    loop {
        terminal.draw(|frame|if let Some(app)=&app { app.draw(frame); } else { welcome(frame); })?;
        if let Some(app)=&app { app.poll_terminal_images(); }
        if crossterm::event::poll(std::time::Duration::from_millis(100))? {
            let input=crossterm::event::read()?;
            if matches!(input,Event::Key(key) if key.code==KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL)) { return Ok(()); }
            if let Some(app)=app.as_mut() { app.handle(input); }
        }
    }
}

fn main() {
    let name = std::env::args().nth(1).expect("scene name");
    let (width,height) = match name.as_str() {
        "welcome" => (72,18),
        "hero" | "triage" | "pane-triage" | "project-label" | "image-preview" | "isolation" | "repo-picker" | "claude-session" | "tool-activity" | "tool-expanded" | "tool-entries" | "restored-tool" | "processing" | "reasoning" | "commands" | "help" | "settings" | "settings-router" | "settings-mcp" | "glm-account" | "setup-docker" | "context" | "usage-quota" | "routing-status" | "queued-prompts" | "background-tasks" | "task-list" | "peer-messages" | "peer-expanded" | "needs-input" | "permissions" | "permission-request" | "effort" | "history" | "queue" | "beliefs" | "belief-hover" | "memory" | "memory-management" | "memory-change" | "fleet-review" | "fleet-dependency" | "fleet-view" | "fleet-release-review" | "codegraph" => (126,31),
        _ => panic!("unknown scene"),
    };
    if std::env::args().nth(2).as_deref()==Some("--terminal") {
        terminal_preview(&name).expect("native terminal scene");
        return;
    }
    let mut terminal = Terminal::new(TestBackend::new(width,height)).unwrap();
    if name=="welcome" {
        // The same native opening renderer used by App, with no provider call.
        terminal.draw(welcome).unwrap();
    } else {
        if name == "image-preview" { std::env::set_var("DOXA_IMAGE_MODE", "halfblock"); }
        if name == "pane-triage" { std::env::set_var("DOXA_RAIL_ENTRIES", "panes"); }
        let app=scene(&name);
        if name == "image-preview" { app.configure_terminal_images("halfblock"); }
        terminal.draw(|frame| app.draw(frame)).unwrap();
        if name == "image-preview" {
            for _ in 0..100 {
                if app.poll_terminal_images() { break; }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            terminal.draw(|frame| app.draw(frame)).unwrap();
            assert!(terminal.backend().buffer().content().iter().any(|cell|
                cell.symbol() == "▀" || cell.symbol() == "▄"), "image fixture did not render");
        }
    }
    let cells: Vec<Value> = (0..height).flat_map(|y| (0..width).map(move |x| (x,y)))
        .map(|(x,y)| {
            let cell = &terminal.backend().buffer()[(x,y)];
            // A printed wide glyph paints both terminal cells. Ratatui's
            // unused continuation cell can retain Reset; it is not a new
            // independently painted background in the real terminal.
            let background = if x > 0 {
                let previous = &terminal.backend().buffer()[(x - 1,y)];
                if previous.symbol().width() > 1 { previous.bg } else { cell.bg }
            } else { cell.bg };
            let background = if background == Color::Reset { doxa_tui::theme::BASE } else { background };
            json!([cell.symbol(),rgb(cell.fg),rgb(background),cell.modifier.bits()])
        }).collect();
    println!("{}",json!({"version":env!("CARGO_PKG_VERSION"),"width":width,"height":height,"cells":cells}));
}
