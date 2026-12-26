//! Native fleet integration uses only the deterministic daemon fixture.
//! Build workspace binaries first; no provider authentication or inference runs.
use doxa_tui::{fleet_control, fleet_view, transport::DaemonClient};
use serde_json::{json, Value};
use std::{fs, path::{Path, PathBuf}, process::{Child, Command, Stdio}, thread, time::{Duration, Instant}};
use std::os::unix::fs::PermissionsExt;

fn daemon() -> PathBuf {
    let path = std::env::var_os("DOXA_TEST_DAEMON_BIN").map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_doxa-rs")).with_file_name("doxa-daemon"));
    assert!(path.is_file(), "build doxa-daemon before native fleet integration tests");
    path
}
struct Fixture { dir: tempfile::TempDir, root: PathBuf, home: PathBuf }
impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let root = dir.path().join("f"); let home = dir.path().join("home");
        Self { dir, root, home }
    }
    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_doxa-rs"));
        command.current_dir(self.dir.path()).env("DOXA_HOME", &self.home)
            .env("DOXA_DAEMON_BIN", daemon()).env("DOXA_WORKTREE", "0")
            .env("DOXA_RUNTIME_DIR", self.dir.path().join("unrelated-runtime"))
            .env_remove("DOXA_SESSION_BUDGET_USD").env_remove("DOXA_PEER_INBOUND_TURNS")
            .env_remove("DOXA_MODEL");
        command
    }
    fn start(&self, quiet: &str) -> Child {
        self.command().args(["fleet", "start", "--isolation", "native", "--confirm-native-workers", "--allow-worker-internet", "--pool", "fixture", "--prompt", "same bounded fixture task",
            "-n", "2", "--allow-unbudgeted", "--run-id", "run", "--quiescence-grace", quiet,
            "--root", self.root.to_str().unwrap()]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::inherit()).spawn().unwrap()
    }
    fn manifest(&self) -> Value { fleet_control::snapshot(&self.root, "run").unwrap() }
    fn wait_monitoring(&self) -> Value {
        wait_until(|| fleet_control::snapshot(&self.root, "run").is_ok_and(|value| value["phase"] == "monitoring"));
        self.manifest()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        // Clean only this isolated, identity-checked fixture runtime on a panic.
        if self.root.join("run/manifest.json").is_file() { let _ = fleet_view::stop(&self.root, "run"); }
    }
}
fn wait_until(mut predicate: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while !predicate() { assert!(Instant::now() < deadline, "native fixture timed out"); thread::sleep(Duration::from_millis(20)); }
}
fn finish(child: &mut Child) {
    wait_until(|| child.try_wait().unwrap().is_some());
    assert!(child.wait().unwrap().success());
}
fn sockets_gone(value: &Value) -> bool {
    value["slots"].as_array().unwrap().iter().all(|row| {
        let socket = Path::new(row["socket_path"].as_str().unwrap());
        let registry = socket.parent().unwrap().join("registry").join(format!("{}.json", row["session_id"].as_str().unwrap()));
        !socket.exists() && !registry.exists()
    })
}

#[test]
fn native_symmetric_fleet_dispatches_all_slots_and_tears_down_isolated_runtime() {
    let fixture = Fixture::new(); let mut child = fixture.start("0.2"); finish(&mut child);
    let manifest = fixture.manifest();
    assert_eq!(manifest["ledger_path"], fixture.root.join("run/home/peers/messages.jsonl").to_string_lossy().as_ref());
    assert_eq!(manifest["mode"], "symmetric"); assert_eq!(manifest["phase"], "finished");
    assert_eq!(manifest["live"], false); assert_eq!(manifest["quiesced"], true);
    let slots = manifest["slots"].as_array().unwrap(); assert_eq!(slots.len(), 2);
    assert!(slots.iter().all(|row| row["phase"] == "dispatched" && row["role"] == "worker"));
    assert!(sockets_gone(&manifest));
    assert!(!fixture.dir.path().join("unrelated-runtime").exists());
    assert!(!fixture.home.join("budgets").exists());
}

#[test]
fn reviewed_native_fleet_freezes_guard_context_budget_and_host_evidence_without_model_calls(){
    let fixture=Fixture::new();
    let mut child=fixture.command().args(["fleet","start","--isolation","native","--confirm-native-workers","--allow-worker-internet","--pool","fixture","--prompt","bounded fixture task","-n","2","--run-budget","4","--review-budget","1","--message-review","enforce","--message-judge","jev:jev-1.13.0","--run-id","run","--quiescence-grace","0.1","--root",fixture.root.to_str().unwrap()]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::inherit()).spawn().unwrap();
    finish(&mut child);let manifest=fixture.manifest();
    let context:doxa_fleet::Context=serde_json::from_value(manifest["supervision"]["context"].clone()).unwrap();context.validate().unwrap();
    assert_eq!(context.assignments.len(),2);assert_eq!(context.charter.task,"bounded fixture task");assert_eq!(context.review.message_mode,doxa_fleet::Mode::Enforce);
    assert_eq!(manifest["supervision"]["calls"],0);assert_eq!(manifest["supervision"]["review_reserved_usd"],0.0);assert_eq!(manifest["phase"],"finished");
    let state:doxa_fleet::State=doxa_fleet::read_private(&context.state_path,doxa_fleet::MAX_STATE).unwrap();assert!(!state.artifacts.is_empty());assert_eq!(state.charter_sha256,context.charter_sha256);assert_eq!(state.calls,0);
    assert!(context.assignments.iter().all(|row|row.pid>0&&row.role=="worker"));assert!(sockets_gone(&manifest));
    let before=fs::read(&context.state_path).unwrap();
    let report=fixture.command().args(["fleet","debrief","run","--root",fixture.root.to_str().unwrap()]).output().unwrap();
    assert!(report.status.success(),"{}",String::from_utf8_lossy(&report.stderr));
    let text=String::from_utf8_lossy(&report.stdout);
    assert!(text.contains("Assignment counts: completion admitted")&&text.contains("Host test receipts: 0"));
    assert_eq!(fs::read(&context.state_path).unwrap(),before,"debrief must not rewrite the guard journal");
}

#[test]
fn reviewed_native_fleet_missing_git_evidence_holds_supervisor_without_model_calls(){
    let fixture=Fixture::new();
    let mut child=fixture.command().args(["fleet","start","--isolation","native","--confirm-native-workers","--allow-worker-internet","--pool","fixture","--prompt","bounded fixture task","-n","1","--run-budget","4","--review-budget","1","--alignment-supervisor","codex:fixture-no-live-model","--supervision-mode","enforce","--run-id","run","--quiescence-grace","0.1","--root",fixture.root.to_str().unwrap()]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::inherit()).spawn().unwrap();
    let manifest=fixture.wait_monitoring();assert_eq!(manifest["supervision"]["paused"],true);assert_eq!(manifest["supervision"]["status"],"uncertain");assert_eq!(manifest["supervision"]["calls"],0);assert!(manifest["supervision"]["reason"].as_str().unwrap().contains("Git evidence unavailable"));
    assert!(manifest["slots"].as_array().unwrap().iter().all(|slot|slot["phase"]!="dispatched"));
    let context:doxa_fleet::Context=serde_json::from_value(manifest["supervision"]["context"].clone()).unwrap();
    let aligned=doxa_fleet::SupervisorVerdict{verdict:doxa_fleet::Alignment::Aligned,evidence_refs:vec![],charter_clause:"task".into(),reason:"unsupported completion claim".into(),recommended_action:"continue".into()};
    assert!(doxa_fleet::apply_supervisor(&context,Ok(aligned)).unwrap().paused,"a model must not erase missing host evidence");
    assert!(fleet_view::stop(&fixture.root,"run").unwrap().complete);finish(&mut child);assert!(sockets_gone(&fixture.manifest()));
}

#[test]
fn a_killed_worker_is_lost_and_the_run_still_finishes() {
    let fixture = Fixture::new(); let mut child = fixture.start("1");
    let socket = PathBuf::from(fixture.wait_monitoring()["slots"][0]["socket_path"].as_str().unwrap());
    let pid = socket.file_stem().unwrap().to_str().unwrap().rsplit('-').next().unwrap().parse::<libc::pid_t>().unwrap();
    unsafe { assert_eq!(libc::kill(pid, libc::SIGKILL), 0); }
    finish(&mut child);
    let manifest = fixture.manifest();
    assert_eq!((&manifest["phase"], &manifest["live"], &manifest["quiesced"]), (&json!("finished"), &json!(false), &json!(true)));
    assert_eq!((&manifest["slots"][0]["phase"], &manifest["slots"][1]["phase"]), (&json!("lost"), &json!("dispatched")));
    assert!(socket.exists(), "nothing but the dead process proves this teardown");
}

#[test]
fn controller_interrupt_reaches_verified_slot_teardown() {
    let fixture = Fixture::new(); let mut child = fixture.start("30"); fixture.wait_monitoring();
    unsafe { assert_eq!(libc::kill(child.id() as libc::pid_t, libc::SIGINT), 0); }
    finish(&mut child);
    let manifest = fixture.manifest(); assert_eq!(manifest["stopped"], true);
    assert_eq!(manifest["live"], false); assert_eq!(manifest["phase"], "finished");
    assert!(sockets_gone(&manifest));
}

#[test]
fn controller_resume_refuses_changed_identity_then_observes_without_redelivery() {
    let fixture = Fixture::new(); let mut child = fixture.start("30");
    let original = fixture.wait_monitoring();
    unsafe { assert_eq!(libc::kill(child.id() as libc::pid_t, libc::SIGKILL), 0); }
    child.wait().unwrap();
    let manifest_path = fixture.root.join("run/manifest.json");
    let mut changed = original.clone(); changed["slots"][0]["session_id"] = json!("changed-id");
    fs::write(&manifest_path, serde_json::to_vec(&changed).unwrap()).unwrap();
    let output = fixture.command().args(["fleet", "resume", "run", "--root", fixture.root.to_str().unwrap()]).output().unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("identity changed"));
    let mut restored = original.clone(); restored["spec"]["quiescence_grace_s"] = json!(0.2);
    fs::write(&manifest_path, serde_json::to_vec(&restored).unwrap()).unwrap();
    let mut observers = Vec::new();
    for row in original["slots"].as_array().unwrap() {
        let socket = row["socket_path"].as_str().unwrap();
        let client = DaemonClient::connect(socket, None).unwrap(); let head = client.hello["next_seq"].as_u64().unwrap(); drop(client);
        observers.push(DaemonClient::connect(socket, Some(head)).unwrap());
    }
    let output = fixture.command().args(["fleet", "resume", "run", "--root", fixture.root.to_str().unwrap()]).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    for observer in &mut observers {
        while let Ok(Some(frame)) = observer.poll_frame(Duration::from_millis(20)) {
            assert_ne!(frame["event"]["type"], "turn_started", "resume redelivered a provider prompt");
        }
    }
    let manifest = fixture.manifest(); assert_eq!(manifest["phase"], "finished"); assert!(sockets_gone(&manifest));
}

#[test]
fn idle_controller_restart_does_not_recount_completed_turns(){
    let fixture=Fixture::new();let mut child=fixture.start("30");fixture.wait_monitoring();
    wait_until(||fixture.manifest()["slots"].as_array().unwrap().iter().all(|row|row["turn_serial"]==1));
    let original=fixture.manifest();
    assert!(original["slots"].as_array().unwrap().iter().all(|row|row["event_cursor"].as_u64().is_some_and(|seq|seq>0)));
    unsafe{assert_eq!(libc::kill(child.id() as libc::pid_t,libc::SIGKILL),0);}child.wait().unwrap();
    let path=fixture.root.join("run/manifest.json");
    let mut legacy=original.clone();for row in legacy["slots"].as_array_mut().unwrap(){row.as_object_mut().unwrap().remove("event_cursor");}
    fs::write(&path,serde_json::to_vec(&legacy).unwrap()).unwrap();
    let refused=fixture.command().args(["fleet","resume","run","--root",fixture.root.to_str().unwrap()]).output().unwrap();
    assert!(!refused.status.success());assert!(String::from_utf8_lossy(&refused.stderr).contains("no processed event cursor"));
    let mut restored=original.clone();restored["spec"]["quiescence_grace_s"]=json!(0.2);
    fs::write(&path,serde_json::to_vec(&restored).unwrap()).unwrap();
    let output=fixture.command().args(["fleet","resume","run","--root",fixture.root.to_str().unwrap()]).output().unwrap();
    assert!(output.status.success(),"{}",String::from_utf8_lossy(&output.stderr));
    let final_state=fixture.manifest();
    for (before,after) in original["slots"].as_array().unwrap().iter().zip(final_state["slots"].as_array().unwrap()){
        assert_eq!(before["turn_serial"],after["turn_serial"],"replayed history is not a new completed turn");
        assert_eq!(before["last_turn"],after["last_turn"]);
        assert_eq!(before["event_cursor"],after["event_cursor"]);
    }
    assert!(sockets_gone(&final_state));
}

#[test]
fn ambiguous_dispatch_resume_never_creates_runtime_or_sends_a_prompt() {
    let fixture = Fixture::new(); let run = fixture.root.join("run");
    fs::create_dir_all(&run).unwrap(); fs::set_permissions(&fixture.root, fs::Permissions::from_mode(0o700)).unwrap();
    fs::set_permissions(&run, fs::Permissions::from_mode(0o700)).unwrap();
    let path = run.join("manifest.json");
    fs::write(&path, serde_json::to_vec(&json!({"native_version":1,"run_id":"run","phase":"dispatching","live":true,
        "slots":[{"phase":"dispatch_pending"}]})).unwrap()).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    let output = fixture.command().args(["fleet", "resume", "run", "--root", fixture.root.to_str().unwrap()]).output().unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("interrupted barrier"));
    assert!(!run.join("rt").exists());
}

#[test]
fn reviewed_prompt_digest_refuses_changed_input_before_launch() {
    let fixture = Fixture::new();
    let output = fixture.command().env("DOXA_FLEET_REVIEW_PROMPT_SHA256", "not-the-reviewed-digest")
        .args(["fleet", "start", "--isolation", "native", "--confirm-native-workers", "--allow-worker-internet", "--pool", "fixture", "--prompt", "changed task", "-n", "1", "--allow-unbudgeted", "--run-id", "run", "--root", fixture.root.to_str().unwrap()]).output().unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("prompt changed after review"));
    assert!(!fixture.root.exists()); assert!(!fixture.home.exists());
}

#[test]
fn fleet_mesh_cli_stops_its_owned_loopback_renderer() {
    use std::io::{BufRead, BufReader};
    let fixture = Fixture::new(); let mut fleet = fixture.start("0.1"); finish(&mut fleet);
    let mut child = fixture.command().env("DOXA_MESH_OPEN_BROWSER", "0")
        .args(["fleet", "mesh", "run", "--root", fixture.root.to_str().unwrap()])
        .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::inherit()).spawn().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap()); let mut line = String::new();
    reader.read_line(&mut line).unwrap(); assert!(line.starts_with("mesh:"));
    line.clear(); reader.read_line(&mut line).unwrap();
    let address = line.trim().trim_start_matches("http://").split('/').next().unwrap().to_owned();
    assert!(std::net::TcpStream::connect(&address).is_ok());
    unsafe { assert_eq!(libc::kill(child.id() as libc::pid_t, libc::SIGINT), 0); }
    finish(&mut child);
    assert!(std::net::TcpStream::connect(address).is_err());
}

#[test]
fn external_stop_requests_controller_teardown_before_reporting_completion() {
    let fixture = Fixture::new(); let mut child = fixture.start("30"); fixture.wait_monitoring();
    let output = fixture.command().args(["fleet", "stop", "run", "--root", fixture.root.to_str().unwrap()]).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    finish(&mut child);
    let manifest = fixture.manifest();
    assert_eq!(manifest["stopped"], true); assert_eq!(manifest["phase"], "finished");
    assert_eq!(manifest["live"], false); assert!(sockets_gone(&manifest));
}

#[test]
fn dead_controller_stop_cleans_verified_slots_and_persists_finished() {
    let fixture = Fixture::new(); let mut child = fixture.start("30"); fixture.wait_monitoring();
    unsafe { assert_eq!(libc::kill(child.id() as libc::pid_t, libc::SIGKILL), 0); }
    child.wait().unwrap();
    let output = fixture.command().args(["fleet", "stop", "run", "--root", fixture.root.to_str().unwrap()]).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let manifest = fixture.manifest(); assert_eq!(manifest["phase"], "finished");
    assert_eq!(manifest["live"], false); assert!(sockets_gone(&manifest));
}

#[test]
fn legacy_memory_off_and_quiet_dwell_reach_isolated_native_daemons() {
    let fixture = Fixture::new();
    let mut child = fixture.command().env("DOXA_LORE", "1")
        .args(["fleet", "start", "--isolation", "native", "--confirm-native-workers", "--allow-worker-internet", "--pool", "fixture", "--prompt", "same bounded fixture task",
            "-n", "4", "--seed", "19", "--memory-off", "2", "--quiet-dwell", "30",
            "--allow-unbudgeted", "--run-id", "run", "--root", fixture.root.to_str().unwrap()])
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::inherit()).spawn().unwrap();
    let running = fixture.wait_monitoring();
    assert_eq!(running["spec"]["memory_off"], 2);
    assert_eq!(running["spec"]["quiet_dwell_s"], 30.0);
    assert_eq!(running["slots"].as_array().unwrap().iter().filter(|row| row["lore"] == false).count(), 2);
    for row in running["slots"].as_array().unwrap() {
        let mut client = DaemonClient::connect(row["socket_path"].as_str().unwrap(), None).unwrap();
        assert_eq!(client.hello["lore_enabled"], row["lore"]);
        let state = client.call("peer_tools_status", Default::default()).unwrap();
        assert_eq!(state["ledger_path"], running["ledger_path"]);
    }
    // Keep the runtime alive while inspecting each slot; a 0.2-second dwell
    // can tear it down between connect and call on a loaded CI runner.
    unsafe { assert_eq!(libc::kill(child.id() as libc::pid_t, libc::SIGINT), 0); }
    finish(&mut child);
    assert!(sockets_gone(&fixture.manifest()));
}

#[test]
fn resume_refuses_a_changed_memory_policy_without_admitting_another_turn() {
    let fixture = Fixture::new(); let mut child = fixture.start("30");
    let mut manifest = fixture.wait_monitoring();
    unsafe { assert_eq!(libc::kill(child.id() as libc::pid_t, libc::SIGKILL), 0); }
    child.wait().unwrap();
    manifest["slots"][0]["lore"] = json!(!manifest["slots"][0]["lore"].as_bool().unwrap());
    fs::write(fixture.root.join("run/manifest.json"), serde_json::to_vec(&manifest).unwrap()).unwrap();
    let output = fixture.command().args(["fleet", "resume", "run", "--root", fixture.root.to_str().unwrap()]).output().unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("memory policy"));
    let client = DaemonClient::connect(manifest["slots"][0]["socket_path"].as_str().unwrap(), None).unwrap();
    assert_ne!(client.hello["lore_enabled"], manifest["slots"][0]["lore"]);
}
