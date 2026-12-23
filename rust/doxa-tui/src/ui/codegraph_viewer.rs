//! Read-only presentation of the bounded, fresh codegraph syntax queries.
use super::{App, ChipInfo};
use doxa_codegraph::{Answer, Query};
use doxa_codegraph::cache::Origin;
use doxa_lore::CodegraphSnapshot;
use std::sync::mpsc::{self, TryRecvError};
use std::time::{Duration, Instant};

fn request(args: &str) -> Result<Query, &'static str> {
    let (kind, value) = args.trim().split_once(char::is_whitespace)
        .ok_or("Usage: /codegraph file|symbol|imports|calls|modules VALUE")?;
    let value = value.trim();
    if value.is_empty() || value.len() > 4096 || value.chars().any(char::is_control) {
        return Err("Code graph value must be 1–4096 bytes without control characters");
    }
    Ok(match kind {
        "file" => Query::File(value.into()),
        "symbol" => Query::Symbol(value.into()),
        "imports" => Query::Imports(value.into()),
        "calls" => Query::Calls(value.into()),
        "modules" => Query::Modules(value.into()),
        _ => return Err("Usage: /codegraph file|symbol|imports|calls|modules VALUE"),
    })
}

fn display(value: &str) -> String {
    crate::markdown::sanitize(value).replace('\n', "\\n").replace('\t', "\\t")
}

fn hash(lines: &mut Vec<String>, label: &str, value: &str) {
    lines.push(format!("  {label} SHA-256: {value}"));
}

fn answer_lines(answer: &Answer) -> Vec<String> {
    let mut lines = vec![
        format!("{} {} · {}", answer.query, display(&answer.value), display(&answer.status)),
        format!("Worktree: {}", display(&answer.scope)),
        format!("Observed: {} Unix ms · live source bytes at query time", answer.observed_unix_ms),
        format!("Coverage: {} listed · {} parsed Rust · {} parsed Python · {} skipped · {} unparseable",
            answer.coverage.enumerated_files, answer.coverage.parsed_rust_files,
            answer.coverage.parsed_python_files,
            answer.coverage.skipped.count, answer.coverage.unparseable.count),
        format!("Rust scan inputs: {}", answer.scan_input_sha256.as_deref()
            .unwrap_or("unknown (skipped or unparseable input)")),
        format!("Python scan inputs: {}", answer.python_scan_input_sha256.as_deref()
            .unwrap_or("unknown (skipped or unparseable input)")),
        "Syntax only · semantic bindings are unknown; Python module targets are unresolved".into(),
    ];
    for (language, count) in &answer.coverage.unsupported_languages {
        lines.push(format!("Unsupported {language}: {count} file(s)"));
    }
    for issue in answer.coverage.skipped.examples.iter().chain(&answer.coverage.unparseable.examples) {
        lines.push(format!("Issue {}: {}", display(&issue.file), display(&issue.reason)));
    }
    for row in &answer.rows {
        lines.push(String::new());
        lines.push(format!("{} · {}:{} · {}", row.kind, display(&row.file), row.line, display(&row.qualified)));
        if let Some(alias) = &row.alias { lines.push(format!("  alias: {}", display(alias))); }
        if row.glob { lines.push("  glob import declaration".into()); }
        hash(&mut lines, "source", &row.sha256);
        lines.push(format!("  read: {} Unix ms", row.read_unix_ms));
    }
    for edge in &answer.edges {
        lines.push(String::new());
        lines.push(format!("call · {}:{}:{} · {} → {}", display(&edge.file), edge.line, edge.column,
            display(&edge.caller), display(&edge.target)));
        lines.push(format!("  {} · {} · {}", edge.form, edge.binding, edge.reason));
        hash(&mut lines, "source", &edge.sha256);
        lines.push(format!("  read: {} Unix ms", edge.read_unix_ms));
        for candidate in &edge.candidates {
            lines.push(format!("  candidate only: {}:{} · {}", display(&candidate.file), candidate.line,
                display(&candidate.qualified)));
            hash(&mut lines, "candidate", &candidate.sha256);
            lines.push(format!("  candidate read: {} Unix ms", candidate.read_unix_ms));
        }
        if edge.omitted_candidates > 0 { lines.push(format!("  +{} omitted candidates", edge.omitted_candidates)); }
    }
    for edge in &answer.module_edges {
        lines.push(String::new());
        lines.push(format!("module · {}:{}:{} · {}", display(&edge.source), edge.line, edge.column,
            display(&edge.module)));
        lines.push(format!("  {} · {}", edge.resolution, edge.reason));
        lines.push(format!("  target: {}", edge.target.as_deref().map(display).unwrap_or_else(|| "unknown".into())));
        if let Some(candidate) = &edge.conditional_candidate {
            lines.push(format!("  conditional candidate only: {}", display(candidate)));
        }
        if let Some(candidate) = &edge.structural_candidate {
            lines.push(format!("  structural candidate only: {}", display(candidate)));
        }
        hash(&mut lines, "source", &edge.source_sha256);
        lines.push(format!("  source read: {} Unix ms", edge.source_read_unix_ms));
        if let Some(value) = &edge.target_sha256 { hash(&mut lines, "target", value); }
        if let Some(value) = edge.target_read_unix_ms { lines.push(format!("  target read: {value} Unix ms")); }
        if let Some(value) = &edge.conditional_candidate_sha256 { hash(&mut lines, "conditional candidate", value); }
        if let Some(value) = edge.conditional_candidate_read_unix_ms {
            lines.push(format!("  conditional candidate read: {value} Unix ms"));
        }
        if let Some(value) = &edge.structural_candidate_sha256 { hash(&mut lines, "structural candidate", value); }
        if let Some(value) = edge.structural_candidate_read_unix_ms {
            lines.push(format!("  structural candidate read: {value} Unix ms"));
        }
    }
    for (label, count) in [("rows", answer.omitted_rows), ("calls", answer.omitted_edges),
        ("modules", answer.omitted_module_edges), ("nested modules skipped", answer.skipped_nested_modules)] {
        if count > 0 { lines.push(format!("+{count} {label}")); }
    }
    if let Some(fallback) = answer.fallback { lines.push(format!("Fallback: {fallback}")); }
    lines.push(String::new());
    lines.push(display(answer.note));
    lines
}

fn stored_lines(snapshot: &CodegraphSnapshot) -> Vec<String> {
    match snapshot {
        CodegraphSnapshot::Missing => vec![
            "No reviewed LORE snapshot for this file and query".into(),
            "Run a fresh /codegraph query; storage requires an explicit LORE review".into(),
        ],
        CodegraphSnapshot::Current(row) => {
            let mut lines = vec![
                format!("Reviewed LORE code graph · revision {}", row.revision),
                format!("{} {} · {}", row.query, display(&row.path), display(&row.project_key)),
                format!("Worktree: {}", display(&row.worktree_root)),
                format!("Requested source SHA-256: {}", row.source_sha256),
                format!("Graph SHA-256: {}", row.graph_sha256),
                "Freshness: requested source verified at read time".into(),
                format!("Included reference files: {} · {} checked at read time",
                    row.referenced_sources.status, row.referenced_sources.checked_files),
                format!("Rust scan inputs: {} · {} checked · {}",
                    row.scan_inputs.status, row.scan_inputs.checked_files, row.scan_inputs.reason),
                format!("Python scan inputs: {} · {} checked · {}",
                    row.python_scan_inputs.status, row.python_scan_inputs.checked_files,
                    row.python_scan_inputs.reason),
                "Binding: unknown · syntax data only".into(),
                String::new(),
            ];
            for issue in &row.referenced_sources.issues {
                lines.push(format!("Reference {}: {}", display(&issue.path), issue.reason));
            }
            match serde_json::to_string_pretty(&row.graph) {
                Ok(graph) => lines.extend(graph.lines().map(display)),
                Err(_) => lines.push("Stored graph could not be displayed".into()),
            }
            lines
        }
    }
}

pub(super) fn wrapped_lines(lines: &[String], width: usize) -> Vec<String> {
    lines.iter().flat_map(|line| crate::memory_menu::wrap_review(line, width.max(1))).collect()
}

impl App {
    /// Render a deterministic syntax-query example through the production modal.
    /// The gallery caller supplies inert text; no worktree scan is started.
    #[doc(hidden)]
    pub fn show_codegraph_fixture(&mut self, lines: &[&str]) {
        self.chip_info = Some(ChipInfo { kind: "codegraph", label: String::new(),
            lines: lines.iter().map(|line| (*line).to_owned()).collect(),
            scroll: 0, owner: None });
    }

    pub(super) fn open_codegraph(&mut self, args: &str) {
        let (stored, args) = args.trim().strip_prefix("stored ")
            .map_or((false, args), |rest| (true, rest));
        let request = match request(args) {
            Ok(value) => value,
            Err(error) => { self.notice = error.into(); return; }
        };
        if stored && request.file_scope().is_none() {
            self.notice = "Stored code graph requires file|imports|calls|modules PATH".into();
            return;
        }
        if self.codegraph_pending.is_some() {
            self.notice = "Wait for the current code graph query to finish".into();
            return;
        }
        let Some(id) = self.groups[self.active_group].active_id().map(str::to_owned) else {
            self.notice = "Select a local session to query its worktree".into();
            return;
        };
        let Some(cwd) = self.session_cwds.get(&id).cloned() else {
            self.notice = "Active session directory unavailable".into();
            return;
        };
        let owner = (id.clone(), cwd.to_string_lossy().into_owned());
        self.chip_info = Some(ChipInfo { kind: "codegraph", label: String::new(),
            lines: vec![if stored { "Reading reviewed LORE snapshot…".into() }
                else { "Scanning current Git worktree…".into() }], scroll: 0, owner: Some(owner) });
        if self.active_chooser_rect().is_none() {
            self.chip_info = None;
            self.notice = "Enlarge active pane to open code graph".into();
            return;
        }
        let (sender, receiver) = mpsc::channel();
        let root = cwd.clone();
        let cache = self.codegraph_cache.clone();
        std::thread::spawn(move || {
            let result = if stored {
                (|| {
                    let root = doxa_codegraph::worktree_root(&root)?;
                    let cwd = root.to_str().ok_or("worktree path is not UTF-8")?;
                    let (kind, path) = request.file_scope().expect("validated file scope");
                    let mut lore = doxa_lore::LoreClient::open(Duration::from_secs(3))
                        .map_err(|error| error.to_string())?;
                    lore.codegraph_snapshot(cwd, kind, path)
                        .map(|snapshot| stored_lines(&snapshot))
                        .map_err(|error| error.to_string())
                })()
            } else {
                (|| {
                    let mut cache = cache.lock()
                        .map_err(|_| "Code graph cache is unavailable".to_owned())?;
                    cache.query(&root, request).map(|(answer, origin)| {
                        let mut lines = answer_lines(&answer);
                        if origin == Origin::Indexed {
                            lines.insert(3, "Reused parsed declarations · complete source inventory rechecked; call sites reparsed".into());
                        }
                        if origin == Origin::Revalidated {
                            lines.insert(3, "Reused syntax answer · Git paths and Rust/Python source hashes rechecked".into());
                        }
                        lines
                    })
                })()
            };
            let _ = sender.send(result);
        });
        self.codegraph_pending = Some((id, cwd, receiver));
        self.input.clear();
        self.input_cursor = 0;
    }

    /// Input wait for one terminal-loop turn. Like a daemon frame, a pending
    /// code-graph answer must not wait through an otherwise idle 10 ms input
    /// poll: it is noticed within 1 ms of its worker finishing.
    pub(super) fn input_poll_timeout(&self) -> Duration {
        Duration::from_millis(if self.codegraph_pending.is_some() { 1 } else { 10 })
    }

    /// Prepare only the active local worktree, on one background worker.
    /// Rapid switching is throttled; every explicit query independently
    /// invalidates changed inventories before using any prepared facts.
    pub(super) fn poll_codegraph_index(&mut self) {
        if let Some(receiver) = &self.codegraph_index_pending {
            match receiver.try_recv() {
                Err(TryRecvError::Empty) => return,
                _ => self.codegraph_index_pending = None,
            }
        }
        if self.active_remote() || self.codegraph_pending.is_some() { return; }
        let Some(id) = self.groups[self.active_group].active_id() else { return; };
        let Some(root) = self.session_cwds.get(id).cloned() else { return; };
        if self.codegraph_index_attempt.as_ref().is_some_and(|(previous, when)|
            when.elapsed() < Duration::from_secs(if previous == &root { 300 } else { 30 })) {
            return;
        }
        self.codegraph_index_attempt = Some((root.clone(), Instant::now()));
        let cache = self.codegraph_cache.clone();
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            // Never enqueue behind an explicit viewer query. One scan at a
            // time, no filesystem watchers and no persistent store authority.
            let result = match cache.try_lock() {
                Ok(mut cache) => cache.prepare(&root),
                Err(_) => Err("Code graph index preparation deferred".into()),
            };
            let _ = sender.send(result);
        });
        self.codegraph_index_pending = Some(receiver);
    }

    pub(super) fn poll_codegraph(&mut self) -> bool {
        let Some((id, cwd, receiver)) = &self.codegraph_pending else { return false; };
        let result = match receiver.try_recv() {
            Ok(value) => value,
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => Err("Code graph query worker stopped".into()),
        };
        let owner = (id.clone(), cwd.to_string_lossy().into_owned());
        let cwd = cwd.clone();
        self.codegraph_pending = None;
        let modal_matches = self.chip_info.as_ref().is_some_and(|info| info.kind == "codegraph" && info.owner.as_ref() == Some(&owner));
        if !modal_matches { return false; }
        if self.groups[self.active_group].active_id() != Some(owner.0.as_str())
            || self.session_cwds.get(&owner.0) != Some(&cwd) {
            self.chip_info = None;
            self.notice = "Session changed; reopen code graph".into();
            return true;
        }
        let info = self.chip_info.as_mut().expect("matched code graph modal");
        info.lines = match result {
            Ok(lines) => lines,
            Err(error) => vec!["Code graph query failed; no partial answer".into(), display(&error)],
        };
        info.scroll = 0;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use ratatui::layout::Rect;
    use std::fs;
    use std::process::Command;

    #[test]
    fn viewer_retains_ambiguity_unknown_and_exact_hashes() {
        let root = tempfile::tempdir().unwrap();
        assert!(Command::new("git").args(["init", "-q"]).arg(root.path()).status().unwrap().success());
        fs::write(root.path().join("lib.rs"), "fn work() { target(); }\nmod missing;\n#[cfg(unix)] mod optional;\n").unwrap();
        fs::write(root.path().join("other.rs"), "fn target() {}\nmod missing;\n").unwrap();
        fs::write(root.path().join("another.rs"), "fn target() {}\n").unwrap();
        fs::write(root.path().join("optional.rs"), "pub fn optional() {}\n").unwrap();
        let calls = doxa_codegraph::query(root.path(), Query::Calls("lib.rs".into())).unwrap();
        let lines = answer_lines(&calls).join("\n");
        assert!(lines.contains("ambiguous · multiple_observed_name_matches"));
        assert!(lines.contains(&calls.edges[0].sha256));
        assert!(lines.contains(&calls.edges[0].candidates[0].sha256));
        let modules = doxa_codegraph::query(root.path(), Query::Modules("lib.rs".into())).unwrap();
        let lines = answer_lines(&modules).join("\n");
        assert!(lines.contains("unknown"));
        assert!(lines.contains(&modules.module_edges[0].source_sha256));
        assert!(lines.contains("conditional candidate only: optional.rs"));
        assert!(modules.module_edges[1].target.is_none());
        assert!(lines.contains(modules.module_edges[1].conditional_candidate_sha256.as_deref().unwrap()));
        assert!(request("module lib.rs").is_err());
        assert!(request("file ../lib.rs\nattack").is_err());
    }

    #[test]
    fn viewer_labels_python_calls_and_import_modules_as_unresolved() {
        let root = tempfile::tempdir().unwrap();
        assert!(Command::new("git").args(["init", "-q"]).arg(root.path()).status().unwrap().success());
        fs::write(root.path().join("service.py"), "from package import helper\nhelper()\n").unwrap();
        let calls = doxa_codegraph::query(root.path(), Query::Calls("service.py".into())).unwrap();
        let lines = answer_lines(&calls).join("\n");
        assert!(lines.contains("python_name · unresolved · python_binding_unknown"));
        assert!(lines.contains(&calls.edges[0].sha256));
        let modules = doxa_codegraph::query(root.path(), Query::Modules("service.py".into())).unwrap();
        let lines = answer_lines(&modules).join("\n");
        assert!(lines.contains("unknown · python_from_import_declaration"));
        assert!(lines.contains("target: unknown"));
        assert!(lines.contains(&modules.module_edges[0].source_sha256));
    }

    #[test]
    fn stored_view_preserves_unknown_binding_and_candidate_details() {
        let row = doxa_lore::StoredCodegraph {
            project_key: "fixture".into(), worktree_root: "/fixture".into(),
            query: "modules".into(), path: "lib.rs".into(), revision: 3,
            source_sha256: "a".repeat(64), graph_sha256: "b".repeat(64),
            graph: serde_json::json!({"module_edges":[{"resolution":"unknown",
                "reason":"conditional_compilation_unverified",
                "conditional_candidate":"child.rs","target":null}]}),
            referenced_sources: doxa_lore::ReferenceFreshness { status: "unknown",
                checked_files: 0, issues: vec![] },
            scan_inputs: doxa_lore::ScanInputFreshness { status: "unknown",
                checked_files: 0, reason: "scan_input_digest_absent" },
            python_scan_inputs: doxa_lore::ScanInputFreshness { status: "unknown",
                checked_files: 0, reason: "python_scan_input_digest_absent" },
        };
        let lines = stored_lines(&CodegraphSnapshot::Current(row)).join("\n");
        assert!(lines.contains("revision 3"));
        assert!(lines.contains("requested source verified at read time"));
        assert!(lines.contains("Included reference files: unknown"));
        assert!(lines.contains("Python scan inputs: unknown"));
        assert!(lines.contains("Binding: unknown"));
        assert!(lines.contains("conditional_candidate"));
        assert!(lines.contains("conditional_compilation_unverified"));
        assert!(stored_lines(&CodegraphSnapshot::Missing).join(" ").contains("No reviewed"));
    }

    #[test]
    fn stored_command_rejects_symbol_without_starting_worker() {
        let mut app = App::default();
        app.open_codegraph("stored symbol Child");
        assert!(app.codegraph_pending.is_none());
        assert!(app.notice.contains("requires file|imports|calls|modules"));
    }

    #[test]
    fn repeated_explicit_query_shows_revalidation_and_edit_rebuilds_answer() {
        let root = tempfile::tempdir().unwrap();
        assert!(Command::new("git").args(["init", "-q"]).arg(root.path()).status().unwrap().success());
        fs::write(root.path().join("lib.rs"), "fn original() {}\n").unwrap();
        let mut app = App::default();
        app.size = Rect::new(0, 0, 96, 32);
        app.rail_visible = false;
        app.groups[0].tabs.push("session".into());
        app.session_cwds.insert("session".into(), root.path().to_path_buf());
        for expected_reuse in [false, true, false] {
            if !expected_reuse && app.chip_info.is_some() {
                fs::write(root.path().join("lib.rs"), "fn changed() {}\n").unwrap();
            }
            app.open_codegraph("file lib.rs");
            for _ in 0..100 {
                if app.poll_codegraph() { break; }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            let lines = app.chip_info.as_ref().unwrap().lines.join("\n");
            assert_eq!(lines.contains("Reused syntax answer"), expected_reuse, "{lines}");
            if !expected_reuse && lines.contains("changed") {
                assert!(!lines.contains("original"));
            }
        }
    }

    #[test]
    fn pending_query_shortens_input_poll_only_until_its_answer_arrives() {
        let root = tempfile::tempdir().unwrap();
        assert!(Command::new("git").args(["init", "-q"]).arg(root.path()).status().unwrap().success());
        fs::write(root.path().join("lib.rs"), "fn original() {}\n").unwrap();
        let mut app = App::default();
        app.size = Rect::new(0, 0, 96, 32); app.rail_visible = false;
        app.groups[0].tabs.push("session".into());
        app.session_cwds.insert("session".into(), root.path().to_path_buf());
        assert_eq!(app.input_poll_timeout(), Duration::from_millis(10));
        app.open_codegraph("file lib.rs");
        assert!(app.codegraph_pending.is_some());
        assert_eq!(app.input_poll_timeout(), Duration::from_millis(1));
        for _ in 0..500 {
            if app.poll_codegraph() { break; }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(app.codegraph_pending.is_none());
        assert!(app.chip_info.as_ref().unwrap().lines.join("\n").contains("file lib.rs"));
        assert_eq!(app.input_poll_timeout(), Duration::from_millis(10));
    }

    #[test]
    fn automatic_and_explicit_scans_never_run_worktree_configured_programs() {
        let base = tempfile::tempdir().unwrap();
        let (root, marker) = (base.path().join("worktree"), base.path().join("ran-on-host"));
        assert!(Command::new("git").args(["init", "-q"]).arg(&root).status().unwrap().success());
        fs::write(root.join("lib.rs"), "fn original() {}\n").unwrap();
        assert!(Command::new("git").args(["config", "core.fsmonitor",
            &format!("touch '{}'; false", marker.display())]).current_dir(&root).status().unwrap().success());
        let mut app = App::default();
        app.size = Rect::new(0, 0, 96, 32); app.rail_visible = false;
        app.groups[0].tabs.push("session".into());
        app.session_cwds.insert("session".into(), root.clone());
        app.poll_codegraph_index();
        assert!(app.codegraph_index_pending.is_some());
        for _ in 0..500 {
            app.poll_codegraph_index();
            if app.codegraph_index_pending.is_none() { break; }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(app.codegraph_index_pending.is_none());
        assert!(!marker.exists(), "automatic index preparation ran a worktree program");
        app.open_codegraph("file lib.rs");
        for _ in 0..500 {
            if app.poll_codegraph() { break; }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(app.chip_info.as_ref().unwrap().lines.join("\n").contains("original"));
        assert!(!marker.exists(), "explicit query ran a worktree program");
    }

    #[test]
    fn automatic_preparation_is_off_input_path_and_preserves_incomplete_coverage() {
        let root = tempfile::tempdir().unwrap();
        assert!(Command::new("git").args(["init", "-q"]).arg(root.path()).status().unwrap().success());
        fs::write(root.path().join("lib.rs"), "fn original() {}\n").unwrap();
        fs::write(root.path().join("broken.py"), "def broken(\n").unwrap();
        let mut app = App::default();
        app.size = Rect::new(0, 0, 96, 32); app.rail_visible = false;
        app.groups[0].tabs.push("session".into());
        app.session_cwds.insert("session".into(), root.path().to_path_buf());
        app.input = "unsent prompt".into();
        app.poll_codegraph_index();
        assert!(app.codegraph_index_pending.is_some());
        assert_eq!(app.input, "unsent prompt");
        for _ in 0..100 {
            app.poll_codegraph_index();
            if app.codegraph_index_pending.is_none() { break; }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(app.codegraph_index_pending.is_none());
        app.open_codegraph("file lib.rs");
        for _ in 0..100 {
            if app.poll_codegraph() { break; }
            std::thread::sleep(Duration::from_millis(10));
        }
        let lines=app.chip_info.as_ref().unwrap().lines.join("\n");
        assert!(lines.contains("Reused parsed declarations"), "{lines}");
        assert!(lines.contains("unparseable"), "{lines}");
    }

    #[test]
    #[ignore = "explicit end-to-end codegraph benchmark; set DOXA_CODEGRAPH_BENCH_ROOT/FILE"]
    fn measure_codegraph_viewer_latency() {
        use ratatui::{backend::TestBackend, Terminal};
        let root = std::env::var_os("DOXA_CODEGRAPH_BENCH_ROOT").expect("benchmark root");
        let file = std::env::var("DOXA_CODEGRAPH_BENCH_FILE").expect("benchmark file");
        let mut app = App::default();
        app.size=Rect::new(0,0,96,32); app.rail_visible=false;
        app.groups[0].tabs.push("session".into());
        app.session_cwds.insert("session".into(), std::path::PathBuf::from(root));
        let mut terminal=Terminal::new(TestBackend::new(96,32)).unwrap();
        let prepare=Instant::now(); app.poll_codegraph_index();
        while app.codegraph_index_pending.is_some() {
            assert!(prepare.elapsed()<Duration::from_secs(30));
            app.poll_codegraph_index(); std::thread::sleep(Duration::from_millis(1));
        }
        println!("DOXA_CODEGRAPH_VIEWER_PREPARE_MS={:.3}",prepare.elapsed().as_secs_f64()*1000.0);
        for round in 0..5 {
            let started=Instant::now(); app.open_codegraph(&format!("file {file}"));
            while app.codegraph_pending.is_some() {
                assert!(started.elapsed()<Duration::from_secs(30));
                app.poll_codegraph(); std::thread::sleep(Duration::from_millis(1));
            }
            terminal.draw(|frame| app.draw(frame)).unwrap();
            let lines=app.chip_info.as_ref().unwrap().lines.join("\n");
            assert!(!lines.contains("Code graph error"), "{lines}");
            println!("DOXA_CODEGRAPH_VIEWER_ROUND={} OPEN_POLL_RENDER_MS={:.3}",round+1,
                started.elapsed().as_secs_f64()*1000.0);
        }
    }

    #[test]
    fn command_stays_local_and_navigation_stops_at_answer_bounds() {
        let root = tempfile::tempdir().unwrap();
        assert!(Command::new("git").args(["init", "-q"]).arg(root.path()).status().unwrap().success());
        fs::write(root.path().join("lib.rs"), "fn work() { target(); }\nfn target() {}\n").unwrap();
        let mut app = App::default();
        app.size = Rect::new(0, 0, 96, 32);
        app.rail_visible = false;
        app.groups[0].tabs.push("session".into());
        app.session_cwds.insert("session".into(), root.path().to_path_buf());
        app.input = "/codegraph calls lib.rs".into();
        app.input_cursor = app.input.len();
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(app.codegraph_pending.is_some(), "notice: {} · input: {}", app.notice, app.input);
        assert!(app.pending_prompts.is_empty() && app.pending_queue_commands.is_empty());
        for _ in 0..100 {
            if app.poll_codegraph() { break; }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let info = app.chip_info.as_ref().unwrap();
        assert_eq!(info.kind, "codegraph");
        assert!(info.lines.join("\n").contains("candidate_only"));
        let area = app.active_chooser_rect().unwrap();
        let count = wrapped_lines(&info.lines, usize::from(area.width.saturating_sub(3))).len();
        let max_scroll = count.saturating_sub(usize::from(area.height.saturating_sub(2)).max(1));
        for _ in 0..100 { app.key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE)); }
        assert_eq!(app.chip_info.as_ref().unwrap().scroll, max_scroll);
        app.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(app.chip_info.is_none());
        app.open_codegraph("file lib.rs");
        app.groups[0].tabs.push("other".into());
        app.groups[0].active = 1;
        for _ in 0..100 {
            if app.poll_codegraph() { break; }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(app.chip_info.is_none());
        assert!(app.notice.contains("Session changed"));
    }
}
