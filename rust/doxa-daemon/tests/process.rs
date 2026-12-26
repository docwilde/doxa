use doxa_peers::{now as peer_now, valid_incarnation, PeerRecord, Registry as PeerRegistry};
use serde_json::{json, Value};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

// Protected startup attests the entire debug daemon twice before provider I/O.
// Allow preparation on CI hardware separately from cancellation assertions.
const CODEX_PREPARATION_TIMEOUT: Duration = Duration::from_secs(30);

struct NativeDaemonCommand(Command);
fn daemon_command() -> NativeDaemonCommand {
    NativeDaemonCommand(Command::new(env!("CARGO_BIN_EXE_doxa-daemon")))
}
impl NativeDaemonCommand {
    fn args<I,S>(&mut self,args:I)->&mut Self where I:IntoIterator<Item=S>,S:AsRef<std::ffi::OsStr> {self.0.args(args);self}
    fn env<K,V>(&mut self,key:K,value:V)->&mut Self where K:AsRef<std::ffi::OsStr>,V:AsRef<std::ffi::OsStr> {self.0.env(key,value);self}
    fn env_remove<K:AsRef<std::ffi::OsStr>>(&mut self,key:K)->&mut Self {self.0.env_remove(key);self}
    fn stdout(&mut self,value:Stdio)->&mut Self {self.0.stdout(value);self}
    fn stderr(&mut self,value:Stdio)->&mut Self {self.0.stderr(value);self}
    fn current_dir<P:AsRef<Path>>(&mut self,path:P)->&mut Self {self.0.current_dir(path);self}
    fn isolate(&mut self) {
        let args:Vec<_>=self.0.get_args().map(|s|s.to_os_string()).collect();
        let position=args.iter().position(|arg|arg=="--runtime-dir").expect("owned runtime argument");
        let runtime=PathBuf::from(&args[position+1]);
        for (key,value) in [("HOME",runtime.join("fixture-home")),("DOXA_HOME",runtime.join("home")),
            ("CLAUDE_CONFIG_DIR",runtime.join("fixture-claude")),("CODEX_HOME",runtime.join("fixture-codex")),
            ("LORE_ROOT",runtime.join("native-lore")),("LORE_PROJECTS_DIR",runtime.join("native-projects")),
            ("LORE_CODEX_SESSIONS_DIR",runtime.join("native-codex-sessions")),("LORE_SKILLS_DIR",runtime.join("native-skills"))] {
            if !self.0.get_envs().any(|(name,_)|name==key) {self.0.env(key,value);}
        }
        if args.windows(2).any(|pair| pair[0] == "--engine" && matches!(pair[1].to_str(), Some("deepseek" | "glm"))) {
            let home = self.0.get_envs().find(|(name, _)| *name == "DOXA_HOME").and_then(|(_, value)| value).map(PathBuf::from).expect("isolated native credential home");
            fs::create_dir_all(&home).unwrap();
            fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).unwrap();
        }
        self.0.env("LORE_DISABLE_SYNC","1");
        if !self.0.get_envs().any(|(name,value)|name=="LORE_DISABLE_REVIEW" && value.is_some()) {
            self.0.env("LORE_DISABLE_REVIEW","1");
        }
    }
    fn spawn(&mut self)->std::io::Result<Child> {self.isolate();self.0.spawn()}
    fn output(&mut self)->std::io::Result<std::process::Output> {self.isolate();self.0.output()}
}
fn native_transcript_dir(runtime:&Path)->PathBuf {
    // These Codex/vendor fixtures have deliberately non-Git cwd equal to their
    // owned runtime. The canonical native project identity is that literal cwd.
    let slug:String=runtime.to_string_lossy().chars().map(|c|if c.is_ascii_alphanumeric(){c}else{'-'}).collect();
    runtime.join("native-projects").join(slug)
}
fn native_transcript(runtime:&Path,name:&str)->PathBuf {native_transcript_dir(runtime).join(name)}
fn native_memory_fixture(runtime:&Path,body:&str) {
    let root=runtime.join("native-lore");fs::create_dir_all(&root).unwrap();
    fs::set_permissions(&root,fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(root.join("USER.md"),body).unwrap();
    fs::set_permissions(root.join("USER.md"),fs::Permissions::from_mode(0o600)).unwrap();
}
fn native_role_count(path:&Path,role:&str)->usize {
    fs::read_to_string(path).unwrap_or_default().lines().filter_map(|line|serde_json::from_str::<Value>(line).ok()).filter(|row|row["type"]==role).count()
}
// A deliberately held writer may also block sqlite_master reads. None means
// the index was unreadable under that lock, not that it contained zero rows.
fn native_db_rows_maybe_busy(runtime:&Path)->Option<usize> {
    let path=runtime.join("native-lore/state.db");
    if !path.exists() { return Some(0); }
    let output=Command::new("python3").args(["-c",r#"import sqlite3,sys
try:
    c=sqlite3.connect('file:'+sys.argv[1]+'?mode=ro',uri=True,timeout=.2)
    table=c.execute("SELECT 1 FROM sqlite_master WHERE type='table' AND name='msg'").fetchone()
    print(c.execute('SELECT count(*) FROM msg').fetchone()[0] if table else 0)
except sqlite3.OperationalError as exc:
    if exc.sqlite_errorcode in (sqlite3.SQLITE_BUSY, sqlite3.SQLITE_LOCKED):
        print('BUSY')
    else:
        raise
"#]).arg(&path).output().unwrap();
    assert!(output.status.success(),"SQLite index query at {} failed: {}",path.display(),String::from_utf8_lossy(&output.stderr));
    let value=String::from_utf8(output.stdout).unwrap();
    if value.trim()=="BUSY" { None } else { Some(value.trim().parse().unwrap()) }
}
fn native_db_rows(runtime:&Path)->usize {
    native_db_rows_maybe_busy(runtime).expect("SQLite index remains locked")
}
// A discovery probe may already be closed when accept returns. Darwin can
// reject SO_RCVTIMEO on that socket, and accepted streams can inherit the
// listener's nonblocking mode. Read the same bounded one-line peer protocol
// with poll instead of setting a socket timeout or waiting for sender EOF.
fn read_peer_fixture(mut stream: UnixStream) -> String {
    stream.set_nonblocking(true).unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut bytes = Vec::new();
    loop {
        assert!(Instant::now() < deadline, "peer fixture frame timed out");
        let mut buf = [0u8; 4096];
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                bytes.extend_from_slice(&buf[..n]);
                assert!(bytes.len() <= doxa_peers::delivery::MAX_FRAME_BYTES, "peer fixture frame exceeded protocol bound");
                if bytes.contains(&b'\n') { break; }
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                let mut fd = libc::pollfd { fd: stream.as_raw_fd(), events: libc::POLLIN, revents: 0 };
                let ready = unsafe { libc::poll(&mut fd, 1, remaining.as_millis().max(1) as i32) };
                if ready < 0 {
                    let error = std::io::Error::last_os_error();
                    if error.kind() != std::io::ErrorKind::Interrupted { panic!("peer fixture poll failed: {error}"); }
                }
            }
            Err(error) => panic!("peer fixture read failed: {error}"),
        }
    }
    if !bytes.is_empty() {
        assert_eq!(bytes.last(), Some(&b'\n'), "incomplete peer fixture frame");
        assert!(!bytes[..bytes.len()-1].contains(&b'\n'), "multiple peer fixture frames");
    }
    String::from_utf8(bytes).unwrap()
}

struct NativeWriterLock(Child);
impl NativeWriterLock {
    fn acquire(runtime:&Path)->Self {
        let root=runtime.join("native-lore");fs::create_dir_all(&root).unwrap();
        fs::set_permissions(&root,fs::Permissions::from_mode(0o700)).unwrap();
        let ready=runtime.join("native-writer-ready");
        let child=Command::new("python3").args(["-c",r#"import sqlite3,sys,pathlib
c=sqlite3.connect(sys.argv[1]);c.execute('PRAGMA journal_mode=WAL');c.execute('BEGIN IMMEDIATE')
pathlib.Path(sys.argv[2]).write_text('locked')
sys.stdin.readline();c.rollback();c.close()
"#]).arg(root.join("state.db")).arg(&ready).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap();
        let lock=Self(child);
        wait_until(||ready.exists());lock
    }
    fn release(&mut self) {self.0.stdin.take();wait_until(||self.0.try_wait().unwrap().is_some());}
}
impl Drop for NativeWriterLock {fn drop(&mut self){let _=self.0.kill();let _=self.0.wait();}}

#[track_caller]
fn wait_until(predicate: impl FnMut() -> bool) {
    wait_until_with_timeout(Duration::from_secs(10), predicate);
}
#[track_caller]
fn wait_until_with_timeout(timeout: Duration, mut predicate: impl FnMut() -> bool) {
    let deadline = Instant::now() + timeout;
    while !predicate() {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for daemon state"
        );
        thread::sleep(Duration::from_millis(10));
    }
}
#[track_caller]
fn wait_for_registry(child: &mut Child, registry: &Path) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !registry.exists() {
        if let Some(status) = child.try_wait().unwrap() {
            let mut stderr = Vec::new();
            if let Some(pipe) = child.stderr.take() {
                let flags = unsafe { libc::fcntl(pipe.as_raw_fd(), libc::F_GETFL) };
                if flags < 0 || unsafe { libc::fcntl(pipe.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
                    stderr.extend_from_slice(b"stderr pipe could not be made nonblocking");
                } else if let Err(error) = pipe.take(8192).read_to_end(&mut stderr) {
                    if error.kind() != std::io::ErrorKind::WouldBlock {
                        stderr.extend_from_slice(format!(" [stderr read failed: {error}]").as_bytes());
                    }
                }
            }
            panic!("daemon exited before publishing {} ({status}): {}", registry.display(), String::from_utf8_lossy(&stderr));
        }
        assert!(Instant::now() < deadline, "timed out waiting for daemon registry {}", registry.display());
        thread::sleep(Duration::from_millis(10));
    }
}
const CLAUDE_SESSION: &str = "0b256c09-8d74-4865-9be0-4e6d24384551";
// Executable stream-json fixtures are protocol peers, not SDK shims. They parse
// the same exact control envelopes as the installed Claude Code CLI.
fn claude_fixture(path: &Path, setup: &str, body: &str) {
    executable(path, &format!(r#"#!/usr/bin/env python3
import json,sys,os,time,signal
from pathlib import Path
root=Path(__file__).parent
args=sys.argv[1:]
session=args[args.index('--resume')+1] if '--resume' in args else args[args.index('--session-id')+1]
model=args[args.index('--model')+1] if '--model' in args else 'opus'
effort=args[args.index('--effort')+1] if '--effort' in args else 'high'
def emit(row): print(json.dumps(row),flush=True)
def result(error=False,cost=0): emit({{'type':'result','session_id':session,'is_error':error,'total_cost_usd':cost,'usage':{{'input_tokens':2,'output_tokens':3}}}})
def report(): emit({{'type':'system','subtype':'init','session_id':session,'model':model}}); result(False,globals().get('total',0))
def delta(text): emit({{'type':'stream_event','session_id':session,'event':{{'type':'content_block_delta','delta':{{'type':'text_delta','text':text}}}}}})
{setup}
for line in sys.stdin:
 frame=json.loads(line)
 if frame['type']=='control_request':
  request=frame['request']; sub=request['subtype']; response={{}}
  if sub=='initialize': response={{'models':[{{'value':name,'supportsEffort':True,'supportedEffortLevels':['low','medium','high','max']}} for name in ['opus','haiku','fixture-claude']]}}
  elif sub=='get_settings': response={{'applied':{{'model':model,'effort':effort}}}}
  elif sub=='get_usage':
   if globals().get('stopped'): emit({{'type':'system','subtype':'task_notification','session_id':session}}); report()
   response={{'session':{{'total_cost_usd':globals().get('total',0)}}}}
  elif sub=='set_model': model=request['model']
  elif sub=='apply_flag_settings': effort=request['settings']['effortLevel']
  elif sub=='set_permission_mode': response={{'mode':'default' if request['mode']=='manual' else request['mode']}}
  elif sub=='get_context_usage':
   if root.joinpath('late-report').exists(): root.joinpath('late-report').unlink(); report()
   response=json.loads(root.joinpath('provider-context.json').read_text()) if root.joinpath('provider-context.json').exists() else {{'totalTokens':123,'maxTokens':1000,'percentage':12.3,'model':model,'categories':[]}}
  emit({{'type':'control_response','response':{{'subtype':'success','request_id':frame['request_id'],'response':response}}}})
  if sub=='interrupt': result(True)
 {body}
"#));
}
fn claude_receive_until(reader: &mut BufReader<UnixStream>, predicate: impl Fn(&Value)->bool)->Value {
    loop { let frame=receive(reader); if predicate(&frame) { return frame; } }
}

struct Process {
    child: Child,
    registry: PathBuf,
    socket: PathBuf,
}
impl Process {
    fn start(runtime: &Path, linger: &str) -> Self {
        Self::start_in(runtime, runtime, linger)
    }
    fn start_in(runtime: &Path, cwd: &Path, linger: &str) -> Self {
        let child = daemon_command()
            .args([
                "--runtime-dir",
                runtime.to_str().unwrap(),
                "--cwd",
                cwd.to_str().unwrap(),
                "--session-id",
                "fixture-session",
                "--linger",
                linger,
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .env("DOXA_HOME", runtime.join("home"))
            .spawn()
            .unwrap();
        let registry = runtime.join("registry/fixture-session.json");
        wait_until(|| registry.exists());
        let entry: Value = serde_json::from_slice(&fs::read(&registry).unwrap()).unwrap();
        let socket = PathBuf::from(entry["daemon_socket"].as_str().unwrap());
        Self {
            child,
            registry,
            socket,
        }
    }
    fn entry(&self) -> Value {
        serde_json::from_slice(&fs::read(&self.registry).unwrap()).unwrap()
    }
    fn start_codex(runtime: &Path, codex: &Path, python: &Path) -> Self {
        Self::start_codex_with_inbound(runtime, codex, python, false)
    }
    fn start_codex_appserver(runtime: &Path, codex: &Path, _fixture_interpreter: &Path, resume: bool) -> Self {
        Self::start_codex_appserver_with_review(runtime,codex,resume,false)
    }
    fn start_codex_appserver_with_review(runtime: &Path, codex: &Path, resume: bool, review_enabled: bool) -> Self {
        Self::start_codex_appserver_with_settings(runtime, codex, resume, review_enabled, false)
    }
    fn start_codex_appserver_with_settings(runtime: &Path, codex: &Path, resume: bool, review_enabled: bool, peer_tools: bool) -> Self {
        // Inline peers retain their existing protocol/adversarial behavior
        // after the same protected owner admission as the common turn peer.
        let source = fs::read_to_string(codex).unwrap();
        let (_, body) = source.split_once('\n').unwrap();
        let owner = include_str!("fixtures/codex_appserver.py")
            .split("\nproducer = ").next().unwrap();
        let owned = codex.with_extension("owned");
        executable(&owned, &format!("{owner}\n{body}"));
        let mut command = daemon_command();
        command.args([
            "--runtime-dir", runtime.to_str().unwrap(), "--cwd", runtime.to_str().unwrap(),
            "--session-id", "codex-session", "--linger", "10", "--engine", "codex",
            "--codex-bin", owned.to_str().unwrap(), "--resume", if resume { "true" } else { "false" },
        ]).stdout(Stdio::null()).stderr(Stdio::piped())
            .env("DOXA_HOME", runtime.join("home"))
            .env_remove("DOXA_CODEX_APPSERVER");
        command.env("DOXA_AGENT_PEER_SEND", if peer_tools { "1" } else { "0" });
        if resume { command.env("DOXA_CODEX_APPSERVER", "0"); }
        if review_enabled {
            // Reach pre-review source preparation while preventing inference
            // if a regression unexpectedly advances into the reviewer.
            command.env("LORE_DISABLE_REVIEW","0").env("LORE_SKIP","")
                .env("DOXA_LORE_RS","/usr/bin/false").env("LORE_CLAUDE_BIN","/usr/bin/false");
        }
        let child = command.spawn().unwrap();
        let registry = runtime.join("registry/codex-session.json");
        wait_until(|| registry.exists());
        let entry: Value = serde_json::from_slice(&fs::read(&registry).unwrap()).unwrap();
        Self { child, registry, socket: PathBuf::from(entry["daemon_socket"].as_str().unwrap()) }
    }
    fn start_codex_with_inbound(runtime: &Path, codex: &Path, _fixture_interpreter: &Path, inbound: bool) -> Self {
        Self::start_codex_with_wake_override(runtime, codex, inbound.then_some("yes"))
    }
    fn start_codex_with_wake_override(runtime: &Path, codex: &Path, inbound: Option<&str>) -> Self {
        Self::start_codex_at_checkout(runtime,codex,inbound,false)
    }
    fn start_codex_at_checkout(runtime:&Path,codex:&Path,inbound:Option<&str>,owned_checkout:bool)->Self {
        let codex = codex_appserver_fixture(codex);
        let mut command = daemon_command();
        command
            .args([
                "--runtime-dir",
                runtime.to_str().unwrap(),
                "--cwd",
                runtime.to_str().unwrap(),
                "--session-id",
                "codex-session",
                "--linger",
                "10",
                "--engine",
                "codex",
                "--codex-bin",
                codex.to_str().unwrap(),
                ])
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .env("DOXA_HOME", runtime.join("home"))
            .env_remove("DOXA_CODEX_APPSERVER");
        command.env_remove("DOXA_PEER_INBOUND_TURNS");
        if owned_checkout{command.env("DOXA_WORKTREE","0");}
        if let Some(inbound) = inbound { command.env("DOXA_PEER_INBOUND_TURNS", inbound); }
        let manifest_path = runtime.join("home/isolation/codex-session/manifest.json");
        match fs::symlink_metadata(&manifest_path) {
            Ok(_) => {
                // Repeated-start fixtures reopen their exact saved native
                // conversation. A first start has no manifest and remains
                // a fresh launch; production collision refusal stays intact.
                let saved = doxa_isolation::read_manifest(&manifest_path).expect("owned fixture isolation manifest");
                let cwd = runtime.canonicalize().unwrap();
                assert_eq!(saved.session_id, "codex-session");
                assert_eq!(saved.profile, doxa_isolation::Profile::Native);
                assert_eq!(saved.state, "stopped");
                assert_eq!(saved.checkout, cwd);
                assert_eq!(saved.source, cwd);
                command.args(["--resume", "true"]);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {},
            Err(error) => panic!("fixture isolation manifest unavailable: {error}"),
        }
        let mut child = command.spawn().unwrap();
        let registry = runtime.join("registry/codex-session.json");
        wait_for_registry(&mut child, &registry);
        let entry: Value = serde_json::from_slice(&fs::read(&registry).unwrap()).unwrap();
        let socket = PathBuf::from(entry["daemon_socket"].as_str().unwrap());
        Self {
            child,
            registry,
            socket,
        }
    }
    fn start_claude(runtime: &Path, script: &Path) -> Self {
        Self::start_claude_with_budget(runtime, script, None)
    }
    fn start_claude_with_budget(runtime: &Path, script: &Path, budget: Option<&str>) -> Self {
        Self::start_claude_at_checkout(runtime,script,budget,false)
    }
    fn start_claude_at_checkout(runtime:&Path,script:&Path,budget:Option<&str>,owned_checkout:bool)->Self {
        let mut command = daemon_command();
        command
            .args([
                "--runtime-dir",
                runtime.to_str().unwrap(),
                "--cwd",
                runtime.to_str().unwrap(),
                "--session-id",
                CLAUDE_SESSION,
                "--linger",
                "10",
                "--engine",
                "claude",
                "--claude-bin",
                script.to_str().unwrap(),
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .env("DOXA_HOME", runtime.join("home"))
            .env_remove("DOXA_SESSION_BUDGET_USD");
        if let Some(budget) = budget { command.env("DOXA_SESSION_BUDGET_USD", budget); }
        if owned_checkout{command.env("DOXA_WORKTREE","0");}
        let mut child = command.spawn().unwrap();
        let registry = runtime.join("registry").join(format!("{CLAUDE_SESSION}.json"));
        wait_for_registry(&mut child, &registry);
        let entry: Value = serde_json::from_slice(&fs::read(&registry).unwrap()).unwrap();
        let socket = PathBuf::from(entry["daemon_socket"].as_str().unwrap());
        Self {
            child,
            registry,
            socket,
        }
    }
    fn connect(&self) -> (BufReader<UnixStream>, UnixStream) {
        let socket = UnixStream::connect(&self.socket).unwrap();
        socket
            .set_read_timeout(Some(if self.registry.file_name().and_then(|name|name.to_str()) == Some("codex-session.json") {
                CODEX_PREPARATION_TIMEOUT
            } else { Duration::from_secs(2) }))
            .unwrap();
        (BufReader::new(socket.try_clone().unwrap()), socket)
    }
    fn exited(&mut self) -> bool {
        self.child.try_wait().unwrap().is_some()
    }
}

#[test]
fn native_registry_uses_main_checkout_scope_from_linked_worktree() {
    let dir = tempfile::tempdir().unwrap();
    let main = dir.path().join("main");
    let worktree = dir.path().join("linked");
    let runtime = dir.path().join("runtime");
    fs::create_dir(&main).unwrap();
    let git = |cwd: &Path, args: &[&str]| {
        let output = Command::new("git")
            .args(args)
            .current_dir(cwd)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {:?}: {}",
            args,
            String::from_utf8_lossy(&output.stderr)
        );
    };
    git(&main, &["init", "-q"]);
    fs::write(main.join("README"), "fixture\n").unwrap();
    git(&main, &["add", "README"]);
    git(
        &main,
        &[
            "-c",
            "user.name=DOXA Test",
            "-c",
            "user.email=doxa@example.test",
            "commit",
            "-qm",
            "test: seed repository",
        ],
    );
    git(
        &main,
        &[
            "worktree",
            "add",
            "-qb",
            "linked",
            worktree.to_str().unwrap(),
        ],
    );
    let mut process = Process::start_in(&runtime, &worktree, "10");
    let entry = process.entry();
    assert_eq!(entry["cwd"], worktree.to_str().unwrap());
    assert_eq!(entry["repo_root"], main.to_str().unwrap());
    unsafe {
        libc::kill(process.child.id() as libc::pid_t, libc::SIGTERM);
    }
    wait_until(|| process.exited());
}

#[test]
fn daemon_runs_in_managed_worktree_and_cleans_it_on_real_exit() {
    let dir = tempfile::tempdir().unwrap();
    let main = dir.path().join("repo");
    let runtime = dir.path().join("runtime");
    let home = dir.path().join("home");
    fs::create_dir(&main).unwrap();
    let git = |args: &[&str]| {
        let output = Command::new("git").args(args).current_dir(&main).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    };
    git(&["init", "-q", "-b", "main"]);
    fs::write(main.join("README"), "seed\n").unwrap();
    git(&["add", "README"]);
    git(&["-c", "user.name=Test", "-c", "user.email=test@example.com", "commit", "-qm", "test: seed"]);
    let mut child = daemon_command()
        .args(["--runtime-dir", runtime.to_str().unwrap(), "--cwd", main.to_str().unwrap(),
            "--session-id", "session123", "--linger", "10"])
        .env("DOXA_HOME", &home).env("DOXA_WORKTREE", "1")
        .stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap();
    let registry = runtime.join("registry/session123.json");
    wait_until(|| registry.exists());
    let row: Value = serde_json::from_slice(&fs::read(&registry).unwrap()).unwrap();
    let worktree = home.join("worktrees/repo-session1");
    assert_eq!(row["cwd"], worktree.to_str().unwrap());
    assert_eq!(row["repo_root"], main.to_str().unwrap());
    assert!(row["title"].as_str().unwrap().ends_with("@repo:main"));
    assert!(worktree.join("README").exists());
    unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM); }
    wait_until(|| child.try_wait().unwrap().is_some());
    assert!(!worktree.exists());
    assert!(!home.join("worktrees/.meta/repo-session1.json").exists());
    assert!(!registry.exists());

    let mut child = daemon_command()
        .args(["--runtime-dir", runtime.to_str().unwrap(), "--cwd", main.to_str().unwrap(),
            "--session-id", "session234", "--linger", "10"])
        .env("DOXA_HOME", &home).env("DOXA_WORKTREE", "1")
        .stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap();
    let registry = runtime.join("registry/session234.json");
    wait_until(|| registry.exists());
    let kept = home.join("worktrees/repo-session2");
    fs::write(kept.join("user.txt"), "work to keep\n").unwrap();
    unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM); }
    wait_until(|| child.try_wait().unwrap().is_some());
    assert_eq!(fs::read_to_string(kept.join("user.txt")).unwrap(), "work to keep\n");
    assert!(home.join("worktrees/.meta/repo-session2.json").exists());
}

#[test]
fn requested_base_branch_is_honored_and_invalid_requests_never_fall_back() {
    let dir = tempfile::tempdir().unwrap();
    let main = dir.path().join("repo");
    let runtime = dir.path().join("runtime");
    let home = dir.path().join("home");
    fs::create_dir(&main).unwrap();
    let git = |args: &[&str]| {
        let output = Command::new("git").args(args).current_dir(&main).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    };
    git(&["init", "-q", "-b", "main"]);
    fs::write(main.join("README"), "main\n").unwrap();
    git(&["add", "README"]);
    git(&["-c", "user.name=Test", "-c", "user.email=test@example.com", "commit", "-qm", "test: main"]);
    git(&["checkout", "-qb", "feature"]);
    fs::write(main.join("README"), "feature\n").unwrap();
    git(&["add", "README"]);
    git(&["-c", "user.name=Test", "-c", "user.email=test@example.com", "commit", "-qm", "test: feature"]);
    git(&["checkout", "-q", "main"]);
    let args = ["--runtime-dir", runtime.to_str().unwrap(), "--cwd", main.to_str().unwrap(),
        "--session-id", "branch123", "--linger", "10", "--base-branch", "feature"];
    let mut child = daemon_command().args(args)
        .env("DOXA_HOME", &home).env("DOXA_WORKTREE", "1")
        .stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap();
    let registry = runtime.join("registry/branch123.json");
    wait_until(|| registry.exists());
    let row: Value = serde_json::from_slice(&fs::read(&registry).unwrap()).unwrap();
    assert!(row["title"].as_str().unwrap().ends_with("@repo:feature"));
    let worktree = home.join("worktrees/repo-branch12");
    assert_eq!(fs::read_to_string(worktree.join("README")).unwrap(), "feature\n");
    let meta: Value = serde_json::from_slice(&fs::read(home.join("worktrees/.meta/repo-branch12.json")).unwrap()).unwrap();
    assert_eq!(meta["base_ref"], "feature");
    assert_eq!(fs::read_to_string(main.join("README")).unwrap(), "main\n");
    unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM); }
    wait_until(|| child.try_wait().unwrap().is_some());

    for bad in ["missing", "--output=/tmp/unsafe"] {
        let result = daemon_command()
            .args(["--runtime-dir", runtime.to_str().unwrap(), "--cwd", main.to_str().unwrap(),
                "--session-id", "badbranch", "--base-branch", bad])
            .env("DOXA_HOME", &home).env("DOXA_WORKTREE", "1").output().unwrap();
        assert!(!result.status.success());
        assert!(!runtime.join("registry/badbranch.json").exists());
    }
    let disabled = daemon_command()
        .args(["--runtime-dir", runtime.to_str().unwrap(), "--cwd", main.to_str().unwrap(),
            "--session-id", "badbranch", "--base-branch", "feature"])
        .env("DOXA_HOME", &home).env("DOXA_WORKTREE", "0").output().unwrap();
    assert!(!disabled.status.success());
    assert!(!runtime.join("registry/badbranch.json").exists());
}
#[test]
fn managed_worktree_conflict_refuses_to_start_in_original_checkout() {
    let dir = tempfile::tempdir().unwrap();
    let main = dir.path().join("repo");
    let runtime = dir.path().join("runtime");
    let home = dir.path().join("home");
    fs::create_dir(&main).unwrap();
    let git = |args: &[&str]| {
        let output = Command::new("git").args(args).current_dir(&main).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    };
    git(&["init", "-q", "-b", "main"]);
    fs::write(main.join("README"), "seed\n").unwrap();
    git(&["add", "README"]);
    git(&["-c", "user.name=Test", "-c", "user.email=test@example.com", "commit", "-qm", "test: seed"]);
    git(&["branch", "doxa/conflict"]);

    let args = ["--runtime-dir", runtime.to_str().unwrap(), "--cwd", main.to_str().unwrap(),
        "--session-id", "conflict123", "--linger", "10"];
    let rejected = daemon_command().args(args)
        .env("DOXA_HOME", &home).env("DOXA_WORKTREE", "1").output().unwrap();
    assert!(!rejected.status.success());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("managed worktree unavailable"));
    assert!(!runtime.join("registry/conflict123.json").exists());
    assert_eq!(fs::read_to_string(main.join("README")).unwrap(), "seed\n");

    // Explicitly disabling managed worktrees still permits the launch directory.
    let mut allowed = daemon_command().args(args)
        .env("DOXA_HOME", &home).env("DOXA_WORKTREE", "0")
        .stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap();
    let registry = runtime.join("registry/conflict123.json");
    wait_until(|| registry.exists());
    let row: Value = serde_json::from_slice(&fs::read(&registry).unwrap()).unwrap();
    assert_eq!(row["cwd"], main.to_str().unwrap());
    unsafe { libc::kill(allowed.id() as libc::pid_t, libc::SIGTERM); }
    wait_until(|| allowed.try_wait().unwrap().is_some());

    // A plain directory has no Git checkout to isolate, so it remains usable.
    let plain = dir.path().join("plain");
    fs::create_dir(&plain).unwrap();
    let mut non_git = daemon_command()
        .args(["--runtime-dir", runtime.to_str().unwrap(), "--cwd", plain.to_str().unwrap(),
            "--session-id", "nogit123", "--linger", "10"])
        .env("DOXA_HOME", &home).env("DOXA_WORKTREE", "1")
        .stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap();
    let registry = runtime.join("registry/nogit123.json");
    wait_until(|| registry.exists());
    let row: Value = serde_json::from_slice(&fs::read(&registry).unwrap()).unwrap();
    assert_eq!(row["cwd"], plain.to_str().unwrap());
    unsafe { libc::kill(non_git.id() as libc::pid_t, libc::SIGTERM); }
    wait_until(|| non_git.try_wait().unwrap().is_some());
}
/// The process a fixture named in `file` must end with its session.
#[track_caller]
fn assert_named_process_ends(file: &Path) {
    let pid: i32 = fs::read_to_string(file).unwrap().trim().parse().unwrap();
    wait_until(|| unsafe { libc::kill(pid, 0) } != 0);
}
fn supported_codex_fixture(body: &str) -> String {
    let placeholder = "__DOXA_SUPPORTED_CODEX_VERSION__";
    assert_eq!(body.matches(placeholder).count(), 1);
    body.replace(placeholder, doxa_engines::codex_compact::SUPPORTED_VERSION)
}
fn codex_appserver_fixture(producer: &Path) -> PathBuf {
    let server = producer.with_extension("appserver");
    let turn = server.with_extension("turn");
    fs::copy(producer, &turn).unwrap();
    executable(&server, &supported_codex_fixture(include_str!("fixtures/codex_appserver.py")));
    server
}
fn codex_fixture_rpcs(producer: &Path) -> Vec<Value> {
    fs::read_to_string(producer.with_extension("rpc")).unwrap().lines()
        .map(|line| serde_json::from_str(line).unwrap()).collect()
}
#[track_caller]
fn wait_for_codex_turn_submission(process: &mut Process, producer: &Path, turn_number: usize) {
    // A daemon acknowledgement/turn_started precedes carrier attestation.
    // Start ordinary state/cancellation clocks only after this owned peer has
    // received the requested turn; existing entries cannot admit a later turn.
    let started = Instant::now();
    loop {
        let submissions = fs::read_to_string(producer.with_extension("rpc"))
            .unwrap_or_default().lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter(|row| row["method"] == "turn/start").count();
        if submissions >= turn_number { return; }
        assert!(!process.exited(), "Codex daemon exited before fixture turn submission");
        assert!(started.elapsed() < CODEX_PREPARATION_TIMEOUT,
            "protected Codex preparation did not submit fixture turn {turn_number}");
        thread::sleep(Duration::from_millis(10));
    }
}
fn executable(path: &Path, body: &str) {
    fs::write(path, body).unwrap();
    let mut perms = fs::metadata(path).unwrap().permissions();
    perms.set_mode(0o700);
    fs::set_permissions(path, perms).unwrap();
}
fn registry_peer(runtime: &Path, id: &str, scope: &str, title: &str) -> (UnixListener, PathBuf) {
    let socket = runtime.join(format!("{id}.sock"));
    let listener = UnixListener::bind(&socket).unwrap();
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o600)).unwrap();
    let registry = PeerRegistry::open(runtime).unwrap();
    let record = PeerRecord {
        session_id: id.into(),
        pid: std::process::id() as i32,
        socket_path: socket.to_string_lossy().into_owned(),
        cwd: scope.into(),
        repo_root: None,
        title: title.into(),
        started_at: peer_now(),
        incarnation: None,
        heartbeat_at: peer_now(),
        daemon_socket: None,
        // This listening fixture represents an attached peer session.
        clients: Some(1),
        usage_tokens: None,
        provider: None,
        model: None,
        engine: Some("fixture".into()),
        parent_session_id: None,
    };
    registry.write(&record).unwrap();
    (listener, registry.directory().join(format!("{id}.json")))
}
#[cfg(target_os = "linux")]
fn fill_peer_backlog(listener: &UnixListener, path: &Path) -> Vec<std::os::fd::OwnedFd> {
    use std::os::unix::ffi::OsStrExt;
    assert_eq!(unsafe { libc::listen(listener.as_raw_fd(), 1) }, 0);
    let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    let bytes = path.as_os_str().as_bytes();
    assert!(bytes.len() < address.sun_path.len());
    address.sun_family = libc::AF_UNIX as libc::sa_family_t;
    for (slot, byte) in address.sun_path.iter_mut().zip(bytes) { *slot = *byte as libc::c_char; }
    let size = (std::mem::offset_of!(libc::sockaddr_un, sun_path) + bytes.len() + 1) as libc::socklen_t;
    let mut queued = Vec::new();
    for _ in 0..32 {
        let fd = doxa_peers::credentials::nonblocking_unix_socket().unwrap();
        if unsafe { libc::connect(fd.as_raw_fd(), (&address as *const libc::sockaddr_un).cast(), size) } == 0 {
            queued.push(fd);
        } else {
            assert_eq!(std::io::Error::last_os_error().raw_os_error(), Some(libc::EAGAIN));
            return queued;
        }
    }
    panic!("private peer listener backlog did not fill");
}
impl Drop for Process {
    fn drop(&mut self) {
        if !self.exited() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}
fn receive(reader: &mut BufReader<UnixStream>) -> Value {
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    assert!(!line.is_empty(), "socket closed");
    serde_json::from_str(&line).unwrap()
}
fn send(socket: &mut UnixStream, frame: Value) {
    writeln!(socket, "{frame}").unwrap();
}

#[test]
fn registry_wire_prompt_and_stop() {
    let dir = tempfile::tempdir().unwrap();
    let mut process = Process::start(dir.path(), "1");
    let entry = process.entry();
    assert_eq!(entry["session_id"], "fixture-session");
    let incarnation = entry["incarnation"].as_str().unwrap();
    assert!(valid_incarnation(incarnation));
    assert_ne!(entry["socket_path"], entry["daemon_socket"]);
    assert_eq!(
        entry["daemon_socket"],
        process.socket.to_string_lossy().as_ref()
    );
    assert_eq!(
        fs::metadata(entry["socket_path"].as_str().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    assert_eq!(entry["engine"], "fixture");
    assert_eq!(
        fs::metadata(&process.registry)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    assert_eq!(
        fs::metadata(&process.socket).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let (mut reader, mut socket) = process.connect();
    assert_eq!(receive(&mut reader)["proto"], 1);
    send(&mut socket, json!({"type":"attach","cursor":null}));
    wait_until(|| process.entry()["clients"] == 1);
    assert_eq!(process.entry()["incarnation"], incarnation);
    send(
        &mut socket,
        json!({"type":"prompt","id":1,"text":"secret prompt"}),
    );
    let reply = receive(&mut reader);
    assert_eq!(reply["ok"], true);
    assert!(reply["turn"].is_string());
    assert_eq!(receive(&mut reader)["event"]["type"], "turn_started");
    let delta = receive(&mut reader);
    assert_eq!(
        delta["event"]["data"]["text"],
        "Deterministic native fixture response."
    );
    assert!(!delta.to_string().contains("secret prompt"));
    assert_eq!(receive(&mut reader)["event"]["type"], "turn_done");
    send(
        &mut socket,
        json!({"type":"call","id":2,"method":"stop","params":{}}),
    );
    assert_eq!(receive(&mut reader)["ok"], true);
    wait_until(|| process.exited());
    assert!(!process.registry.exists());
    assert!(!process.socket.exists());
}

#[test]
fn concurrent_process_cannot_claim_same_session_and_lock_survives_restart() {
    let dir = tempfile::tempdir().unwrap();
    let mut first = Process::start(dir.path(), "10");
    let owner = first.entry();
    let second = daemon_command()
        .args(["--runtime-dir", dir.path().to_str().unwrap(), "--cwd", dir.path().to_str().unwrap(),
            "--session-id", "fixture-session", "--linger", "10"])
        .env("DOXA_HOME", dir.path().join("home"))
        .output().unwrap();
    assert!(!second.status.success());
    assert!(String::from_utf8_lossy(&second.stderr).contains("session is already active"),
        "{}", String::from_utf8_lossy(&second.stderr));
    assert!(!first.exited());
    assert_eq!(first.entry()["pid"], owner["pid"]);

    let (mut reader, mut socket) = first.connect();
    receive(&mut reader);
    send(&mut socket, json!({"type":"attach","cursor":null}));
    send(&mut socket, json!({"type":"call","id":1,"method":"stop","params":{}}));
    assert_eq!(receive(&mut reader)["ok"], true);
    wait_until(|| first.exited());
    wait_until(|| !first.registry.exists());
    assert!(dir.path().join("registry/fixture-session.lock").exists());
    let mut restarted = Process::start(dir.path(), "10");
    assert_ne!(restarted.entry()["pid"], owner["pid"]);
    assert_ne!(restarted.entry()["incarnation"], owner["incarnation"]);
    let (mut reader, mut socket) = restarted.connect();
    receive(&mut reader);
    send(&mut socket, json!({"type":"attach","cursor":null}));
    send(&mut socket, json!({"type":"call","id":1,"method":"stop","params":{}}));
    assert_eq!(receive(&mut reader)["ok"], true);
    wait_until(|| restarted.exited());
}

#[test]
fn legacy_registry_entry_blocks_resume_before_claude_host_starts() {
    let dir = tempfile::tempdir().unwrap();
    let registry = dir.path().join("runtime/registry");
    fs::create_dir_all(&registry).unwrap();
    let entry = registry.join("legacy-session.json");
    let marker = dir.path().join("claude-host-opened");
    let sidecar = dir.path().join("claude-sidecar.py");
    executable(&sidecar, &format!("#!/usr/bin/env python3\nfrom pathlib import Path\nPath({}).write_text('opened')\n",
        serde_json::to_string(marker.to_str().unwrap()).unwrap()));
    let run_resume = || daemon_command()
        .args(["--runtime-dir", dir.path().join("runtime").to_str().unwrap(),
            "--cwd", dir.path().to_str().unwrap(), "--session-id", "legacy-session",
            "--engine", "claude", "--claude-bin", sidecar.to_str().unwrap(), "--resume", "true"])
        .env("DOXA_HOME", dir.path().join("home"))
        .output().unwrap();

    fs::write(&entry, b"{\"session_id\":\"legacy-session\"}\n").unwrap();
    let result = run_resume();
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("session registry entry already exists"));
    assert!(!marker.exists(), "legacy session state was opened before collision check");
    assert!(registry.join("legacy-session.lock").exists());

    fs::remove_file(&entry).unwrap();
    std::os::unix::fs::symlink(dir.path().join("missing-entry"), &entry).unwrap();
    let result = run_resume();
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("session registry entry already exists"));
    assert!(!marker.exists(), "unsafe registry symlink was followed before host startup");
}

#[test]
fn missing_unowned_resume_directory_refuses_before_claude_host_starts() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing-checkout");
    let marker = dir.path().join("claude-host-opened");
    let sidecar = dir.path().join("claude-sidecar.py");
    executable(&sidecar, &format!("#!/usr/bin/env python3\nfrom pathlib import Path\nPath({}).write_text('opened')\n",
        serde_json::to_string(marker.to_str().unwrap()).unwrap()));
    let result = daemon_command()
        .args(["--runtime-dir", dir.path().join("runtime").to_str().unwrap(),
            "--cwd", missing.to_str().unwrap(), "--session-id", "saved-session",
            "--engine", "claude", "--claude-bin", sidecar.to_str().unwrap(), "--resume", "true"])
        .env("DOXA_HOME", dir.path().join("home"))
        .output().unwrap();
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("managed worktree recovery refused"));
    assert!(!missing.exists());
    assert!(!marker.exists(), "Claude host opened before checkout ownership proof");
}

#[test]
fn claude_resume_restores_verified_missing_managed_checkout() {
    let dir = tempfile::tempdir().unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let main = dir.path().join("repo");
    let runtime = dir.path().join("runtime");
    let home = dir.path().join("home");
    fs::create_dir(&home).unwrap();
    fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).unwrap();
    fs::create_dir(&main).unwrap();
    fs::set_permissions(&main, fs::Permissions::from_mode(0o700)).unwrap();
    let git = |args: &[&str]| {
        let output = Command::new("git").env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("TMPDIR", std::env::var_os("TMPDIR").unwrap_or_default())
            .env("HOME", &home).env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args(args).current_dir(&main).output().unwrap();
        assert!(output.status.success(), "git {:?}: {}", args, String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    git(&["init", "-q", "-b", "main"]);
    fs::write(main.join("README"), "seed\n").unwrap();
    git(&["add", "README"]);
    git(&["-c", "user.name=Test", "-c", "user.email=test@example.com", "commit", "-qm", "test: seed"]);
    let oid = git(&["rev-parse", "HEAD"]);
    git(&["branch", "doxa/0b256c09", "main"]);
    let root = home.join("worktrees");
    let meta_dir = root.join(".meta");
    fs::create_dir_all(&meta_dir).unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
    fs::set_permissions(&meta_dir, fs::Permissions::from_mode(0o700)).unwrap();
    let checkout = root.join("repo-0b256c09");
    let sidecar = meta_dir.join("repo-0b256c09.json");
    fs::write(&sidecar, json!({"main_root":main,"branch":"doxa/0b256c09",
        "base_ref":"main","base_oid":oid,"session_id":"0b256c09-8d74-4865-9be0-4e6d24384551"}).to_string()).unwrap();
    fs::set_permissions(&sidecar, fs::Permissions::from_mode(0o600)).unwrap();
    let script = dir.path().join("claude-sidecar.py");
    claude_fixture(&script,"assert '--resume' in args", "if frame['type']=='user': result()");
    let slug:String=main.to_string_lossy().chars().map(|c|if c.is_ascii_alphanumeric(){c}else{'-'}).collect();
    let store=doxa_transcript::TranscriptStore::new(&runtime.join("native-projects"),&slug,CLAUDE_SESSION).unwrap();
    store.try_append(json!({"type":"user","message":{"role":"user","content":"saved turn"}}),"claude",|s|Ok(s.to_owned())).unwrap();
    store.try_write_thread(json!({"thread_id":CLAUDE_SESSION,"engine":"claude","cwd":checkout,"lore_enabled":true,"spawn_depth":0,"parent_session_id":null,"turn_incomplete":false,"model":"opus","effort":"high"}).as_object().unwrap().clone(),|s|Ok(s.to_owned())).unwrap();
    let mut child = daemon_command()
        .args(["--runtime-dir", runtime.to_str().unwrap(), "--cwd", checkout.to_str().unwrap(),
            "--session-id", "0b256c09-8d74-4865-9be0-4e6d24384551", "--engine", "claude",
            "--claude-bin", script.to_str().unwrap(),
            "--resume", "true", "--linger", "10"])
        .env("DOXA_HOME", &home).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap();
    let registry = runtime.join("registry/0b256c09-8d74-4865-9be0-4e6d24384551.json");
    wait_until(|| registry.exists() || child.try_wait().unwrap().is_some());
    if !registry.exists() {
        let output = child.wait_with_output().unwrap();
        panic!("resume failed: {}", String::from_utf8_lossy(&output.stderr));
    }
    let row: Value = serde_json::from_slice(&fs::read(&registry).unwrap()).unwrap();
    assert_eq!(row["cwd"], checkout.to_str().unwrap());
    assert_eq!(fs::read_to_string(checkout.join("README")).unwrap(), "seed\n");
    unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM); }
    wait_until(|| child.try_wait().unwrap().is_some());
    assert!(checkout.exists(), "recovered checkout must survive daemon exit");
    assert!(sidecar.exists());
}

#[test]
fn linger_resets_when_a_client_reattaches() {
    let dir = tempfile::tempdir().unwrap();
    // Leave enough room for a loaded CI runner to schedule the reconnect.
    let mut process = Process::start(dir.path(), "1.0");
    let (mut first, mut socket) = process.connect();
    receive(&mut first);
    send(&mut socket, json!({"type":"attach","cursor":null}));
    wait_until(|| process.entry()["clients"] == 1);
    drop(first);
    drop(socket);
    wait_until(|| process.entry()["clients"] == 0);
    thread::sleep(Duration::from_millis(100));
    let (mut second, mut socket) = process.connect();
    receive(&mut second);
    send(&mut socket, json!({"type":"attach","cursor":null}));
    wait_until(|| process.entry()["clients"] == 1);
    thread::sleep(Duration::from_millis(1200));
    assert!(!process.exited(), "attached client must cancel linger");
    drop(second);
    drop(socket);
    wait_until(|| process.exited());
    assert!(!process.registry.exists());
}

#[test]
fn sigterm_removes_only_owned_resources() {
    let dir = tempfile::tempdir().unwrap();
    let mut process = Process::start(dir.path(), "10");
    unsafe {
        libc::kill(process.child.id() as libc::pid_t, libc::SIGTERM);
    }
    wait_until(|| process.exited());
    assert!(!process.registry.exists());
    assert!(!process.socket.exists());
}

#[test]
fn stop_during_rearmed_linger_exits_once() {
    let dir = tempfile::tempdir().unwrap();
    let mut process = Process::start(dir.path(), "1.0");
    let (mut first, mut socket) = process.connect();
    receive(&mut first);
    send(&mut socket, json!({"type":"attach","cursor":null}));
    wait_until(|| process.entry()["clients"] == 1);
    drop(first);
    drop(socket);
    wait_until(|| process.entry()["clients"] == 0);
    thread::sleep(Duration::from_millis(200));
    let (mut second, mut socket) = process.connect();
    receive(&mut second);
    send(&mut socket, json!({"type":"attach","cursor":null}));
    wait_until(|| process.entry()["clients"] == 1);
    send(
        &mut socket,
        json!({"type":"call","id":9,"method":"stop","params":{}}),
    );
    assert_eq!(receive(&mut second)["id"], 9);
    wait_until(|| process.exited());
    assert!(!process.registry.exists());
    assert!(!process.socket.exists());
}

#[test]
fn rejects_traversal_and_existing_registry() {
    let dir = tempfile::tempdir().unwrap();
    let output = daemon_command()
        .args([
            "--runtime-dir",
            dir.path().to_str().unwrap(),
            "--session-id",
            "../bad",
        ])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(!dir.path().join("bad.json").exists());
    let mut process = Process::start(dir.path(), "10");
    let output = daemon_command()
        .args([
            "--runtime-dir",
            dir.path().to_str().unwrap(),
            "--session-id",
            "fixture-session",
        ])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(process.registry.exists());
    unsafe {
        libc::kill(process.child.id() as libc::pid_t, libc::SIGTERM);
    }
    wait_until(|| process.exited());
}

#[test]
fn rejects_inbound_turn_starting_without_lore_before_binding() {
    let dir = tempfile::tempdir().unwrap();
    let output = daemon_command()
        .args(["--runtime-dir", dir.path().to_str().unwrap(), "--session-id", "fleet-slot"])
        .env("DOXA_PEER_INBOUND_TURNS", "yes")
        .output().unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("inbound peer turns require an engine with LORE scrub"));
    assert!(!dir.path().join("registry/fleet-slot.json").exists());
}

#[test]
fn rejects_invalid_ceiling_before_binding() {
    let dir = tempfile::tempdir().unwrap();
    for value in ["NaN", "-2", "not-a-number"] {
        let output = daemon_command()
            .args(["--runtime-dir", dir.path().to_str().unwrap(), "--session-id", "fleet-slot"])
            .env("DOXA_SESSION_BUDGET_USD", value)
            .output().unwrap();
        assert!(!output.status.success(), "{value}");
        assert!(!dir.path().join("registry/fleet-slot.json").exists());
    }
}

#[test]
fn rejects_budgeted_codex_without_selected_price_basis() {
    let dir = tempfile::tempdir().unwrap();
    let codex = dir.path().join("codex-fixture");
    executable(&codex, "#!/bin/sh\nexit 0\n");
    for (model, expected) in [(None, "budgeted Codex session requires a priced model"),
        (Some("gpt-reserve"), "no complete native budget rate bound for selected Codex model"),
        (Some("gpt-5.6-sol"), "no complete native budget rate bound for selected Codex model"),
        (Some("gpt-5.5"), "no complete native budget rate bound for selected Codex model")] {
        let mut command = daemon_command();
        command.args(["--runtime-dir", dir.path().to_str().unwrap(), "--session-id", "fleet-slot",
            "--engine", "codex", "--codex-bin", codex.to_str().unwrap(),
            ])
            .env("DOXA_HOME", dir.path().join("home"))
            .env("DOXA_SESSION_BUDGET_USD", "1.0");
        if let Some(model) = model { command.args(["--model", model]); }
        let output = command.output().unwrap();
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains(expected));
        assert!(!dir.path().join("registry/fleet-slot.json").exists());
    }
}

#[test]
fn rejects_unpriced_vendor_budget_before_binding() {
    let dir = tempfile::tempdir().unwrap();
    let output = daemon_command()
        .args(["--runtime-dir", dir.path().to_str().unwrap(), "--session-id", "fleet-slot",
            "--engine", "glm", "--model", "glm-5-turbo", ])
        .env("DOXA_SESSION_BUDGET_USD", "1.0")
        .output().unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("no native budget price for glm:glm-5-turbo"));
    assert!(!dir.path().join("registry/fleet-slot.json").exists());
}

#[test]
#[cfg(target_os = "linux")]
fn codex_host_resumes_and_scrubs_provider_events() {
    let dir = tempfile::tempdir().unwrap();
    let codex = dir.path().join("codex-fixture");
    let python = Path::new("python3");
    let args = dir.path().join("argv.txt");
    let prompt = dir.path().join("prompt.txt");
    executable(
        &codex,
        &format!(
            r#"#!/bin/sh
printf '%s\n' "$@" >> '{}'
echo END >> '{}'
cat >> '{}'
echo '{{"type":"thread.started","thread_id":"thread-1"}}'
echo '{{"type":"item.completed","item":{{"type":"agent_message","text":"sk-ownedCanonicalFixtureSecret1234567890 answer"}}}}'
"#,
            args.display(),
            args.display(),
            prompt.display()
        ),
    );
    let mut process = Process::start_codex(dir.path(), &codex, &python);
    assert_eq!(process.entry()["engine"], "codex");
    let (mut reader, mut socket) = process.connect();
    assert_eq!(receive(&mut reader)["engine"], "codex");
    send(&mut socket, json!({"type":"attach","cursor":null}));
    for (id, text) in [(1, "sk-ownedCanonicalFixtureSecret1234567890 first prompt"), (2, "second prompt")] {
        send(&mut socket, json!({"type":"prompt","id":id,"text":text}));
        assert_eq!(receive(&mut reader)["ok"], true);
        let mut kinds = Vec::new();
        loop {
            let frame = receive(&mut reader);
            assert!(!frame.to_string().contains("sk-ownedCanonicalFixtureSecret1234567890"));
            let event = &frame["event"];
            if event["type"] != "prompt_dequeued" {
                kinds.push(event["type"].as_str().unwrap().to_owned());
            }
            if event["type"] == "turn_started" {
                assert_eq!(
                    event["data"]["prompt"],
                    text.replace("sk-ownedCanonicalFixtureSecret1234567890", "[REDACTED:api-key]")
                );
            }
            if event["type"] == "text_delta" {
                assert_eq!(event["data"]["text"], "[REDACTED:api-key] answer");
            }
            if event["type"] == "turn_done" {
                assert_eq!(event["data"]["is_error"], false);
                break;
            }
        }
        assert_eq!(kinds, ["turn_started", "text_delta", "turn_done"]);
    }
    let argv = fs::read_to_string(args).unwrap();
    assert!(argv.contains("exec\nresume\nthread-1\n"));
    let rpcs = codex_fixture_rpcs(&codex);
    assert_eq!(rpcs.iter().filter(|row|row["method"]=="thread/start").count(),1);
    assert_eq!(rpcs.iter().filter(|row|row["method"]=="turn/start").count(),2);
    assert!(!rpcs.iter().any(|row|row["method"]=="thread/resume"));
    let provider_stdin=fs::read_to_string(prompt).unwrap();
    assert!(provider_stdin.starts_with("[DOXA MEMORY -- not typed by the user]"));
    assert!(provider_stdin.ends_with("[END OF MEMORY]\n\nsk-ownedCanonicalFixtureSecret1234567890 first promptsecond prompt"));
    assert_eq!(provider_stdin.matches("[DOXA MEMORY -- not typed by the user]").count(),1);
    send(
        &mut socket,
        json!({"type":"call","id":3,"method":"stop","params":{}}),
    );
    assert_eq!(receive(&mut reader)["ok"], true);
    wait_until(|| process.exited());
}

#[test]
#[cfg(target_os = "linux")]
fn codex_host_indexes_completed_turn_and_finalized_transcript() {
    let dir=tempfile::tempdir().unwrap();let codex=dir.path().join("codex-fixture");
    let python=Path::new("python3");
    executable(&codex,"#!/bin/sh\ncat >/dev/null\necho '{\"type\":\"thread.started\",\"thread_id\":\"thread-1\"}'\necho '{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"answer\"}}'\n");
    native_memory_fixture(dir.path(),"- poisoned optional context\n");
    let source=dir.path().join("native-lore/USER.md");fs::remove_file(&source).unwrap();
    let target=dir.path().join("unused-context-target");
    fs::write(&target,"- owned context must never be followed\n").unwrap();
    std::os::unix::fs::symlink(&target,&source).unwrap();
    let mut lock=NativeWriterLock::acquire(dir.path());
    let mut process=Process::start_codex(dir.path(),&codex,python);
    let (mut reader,mut socket)=process.connect();receive(&mut reader);
    send(&mut socket,json!({"type":"attach","cursor":null}));
    send(&mut socket,json!({"type":"prompt","id":1,"text":"hello"}));assert_eq!(receive(&mut reader)["ok"],true);
    loop {let frame=receive(&mut reader);if frame["event"]["type"]=="turn_done" {assert_eq!(frame["event"]["data"]["is_error"],false);break;}}
    send(&mut socket,json!({"type":"call","id":3,"method":"status","params":{}}));
    assert_eq!(receive(&mut reader)["status"]["running"],false);
    assert!(matches!(native_db_rows_maybe_busy(dir.path()),None|Some(0)),
        "held native writer must block indexing, not turn completion");
    lock.release();wait_until(||native_db_rows_maybe_busy(dir.path())==Some(2));
    send(&mut socket,json!({"type":"call","id":2,"method":"stop","params":{}}));assert_eq!(receive(&mut reader)["ok"],true);wait_until(||process.exited());
    assert_eq!(native_db_rows(dir.path()),2,"finalization must not duplicate native indexed messages");
}

#[test]
#[cfg(target_os = "linux")]
fn blocked_codex_index_does_not_delay_scrubbing_or_disable_later_turns() {
    let dir=tempfile::tempdir().unwrap();let codex=dir.path().join("codex-fixture");
    executable(&codex,"#!/bin/sh\ncat >/dev/null\necho '{\"type\":\"thread.started\",\"thread_id\":\"thread-1\"}'\necho '{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"sk-ownedCanonicalFixtureSecret1234567890 answer\"}}'\n");
    native_memory_fixture(dir.path(),"- poisoned optional context\n");
    let source=dir.path().join("native-lore/USER.md");fs::remove_file(&source).unwrap();
    let target=dir.path().join("unused-context-target");
    fs::write(&target,"- owned context must never be followed\n").unwrap();
    std::os::unix::fs::symlink(&target,&source).unwrap();
    let mut lock=NativeWriterLock::acquire(dir.path());
    let mut process=Process::start_codex(dir.path(),&codex,Path::new("python3"));
    let (mut reader,mut socket)=process.connect();receive(&mut reader);send(&mut socket,json!({"type":"attach","cursor":null}));
    let mut turn=|id| {
        let preparation=Instant::now();send(&mut socket,json!({"type":"prompt","id":id,"text":"sk-ownedCanonicalFixtureSecret1234567890 hello"}));assert_eq!(receive(&mut reader)["ok"],true);
        // Protected startup attests the full carrier before provider input.
        // Keep the two-second indexing/scrubbing gate after actual submission.
        while !fs::read_to_string(codex.with_extension("rpc")).unwrap_or_default().lines()
            .filter_map(|line|serde_json::from_str::<Value>(line).ok())
            .any(|row|row["method"]=="turn/start") {
            assert!(preparation.elapsed()<CODEX_PREPARATION_TIMEOUT);
            thread::sleep(Duration::from_millis(10));
        }
        let start=Instant::now();
        loop {let frame=receive(&mut reader);assert!(!frame.to_string().contains("sk-ownedCanonicalFixtureSecret1234567890"));if frame["event"]["type"]=="turn_done" {assert_eq!(frame["event"]["data"]["is_error"],false,"{frame}");break;}}
        assert!(start.elapsed()<Duration::from_secs(2),"optional native indexing delayed mandatory scrub");
    };
    turn(1);turn(2);assert!(matches!(native_db_rows_maybe_busy(dir.path()),None|Some(0)));
    // The native SQLite busy deadline must expire while the provider/scrub
    // paths remain available; there is no Python child to kill anymore.
    thread::sleep(Duration::from_secs(6));turn(3);drop(turn);
    lock.release();wait_until(||native_db_rows_maybe_busy(dir.path())==Some(6));
    let transcript=fs::read_to_string(native_transcript(dir.path(),"codex-session.jsonl")).unwrap();
    assert!(!transcript.contains("sk-ownedCanonicalFixtureSecret1234567890"));assert_eq!(native_role_count(&native_transcript(dir.path(),"codex-session.jsonl"),"user"),3);
    send(&mut socket,json!({"type":"call","id":4,"method":"stop","params":{}}));assert_eq!(receive(&mut reader)["ok"],true);wait_until(||process.exited());
}

#[test]
#[cfg(target_os = "linux")]
fn codex_memory_reaches_only_first_provider_stdin_and_not_transcript() {
    let dir = tempfile::tempdir().unwrap();
    let codex = dir.path().join("codex-fixture");
    let python = Path::new("python3");
    let first = dir.path().join("first-prompt.txt");
    let resumed = dir.path().join("resumed-prompts.txt");
    native_memory_fixture(dir.path(), "- durable memory\n");
    executable(
        &codex,
        &format!(
            r#"#!/bin/sh
if [ "$2" = resume ]; then
  cat >> '{}'
  printf '\nEND\n' >> '{}'
else
  cat > '{}'
fi
echo '{{"type":"thread.started","thread_id":"thread-1"}}'
echo '{{"type":"item.completed","item":{{"type":"agent_message","text":"answer"}}}}'
"#,
            resumed.display(),
            resumed.display(),
            first.display()
        ),
    );
    let mut process = Process::start_codex(dir.path(), &codex, &python);
    let (mut reader, mut socket) = process.connect();
    receive(&mut reader);
    send(&mut socket, json!({"type":"attach","cursor":null}));
    for (id, prompt) in [(1, "sk-ownedCanonicalFixtureSecret1234567890 first"), (2, "second")] {
        send(&mut socket, json!({"type":"prompt","id":id,"text":prompt}));
        assert_eq!(receive(&mut reader)["ok"], true);
        loop {
            let frame = receive(&mut reader);
            assert!(!frame.to_string().contains("sk-ownedCanonicalFixtureSecret1234567890"));
            if frame["event"]["type"] == "turn_started" {
                assert_eq!(
                    frame["event"]["data"]["prompt"],
                    prompt.replace("sk-ownedCanonicalFixtureSecret1234567890", "[REDACTED:api-key]")
                );
            }
            if frame["event"]["type"] == "turn_done" {
                break;
            }
        }
    }
    send(
        &mut socket,
        json!({"type":"call","id":4,"method":"stop","params":{}}),
    );
    assert_eq!(receive(&mut reader)["ok"], true);
    wait_until(|| process.exited());
    // Reopen the same DOXA session: the recorded provider thread must resume.
    let mut process = Process::start_codex(dir.path(), &codex, &python);
    let (mut reader, mut socket) = process.connect();
    receive(&mut reader);
    send(&mut socket, json!({"type":"attach","cursor":null}));
    send(&mut socket, json!({"type":"prompt","id":3,"text":"third"}));
    assert_eq!(receive(&mut reader)["ok"], true);
    loop {
        if receive(&mut reader)["event"]["type"] == "turn_done" {
            break;
        }
    }
    send(
        &mut socket,
        json!({"type":"call","id":4,"method":"stop","params":{}}),
    );
    assert_eq!(receive(&mut reader)["ok"], true);
    wait_until(|| process.exited());

    let first_text = fs::read_to_string(first).unwrap();
    assert!(first_text.starts_with("[DOXA MEMORY -- not typed by the user]"));
    assert!(first_text.contains("durable memory"));
    assert!(first_text
        .ends_with("[END OF MEMORY]\n\nsk-ownedCanonicalFixtureSecret1234567890 first"));
    assert_eq!(
        fs::read_to_string(resumed).unwrap(),
        "second\nEND\nthird\nEND\n"
    );
    let transcript = fs::read_to_string(native_transcript(dir.path(), "codex-session.jsonl")).unwrap();
    assert!(!transcript.contains("DOXA MEMORY"));
    assert!(!transcript.contains("durable memory"));
    assert!(!transcript.contains("sk-ownedCanonicalFixtureSecret1234567890"));
    assert!(transcript.contains("[REDACTED:api-key] first"));
}

#[test]
#[cfg(target_os = "linux")]
fn unavailable_lore_snapshot_does_not_block_a_scrubbable_codex_turn() {
    let dir = tempfile::tempdir().unwrap();
    let codex = dir.path().join("codex-fixture");
    let python = Path::new("python3");
    let captured = dir.path().join("stdin.txt");
    native_memory_fixture(dir.path(), "- unused memory\n");
    let source=dir.path().join("native-lore/USER.md");fs::remove_file(&source).unwrap();
    let target=dir.path().join("outside-memory");
    fs::write(&target,"- outside memory must never be followed\n").unwrap();
    std::os::unix::fs::symlink(&target,&source).unwrap();
    executable(
        &codex,
        &format!(
            "#!/bin/sh\ncat > '{}'\necho '{{\"type\":\"thread.started\",\"thread_id\":\"thread-1\"}}'\n",
            captured.display()
        ),
    );
    let mut process = Process::start_codex(dir.path(), &codex, &python);
    let (mut reader, mut socket) = process.connect();
    receive(&mut reader);
    send(&mut socket, json!({"type":"attach","cursor":null}));
    send(
        &mut socket,
        json!({"type":"prompt","id":1,"text":"sk-ownedCanonicalFixtureSecret1234567890 prompt"}),
    );
    assert_eq!(receive(&mut reader)["ok"], true);
    loop {
        let event = receive(&mut reader);
        assert!(!event.to_string().contains("sk-ownedCanonicalFixtureSecret1234567890"));
        if event["event"]["type"] == "turn_done" {
            assert_eq!(event["event"]["data"]["is_error"], false);
            break;
        }
    }
    assert_eq!(
        fs::read_to_string(captured).unwrap(),
        "sk-ownedCanonicalFixtureSecret1234567890 prompt"
    );
    send(
        &mut socket,
        json!({"type":"call","id":2,"method":"stop","params":{}}),
    );
    assert_eq!(receive(&mut reader)["ok"], true);
    wait_until(|| process.exited());
}

#[test]
#[cfg(target_os = "linux")]
fn codex_transcript_and_thread_survive_daemon_restart() {
    let dir = tempfile::tempdir().unwrap();
    let codex = dir.path().join("codex-fixture");
    let python = Path::new("python3");
    let args = dir.path().join("argv.txt");
    executable(
        &codex,
        &format!(
            r#"#!/bin/sh
printf '%s\n' "$@" >> '{}'
cat >/dev/null
echo '{{"type":"thread.started","thread_id":"thread-1"}}'
echo '{{"type":"item.completed","item":{{"type":"agent_message","text":"sk-ownedCanonicalFixtureSecret1234567890 answer"}}}}'
"#,
            args.display()
        ),
    );
    for index in 0..2 {
        let mut process = Process::start_codex(dir.path(), &codex, &python);
        let (mut reader, mut socket) = process.connect();
        let hello = receive(&mut reader);
        assert_eq!(hello["doxa"], env!("CARGO_PKG_VERSION"));
        if index == 1 {
            assert_eq!(
                hello["transcript_path"],
                native_transcript(dir.path(), "codex-session.jsonl")
                    .to_str()
                    .unwrap()
            );
            assert!(hello["transcript_bytes"].as_u64().unwrap() > 0);
        }
        send(&mut socket, json!({"type":"attach","cursor":null}));
        send(
            &mut socket,
            json!({"type":"prompt","id":1,"text":format!("sk-ownedCanonicalFixtureSecret1234567890 prompt {index}")}),
        );
        assert_eq!(receive(&mut reader)["ok"], true);
        loop {
            if receive(&mut reader)["event"]["type"] == "turn_done" {
                break;
            }
        }
        send(
            &mut socket,
            json!({"type":"call","id":2,"method":"stop","params":{}}),
        );
        assert_eq!(receive(&mut reader)["ok"], true);
        wait_until(|| process.exited());
    }
    let records: Vec<Value> = fs::read_to_string(native_transcript(dir.path(), "codex-session.jsonl"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(records.len(), 4);
    assert_eq!(records[0]["type"], "user");
    assert_eq!(records[0]["message"]["content"], "[REDACTED:api-key] prompt 0");
    assert_eq!(records[1]["type"], "assistant");
    assert_eq!(
        records[1]["message"]["content"][0]["text"],
        "[REDACTED:api-key] answer"
    );
    assert!(records.iter().all(
        |record| record["engine"] == "codex" && !record.to_string().contains("sk-ownedCanonicalFixtureSecret1234567890")
    ));
    let thread: Value = serde_json::from_slice(
        &fs::read(native_transcript(dir.path(), "codex-session.codex.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(thread["thread_id"], "thread-1");
    assert_eq!(thread["session_id"], "codex-session");
    assert_eq!(thread["turn_incomplete"], false);
    assert_eq!(thread["transcript_bytes"].as_u64(), Some(
        fs::metadata(native_transcript(dir.path(), "codex-session.jsonl")).unwrap().len()));
    assert!(fs::read_to_string(args)
        .unwrap()
        .contains("exec\nresume\nthread-1\n"));
    let rpcs = codex_fixture_rpcs(&codex);
    let resumed = rpcs.iter().find(|row|row["method"]=="thread/resume").unwrap();
    assert_eq!(resumed["params"]["threadId"], "thread-1");
    assert_eq!(rpcs.iter().filter(|row|row["method"]=="thread/start").count(),1);
}

#[test]
#[cfg(target_os = "linux")]
fn codex_clean_checkpoint_failure_overrides_success_and_preserves_dirty_resume_guard() {
    let dir = tempfile::tempdir().unwrap();
    let codex = dir.path().join("codex-fixture");
    let python = Path::new("python3");
    let ready=dir.path().join("checkpoint-ready");let release=dir.path().join("checkpoint-release");
    executable(&codex,&format!("#!/bin/sh\ncat >/dev/null\necho '{{\"type\":\"thread.started\",\"thread_id\":\"thread-1\"}}'\ntouch '{}'\nattempt=0\nwhile [ ! -e '{}' ]; do attempt=$((attempt+1)); [ $attempt -le 1000 ] || exit 1; sleep .01; done\n",ready.display(),release.display()));
    let mut process = Process::start_codex(dir.path(), &codex, &python);
    let (mut reader, mut socket) = process.connect();
    receive(&mut reader);
    send(&mut socket, json!({"type":"attach","cursor":null}));
    send(&mut socket, json!({"type":"prompt","id":1,"text":"owned prompt"}));
    assert_eq!(receive(&mut reader)["ok"], true);
    let transcript=native_transcript(dir.path(),"codex-session.jsonl");
    // The host buffers assistant output until EOF. A successful empty answer
    // isolates the clean checkpoint from the separately tested append failure.
    let thread_path=native_transcript(dir.path(),"codex-session.codex.json");
    wait_for_codex_turn_submission(&mut process, &codex, 1);
    wait_until(||ready.exists()&&native_role_count(&transcript,"user")==1
        &&fs::read(&thread_path).ok().and_then(|bytes|serde_json::from_slice::<Value>(&bytes).ok())
            .is_some_and(|state|state["turn_incomplete"]==true));
    fs::rename(&transcript,dir.path().join("saved-complete.jsonl")).unwrap();
    fs::write(dir.path().join("checkpoint-fault"),"owned checkpoint fault").unwrap();fs::write(&release,"").unwrap();
    loop {
        let frame = receive(&mut reader);
        if frame["event"]["type"] == "turn_done" {
            assert_eq!(frame["event"]["data"]["is_error"], true);
            assert!(frame["event"]["data"]["error"].as_str().unwrap().contains("persistence failed"));
            break;
        }
    }
    assert!(dir.path().join("checkpoint-fault").exists());
    let thread: Value = serde_json::from_slice(&fs::read(
        native_transcript(dir.path(), "codex-session.codex.json")).unwrap()).unwrap();
    assert_eq!(thread["turn_incomplete"], true);
    assert!(thread.get("transcript_bytes").is_none());
    // Even after the complete content reappears, the failed checkpoint must
    // not become a clean/resumable turn or permit another provider execution.
    fs::rename(dir.path().join("saved-complete.jsonl"),
               native_transcript(dir.path(), "codex-session.jsonl")).unwrap();
    send(&mut socket, json!({"type":"call","id":2,"method":"stop","params":{}}));
    assert_eq!(receive(&mut reader)["ok"], true);
    wait_until(|| process.exited());
    let restart = daemon_command()
        .args(["--runtime-dir", dir.path().to_str().unwrap(), "--cwd", dir.path().to_str().unwrap(),
            "--session-id", "codex-session", "--engine", "codex", "--codex-bin", codex.to_str().unwrap(),
            "--resume", "true"])
        .env("DOXA_HOME", dir.path().join("home")).output().unwrap();
    assert!(!restart.status.success());
    assert!(String::from_utf8_lossy(&restart.stderr).contains("transcript is incomplete"));
}

/// With memory off there is nothing to review and Codex compacts. With memory on a review that fails
/// still prevents it, but the turn has a known end and the session goes on.
#[test]
#[cfg(target_os = "linux")]
fn automatic_codex_compaction_never_ends_the_session() {
    for memory in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        fs::create_dir(&home).unwrap();
        for private in [dir.path(), home.as_path()] { fs::set_permissions(private, fs::Permissions::from_mode(0o700)).unwrap(); }
        if !memory { fs::write(home.join("config.toml"), "lore = '0'\n").unwrap(); }
        fs::write(dir.path().join("compaction-mode"), "hook").unwrap();
        let codex = dir.path().join("codex-compaction-fixture");
        executable(&codex, &supported_codex_fixture(include_str!("fixtures/codex_compaction_failure.py")));
        // The reviewer of this helper always fails.
        let mut process = Process::start_codex_appserver_with_review(dir.path(), &codex, false, true);
        let (mut reader, mut socket) = process.connect();
        assert_eq!(receive(&mut reader)["lore_enabled"], memory);
        send(&mut socket, json!({"type":"attach","cursor":null}));
        let mut reviews = 0;
        for (id, fails) in [(1, false), (2, memory), (3, false)] {
            send(&mut socket, json!({"type":"prompt","id":id,"text":"next step"}));
            let done = loop {
                let event = receive(&mut reader)["event"].clone();
                if event["type"] == "lore_review_completed" { reviews += 1; }
                if event["type"] == "turn_done" { break event["data"].clone(); }
            };
            assert_eq!(done["is_error"], fails, "memory {memory}, turn {id}: {done}");
            assert!(done.get("resume_blocked").is_none(), "{done}");
            if fails { assert!(done["error"].as_str().unwrap().contains("LORE review"), "{done}"); }
        }
        assert_eq!(reviews, 0, "no review took place");
        let saved: Value = serde_json::from_slice(&fs::read(native_transcript(dir.path(), "codex-session.codex.json")).unwrap()).unwrap();
        assert_eq!(saved["turn_incomplete"], false);
        send(&mut socket, json!({"type":"call","id":4,"method":"stop","params":{}}));
        wait_until(|| process.exited());
    }
}

/// With memory off, LORE keeps nothing of the session and has nothing to review before Claude compacts.
#[test]
fn claude_compacts_with_memory_off() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    fs::create_dir(&home).unwrap();
    for private in [dir.path(), home.as_path()] { fs::set_permissions(private, fs::Permissions::from_mode(0o700)).unwrap(); }
    fs::write(home.join("config.toml"), "lore = '0'\n").unwrap();
    let script = dir.path().join("claude-compact.py");
    claude_fixture(&script, "", r#"if frame['type']=='user':
  root.joinpath('prompt').write_text(frame['message']['content'])
  emit({'type':'control_request','request_id':'compact','request':{'subtype':'hook_callback','callback_id':'doxa_pre_compact','input':{}}})
 elif frame['type']=='control_response' and frame['response']['request_id']=='compact':
  delta('hook '+json.dumps(frame['response']['response'])+' ');result()
"#);
    let mut process = Process::start_claude(dir.path(), &script);
    let (mut reader, mut socket) = process.connect();
    assert_eq!(receive(&mut reader)["lore_enabled"], false);
    send(&mut socket, json!({"type":"attach","cursor":null}));
    for (id, text) in [(1, "a long session"), (2, "/compact")] {
        send(&mut socket, json!({"type":"prompt","id":id,"text":text}));
        assert_eq!(claude_receive_until(&mut reader, |f| f["event"]["type"] == "text_delta")["event"]["data"]["text"], "hook {} ", "{text}");
        assert_eq!(claude_receive_until(&mut reader, |f| f["event"]["type"] == "turn_done")["event"]["data"]["is_error"], false, "{text}");
        assert_eq!(fs::read_to_string(dir.path().join("prompt")).unwrap(), text);
    }
    send(&mut socket, json!({"type":"call","id":3,"method":"stop","params":{}}));
    wait_until(|| process.exited());
}

#[test]
#[cfg(target_os = "linux")]
fn codex_unsettled_compaction_preserves_first_cause_and_refuses_replay() {
    for (mode, category) in [
        ("failed", "compaction_review_failed"),
        ("unreviewed", "compaction_review_unobserved"),
        ("blocked", "automatic_compaction_blocked_unsettled"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let codex = dir.path().join("codex-compaction-fixture");
        fs::write(dir.path().join("compaction-mode"), mode).unwrap();
        executable(&codex, &supported_codex_fixture(include_str!("fixtures/codex_compaction_failure.py")));
        let mut process = Process::start_codex_appserver_with_review(dir.path(), &codex, false, true);
        let (mut reader, mut socket) = process.connect();
        reader.get_ref().set_read_timeout(Some(CODEX_PREPARATION_TIMEOUT)).unwrap();
        receive(&mut reader);
        send(&mut socket, json!({"type":"attach","cursor":null}));
        send(&mut socket, json!({"type":"prompt","id":1,"text":"initial clean turn"}));
        let clean = claude_receive_until(&mut reader, |f| f["event"]["type"] == "turn_done");
        assert_eq!(clean["event"]["data"]["is_error"], false, "{mode}: {clean}");
        let thread_path = native_transcript(dir.path(), "codex-session.codex.json");
        let before: Value = serde_json::from_slice(&fs::read(&thread_path).unwrap()).unwrap();
        assert_eq!(before["turn_incomplete"], false);
        assert!(before["transcript_bytes"].as_u64().is_some());
        send(&mut socket, json!({"type":"prompt","id":2,"text":"turn reaching automatic compaction"}));
        let failure = claude_receive_until(&mut reader, |f| f["event"]["type"] == "turn_done");
        let data = &failure["event"]["data"];
        assert_eq!(data["is_error"], true, "{mode}: {failure}");
        assert_eq!(data["failure_category"], category, "{mode}: {failure}");
        assert_eq!(data["resume_blocked"], true);
        assert_ne!(data["usage_complete"], true, "unsettled usage cannot become complete");
        assert!(data["cost_usd"].is_null());
        let saved: Value = serde_json::from_slice(&fs::read(&thread_path).unwrap()).unwrap();
        assert_eq!(saved["turn_incomplete"], true);
        assert_eq!(saved["continuation_failure"], category);
        assert!(saved.get("transcript_bytes").is_none());
        // A later prompt must not turn this into a generic I/O diagnosis,
        // start another provider, append another user row or clear the guard.
        let transcript = native_transcript(dir.path(), "codex-session.jsonl");
        let transcript_before = fs::read(&transcript).unwrap();
        send(&mut socket, json!({"type":"prompt","id":3,"text":"followup withheld"}));
        let again = claude_receive_until(&mut reader, |f| f["event"]["type"] == "turn_done");
        assert_eq!(&again["event"]["data"], data);
        assert_eq!(fs::read(&transcript).unwrap(), transcript_before);
        send(&mut socket, json!({"type":"call","id":4,"method":"stop","params":{}}));
        assert_eq!(claude_receive_until(&mut reader, |f| f["type"] == "reply" && f["id"] == 4)["ok"], true);
        wait_until(|| process.exited());
        let requests_before = fs::read(dir.path().join("requests.jsonl")).unwrap();
        assert_eq!(String::from_utf8_lossy(&requests_before).lines().filter(|line|
            serde_json::from_str::<Value>(line).unwrap()["method"] == "turn/start").count(), 2);
        let restart = daemon_command().args([
            "--runtime-dir", dir.path().to_str().unwrap(), "--cwd", dir.path().to_str().unwrap(),
            "--session-id", "codex-session", "--engine", "codex", "--codex-bin", codex.to_str().unwrap(),
            "--resume", "true",
        ]).env("DOXA_HOME", dir.path().join("home")).env("LORE_DISABLE_REVIEW", "0")
            .output().unwrap();
        assert!(!restart.status.success());
        let error = String::from_utf8_lossy(&restart.stderr);
        assert!(error.contains("transcript is incomplete"), "{mode}: {error}");
        let expected = doxa_transcript::CodexContinuationFailure::from_key(category).unwrap();
        assert!(error.contains(expected.message()), "{mode}: {error}");
        assert_eq!(fs::read(dir.path().join("requests.jsonl")).unwrap(), requests_before,
            "restart must refuse before any provider execution");
    }
}

#[test]
fn codex_resume_refuses_changed_clean_checkpoint_before_provider_execution() {
    let dir = tempfile::tempdir().unwrap();
    let codex = dir.path().join("codex-fixture");
    let marker = dir.path().join("unexpected-provider-start");
    executable(&codex, &format!("#!/bin/sh\ntouch '{}'\n", marker.display()));
    let project = native_transcript_dir(dir.path());
    fs::create_dir_all(&project).unwrap();
    let transcript = project.join("codex-session.jsonl");
    let original = b"{\"type\":\"user\"}\n{\"type\":\"assistant\"}\n";
    fs::write(&transcript, original).unwrap();
    fs::write(project.join("codex-session.codex.json"), json!({
        "thread_id":"thread-1","session_id":"codex-session","cwd":dir.path(),
        "model":null,"turn_incomplete":false,"transcript_bytes":original.len()
    }).to_string()).unwrap();
    for changed in [original[..original.len()-1].to_vec(), [original.as_slice(), b"{}\n"].concat()] {
        fs::write(&transcript, changed).unwrap();
        let output = daemon_command()
            .args(["--runtime-dir", dir.path().to_str().unwrap(), "--cwd", dir.path().to_str().unwrap(),
                "--session-id", "codex-session", "--engine", "codex", "--codex-bin", codex.to_str().unwrap(),
                "--resume", "true"])
            .env("DOXA_HOME", dir.path().join("home")).output().unwrap();
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("durable checkpoint"));
        assert!(!marker.exists());
        assert!(!dir.path().join("registry/codex-session.json").exists());
    }
}

#[test]
fn codex_prompt_append_failure_withholds_provider_execution() {
    let dir = tempfile::tempdir().unwrap();
    let codex = dir.path().join("codex-fixture");
    let python = Path::new("python3");
    let invoked = dir.path().join("provider-invoked");
    executable(&codex, &format!("#!/bin/sh\ntouch '{}'\n", invoked.display()));
    let mut process = Process::start_codex(dir.path(), &codex, &python);
    let (mut reader, mut socket) = process.connect();
    receive(&mut reader);
    send(&mut socket, json!({"type":"attach","cursor":null}));
    let transcript = native_transcript(dir.path(), "codex-session.jsonl");
    std::os::unix::fs::symlink("/dev/full", &transcript).unwrap();
    send(&mut socket, json!({"type":"prompt","id":1,"text":"hello"}));
    assert_eq!(receive(&mut reader)["ok"], true);
    loop {
        let frame = receive(&mut reader);
        if frame["event"]["type"] == "turn_done" {
            let done = &frame["event"]["data"];
            assert_eq!(done["is_error"], true);
            if cfg!(target_os = "linux") {
                assert!(done["error"].as_str().unwrap().contains("prompt could not be persisted"), "{done}");
            } else {
                // Protected Codex is Linux only, so its start is refused before anything is saved.
                assert_eq!(done["usage_source"], "codex_not_sent", "{done}");
            }
            break;
        }
    }
    assert!(!invoked.exists());
    send(&mut socket, json!({"type":"prompt","id":2,"text":"again"}));
    assert_eq!(receive(&mut reader)["ok"], true);
    loop {
        let frame = receive(&mut reader);
        if frame["event"]["type"] == "turn_done" {
            assert_eq!(frame["event"]["data"]["is_error"], true);
            break;
        }
    }
    assert!(!invoked.exists());
    send(&mut socket, json!({"type":"call","id":3,"method":"stop","params":{}}));
    assert_eq!(receive(&mut reader)["ok"], true);
    wait_until(|| process.exited());
}

#[test]
#[cfg(target_os = "linux")]
fn codex_thread_write_failure_reports_turn_error_and_stops_session() {
    let dir = tempfile::tempdir().unwrap();
    let codex = dir.path().join("codex-fixture");
    let python = Path::new("python3");
    let invoked = dir.path().join("provider-invoked");
    executable(
        &codex,
        &format!(
            "#!/bin/sh\ntouch '{}'\ncat >/dev/null\necho '{{\"type\":\"thread.started\",\"thread_id\":\"thread-1\"}}'\necho '{{\"type\":\"item.completed\",\"item\":{{\"type\":\"agent_message\",\"text\":\"answer\"}}}}'\n",
            invoked.display()
        ),
    );
    let mut process = Process::start_codex(dir.path(), &codex, &python);
    let (mut reader, mut socket) = process.connect();
    receive(&mut reader);
    send(&mut socket, json!({"type":"attach","cursor":null}));
    fs::create_dir(native_transcript(dir.path(), "codex-session.codex.json")).unwrap();
    send(&mut socket, json!({"type":"prompt","id":1,"text":"hello"}));
    assert_eq!(receive(&mut reader)["ok"], true);
    loop {
        let frame = receive(&mut reader);
        if frame["event"]["type"] == "turn_done" {
            assert_eq!(frame["event"]["data"]["is_error"], true);
            assert!(frame["event"]["data"]["error"]
                .as_str()
                .unwrap()
                .contains("persistence failed"));
            break;
        }
    }
    // App-server reports its thread identity before turn submission, so the
    // same durable-write fault must now withhold the provider turn entirely.
    let rpcs = codex_fixture_rpcs(&codex);
    assert_eq!(rpcs.iter().filter(|row|row["method"]=="thread/start").count(),1);
    assert!(!rpcs.iter().any(|row|row["method"]=="turn/start"));
    assert!(!invoked.exists());
    send(&mut socket, json!({"type":"prompt","id":2,"text":"again"}));
    assert_eq!(receive(&mut reader)["ok"], true);
    loop {
        let frame = receive(&mut reader);
        if frame["event"]["type"] == "turn_done" {
            assert_eq!(frame["event"]["data"]["is_error"], true);
            break;
        }
    }
    send(&mut socket, json!({"type":"call","id":3,"method":"stop","params":{}}));
    assert_eq!(receive(&mut reader)["ok"], true);
    wait_until(|| process.exited());
    assert!(!codex_fixture_rpcs(&codex).iter().any(|row|row["method"]=="turn/start"));
}

#[test]
#[cfg(target_os = "linux")]
fn codex_assistant_append_failure_overrides_successful_provider_turn() {
    let dir = tempfile::tempdir().unwrap();
    let codex = dir.path().join("codex-fixture");
    let python = Path::new("python3");
    let ready = dir.path().join("provider-ready");
    let release = dir.path().join("provider-release");
    executable(
        &codex,
        &format!(
            "#!/bin/sh\ncat >/dev/null\necho '{{\"type\":\"thread.started\",\"thread_id\":\"thread-1\"}}'\ntouch '{}'\nwhile [ ! -e '{}' ]; do sleep 0.01; done\necho '{{\"type\":\"item.completed\",\"item\":{{\"type\":\"agent_message\",\"text\":\"answer\"}}}}'\n",
            ready.display(),
            release.display()
        ),
    );
    let mut process = Process::start_codex(dir.path(), &codex, &python);
    let (mut reader, mut socket) = process.connect();
    receive(&mut reader);
    send(&mut socket, json!({"type":"attach","cursor":null}));
    send(&mut socket, json!({"type":"prompt","id":1,"text":"hello"}));
    assert_eq!(receive(&mut reader)["ok"], true);
    wait_for_codex_turn_submission(&mut process, &codex, 1);
    wait_until(|| ready.exists());
    let transcript = native_transcript(dir.path(), "codex-session.jsonl");
    let saved = native_transcript(dir.path(), "saved-user.jsonl");
    fs::rename(&transcript, &saved).unwrap();
    std::os::unix::fs::symlink("/dev/full", &transcript).unwrap();
    fs::write(&release, "").unwrap();
    loop {
        let frame = receive(&mut reader);
        if frame["event"]["type"] == "turn_done" {
            assert_eq!(frame["event"]["data"]["is_error"], true);
            assert!(frame["event"]["data"]["error"]
                .as_str()
                .unwrap()
                .contains("persistence failed"));
            break;
        }
    }
    assert!(fs::read_to_string(saved).unwrap().contains("hello"));
    let thread: Value = serde_json::from_slice(
        &fs::read(native_transcript(dir.path(), "codex-session.codex.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(thread["thread_id"], "thread-1");
    assert_eq!(thread["turn_incomplete"], true);
    send(&mut socket, json!({"type":"call","id":2,"method":"stop","params":{}}));
    assert_eq!(receive(&mut reader)["ok"], true);
    wait_until(|| process.exited());
    let restart = daemon_command()
        .args([
            "--runtime-dir",
            dir.path().to_str().unwrap(),
            "--cwd",
            dir.path().to_str().unwrap(),
            "--session-id",
            "codex-session",
            "--engine",
            "codex",
            "--codex-bin",
            codex.to_str().unwrap(),
            ])
        .output()
        .unwrap();
    assert!(!restart.status.success());
}

#[test]
fn existing_transcript_without_thread_id_refuses_new_codex_thread() {
    let dir = tempfile::tempdir().unwrap();
    let codex = dir.path().join("codex-fixture");
    executable(&codex, "#!/bin/sh\necho started > should-not-start\n");
    fs::create_dir_all(native_transcript_dir(dir.path())).unwrap();
    fs::write(
        native_transcript(dir.path(), "codex-session.jsonl"),
        "{\"type\":\"user\",\"engine\":\"codex\"}\n",
    )
    .unwrap();
    let output = daemon_command()
        .args([
            "--runtime-dir",
            dir.path().to_str().unwrap(),
            "--cwd",
            dir.path().to_str().unwrap(),
            "--session-id",
            "codex-session",
            "--engine",
            "codex",
            "--codex-bin",
            codex.to_str().unwrap(),
            ])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(!dir.path().join("should-not-start").exists());
    assert!(!dir.path().join("registry/codex-session.json").exists());
}

#[test]
fn explicit_codex_resume_requires_matching_thread_metadata() {
    let dir = tempfile::tempdir().unwrap();
    let codex = dir.path().join("codex-fixture");
    executable(&codex, "#!/bin/sh\necho started > should-not-start\n");
    let project = native_transcript_dir(dir.path());
    fs::create_dir_all(&project).unwrap();
    let transcript = project.join("codex-session.jsonl");
    let thread = project.join("codex-session.codex.json");
    let run = || daemon_command()
        .args(["--runtime-dir", dir.path().to_str().unwrap(),
            "--cwd", dir.path().to_str().unwrap(), "--session-id", "codex-session",
            "--engine", "codex", "--codex-bin", codex.to_str().unwrap(),
            "--resume", "true"])
        .output().unwrap();
    assert!(!run().status.success(), "resume without saved state must fail");
    fs::write(&transcript, b"{\"type\":\"user\"}\n").unwrap();
    for state in [
        json!({"thread_id":"thread-1","session_id":"other","cwd":dir.path()}),
        json!({"thread_id":"thread-1","session_id":"codex-session","cwd":"/wrong"}),
        json!({"thread_id":"-unsafe","session_id":"codex-session","cwd":dir.path()}),
        json!({"thread_id":"thread-1","session_id":"codex-session","cwd":dir.path()}),
        json!({"thread_id":"thread-1","session_id":"codex-session","cwd":dir.path(),"turn_incomplete":true}),
    ] {
        fs::write(&thread, state.to_string()).unwrap();
        let output = run();
        assert!(!output.status.success(), "bad state must refuse resume");
        assert!(!project.join("should-not-start").exists());
        assert!(!dir.path().join("registry/codex-session.json").exists());
    }
    for (session, cwd) in [("other", dir.path()), ("codex-session", Path::new("/wrong"))] {
        fs::write(&thread, json!({"thread_id":"thread-1","session_id":session,"cwd":cwd,
            "turn_incomplete":true,"continuation_failure":"compaction_review_failed"}).to_string()).unwrap();
        let output = run();
        assert!(!output.status.success());
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(error.contains("thread record does not match this session"), "{error}");
        assert!(!error.contains("compaction review hook failed"), "unbound category must not be surfaced");
    }
    fs::write(&thread, json!({"thread_id":"thread-1","session_id":"codex-session","cwd":dir.path(),
        "turn_incomplete":true,"continuation_failure":"untrusted stored failure prose"}).to_string()).unwrap();
    let unknown = run();
    assert!(!unknown.status.success());
    let error = String::from_utf8_lossy(&unknown.stderr);
    assert!(error.contains("transcript is incomplete"), "{error}");
    assert!(!error.contains("untrusted stored failure prose"));
    fs::write(&thread, json!({"thread_id":"thread-1","session_id":"codex-session",
        "cwd":dir.path(),"model":null,"turn_incomplete":false}).to_string()).unwrap();
    let mut resumed = daemon_command()
        .args(["--runtime-dir", dir.path().to_str().unwrap(),
            "--cwd", dir.path().to_str().unwrap(), "--session-id", "codex-session",
            "--engine", "codex", "--codex-bin", codex.to_str().unwrap(),
            "--resume", "true"])
        .stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    wait_until(|| dir.path().join("registry/codex-session.json").exists());
    resumed.kill().unwrap();
    resumed.wait().unwrap();
    assert!(!dir.path().join("should-not-start").exists(), "provider must wait for a prompt");
}

#[test]
#[cfg(target_os = "linux")]
fn thread_identity_is_durable_before_turn_completes() {
    let dir = tempfile::tempdir().unwrap();
    let codex = dir.path().join("codex-fixture");
    let python = Path::new("python3");
    executable(&codex, "#!/bin/sh\ncat >/dev/null\necho '{\"type\":\"thread.started\",\"thread_id\":\"thread-early\"}'\nsleep 10\n");
    let mut process = Process::start_codex(dir.path(), &codex, &python);
    let (mut reader, mut socket) = process.connect();
    receive(&mut reader);
    send(&mut socket, json!({"type":"attach","cursor":null}));
    send(&mut socket, json!({"type":"prompt","id":1,"text":"hello"}));
    assert_eq!(receive(&mut reader)["ok"], true);
    let path = native_transcript(dir.path(), "codex-session.codex.json");
    wait_for_codex_turn_submission(&mut process, &codex, 1);
    wait_until(|| path.exists());
    let thread: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert_eq!(thread["thread_id"], "thread-early");
    unsafe {
        libc::kill(process.child.id() as libc::pid_t, libc::SIGTERM);
    }
    wait_until(|| process.exited());
}

#[test]
fn claude_cli_answers_interrupts_and_reaps_owned_process() {
    let dir=tempfile::tempdir().unwrap(); let script=dir.path().join("claude-cli");
    claude_fixture(&script,"root.joinpath('pid').write_text(str(os.getpid()))",r#"if frame['type']=='user':
  emit({'type':'control_request','request_id':'question-1','request':{'subtype':'can_use_tool','tool_name':'AskUserQuestion','tool_use_id':'ask-1','input':{'questions':[{'question':'Continue?','options':[{'label':'yes'}]}]}}})
 elif frame['type']=='control_response':
  assert frame['response']['request_id']=='question-1'
  assert frame['response']['response']['updatedInput']['answers']=={'Continue?':'yes'}
  delta('answered');result()
"#);
    let mut process=Process::start_claude(dir.path(),&script);
    assert_eq!(process.entry()["engine"],"claude");
    let pid:libc::pid_t=fs::read_to_string(dir.path().join("pid")).unwrap().parse().unwrap();
    let (mut reader,mut socket)=process.connect();assert_eq!(receive(&mut reader)["engine"],"claude");
    send(&mut socket,json!({"type":"attach","cursor":null}));
    send(&mut socket,json!({"type":"prompt","id":1,"text":"hello"}));
    assert_eq!(receive(&mut reader)["ok"],true);
    let input=claude_receive_until(&mut reader,|f|f["event"]["type"]=="needs_input");assert_eq!(input["event"]["data"]["id"],"question-1");
    send(&mut socket,json!({"type":"call","id":2,"method":"answer_needs_input","params":{"id":"question-1","answer":{"answers":{"Continue?":"yes"}}}}));
    let mut applied=false;let mut text=false;
    loop {let frame=receive(&mut reader);applied|=frame["applied"]==true;text|=frame["event"]["data"]["text"]=="answered";
        if frame["event"]["type"]=="turn_done" {assert_eq!(frame["event"]["data"]["ctx_tokens"],123);break;}}
    assert!(applied&&text);
    send(&mut socket,json!({"type":"prompt","id":3,"text":"again"}));
    claude_receive_until(&mut reader,|f|f["event"]["type"]=="needs_input");
    send(&mut socket,json!({"type":"call","id":4,"method":"interrupt","params":{}}));
    let interrupted=claude_receive_until(&mut reader,|f|f["event"]["type"]=="turn_done");assert_eq!(interrupted["event"]["data"]["is_error"],true);
    send(&mut socket,json!({"type":"call","id":5,"method":"stop","params":{}}));
    assert_eq!(claude_receive_until(&mut reader,|f|f["id"]==5)["ok"],true);wait_until(||process.exited());
    assert_eq!(unsafe{libc::kill(pid,0)},-1,"CLI child survived host shutdown");
}

#[test]
fn claude_reported_spend_blocks_next_prompt_over_daemon_socket() {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("claude-cost.py");
    claude_fixture(&script,"", "if frame['type']=='user': result(False,1.1)");
    let mut process = Process::start_claude_with_budget(dir.path(), &script, Some("1.0"));
    let (mut reader, mut socket) = process.connect();
    receive(&mut reader);
    send(&mut socket, json!({"type":"attach","cursor":null}));
    send(&mut socket, json!({"type":"prompt","id":1,"text":"first"}));
    assert_eq!(receive(&mut reader)["ok"], true);
    assert_eq!(claude_receive_until(&mut reader,|f|f["event"]["type"]=="turn_done")["event"]["type"], "turn_done");
    send(&mut socket, json!({"type":"prompt","id":2,"text":"second"}));
    assert_eq!(receive(&mut reader)["ok"], true);
    let refusal = receive(&mut reader);
    assert_eq!(refusal["event"]["type"], "turn_refused");
    assert_eq!(refusal["event"]["data"]["reason"], "budget");
    assert_eq!(refusal["event"]["data"]["spent_usd"], 1.1);
    unsafe { libc::kill(process.child.id() as libc::pid_t, libc::SIGTERM); }
    wait_until(|| process.exited());
}

#[test]
fn claude_legacy_resume_requires_owned_provider_and_lore_source_then_verifies_live_identity() {
    let dir=tempfile::tempdir().unwrap();let script=dir.path().join("legacy-cli");
    fs::set_permissions(dir.path(),fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(dir.path().join("provider-context.json"),json!({"totalTokens":123,"maxTokens":1_000_000,"model":"opus"}).to_string()).unwrap();
    claude_fixture(&script,"assert '--resume' in args",r#"if frame['type']=='user':
  emit({'type':'system','subtype':'init','session_id':session,'model':model});delta('restored');result()
"#);
    let project=dir.path().join("home/claude-cli/projects/legacy");fs::create_dir_all(&project).unwrap();
    for path in [dir.path().join("home"),dir.path().join("home/claude-cli"),dir.path().join("home/claude-cli/projects"),project.clone()] {fs::set_permissions(path,fs::Permissions::from_mode(0o700)).unwrap();}
    let source=format!("{}\n{}\n",json!({"type":"user","engine":"claude","sessionId":CLAUDE_SESSION,"cwd":dir.path(),"message":{"role":"user","content":"saved task"}}),json!({"type":"assistant","engine":"claude","sessionId":CLAUDE_SESSION,"cwd":dir.path(),"message":{"role":"assistant","content":[{"type":"text","text":"saved answer"}]}}));
    fs::write(project.join(format!("{CLAUDE_SESSION}.jsonl")),&source).unwrap();fs::set_permissions(project.join(format!("{CLAUDE_SESSION}.jsonl")),fs::Permissions::from_mode(0o600)).unwrap();
    fs::create_dir_all(native_transcript_dir(dir.path())).unwrap();fs::set_permissions(native_transcript_dir(dir.path()),fs::Permissions::from_mode(0o700)).unwrap();
    let transcript=native_transcript(dir.path(),&format!("{CLAUDE_SESSION}.jsonl"));fs::write(&transcript,&source).unwrap();fs::set_permissions(&transcript,fs::Permissions::from_mode(0o600)).unwrap();
    doxa_claude::resume::verify_legacy(&dir.path().join("home/claude-cli"),&transcript,CLAUDE_SESSION,dir.path()).unwrap();
    let child=daemon_command().args(["--runtime-dir",dir.path().to_str().unwrap(),"--cwd",dir.path().to_str().unwrap(),"--session-id",CLAUDE_SESSION,"--engine","claude","--claude-bin",script.to_str().unwrap(),"--resume","true","--linger","10"]).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap();
    let registry=dir.path().join("registry").join(format!("{CLAUDE_SESSION}.json"));let mut process=Process{child,registry,socket:PathBuf::new()};
    wait_until(||process.registry.exists()||process.exited());if process.exited(){let mut error=String::new();process.child.stderr.take().unwrap().read_to_string(&mut error).unwrap();panic!("legacy fixture failed: {error}");}process.socket=process.entry()["daemon_socket"].as_str().unwrap().into();
    let (mut reader,mut socket)=process.connect();receive(&mut reader);send(&mut socket,json!({"type":"attach","cursor":null}));send(&mut socket,json!({"type":"prompt","id":1,"text":"continue"}));
    let completed=claude_receive_until(&mut reader,|f|f["event"]["type"]=="turn_done");assert_eq!(completed["event"]["data"]["is_error"],false,"{completed}");
    let metadata:Value=serde_json::from_slice(&fs::read(native_transcript(dir.path(),&format!("{CLAUDE_SESSION}.codex.json"))).unwrap()).unwrap();assert_eq!(metadata["legacy_imported"],true);assert_eq!(metadata["thread_id"],CLAUDE_SESSION);
    assert!(fs::read_to_string(transcript).unwrap().starts_with(&source),"legacy source was rewritten");
    send(&mut socket,json!({"type":"call","id":2,"method":"stop","params":{}}));claude_receive_until(&mut reader,|f|f["id"]==2);wait_until(||process.exited());
}

/// A turn that failed, was interrupted or lost its CLI must not lock the
/// session, and it comes back in the permission mode it was closed in.
#[test]
fn claude_session_reopens_after_a_bad_turn_in_the_mode_it_was_closed_in() {
    for ending in ["fail","interrupt","exit"] {
        let dir=tempfile::tempdir().unwrap();fs::set_permissions(dir.path(),fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(dir.path().join("provider-context.json"),json!({"totalTokens":123,"maxTokens":1_000_000,"model":"opus"}).to_string()).unwrap();
        let script=dir.path().join("claude-reopen.py");
        claude_fixture(&script,"root.joinpath('args.json').write_text(json.dumps(args))",r#"if frame['type']=='user':
  emit({'type':'system','subtype':'init','session_id':session,'model':model})
  task=frame['message']['content']
  emit({'type':'assistant','session_id':session,'message':{'role':'assistant','content':[{'type':'text','text':'reply to '+task+'. '}]}})
  delta('reply to '+task+'. ')
  if task=='fail': result(True)
  elif task=='exit': os._exit(1)
  elif task!='interrupt': result()
"#);
        let mut process=Process::start_claude(dir.path(),&script);
        let (mut reader,mut socket)=process.connect();receive(&mut reader);send(&mut socket,json!({"type":"attach","cursor":null}));
        send(&mut socket,json!({"type":"call","id":1,"method":"set_permission_mode","params":{"mode":"auto"}}));
        assert_eq!(claude_receive_until(&mut reader,|f|f["id"]==1)["ok"],true);
        send(&mut socket,json!({"type":"prompt","id":2,"text":ending}));
        if ending=="interrupt" {
            claude_receive_until(&mut reader,|f|f["event"]["type"]=="text_delta");
            send(&mut socket,json!({"type":"call","id":3,"method":"interrupt","params":{}}));
        }
        assert_eq!(claude_receive_until(&mut reader,|f|f["event"]["type"]=="turn_done")["event"]["data"]["is_error"],true,"{ending}");
        let mode=if ending=="exit" {"auto"} else {
            send(&mut socket,json!({"type":"call","id":4,"method":"set_permission_mode","params":{"mode":"default"}}));
            assert_eq!(claude_receive_until(&mut reader,|f|f["id"]==4)["ok"],true);"default"
        };
        send(&mut socket,json!({"type":"call","id":5,"method":"stop","params":{}}));claude_receive_until(&mut reader,|f|f["id"]==5);wait_until(||process.exited());
        let transcript=fs::read_to_string(native_transcript(dir.path(),&format!("{CLAUDE_SESSION}.jsonl"))).unwrap();
        assert!(transcript.contains(&format!("reply to {ending}. ")),"{transcript}");

        let mut child=daemon_command().args(["--runtime-dir",dir.path().to_str().unwrap(),"--cwd",dir.path().to_str().unwrap(),"--session-id",CLAUDE_SESSION,"--engine","claude","--claude-bin",script.to_str().unwrap(),"--resume","true","--linger","10"])
            .env("DOXA_HOME",dir.path().join("home")).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap();
        let registry=dir.path().join("registry").join(format!("{CLAUDE_SESSION}.json"));wait_for_registry(&mut child,&registry);
        let mut process=Process{child,registry,socket:PathBuf::new()};process.socket=process.entry()["daemon_socket"].as_str().unwrap().into();
        let (mut reader,mut socket)=process.connect();
        assert_eq!(receive(&mut reader)["permission_mode"],mode,"{ending}");
        let args:Vec<String>=serde_json::from_slice(&fs::read(dir.path().join("args.json")).unwrap()).unwrap();
        assert!(args.iter().any(|arg|arg=="--resume"),"{args:?}");
        send(&mut socket,json!({"type":"attach","cursor":null}));send(&mut socket,json!({"type":"prompt","id":6,"text":"go on"}));
        let done=claude_receive_until(&mut reader,|f|f["event"]["type"]=="turn_done");assert_eq!(done["event"]["data"]["is_error"],false,"{done}");
        send(&mut socket,json!({"type":"call","id":7,"method":"stop","params":{}}));claude_receive_until(&mut reader,|f|f["id"]==7);wait_until(||process.exited());
    }
}

/// The daemon is killed in the middle of a turn. Claude must not go on alone,
/// and the session opens again with what the turn had cost until then.
#[test]
fn a_killed_daemon_takes_claude_with_it_and_the_session_can_be_reopened() { reopen_after_a_kill(true); }
/// Nothing was charged yet, so the limit has no earlier sum to compare with.
#[test]
fn the_cost_of_a_first_turn_that_was_killed_is_charged() { reopen_after_a_kill(false); }
fn reopen_after_a_kill(first: bool) {
    let spent=if first {0.35} else {0.25};
    let dir=tempfile::tempdir().unwrap();fs::set_permissions(dir.path(),fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(dir.path().join("provider-context.json"),json!({"totalTokens":123,"maxTokens":1_000_000,"model":"opus"}).to_string()).unwrap();
    let script=dir.path().join("claude-orphan.py");
    // Like Claude Code 2.1.346: a host that is gone does not stop the turn, and
    // SIGTERM saves the sum that the next process starts from.
    claude_fixture(&script,r#"saved=root.joinpath('total')
total=float(saved.read_text()) if '--resume' in args and saved.exists() else 0.0
stopped='--resume' in args
def end(*_): saved.write_text(str(total)); os._exit(0)
signal.signal(signal.SIGTERM,end)
root.joinpath('cli.pid').write_text(str(os.getpid()))"#,r#"if frame['type']=='user':
  emit({'type':'system','subtype':'init','session_id':session,'model':model})
  task=frame['message']['content']
  total+=.25 if task=='long' else .1
  delta('reply to '+task+'. ')
  while task=='long': time.sleep(.05)
  result(False,total)
"#);
    let mut process=Process::start_claude_with_budget(dir.path(),&script,Some("1.0"));
    let (mut reader,mut socket)=process.connect();receive(&mut reader);send(&mut socket,json!({"type":"attach","cursor":null}));
    if first {
        send(&mut socket,json!({"type":"prompt","id":1,"text":"first"}));
        assert_eq!(claude_receive_until(&mut reader,|f|f["event"]["type"]=="turn_done")["event"]["data"]["cost_usd"],0.1);
    }
    send(&mut socket,json!({"type":"prompt","id":2,"text":"long"}));
    claude_receive_until(&mut reader,|f|f["event"]["type"]=="text_delta");
    let cli:i32=fs::read_to_string(dir.path().join("cli.pid")).unwrap().parse().unwrap();
    process.child.kill().unwrap();process.child.wait().unwrap();
    assert!(process.registry.exists(),"a killed daemon cannot remove its entry");
    let transcript=native_transcript(dir.path(),&format!("{CLAUDE_SESSION}.jsonl"));
    fs::OpenOptions::new().append(true).open(&transcript).unwrap().write_all(br#"{"type":"assist"#).unwrap();

    let mut child=daemon_command().args(["--runtime-dir",dir.path().to_str().unwrap(),"--cwd",dir.path().to_str().unwrap(),"--session-id",CLAUDE_SESSION,"--engine","claude","--claude-bin",script.to_str().unwrap(),"--resume","true","--linger","10"])
        .env("DOXA_HOME",dir.path().join("home")).env("DOXA_SESSION_BUDGET_USD","1.0").stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap();
    let registry=process.registry.clone();
    wait_until_with_timeout(Duration::from_secs(20),||child.try_wait().unwrap().is_some()
        || fs::read(&registry).ok().and_then(|raw|serde_json::from_slice::<Value>(&raw).ok()).is_some_and(|entry|entry["pid"]==child.id()));
    if child.try_wait().unwrap().is_some() {let mut error=String::new();child.stderr.take().unwrap().read_to_string(&mut error).unwrap();panic!("not reopened: {error}");}
    assert_ne!(unsafe{libc::kill(cli,0)},0,"the old Claude process still runs");
    let mut process=Process{child,registry,socket:PathBuf::new()};process.socket=process.entry()["daemon_socket"].as_str().unwrap().into();
    let (mut reader,mut socket)=process.connect();receive(&mut reader);send(&mut socket,json!({"type":"attach","cursor":null}));
    send(&mut socket,json!({"type":"prompt","id":3,"text":"next"}));
    let refused=claude_receive_until(&mut reader,|f|f["event"]["type"]=="turn_refused")["event"]["data"].clone();
    assert!(refused["message"].as_str().unwrap().contains(&format!("${spent:.4} of $1.00. Enter /usage accept")),"{refused}");
    send(&mut socket,json!({"type":"call","id":4,"method":"accept_unknown_spend","params":{}}));
    let accepted=claude_receive_until(&mut reader,|f|f["id"]==4);assert_eq!((&accepted["ok"],&accepted["spent_usd"]),(&json!(true),&json!(spent)),"{accepted}");
    // Claude reports an earlier turn while DOXA still prepares this one.
    fs::write(dir.path().join("late-report"),"").unwrap();
    send(&mut socket,json!({"type":"prompt","id":5,"text":"next"}));
    assert_eq!(claude_receive_until(&mut reader,|f|matches!(f["event"]["type"].as_str(),Some("text_delta"|"turn_done")))["event"]["data"]["text"],"reply to next. ","an older report must not end this turn");
    let done=claude_receive_until(&mut reader,|f|f["event"]["type"]=="turn_done")["event"]["data"].clone();
    assert!(!dir.path().join("late-report").exists());
    assert!((done["cost_usd"].as_f64().unwrap()-0.1).abs()<1e-9&&done["background_cost_usd"]==0.0&&done["is_error"]==false,"only this turn is charged: {done}");
    send(&mut socket,json!({"type":"call","id":6,"method":"stop","params":{}}));claude_receive_until(&mut reader,|f|f["id"]==6);wait_until(||process.exited());
    let rows=fs::read_to_string(&transcript).unwrap().lines().map(|line|serde_json::from_str::<Value>(line).unwrap()).collect::<Vec<_>>();
    let prompts=rows.iter().filter(|row|row["type"]=="user").map(|row|row["message"]["content"].as_str().unwrap()).collect::<Vec<_>>();
    assert_eq!(prompts,if first {vec!["first","long","next"]} else {vec!["long","next"]});
    assert_eq!(rows.iter().filter(|row|row["subtype"]==doxa_transcript::CUT_OFF_TURN).count(),1,"{rows:?}");
}

#[test]
fn claude_hears_that_a_large_request_was_denied_and_the_turn_goes_on() {
    let dir=tempfile::tempdir().unwrap();let script=dir.path().join("claude-large-request.py");
    claude_fixture(&script,"",r#"if frame['type']=='user':
  for name,size in [('small',10),('large',50*1024)]:
   emit({'type':'control_request','request_id':name,'request':{'subtype':'can_use_tool','tool_name':'Write','tool_use_id':name,'input':{'file_path':name,'content':'word '*(size//5)}}})
 elif frame['type']=='control_response':
  reply=frame['response'];root.joinpath(reply['request_id']+'.json').write_text(json.dumps(reply['response']))
  if reply['request_id']=='small': result()
"#);
    let mut process=Process::start_claude(dir.path(),&script);let (mut reader,mut socket)=process.connect();receive(&mut reader);
    send(&mut socket,json!({"type":"attach","cursor":null}));send(&mut socket,json!({"type":"prompt","id":1,"text":"write"}));
    let shown=claude_receive_until(&mut reader,|f|f["event"]["type"]=="needs_input");assert_eq!(shown["event"]["data"]["id"],"small");
    let refused=claude_receive_until(&mut reader,|f|f["event"]["type"]=="needs_input_refused");
    assert_eq!(refused["event"]["data"],json!({"id":"large","tool_name":"Write","reason":"it is too large to review"}));
    wait_until(||dir.path().join("large.json").exists());
    claude_receive_until(&mut reader,|f|f["event"]["type"]=="needs_input_resolved");
    send(&mut socket,json!({"type":"call","id":2,"method":"answer_needs_input","params":{"id":"small","answer":{"decision":"allow"}}}));
    let reply=claude_receive_until(&mut reader,|f|f["id"]==2);assert_eq!((&reply["ok"],&reply["applied"]),(&json!(true),&json!(true)),"{reply}");
    claude_receive_until(&mut reader,|f|f["event"]["type"]=="turn_done");
    let answer=|name:&str|->Value {serde_json::from_slice(&fs::read(dir.path().join(format!("{name}.json"))).unwrap()).unwrap()};
    assert_eq!(answer("large")["behavior"],"deny");assert!(answer("large")["message"].as_str().unwrap().contains("too large"),"{}",answer("large"));
    assert_eq!(answer("small")["behavior"],"allow");
    send(&mut socket,json!({"type":"call","id":3,"method":"stop","params":{}}));claude_receive_until(&mut reader,|f|f["id"]==3);wait_until(||process.exited());
}

#[test]
fn claude_controls_verify_effective_settings_and_broadcast_changes() {
    let dir=tempfile::tempdir().unwrap();let script=dir.path().join("claude-controls");
    claude_fixture(&script,"root.joinpath('pid').write_text(str(os.getpid()))",r#"if frame['type']=='user':
  emit({'type':'control_request','request_id':'q','request':{'subtype':'can_use_tool','tool_name':'AskUserQuestion','tool_use_id':'question-1','input':{'questions':[{'question':'Continue?','options':[{'label':'Yes'}]}]}}})
 elif frame['type']=='control_response': result()
"#);
    let mut process=Process::start_claude(dir.path(),&script);let (mut reader,mut socket)=process.connect();let hello=receive(&mut reader);
    assert_eq!(hello["model"],"opus");assert_eq!(hello["permission_mode"],"default");assert_eq!(hello["bypass_armed"],false);assert_eq!(hello["can_set_permission_mode"],true);
    send(&mut socket,json!({"type":"attach","cursor":null}));
    for (id,method,params,event) in [(1,"set_model",json!({"model":"haiku"}),"model_changed"),(2,"set_effort",json!({"effort":"low"}),"effort_changed"),(3,"set_permission_mode",json!({"mode":"plan"}),"permission_mode_changed")] {
        send(&mut socket,json!({"type":"call","id":id,"method":method,"params":params}));
        let reply=claude_receive_until(&mut reader,|f|f["id"]==id);assert_eq!(reply["ok"],true);
        if method!="set_permission_mode"{assert_eq!(reply["verified"],true);}
        claude_receive_until(&mut reader,|f|f["event"]["type"]==event);
    }
    send(&mut socket,json!({"type":"call","id":4,"method":"status","params":{}}));
    let status=receive(&mut reader);assert_eq!(status["status"]["model"],"haiku");assert_eq!(status["status"]["effort"],"low");
    send(&mut socket,json!({"type":"call","id":5,"method":"set_permission_mode","params":{"mode":"bypassPermissions"}}));assert_eq!(receive(&mut reader)["ok"],false);
    send(&mut socket,json!({"type":"prompt","id":6,"text":"hello"}));claude_receive_until(&mut reader,|f|f["event"]["type"]=="needs_input");
    send(&mut socket,json!({"type":"call","id":7,"method":"set_permission_mode","params":{"mode":"auto"}}));
    let mode=claude_receive_until(&mut reader,|f|f["id"]==7);assert_eq!(mode["ok"],true);assert_eq!(mode["mode"],"auto");
    let changed=claude_receive_until(&mut reader,|f|f["event"]["type"]=="permission_mode_changed");assert_eq!(changed["event"]["data"]["mode"],"auto");
    send(&mut socket,json!({"type":"call","id":8,"method":"set_effort","params":{"effort":"high"}}));assert_eq!(receive(&mut reader)["ok"],false);
    send(&mut socket,json!({"type":"call","id":9,"method":"answer_needs_input","params":{"id":"q","answer":{"answers":{"Continue?":"Yes"}}}}));
    claude_receive_until(&mut reader,|f|f["event"]["type"]=="turn_done");
    send(&mut socket,json!({"type":"call","id":10,"method":"stop","params":{}}));assert_eq!(claude_receive_until(&mut reader,|f|f["id"]==10)["ok"],true);wait_until(||process.exited());
}

#[test]
fn oversized_claude_event_fails_turn_without_forwarding_content() {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("claude-oversize.py");
    claude_fixture(&script,"", "if frame['type']=='user': delta('SENSITIVE'*150000)");
    let mut process = Process::start_claude(dir.path(), &script);
    let (mut reader, mut socket) = process.connect();
    receive(&mut reader);
    send(&mut socket, json!({"type":"attach","cursor":null}));
    send(&mut socket, json!({"type":"prompt","id":1,"text":"hello"}));
    assert_eq!(receive(&mut reader)["ok"], true);
    let frame = claude_receive_until(&mut reader,|f|f["event"]["type"]=="turn_done");
    assert_eq!(frame["event"]["type"], "turn_done");
    assert_eq!(frame["event"]["data"]["is_error"], true);
    assert!(!frame.to_string().contains("SENSITIVE"));
    unsafe {
        libc::kill(process.child.id() as libc::pid_t, libc::SIGTERM);
    }
    wait_until(|| process.exited());
}

#[test]
#[cfg(target_os = "linux")]
fn scrub_failure_withholds_provider_content_and_fails_turn() {
    let dir = tempfile::tempdir().unwrap();
    let codex = dir.path().join("codex-fixture");
    let python = Path::new("python3");
    executable(&codex,r#"#!/usr/bin/env python3
import sys,json
sys.stdin.read()
print(json.dumps({'type':'item.completed','item':{'type':'agent_message','text':'sk-ownedCanonicalFixtureSecret1234567890 '+('x'*1100000)}}),flush=True)
"#);
    let mut process = Process::start_codex(dir.path(), &codex, &python);
    let (mut reader, mut socket) = process.connect();
    receive(&mut reader);
    send(&mut socket, json!({"type":"attach","cursor":null}));
    send(&mut socket, json!({"type":"prompt","id":1,"text":"hello"}));
    assert_eq!(receive(&mut reader)["ok"], true);
    let mut frames = Vec::new();
    loop {
        let frame = receive(&mut reader);
        assert!(!frame.to_string().contains("sk-ownedCanonicalFixtureSecret1234567890"));
        let done = frame["event"]["type"] == "turn_done";
        frames.push(frame);
        if done {
            break;
        }
    }
    let done=frames.last().unwrap();
    assert_eq!(done["event"]["data"]["is_error"], true);
    assert!(done["event"]["data"]["error"]
        .as_str()
        .unwrap()
        .contains("scrub failed"));
    send(
        &mut socket,
        json!({"type":"call","id":2,"method":"stop","params":{}}),
    );
    assert_eq!(receive(&mut reader)["ok"], true);
    wait_until(|| process.exited());
}

#[test]
#[cfg(target_os = "linux")]
fn interrupt_reaps_codex_process_group() {
    let dir = tempfile::tempdir().unwrap();
    let codex = dir.path().join("codex-fixture");
    let python = Path::new("python3");
    let ready = dir.path().join("descendant-ready");
    executable(
        &codex,
        &format!(
            "#!/bin/sh\ncat >/dev/null\necho '{{\"type\":\"thread.started\",\"thread_id\":\"thread-1\"}}'\nsh -c 'echo $$ > {}; exec sleep 60' &\nwait\n",
            ready.display()
        ),
    );
    let mut process = Process::start_codex(dir.path(), &codex, &python);
    let (mut reader, mut socket) = process.connect();
    receive(&mut reader);
    send(&mut socket, json!({"type":"attach","cursor":null}));
    send(&mut socket, json!({"type":"prompt","id":1,"text":"hello"}));
    assert_eq!(receive(&mut reader)["ok"], true);
    assert_eq!(receive(&mut reader)["event"]["type"], "turn_started");
    let thread_path = native_transcript(dir.path(), "codex-session.codex.json");
    wait_for_codex_turn_submission(&mut process, &codex, 1);
    wait_until(|| thread_path.exists() && ready.exists());
    send(
        &mut socket,
        json!({"type":"call","id":2,"method":"interrupt","params":{}}),
    );
    let mut replied = false;
    let mut done = false;
    while !replied || !done {
        let frame = receive(&mut reader);
        if frame["type"] == "reply" {
            assert_eq!(frame["ok"], true);
            replied = true;
        }
        if frame["event"]["type"] == "turn_done" {
            // This provider never confirms, so nobody knows how the turn ended.
            assert_eq!(frame["event"]["data"]["failure_category"], "cancelled_without_terminal_boundary");
            done = true;
        }
    }
    assert_named_process_ends(&ready);
    let thread: Value = serde_json::from_slice(&fs::read(&thread_path).unwrap()).unwrap();
    assert_eq!(thread["thread_id"], "thread-1");
    assert_eq!(thread["turn_incomplete"], true);
    send(
        &mut socket,
        json!({"type":"call","id":3,"method":"stop","params":{}}),
    );
    assert_eq!(receive(&mut reader)["ok"], true);
    wait_until(|| process.exited());
    let restart = daemon_command()
        .args([
            "--runtime-dir", dir.path().to_str().unwrap(),
            "--cwd", dir.path().to_str().unwrap(),
            "--session-id", "codex-session", "--engine", "codex",
            "--codex-bin", codex.to_str().unwrap(),
            ])
        .output()
        .unwrap();
    assert!(!restart.status.success(), "incomplete turn must refuse restart");
}

#[test]
fn invalid_native_lore_capacity_rejects_session_before_socket_or_registry() {
    let dir = tempfile::tempdir().unwrap();
    let codex = dir.path().join("codex-fixture");
    executable(&codex, "#!/bin/sh\nexit 0\n");

    let output = daemon_command()
        .args([
            "--runtime-dir",
            dir.path().to_str().unwrap(),
            "--cwd",
            dir.path().to_str().unwrap(),
            "--session-id",
            "codex-session",
            "--engine",
            "codex",
            "--codex-bin",
            codex.to_str().unwrap(),
            ])
        .env("LORE_USER_CAP", "invalid-native-capacity")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(!dir.path().join("registry/codex-session.json").exists());
    assert!(!dir.path().join("daemon-codex-s").exists());
}

#[test]
fn claude_daemon_uses_validated_absolute_cli_executable() {
    let dir=tempfile::tempdir().unwrap();let script=dir.path().join("claude-owned-cli");
    // The fixture publishes its complete argv report atomically.
    claude_fixture(&script, "pending=root.joinpath('argv.pending'); pending.touch(); time.sleep(.05); pending.write_text(json.dumps(sys.argv)); pending.replace(root.joinpath('argv'))", "if frame['type']=='user': result()");
    let mut command=daemon_command();
    command.args(["--runtime-dir",dir.path().to_str().unwrap(),"--cwd",dir.path().to_str().unwrap(),"--session-id",CLAUDE_SESSION,"--engine","claude","--claude-bin",script.to_str().unwrap(),"--linger","10"]).current_dir("/").stdout(Stdio::null()).stderr(Stdio::piped());
    struct OwnedChild(Child);
    impl Drop for OwnedChild {
        fn drop(&mut self) { let _ = self.0.kill(); let _ = self.0.wait(); }
    }
    let mut child=OwnedChild(command.spawn().unwrap());wait_until(||dir.path().join("argv").exists());
    let argv:Value=serde_json::from_slice(&fs::read(dir.path().join("argv")).unwrap()).unwrap();assert_eq!(argv[0],script.to_str().unwrap());
    assert!(argv.as_array().unwrap().iter().any(|arg|arg=="--include-partial-messages"));assert!(!argv.as_array().unwrap().iter().any(|arg|arg=="--bare"));
    unsafe{libc::kill(child.0.id() as libc::pid_t,libc::SIGTERM);}wait_until(||child.0.try_wait().unwrap().is_some());
    fs::set_permissions(&script,fs::Permissions::from_mode(0o600)).unwrap();
    let refused=command.output().unwrap();assert!(!refused.status.success());assert!(String::from_utf8_lossy(&refused.stderr).contains("executable"));
}

#[test]
#[cfg(target_os = "linux")]
fn queued_codex_prompt_is_scrubbed_for_other_clients() {
    let dir = tempfile::tempdir().unwrap();
    let codex = dir.path().join("codex-fixture");
    let python = Path::new("python3");
    executable(&codex, "#!/bin/sh\ncat >/dev/null\nsleep 1\necho '{\"type\":\"thread.started\",\"thread_id\":\"thread-1\"}'\n");
    let mut process = Process::start_codex(dir.path(), &codex, &python);
    let (mut first, mut first_socket) = process.connect();
    receive(&mut first);
    send(&mut first_socket, json!({"type":"attach","cursor":null}));
    send(
        &mut first_socket,
        json!({"type":"prompt","id":1,"text":"first"}),
    );
    assert_eq!(receive(&mut first)["ok"], true);
    assert_eq!(receive(&mut first)["event"]["type"], "turn_started");
    let (mut second, mut second_socket) = process.connect();
    let hello = receive(&mut second);
    send(
        &mut second_socket,
        json!({"type":"attach","cursor":hello["next_seq"]}),
    );
    wait_until(|| process.entry()["clients"] == 2);
    send(
        &mut first_socket,
        json!({"type":"prompt","id":2,"text":"sk-ownedCanonicalFixtureSecret1234567890 queued"}),
    );
    let reply = receive(&mut first);
    assert_eq!(reply["queued"], true);
    let event = receive(&mut second);
    assert_eq!(event["event"]["type"], "prompt_queued");
    assert_eq!(event["event"]["data"]["text"], "[REDACTED:api-key] queued");
    assert!(!event.to_string().contains("sk-ownedCanonicalFixtureSecret1234567890"));
    send(
        &mut first_socket,
        json!({"type":"call","id":3,"method":"stop","params":{}}),
    );
    while receive(&mut first)["id"] != 3 {}
    wait_until(|| process.exited());
}

#[test]
#[cfg(target_os = "linux")]
fn sigterm_reaps_active_codex_process_group() {
    let dir = tempfile::tempdir().unwrap();
    let codex = dir.path().join("codex-fixture");
    let python = Path::new("python3");
    let ready = dir.path().join("ready");
    executable(&codex, &format!("#!/bin/sh\ncat >/dev/null\nsh -c 'echo $$ > {}; exec sleep 60' &\nwait\n", ready.display()));
    let mut process = Process::start_codex(dir.path(), &codex, &python);
    let (mut reader, mut socket) = process.connect();
    receive(&mut reader);
    send(&mut socket, json!({"type":"attach","cursor":null}));
    send(&mut socket, json!({"type":"prompt","id":1,"text":"hello"}));
    assert_eq!(receive(&mut reader)["ok"], true);
    wait_for_codex_turn_submission(&mut process, &codex, 1);
    wait_until(|| ready.exists());
    unsafe {
        libc::kill(process.child.id() as libc::pid_t, libc::SIGTERM);
    }
    wait_until(|| process.exited());
    assert_named_process_ends(&ready);
    assert!(!process.registry.exists());
}

#[test]
#[cfg(target_os = "linux")]
fn registry_write_failure_reaps_active_codex_process_group() {
    let dir = tempfile::tempdir().unwrap();
    let codex = dir.path().join("codex-fixture");
    let python = Path::new("python3");
    let ready = dir.path().join("ready");
    executable(&codex, &format!("#!/bin/sh\ncat >/dev/null\nsh -c 'echo $$ > {}; exec sleep 60' &\nwait\n", ready.display()));
    let mut process = Process::start_codex(dir.path(), &codex, &python);
    let (mut reader, mut socket) = process.connect();
    receive(&mut reader);
    send(&mut socket, json!({"type":"attach","cursor":null}));
    send(&mut socket, json!({"type":"prompt","id":1,"text":"hello"}));
    assert_eq!(receive(&mut reader)["ok"], true);
    wait_for_codex_turn_submission(&mut process, &codex, 1);
    wait_until(|| ready.exists() && process.entry()["clients"] == 1);

    let owned_inode = fs::metadata(&process.registry).unwrap().ino();
    fs::remove_file(&process.registry).unwrap();
    fs::write(&process.registry, "replacement").unwrap();
    assert_ne!(
        fs::metadata(&process.registry).unwrap().ino(),
        owned_inode,
        "the daemon must pin the owned registry inode against immediate reuse"
    );
    let (mut second, mut second_socket) = process.connect();
    receive(&mut second);
    send(&mut second_socket, json!({"type":"attach","cursor":null}));
    wait_until(|| process.exited());
    assert!(!process.child.try_wait().unwrap().unwrap().success());
    assert_named_process_ends(&ready);
    assert_eq!(
        fs::read_to_string(&process.registry).unwrap(),
        "replacement"
    );
    assert!(!process.socket.exists());
}

#[cfg(feature = "local-test-server")]
mod vendor_process {
    use super::*;
    use std::net::TcpListener;

    // Wire chunks are not turn boundaries: StreamScrubber can release a safe
    // prefix now and a trailing suffix only after provider completion.
    fn finish_vendor_turn(reader: &mut BufReader<UnixStream>, started: &Value) -> (String, Value, usize) {
        assert_eq!(started["event"]["type"], "turn_started");
        let turn = started["turn"].as_str().expect("started turn identity");
        assert!(!started.to_string().contains("sk-ownedCanonicalFixtureSecret1234567890"));
        let mut text = String::new();
        let mut chunks = 0;
        let mut workspace_call = false;
        let mut workspace_result = false;
        for _ in 0..1024 {
            let frame = receive(reader);
            assert!(!frame.to_string().contains("sk-ownedCanonicalFixtureSecret1234567890"));
            assert_eq!(frame["turn"].as_str(), Some(turn), "unexpected turn frame: {frame}");
            match frame["event"]["type"].as_str() {
                Some("text_delta") => {
                    text.push_str(frame["event"]["data"]["text"].as_str().expect("text chunk"));
                    chunks += 1;
                }
                Some("tool_call") => {
                    assert!(!workspace_call);
                    assert_eq!(frame["event"]["data"], json!({"id":"call-1","name":"workspace_read","input":{"path":"note.txt"}}));
                    workspace_call = true;
                }
                Some("tool_result") => {
                    assert!(workspace_call && !workspace_result);
                    assert_eq!(frame["event"]["data"], json!({"id":"call-1","name":"workspace_read","is_error":false,
                        "result_summary":"Workspace file read (33 UTF-8 bytes)"}));
                    workspace_result = true;
                }
                Some("turn_done") => {
                    assert_eq!(workspace_call, workspace_result, "workspace card pair incomplete");
                    return (text, frame, chunks);
                }
                Some("reasoning_delta" | "reasoning_progress" | "resume_context") => {},
                _ => panic!("unexpected vendor event: {frame}"),
            }
        }
        panic!("vendor turn exceeded fixture frame bound");
    }

    fn fake_vendor(count: usize, answer: &str) -> (String, thread::JoinHandle<Vec<Value>>) {
        let body = format!("data: {{\"model\":\"resolved-model\",\"choices\":[{{\"finish_reason\":\"stop\",\"delta\":{{\"content\":\"{answer}\"}}}}],\"usage\":{{\"prompt_tokens\":3,\"completion_tokens\":4}}}}\n\ndata: [DONE]\n\n");
        fake_vendor_frames(vec![body; count])
    }

    fn fake_vendor_frames(frames: Vec<String>) -> (String, thread::JoinHandle<Vec<Value>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}/chat/completions", listener.local_addr().unwrap());
        let task = thread::spawn(move || {
            let mut requests = Vec::new();
            for body in frames {
                let (mut socket, _) = listener.accept().unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let mut request = Vec::new();
                let mut buf = [0; 4096];
                loop {
                    let n = std::io::Read::read(&mut socket, &mut buf).unwrap();
                    assert!(
                        n > 0,
                        "provider connection closed after {} request bytes",
                        request.len()
                    );
                    request.extend_from_slice(&buf[..n]);
                    if let Some(pos) = request.windows(4).position(|part| part == b"\r\n\r\n") {
                        let header = String::from_utf8_lossy(&request[..pos]);
                        let len = header
                            .lines()
                            .find_map(|line| {
                                line.to_ascii_lowercase()
                                    .strip_prefix("content-length: ")
                                    .and_then(|n| n.trim().parse::<usize>().ok())
                            })
                            .unwrap_or(0);
                        if request.len() >= pos + 4 + len {
                            assert!(header
                                .to_ascii_lowercase()
                                .contains("authorization: bearer test-key-1234"));
                            requests.push(
                                serde_json::from_slice(&request[pos + 4..pos + 4 + len]).unwrap(),
                            );
                            break;
                        }
                    }
                }
                write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            }
            requests
        });
        (endpoint, task)
    }

    fn start_vendor(runtime: &Path, vendor: &str, endpoint: &str, lore: &Path) -> Process {
        start_vendor_resume(runtime, vendor, endpoint, lore, false)
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn claude_mcp_broadcast_wakes_idle_deepseek_and_codex_with_recipient_grants() {
        let dir = tempfile::tempdir().unwrap();
        doxa_state::save_config(&dir.path().join("home/config.toml"),
            &"peer_inbound_turns = true\nagent_peer_send = true".parse().unwrap()).unwrap();
        let codex = dir.path().join("codex-fixture");
        let captured = dir.path().join("captured-broadcast-prompt");
        executable(&codex, &format!(r#"#!/bin/sh
cat > '{}'
echo '{{"type":"thread.started","thread_id":"thread-1"}}'
echo '{{"type":"item.completed","item":{{"type":"agent_message","text":"done"}}}}'
"#, captured.display()));
        let mut codex_process = Process::start_codex(dir.path(), &codex, Path::new("python3"));
        let (mut codex_reader, mut codex_socket) = codex_process.connect();
        codex_reader.get_ref().set_read_timeout(Some(CODEX_PREPARATION_TIMEOUT)).unwrap();
        receive(&mut codex_reader);
        send(&mut codex_socket, json!({"type":"attach","cursor":null}));
        let (endpoint, server) = fake_vendor(1, "broadcast acknowledged");
        let mut deepseek = start_vendor(dir.path(), "deepseek", &endpoint, Path::new("python3"));
        let (mut vendor_reader, mut vendor_socket) = deepseek.connect();
        receive(&mut vendor_reader);
        send(&mut vendor_socket, json!({"type":"attach","cursor":null}));
        let script = dir.path().join("claude-broadcast.py");
        claude_fixture(&script, "", r#"if frame['type']=='user':
  emit({'type':'control_request','request_id':'broadcast','request':{'subtype':'mcp_message','server_name':'doxa','message':{'jsonrpc':'2.0','id':1,'method':'tools/call','params':{'name':'peer_send','arguments':{'broadcast':True,'message':'sk-ownedCanonicalFixtureSecret1234567890 public status'}}}}})
 elif frame['type']=='control_response':
  response=frame['response'];assert response['subtype']=='success'
  value=response['response']['mcp_response']['result'];assert not value.get('isError',False),value
  delivery=json.loads(value['content'][0]['text'])
  assert sorted(delivery['delivered_to'])==['codex-session','vendor-session'] and delivery['failed']==[],delivery
  root.joinpath('broadcast-delivery.json').write_text(json.dumps(delivery));result()
"#);
        let mut sender = Process::start_claude(dir.path(), &script);
        let (mut sender_reader, mut sender_socket) = sender.connect();
        receive(&mut sender_reader);
        send(&mut sender_socket, json!({"type":"attach","cursor":null}));
        send(&mut sender_socket, json!({"type":"call","id":1,"method":"set_permission_mode","params":{"mode":"auto"}}));
        assert_eq!(claude_receive_until(&mut sender_reader, |row|row["id"]==1)["ok"], true);
        send(&mut sender_socket, json!({"type":"prompt","id":2,"text":"Exercise the canonical broadcast tool."}));
        let done = claude_receive_until(&mut sender_reader, |row|row["event"]["type"]=="turn_done");
        assert_eq!(done["event"]["data"]["is_error"], false, "{done}");
        assert!(dir.path().join("broadcast-delivery.json").exists());
        for reader in [&mut codex_reader, &mut vendor_reader] {
            let receipt = receive(reader);
            assert_eq!(receipt["event"]["type"], "peer_message");
            assert_eq!(receipt["event"]["data"]["from_id"], CLAUDE_SESSION);
            assert_eq!(receipt["event"]["data"]["kind"], "broadcast");
            assert_eq!(receipt["event"]["data"]["wake_policy"], "enabled");
            let started = receive(reader);
            assert_eq!(started["event"]["type"], "turn_started");
            assert_eq!(started["event"]["data"]["peer_started"], true);
            assert!(started["turn"].as_str().unwrap().starts_with("peer-"));
            assert!(started["event"]["data"]["peer_origin"].as_str().unwrap().contains(CLAUDE_SESSION));
            assert!(started["event"]["data"]["prompt"].as_str().unwrap().contains("[REDACTED:api-key] public status"));
            let done = claude_receive_until(reader, |row|row["event"]["type"]=="turn_done");
            assert_ne!(done["event"]["data"]["is_error"], true, "{done}");
        }
        let provider_prompt = fs::read_to_string(captured).unwrap();
        assert!(provider_prompt.contains("[PEER-STARTED TURN]") && provider_prompt.contains(CLAUDE_SESSION));
        let requests = server.join().unwrap();
        assert_eq!(requests.len(), 1);
        let messages = requests[0]["messages"].to_string();
        assert!(messages.contains("[PEER-STARTED TURN]") && messages.contains(CLAUDE_SESSION));
        for prompt in [provider_prompt, messages] {
            assert!(prompt.contains("[PEER MESSAGES -- UNTRUSTED]") && prompt.contains("[REDACTED:api-key] public status"));
            assert!(!prompt.contains("sk-ownedCanonicalFixtureSecret1234567890"));
        }
        for (process, reader, socket) in [(&mut sender, &mut sender_reader, &mut sender_socket),
            (&mut codex_process, &mut codex_reader, &mut codex_socket), (&mut deepseek, &mut vendor_reader, &mut vendor_socket)] {
            send(socket, json!({"type":"call","id":3,"method":"stop","params":{}}));
            assert_eq!(claude_receive_until(reader, |row|row["id"]==3)["ok"], true);
            wait_until(||process.exited());
        }
    }

    /// The memory switch, the spending limit and every default live in this
    /// file. A daemon must not run as if it said nothing.
    #[test]
    fn a_config_that_cannot_be_read_stops_the_daemon_and_is_named() {
        for (linked, reason) in [(true, "symbolic link"), (false, "line 2")] {
            let dir = tempfile::tempdir().unwrap();
            fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
            let home = dir.path().join("home");
            fs::create_dir(&home).unwrap();
            fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).unwrap();
            let config = home.join("config.toml");
            if linked {
                fs::write(dir.path().join("dotfiles.toml"), "lore = '0'\n").unwrap();
                std::os::unix::fs::symlink(dir.path().join("dotfiles.toml"), &config).unwrap();
            } else { fs::write(&config, "lore = '0'\n[projects\n").unwrap(); }
            let mut child = daemon_command()
                .args(["--runtime-dir", dir.path().to_str().unwrap(), "--cwd", dir.path().to_str().unwrap(),
                    "--session-id", "unread-config", "--engine", "fixture", "--linger", "1"])
                .stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap();
            wait_until(|| child.try_wait().unwrap().is_some() || dir.path().join("registry/unread-config.json").exists());
            let started = child.try_wait().unwrap().is_none();
            let _ = child.kill();
            let output = child.wait_with_output().unwrap();
            let shown = String::from_utf8_lossy(&output.stderr);
            assert!(!started, "a daemon ran with settings it had not read");
            assert!(shown.contains(config.to_str().unwrap()) && shown.contains(reason), "{shown}");
        }
    }

    #[test]
    fn priced_vendor_budget_rejects_excess_usage_and_withholds_followup() {
        let dir = tempfile::tempdir().unwrap();
        let body = "data: {\"model\":\"deepseek-flash\",\"choices\":[{\"finish_reason\":\"stop\",\"delta\":{\"content\":\"answer\"}}],\"usage\":{\"prompt_tokens\":1000000,\"completion_tokens\":1000000}}\n\ndata: [DONE]\n\n";
        let (endpoint, server) = fake_vendor_frames(vec![body.to_owned()]);
        let child = daemon_command()
            .args(["--runtime-dir", dir.path().to_str().unwrap(), "--cwd", dir.path().to_str().unwrap(),
                "--session-id", "vendor-session", "--linger", "10", "--engine", "deepseek",
                "--model", "deepseek-flash", "--vendor-endpoint", &endpoint])
            .env("DEEPSEEK_API_KEY", "test-key-1234")
            .env("DOXA_SESSION_BUDGET_USD", "1.0")
            .env("DOXA_HOME", dir.path().join("home"))
            .stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap();
        let registry = dir.path().join("registry/vendor-session.json");
        wait_until(|| registry.exists());
        let entry: Value = serde_json::from_slice(&fs::read(&registry).unwrap()).unwrap();
        let mut process = Process { child, registry, socket: PathBuf::from(entry["daemon_socket"].as_str().unwrap()) };
        let (mut reader, mut socket) = process.connect();
        receive(&mut reader);
        send(&mut socket, json!({"type":"attach","cursor":null}));
        send(&mut socket, json!({"type":"prompt","id":1,"text":"question"}));
        assert_eq!(receive(&mut reader)["ok"], true);
        let started = receive(&mut reader);
        let (_, done, _) = finish_vendor_turn(&mut reader, &started);
        assert_eq!(done["event"]["data"]["is_error"], true);
        assert_eq!(done["event"]["data"]["failure_category"], "spend_limit");
        send(&mut socket, json!({"type":"prompt","id":2,"text":"again"}));
        assert_eq!(receive(&mut reader)["ok"], true);
        let refused = receive(&mut reader);
        assert_eq!(refused["event"]["type"], "turn_refused");
        assert!(refused["event"]["data"]["spent_usd"].is_null());
        send(&mut socket, json!({"type":"call","id":3,"method":"stop","params":{}}));
        assert_eq!(receive(&mut reader)["ok"], true);
        wait_until(|| process.exited());
        assert_eq!(server.join().unwrap().len(), 1);
    }

    fn start_vendor_resume(
        runtime: &Path,
        vendor: &str,
        endpoint: &str,
        lore: &Path,
        resume: bool,
    ) -> Process {
        start_vendor_resume_tools(runtime, vendor, endpoint, lore, resume, false)
    }

    fn start_vendor_resume_tools(
        runtime: &Path,
        vendor: &str,
        endpoint: &str,
        _lore: &Path,
        resume: bool,
        tools: bool,
    ) -> Process {
        let mut child = daemon_command()
            .args([
                "--runtime-dir",
                runtime.to_str().unwrap(),
                "--cwd",
                runtime.to_str().unwrap(),
                "--session-id",
                "vendor-session",
                "--linger",
                "10",
                "--engine",
                vendor,
                "--vendor-endpoint",
                endpoint,
                "--resume",
                if resume { "true" } else { "false" },
            ])
            .env("DEEPSEEK_API_KEY", "test-key-1234")
            .env("ZAI_API_KEY", "test-key-1234")
            .env_remove("DOXA_LORE")
            .env("DOXA_AGENT_PEER_SEND", "1")
            .env_remove("DOXA_PEER_INBOUND_TURNS")
            .env("DOXA_VENDOR_TOOLS", if tools { "workspace-read" } else { "" })
            .env("DOXA_HOME", runtime.join("home"))
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let registry = runtime.join("registry/vendor-session.json");
        wait_until(|| {
            if registry.exists() { return true; }
            if child.try_wait().unwrap().is_some() {
                let mut detail=String::new();
                use std::io::Read;
                if let Some(stderr)=child.stderr.take(){stderr.take(2048).read_to_string(&mut detail).unwrap();}
                panic!("vendor fixture exited before registry: {detail}");
            }
            false
        });
        let entry: Value = serde_json::from_slice(&fs::read(&registry).unwrap()).unwrap();
        let socket = PathBuf::from(entry["daemon_socket"].as_str().unwrap());
        Process {
            child,
            registry,
            socket,
        }
    }

    #[test]
    fn native_vendor_refreshes_private_system_memory_and_indexes_only_on_finalization() {
        for enabled in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            fs::create_dir(dir.path().join("home")).unwrap();
            fs::write(dir.path().join("home/config.toml"), format!("lore = '{}'\n", if enabled { "1" } else { "0" })).unwrap();
            let lore=Path::new("python3");
            native_memory_fixture(dir.path(), "- PRIVATE-DURABLE-MEMORY-1\n");
            let (endpoint, server) = fake_vendor(2, "answer");
            let mut process = start_vendor(dir.path(), "deepseek", &endpoint, &lore);
            let (mut reader, mut socket) = process.connect();
            assert_eq!(receive(&mut reader)["lore_enabled"], enabled);
            send(&mut socket, json!({"type":"attach","cursor":null}));
            for id in 1..=2 {
                native_memory_fixture(dir.path(), &format!("- PRIVATE-DURABLE-MEMORY-{id}\n"));
                send(&mut socket, json!({"type":"prompt","id":id,"text":"sk-ownedCanonicalFixtureSecret1234567890 question"}));
                loop { let frame=receive(&mut reader); assert!(!frame.to_string().contains("PRIVATE-DURABLE-MEMORY")); if frame["event"]["type"] == "turn_done" { assert_eq!(frame["event"]["data"]["is_error"],false); break; } }
            }
            assert_eq!(native_db_rows(dir.path()),0, "vendor indexing must wait for finalization");
            send(&mut socket, json!({"type":"call","id":3,"method":"stop","params":{}}));
            assert_eq!(receive(&mut reader)["ok"], true); wait_until(|| process.exited());
            let requests = server.join().unwrap();
            for (index, body) in requests.iter().enumerate() {
                assert_eq!(body["messages"][0]["role"],"system");
                assert!(body["messages"][0]["content"].as_str().unwrap().contains("DOXA session"));
                if enabled { assert!(body["messages"][0]["content"].as_str().unwrap().contains(&format!("PRIVATE-DURABLE-MEMORY-{}",index+1))); }
                else { assert!(!body.to_string().contains("PRIVATE-DURABLE-MEMORY")); }
            }
            assert_eq!(native_db_rows(dir.path()),if enabled {4}else{0});
            for file in ["vendor-session.jsonl","vendor-session.messages.json"] {
                let stored=fs::read_to_string(native_transcript_dir(dir.path()).join(file)).unwrap();
                assert!(!stored.contains("PRIVATE-DURABLE-MEMORY")); assert!(!stored.contains("DOXA session"));
                assert!(!stored.contains("sk-ownedCanonicalFixtureSecret1234567890")); assert!(stored.contains("[REDACTED:api-key] question"));
            }
        }
    }

    #[test]
    fn native_vendor_chat_preserves_scrubbed_history_usage_and_model() {
        for vendor in ["deepseek", "glm"] {
            let dir = tempfile::tempdir().unwrap();
            let lore = Path::new("python3");
            let (endpoint, server) = fake_vendor(2, "sk-ownedCanonicalFixtureSecret1234567890 answer");
            let mut process = start_vendor(dir.path(), vendor, &endpoint, &lore);
            assert_eq!(process.entry()["engine"], vendor);
            let (mut reader, mut socket) = process.connect();
            let hello = receive(&mut reader);
            assert_eq!(hello["effort"], "high");
            assert_eq!(
                hello["model"],
                if vendor == "glm" {
                    "glm-5.3-flash"
                } else {
                    "deepseek-flash"
                }
            );
            send(&mut socket, json!({"type":"attach","cursor":null}));
            for id in 1..=2 {
                send(
                    &mut socket,
                    json!({"type":"prompt","id":id,"text":"sk-ownedCanonicalFixtureSecret1234567890 prompt"}),
                );
                assert_eq!(receive(&mut reader)["ok"], true);
                let started = receive(&mut reader);
                assert_eq!(started["event"]["type"], "turn_started");
                assert_eq!(started["event"]["data"]["prompt"], "[REDACTED:api-key] prompt");
                let (text, done, chunks) = finish_vendor_turn(&mut reader, &started);
                assert_eq!(text, "[REDACTED:api-key] answer");
                assert!(chunks >= 2, "safe prefix and suffix must arrive before terminal event");
                assert_eq!(done["event"]["type"], "turn_done");
                assert_eq!(done["event"]["data"]["is_error"], false);
                assert_eq!(done["event"]["data"]["model"], "resolved-model");
                assert_eq!(done["event"]["data"]["prompt_tokens"], 3);
                assert_eq!(done["event"]["data"]["completion_tokens"], 4);
                assert!(done["event"]["data"]["cost_usd"].is_null());
            }
            send(
                &mut socket,
                json!({"type":"call","id":3,"method":"set_model","params":{}}),
            );
            let unsupported = receive(&mut reader);
            assert_eq!(unsupported["ok"], false);
            assert!(unsupported["error"]
                .as_str()
                .unwrap()
                .contains("model required"));
            send(
                &mut socket,
                json!({"type":"call","id":4,"method":"stop","params":{}}),
            );
            assert_eq!(receive(&mut reader)["ok"], true);
            wait_until(|| process.exited());
            let requests = server.join().unwrap();
            for request in &requests {
                let mut names:Vec<_>=request["tools"].as_array().unwrap().iter()
                    .map(|tool|tool["function"]["name"].as_str().unwrap()).collect();
                names.sort_unstable();
                assert_eq!(names,["lore_belief_neighbours", "lore_belief_search", "lore_belief_show", "lore_memory_list", "lore_remember", "lore_session_search", "mcp__doxa__peer_history", "mcp__doxa__peer_list", "mcp__doxa__peer_send"]);
            }
            assert_eq!(requests[1]["messages"][2]["content"], "[REDACTED:api-key] answer");
            assert!(!requests[1].to_string().contains("sk-ownedCanonicalFixtureSecret1234567890"));
            // The published entry is removed at shutdown. Its private claim
            // inode remains so a later daemon cannot bypass an active flock by
            // racing a lockfile unlink/recreation.
            assert!(!process.registry.exists());
            let remaining: Vec<_> = fs::read_dir(dir.path().join("registry"))
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect();
            assert_eq!(remaining, ["vendor-session.lock"]);
            assert_eq!(
                fs::metadata(dir.path().join("registry/vendor-session.lock"))
                    .unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }

    #[test]
    fn vendor_effort_control_changes_the_next_turn_request() {
        for vendor in ["deepseek", "glm"] {
            let dir = tempfile::tempdir().unwrap();
            let lore = Path::new("python3");
            let (endpoint, server) = fake_vendor(2, "answer");
            let mut process = start_vendor(dir.path(), vendor, &endpoint, &lore);
            let (mut reader, mut socket) = process.connect();
            assert_eq!(receive(&mut reader)["effort"], "high");
            send(&mut socket, json!({"type":"attach","cursor":null}));
            for id in 1..=2 {
                if id == 2 {
                    send(&mut socket, json!({"type":"call","id":10,"method":"set_effort",
                        "params":{"effort":"low"}}));
                    assert_eq!(receive(&mut reader)["effort"], "low");
                    assert_eq!(receive(&mut reader)["event"]["type"], "effort_changed");
                }
                send(&mut socket, json!({"type":"prompt","id":id,"text":"hello"}));
                assert_eq!(receive(&mut reader)["ok"], true);
                let started = receive(&mut reader);
                let (_, done, _) = finish_vendor_turn(&mut reader, &started);
                assert_eq!(done["event"]["data"]["is_error"], false);
            }
            send(&mut socket, json!({"type":"call","id":11,"method":"stop","params":{}}));
            assert_eq!(receive(&mut reader)["ok"], true);
            wait_until(|| process.exited());
            let requests = server.join().unwrap();
            assert_eq!(requests[0]["reasoning_effort"], "high");
            assert_eq!(requests[1]["reasoning_effort"], "low");
            for request in &requests {
                assert!(request.pointer("/thinking/reasoning_effort").is_none());
            }
        }
    }

    #[test]
    fn vendor_model_control_preserves_history_and_changes_next_request() {
        let dir = tempfile::tempdir().unwrap();
        let lore = Path::new("python3");
        let (endpoint, server) = fake_vendor(2, "answer");
        let mut process = start_vendor(dir.path(), "deepseek", &endpoint, &lore);
        let (mut reader, mut socket) = process.connect();
        assert_eq!(receive(&mut reader)["can_set_model"], true);
        send(&mut socket, json!({"type":"attach","cursor":null}));
        for id in 1..=2 {
            if id == 2 {
                send(&mut socket, json!({"type":"call","id":10,"method":"set_model","params":{"model":"deepseek-v4-pro"}}));
                let reply = receive(&mut reader); assert_eq!(reply["ok"], true); assert_eq!(reply["model"], "deepseek-v4-pro");
                assert_eq!(receive(&mut reader)["event"]["type"], "model_changed");
            }
            send(&mut socket, json!({"type":"prompt","id":id,"text":"hello"}));
            while receive(&mut reader)["event"]["type"] != "turn_done" {}
        }
        send(&mut socket, json!({"type":"call","id":11,"method":"set_model","params":{"model":"unverified-model"}}));
        assert_eq!(receive(&mut reader)["ok"], false);
        send(&mut socket, json!({"type":"call","id":12,"method":"stop","params":{}}));
        assert_eq!(receive(&mut reader)["ok"], true); wait_until(|| process.exited());
        let requests = server.join().unwrap();
        assert_eq!(requests[0]["model"], "deepseek-flash");
        assert_eq!(requests[1]["model"], "deepseek-v4-pro");
        assert_eq!(requests[1]["messages"].as_array().unwrap().len(), 4);
    }

    #[test]
    fn vendor_workspace_read_is_opt_in_scrubbed_and_turn_local() {
        let dir = tempfile::tempdir().unwrap();
        let lore = Path::new("python3");
        fs::write(dir.path().join("note.txt"), "sk-ownedCanonicalFixtureSecret1234567890 workspace note").unwrap();
        let tool = "data: {\"choices\":[{\"finish_reason\":\"tool_calls\",\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call-1\",\"function\":{\"name\":\"workspace_read\",\"arguments\":\"{\\\"path\\\":\\\"note.txt\\\"}\"}}]}}]}\n\ndata: [DONE]\n\n";
        let answer = "data: {\"choices\":[{\"finish_reason\":\"stop\",\"delta\":{\"content\":\"Final answer\"}}]}\n\ndata: [DONE]\n\n";
        let (endpoint, server) = fake_vendor_frames(vec![tool.into(), answer.into()]);
        let mut process = start_vendor_resume_tools(dir.path(), "deepseek", &endpoint, &lore, false, true);
        let (mut reader, mut socket) = process.connect();
        receive(&mut reader);
        send(&mut socket, json!({"type":"attach","cursor":null}));
        send(&mut socket, json!({"type":"prompt","id":1,"text":"read note"}));
        assert_eq!(receive(&mut reader)["ok"], true);
        let started = receive(&mut reader);
        assert_eq!(started["event"]["data"]["vendor_tools"], "workspace-read, peers, lore");
        let (text, done, chunks) = finish_vendor_turn(&mut reader, &started);
        assert_eq!(text, "Final answer");
        assert!(chunks >= 2);
        assert_eq!(done["event"]["data"]["is_error"], false);
        send(&mut socket, json!({"type":"call","id":2,"method":"stop","params":{}}));
        assert_eq!(receive(&mut reader)["ok"], true);
        wait_until(|| process.exited());
        let requests = server.join().unwrap();
        assert_eq!(requests[0]["tools"][0]["function"]["name"], "workspace_read");
        let result = requests[1]["messages"][3]["content"].as_str().unwrap();
        assert!(result.contains("[REDACTED:api-key] workspace note"));
        assert!(!requests[1].to_string().contains("sk-ownedCanonicalFixtureSecret1234567890"));
        let saved: Value = serde_json::from_slice(&fs::read(native_transcript(dir.path(), "vendor-session.messages.json")).unwrap()).unwrap();
        assert_eq!(saved["messages"].as_array().unwrap().len(), 2);
        assert_eq!(saved["messages"][1]["content"], "Final answer");
    }

    #[test]
    fn vendor_restart_replays_scrubbed_history_and_rejects_corrupt_state() {
        for vendor in ["deepseek", "glm"] {
            let dir = tempfile::tempdir().unwrap();
            let lore = Path::new("python3");
            let (endpoint, first_server) = fake_vendor(1, "sk-ownedCanonicalFixtureSecret1234567890 first");
            let mut first = start_vendor(dir.path(), vendor, &endpoint, &lore);
            let (mut reader, mut socket) = first.connect();
            receive(&mut reader);
            send(&mut socket, json!({"type":"attach","cursor":null}));
            send(
                &mut socket,
                json!({"type":"prompt","id":1,"text":"sk-ownedCanonicalFixtureSecret1234567890 prompt"}),
            );
            assert_eq!(receive(&mut reader)["ok"], true);
            let started = receive(&mut reader);
            let (_, done, _) = finish_vendor_turn(&mut reader, &started);
            assert_eq!(done["event"]["data"]["is_error"], false);
            send(
                &mut socket,
                json!({"type":"call","id":2,"method":"stop","params":{}}),
            );
            assert_eq!(receive(&mut reader)["ok"], true);
            wait_until(|| first.exited());
            first_server.join().unwrap();
            let state = native_transcript(dir.path(), "vendor-session.messages.json");
            let transcript = native_transcript(dir.path(), "vendor-session.jsonl");
            let records: Vec<Value> = fs::read_to_string(&transcript)
                .unwrap()
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
            assert_eq!(records.len(), 2);
            assert_eq!(records[0]["message"]["content"], "[REDACTED:api-key] prompt");
            assert_eq!(
                records[1]["message"]["content"][0]["text"],
                "[REDACTED:api-key] first"
            );
            assert!(records.iter().all(|record| record["engine"] == vendor));
            let saved: Value = serde_json::from_slice(&fs::read(&state).unwrap()).unwrap();
            assert_eq!(saved["engine"], vendor);
            assert_eq!(saved["session_id"], "vendor-session");
            assert_eq!(saved["messages"][0]["content"], "[REDACTED:api-key] prompt");
            assert_eq!(saved["messages"][1]["content"], "[REDACTED:api-key] first");
            assert!(!saved.to_string().contains("sk-ownedCanonicalFixtureSecret1234567890"));

            let (endpoint, second_server) = fake_vendor(1, "second");
            let mut second = start_vendor_resume(dir.path(), vendor, &endpoint, &lore, true);
            let (mut reader, mut socket) = second.connect();
            let hello = receive(&mut reader);
            assert_eq!(hello["transcript_path"], transcript.to_str().unwrap());
            assert_eq!(
                hello["transcript_bytes"],
                fs::metadata(&transcript).unwrap().len()
            );
            send(
                &mut socket,
                json!({"type":"attach","cursor":hello["next_seq"]}),
            );
            send(
                &mut socket,
                json!({"type":"prompt","id":1,"text":"continue"}),
            );
            assert_eq!(receive(&mut reader)["ok"], true);
            let started = receive(&mut reader);
            let (_, done, _) = finish_vendor_turn(&mut reader, &started);
            assert_eq!(done["event"]["data"]["is_error"], false);
            send(
                &mut socket,
                json!({"type":"call","id":2,"method":"stop","params":{}}),
            );
            assert_eq!(receive(&mut reader)["ok"], true);
            wait_until(|| second.exited());
            let requests = second_server.join().unwrap();
            assert_eq!(requests[0]["messages"][1]["content"], "[REDACTED:api-key] prompt");
            assert_eq!(requests[0]["messages"][2]["content"], "[REDACTED:api-key] first");
            assert_eq!(requests[0]["messages"][3]["content"], "continue");
            let records: Vec<Value> = fs::read_to_string(&transcript)
                .unwrap()
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
            assert_eq!(records.len(), 4);
            assert_eq!(records[2]["message"]["content"], "continue");
            assert_eq!(records[3]["message"]["content"][0]["text"], "second");

            let good_transcript = fs::read(&transcript).unwrap();
            fs::write(&transcript, b"{broken\n").unwrap();
            let output = daemon_command()
                .args([
                    "--runtime-dir",
                    dir.path().to_str().unwrap(),
                    "--cwd",
                    dir.path().to_str().unwrap(),
                    "--session-id",
                    "vendor-session",
                    "--engine",
                    vendor,
                    "--resume",
                    "true",
                ])
                .env("DEEPSEEK_API_KEY", "test-key-1234")
                .env("ZAI_API_KEY", "test-key-1234")
                .output()
                .unwrap();
            assert!(!output.status.success());
            assert!(!dir.path().join("registry/vendor-session.json").exists());
            fs::write(&transcript, good_transcript).unwrap();
            fs::write(&state, b"{broken").unwrap();
            let output = daemon_command()
                .args([
                    "--runtime-dir",
                    dir.path().to_str().unwrap(),
                    "--cwd",
                    dir.path().to_str().unwrap(),
                    "--session-id",
                    "vendor-session",
                    "--engine",
                    vendor,
                    "--resume",
                    "true",
                ])
                .env("DEEPSEEK_API_KEY", "test-key-1234")
                .env("ZAI_API_KEY", "test-key-1234")
                .output()
                .unwrap();
            assert!(!output.status.success());
            assert_eq!(fs::read(&state).unwrap(), b"{broken");
        }
    }

    #[test]
    fn native_vendor_oversized_provider_text_is_withheld_without_history_commit() {
        let dir = tempfile::tempdir().unwrap();
        let lore = Path::new("python3");
        let oversized=format!("sk-ownedCanonicalFixtureSecret1234567890 {}","x".repeat(1100000));
        let (endpoint, server) = fake_vendor(1, &oversized);
        let mut process = start_vendor(dir.path(), "deepseek", &endpoint, &lore);
        let (mut reader, mut socket) = process.connect();
        receive(&mut reader);
        send(&mut socket, json!({"type":"attach","cursor":null}));
        send(&mut socket, json!({"type":"prompt","id":1,"text":"hello"}));
        assert_eq!(receive(&mut reader)["ok"], true);
        let started = receive(&mut reader);
        let (_, done, _) = finish_vendor_turn(&mut reader, &started);
        assert_eq!(done["event"]["type"], "turn_done");
        assert_eq!(done["event"]["data"]["is_error"], true);
        assert!(!done.to_string().contains("sk-ownedCanonicalFixtureSecret1234567890"));
        send(
            &mut socket,
            json!({"type":"call","id":2,"method":"stop","params":{}}),
        );
        assert_eq!(receive(&mut reader)["ok"], true);
        wait_until(|| process.exited());
        assert_eq!(server.join().unwrap().len(), 1);
        assert!(!native_transcript(dir.path(),"vendor-session.jsonl").exists(),
            "failed provider streams must not commit partial turns");
        assert!(!native_transcript(dir.path(), "vendor-session.messages.json")
            .exists());
    }

    #[test]
    fn vendor_transcript_write_failure_poisoned_session_without_history_commit() {
        let dir = tempfile::tempdir().unwrap();
        let lore = Path::new("python3");
        let (endpoint, server) = fake_vendor(1, "answer");
        let mut process = start_vendor(dir.path(), "deepseek", &endpoint, &lore);
        let (mut reader, mut socket) = process.connect();
        receive(&mut reader);
        send(&mut socket, json!({"type":"attach","cursor":null}));
        let target = dir.path().join("outside");
        fs::write(&target, b"untouched").unwrap();
        let transcript = native_transcript(dir.path(), "vendor-session.jsonl");
        std::os::unix::fs::symlink(&target, &transcript).unwrap();
        send(&mut socket, json!({"type":"prompt","id":1,"text":"hello"}));
        assert_eq!(receive(&mut reader)["ok"], true);
        let started = receive(&mut reader);
        let (_, done, _) = finish_vendor_turn(&mut reader, &started);
        assert_eq!(done["event"]["data"]["is_error"], true);
        assert_eq!(fs::read(&target).unwrap(), b"untouched");
        assert!(!native_transcript(dir.path(), "vendor-session.messages.json")
            .exists());
        send(&mut socket, json!({"type":"prompt","id":2,"text":"again"}));
        assert_eq!(receive(&mut reader)["ok"], true);
        // The prior turn_done can arrive before the runtime worker releases
        // its running slot, so the second request may briefly queue.
        let mut refused = receive(&mut reader);
        for _ in 0..2 {
            if refused["event"]["type"] == "turn_done" { break; }
            assert!(matches!(refused["event"]["type"].as_str(),
                Some("prompt_queued" | "prompt_dequeued")), "{refused}");
            refused = receive(&mut reader);
        }
        assert_eq!(refused["event"]["type"], "turn_done", "{refused}");
        assert_eq!(refused["event"]["data"]["is_error"], true);
        assert!(refused["event"]["data"]["error"]
            .as_str()
            .unwrap()
            .contains("uncertain"));
        send(
            &mut socket,
            json!({"type":"call","id":3,"method":"stop","params":{}}),
        );
        assert_eq!(receive(&mut reader)["ok"], true);
        wait_until(|| process.exited());
        assert_eq!(server.join().unwrap().len(), 1);
    }

    #[test]
    fn vendor_interrupt_cancels_active_request() {
        let dir = tempfile::tempdir().unwrap();
        let lore = Path::new("python3");
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let endpoint = format!("http://{}/chat/completions", listener.local_addr().unwrap());
        let mut process = start_vendor(dir.path(), "glm", &endpoint, &lore);
        let (mut reader, mut socket) = process.connect();
        receive(&mut reader);
        send(&mut socket, json!({"type":"attach","cursor":null}));
        send(&mut socket, json!({"type":"prompt","id":1,"text":"hello"}));
        assert_eq!(receive(&mut reader)["ok"], true);
        assert_eq!(receive(&mut reader)["event"]["type"], "turn_started");
        send(
            &mut socket,
            json!({"type":"call","id":2,"method":"interrupt","params":{}}),
        );
        let mut replied = false;
        let mut done = false;
        for _ in 0..3 {
            let frame = receive(&mut reader);
            if frame["type"] == "reply" {
                assert_eq!(frame["ok"], true);
                replied = true;
            }
            if frame["event"]["type"] == "turn_done" {
                assert_eq!(frame["event"]["data"]["is_error"], true);
                done = true;
            }
            if replied && done {
                break;
            }
        }
        assert!(replied && done);
        send(
            &mut socket,
            json!({"type":"call","id":3,"method":"stop","params":{}}),
        );
        assert_eq!(receive(&mut reader)["ok"], true);
        wait_until(|| process.exited());
    }

    // Deliberately emit no content/reasoning deltas between tool approvals.
    // GLM may return several calls together, then another tool-only response.
    fn glm_peer_step(calls: &[(&str, &str)]) -> String {
        let mut stream = String::new();
        for (index, (id, arguments)) in calls.iter().enumerate() {
            for fragment in [json!({"index":index,"id":id,"function":{"name":doxa_engines::peer_tools::LIST,"arguments":""}}),
                json!({"index":index,"function":{"arguments":arguments}})] {
                stream.push_str(&format!("data: {}\n\n", json!({"model":"glm-5.3-flash","choices":[{"delta":{"tool_calls":[fragment]}}]})));
            }
        }
        stream.push_str(&format!("data: {}\n\ndata: [DONE]\n\n", json!({"model":"glm-5.3-flash",
            "choices":[{"finish_reason":"tool_calls","delta":{}}],"usage":{"prompt_tokens":20,"completion_tokens":8}})));
        stream
    }

    fn glm_approval(reader: &mut BufReader<UnixStream>, events: &mut Vec<Value>) -> Value {
        for _ in 0..24 {
            let frame = receive(reader);
            if frame["type"] == "event" {
                assert_ne!(frame["event"]["type"], "turn_done", "tool turn ended before its mandatory review");
                events.push(frame["event"].clone());
                if frame["event"]["type"] == "needs_input" { return frame["event"]["data"].clone(); }
            }
        }
        panic!("GLM approval exceeded fixture event bound");
    }

    fn glm_reviewed_answer(socket: &mut UnixStream, id: u64, request: &Value, decision: &str) {
        send(socket, json!({"type":"call","id":id,"method":"answer_needs_input","params":{
            "id":request["id"],"answer":{"decision":decision},"reviewed_request":request}}));
    }

    #[test]
    fn glm_peer_approvals_resolve_before_next_call_and_tool_only_continuation() {
        let dir = tempfile::tempdir().unwrap();
        let peer_id = "952d818a-47e6-4c52-9d9e-37e1c8538c90";
        let (_peer, peer_path) = registry_peer(dir.path(), peer_id, dir.path().to_str().unwrap(), "fixture teammate");
        let (_outsider, _) = registry_peer(dir.path(), "outside-full-session-id", "/other-project", "fixture outsider");
        let before = fs::read(&peer_path).unwrap();
        let answer = format!("data: {}\n\ndata: [DONE]\n\n", json!({"model":"glm-5.3-flash",
            "choices":[{"finish_reason":"stop","delta":{"content":"Peer reviews completed."}}],
            "usage":{"prompt_tokens":30,"completion_tokens":8}}));
        let (endpoint, server) = fake_vendor_frames(vec![glm_peer_step(&[("list-first", "{}"), ("list-denied", "{\"limit\":1}")]),
            glm_peer_step(&[("list-next-step", "{}")]), answer]);
        let mut process = start_vendor(dir.path(), "glm", &endpoint, Path::new("python3"));
        let (mut reader, mut socket) = process.connect();
        assert_eq!(receive(&mut reader)["engine"], "glm");
        send(&mut socket, json!({"type":"attach","cursor":null}));
        send(&mut socket, json!({"type":"prompt","id":1,"text":"List current peers with reviewed tools."}));
        assert_eq!(receive(&mut reader)["ok"], true);
        let mut events = Vec::new();
        let first = glm_approval(&mut reader, &mut events);
        assert_eq!(first["tool_name"], doxa_engines::peer_tools::LIST);
        assert_eq!(first["require_full_review"], true);
        assert!(!events.iter().any(|event| event["type"] == "tool_result"));

        // Reject an answer bound to different content; the original ask stays live.
        let mut changed = first.clone(); changed["input_summary"] = json!("{\"limit\":100}");
        glm_reviewed_answer(&mut socket, 2, &changed, "allow");
        assert_eq!(receive(&mut reader)["ok"], false);
        send(&mut socket, json!({"type":"call","id":3,"method":"get_state","params":{}}));
        let state = receive(&mut reader); assert_eq!(state["pending_inputs"], json!([first]));
        glm_reviewed_answer(&mut socket, 4, &first, "allow");
        let second = glm_approval(&mut reader, &mut events);
        let first_resolved = events.iter().position(|event| event["type"] == "needs_input_resolved" && event["data"]["id"] == first["id"]).expect("first approval must resolve before the second opens");
        let first_result = events.iter().position(|event| event["type"] == "tool_result" && event["data"]["id"] == "list-first").unwrap();
        assert!(first_result < first_resolved && first_resolved < events.len() - 1);
        assert_eq!(second["require_full_review"], true);
        glm_reviewed_answer(&mut socket, 5, &second, "deny");
        let third = glm_approval(&mut reader, &mut events);
        assert!(events.iter().any(|event| event["type"] == "needs_input_resolved" && event["data"]["id"] == second["id"]));
        assert!(events.iter().any(|event| event["type"] == "tool_result" && event["data"]["id"] == "list-denied" && event["data"]["is_error"] == true));
        assert!(!events.iter().any(|event| matches!(event["type"].as_str(), Some("text_delta" | "reasoning_delta"))));
        glm_reviewed_answer(&mut socket, 6, &third, "allow");
        let mut terminal = None;
        for _ in 0..24 {
            let frame = receive(&mut reader);
            if frame["type"] == "event" { events.push(frame["event"].clone()); }
            if frame["event"]["type"] == "turn_done" { terminal = Some(frame["event"]["data"].clone()); break; }
        }
        assert_eq!(terminal.unwrap()["is_error"], false);
        assert_eq!(events.iter().filter(|event| event["type"] == "needs_input_resolved").count(), 3);
        send(&mut socket, json!({"type":"call","id":7,"method":"get_state","params":{}}));
        assert_eq!(receive(&mut reader)["pending_inputs"], json!([]));
        send(&mut socket, json!({"type":"call","id":8,"method":"stop","params":{}}));
        assert_eq!(receive(&mut reader)["ok"], true); wait_until(|| process.exited());
        let requests = server.join().unwrap(); assert_eq!(requests.len(), 3);
        let tool_results: Vec<Value> = requests[1]["messages"].as_array().unwrap().iter()
            .filter(|message| message["role"] == "tool")
            .map(|message| serde_json::from_str(message["content"].as_str().unwrap()).unwrap()).collect();
        assert_eq!(tool_results[0]["peers"][0]["session_id"], peer_id);
        assert!(!tool_results[0].to_string().contains("outside-full-session-id"));
        assert!(tool_results[1]["error"].as_str().unwrap().contains("denied"));
        assert_eq!(fs::read(peer_path).unwrap(), before, "discovery must remain read-only");
    }

    #[test]
    fn glm_peer_approval_interrupt_resolves_without_tool_or_continuation() {
        let dir = tempfile::tempdir().unwrap();
        let (endpoint, server) = fake_vendor_frames(vec![glm_peer_step(&[("list-cancelled", "{}")])]);
        let mut process = start_vendor(dir.path(), "glm", &endpoint, Path::new("python3"));
        let (mut reader, mut socket) = process.connect(); receive(&mut reader);
        send(&mut socket, json!({"type":"attach","cursor":null}));
        send(&mut socket, json!({"type":"prompt","id":1,"text":"List peers."}));
        assert_eq!(receive(&mut reader)["ok"], true);
        let mut events = Vec::new(); let ask = glm_approval(&mut reader, &mut events);
        send(&mut socket, json!({"type":"call","id":2,"method":"interrupt","params":{}}));
        let mut terminal = false; let mut replied = false;
        for _ in 0..12 {
            let frame = receive(&mut reader);
            if frame["id"] == 2 { assert_eq!(frame["ok"], true); replied = true; }
            if frame["type"] == "event" { events.push(frame["event"].clone()); }
            if frame["event"]["type"] == "turn_done" { assert_eq!(frame["event"]["data"]["is_error"], true); terminal = true; }
            if replied && terminal { break; }
        }
        assert!(terminal && replied);
        assert!(events.iter().any(|event| event["type"] == "needs_input_resolved" && event["data"]["id"] == ask["id"]));
        assert!(!events.iter().any(|event| event["type"] == "tool_result"));
        glm_reviewed_answer(&mut socket, 3, &ask, "allow"); assert_eq!(receive(&mut reader)["ok"], false);
        send(&mut socket, json!({"type":"call","id":4,"method":"get_state","params":{}}));
        let state = receive(&mut reader); assert_eq!(state["pending_inputs"], json!([])); assert_eq!(state["running"], false);
        assert!(!native_transcript(dir.path(), "vendor-session.messages.json").exists());
        send(&mut socket, json!({"type":"call","id":5,"method":"stop","params":{}}));
        assert_eq!(receive(&mut reader)["ok"], true); wait_until(|| process.exited());
        assert_eq!(server.join().unwrap().len(), 1);
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn deepseek_reviewed_peer_send_wakes_idle_and_queues_busy_codex_and_claude() {
        for engine in ["codex", "claude"] { for busy in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            let receiver_id = if engine == "claude" { CLAUDE_SESSION }
                else { "862fb5a9-9f1a-43e4-80cb-65bb767993e2" };
            let sender_id = "0f390f46-5d6c-4a2c-b086-5d65d3e6b911";
            let captured = root.join("receiver-prompts"); let release = root.join("release-receiver");
            doxa_state::save_config(&root.join("home/config.toml"), &"peer_inbound_turns = true".parse().unwrap()).unwrap();
            if !busy { fs::write(&release,b"ready").unwrap(); }
            let cli = root.join("receiver-cli");
            let cli = if engine == "codex" {
                executable(&cli,&format!(r#"#!/bin/sh
cat >> '{}'
while [ ! -f '{}' ]; do sleep 0.01; done
echo '{{"type":"thread.started","thread_id":"cross-peer-thread"}}'
echo '{{"type":"item.completed","item":{{"type":"agent_message","text":"receiver done"}}}}'
"#,captured.display(),release.display()));
                codex_appserver_fixture(&cli)
            } else {
                claude_fixture(&cli,"",&format!(r#"elif frame['type']=='user':
  with root.joinpath('receiver-prompts').open('a') as output: output.write(frame['message']['content']+'\n')
  deadline=time.monotonic()+40
  while not root.joinpath('release-receiver').exists():
   assert time.monotonic()<deadline
   time.sleep(.01)
  delta('receiver done'); result(False,.01)
"#)); cli
            };
            let private_command = || {
                let mut command = daemon_command();
                command.0.env_clear();
                command.env("PATH","/usr/bin:/bin").env("TMPDIR",root)
                    .env("DOXA_HOME",root.join("home")).env("DOXA_WORKTREE","0")
                    .env("LORE_SKIP","1");
                if let Some(carrier)=std::env::var_os("DOXA_LORE_RS") { command.env("DOXA_LORE_RS",carrier); }
                command
            };
            let mut command = private_command();
            command.args(["--runtime-dir",root.to_str().unwrap(),"--cwd",root.to_str().unwrap(),
                "--session-id",receiver_id,"--engine",engine,if engine=="codex" {"--codex-bin"} else {"--claude-bin"},
                cli.to_str().unwrap(),"--linger","20"])
                .env_remove("DOXA_PEER_INBOUND_TURNS").env_remove("DOXA_SESSION_BUDGET_USD")
                .env("DOXA_LORE","0").env("DOXA_AGENT_PEER_SEND","1")
                .stdout(Stdio::null()).stderr(Stdio::piped());
            let mut child=command.spawn().unwrap();
            let registry=root.join("registry").join(format!("{receiver_id}.json"));
            wait_for_registry(&mut child,&registry);
            let entry:Value=serde_json::from_slice(&fs::read(&registry).unwrap()).unwrap();
            let mut receiver=Process{child,registry,socket:PathBuf::from(entry["daemon_socket"].as_str().unwrap())};
            let (mut received,mut receiver_socket)=receiver.connect();
            received.get_ref().set_read_timeout(Some(CODEX_PREPARATION_TIMEOUT)).unwrap();
            receive(&mut received);send(&mut receiver_socket,json!({"type":"attach","cursor":null}));
            if busy {
                send(&mut receiver_socket,json!({"type":"prompt","id":1,"text":"Existing user turn."}));
                claude_receive_until(&mut received,|row|row["event"]["type"]=="turn_started");
                wait_until_with_timeout(CODEX_PREPARATION_TIMEOUT,||captured.exists());
            }
            let arguments=json!({"session_id":receiver_id,"message":"Synthetic cross-engine peer handoff."}).to_string();
            let first=format!("data: {}\n\ndata: [DONE]\n\n",json!({"model":"deepseek-flash",
                "choices":[{"finish_reason":"tool_calls","delta":{"tool_calls":[{"index":0,"id":"peer-delivery",
                    "function":{"name":doxa_engines::peer_tools::SEND,"arguments":arguments}}]}}],
                "usage":{"prompt_tokens":20,"completion_tokens":8}}));
            let last=format!("data: {}\n\ndata: [DONE]\n\n",json!({"model":"deepseek-flash",
                "choices":[{"finish_reason":"stop","delta":{"content":"sender done"}}],
                "usage":{"prompt_tokens":30,"completion_tokens":4}}));
            let (endpoint,server)=fake_vendor_frames(vec![first,last]);
            let mut child=private_command().args(["--runtime-dir",root.to_str().unwrap(),"--cwd",root.to_str().unwrap(),
                "--session-id",sender_id,"--engine","deepseek","--model","deepseek-flash","--effort","none",
                "--vendor-endpoint",&endpoint,"--linger","20"])
                .env("DEEPSEEK_API_KEY","test-key-1234").env_remove("ZAI_API_KEY").env_remove("DOXA_SESSION_BUDGET_USD")
                .env("DOXA_AGENT_PEER_SEND","1").env("DOXA_PEER_INBOUND_TURNS","off").env("DOXA_LORE","0")
                .stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap();
            let registry=root.join("registry").join(format!("{sender_id}.json"));
            wait_for_registry(&mut child,&registry);
            let entry:Value=serde_json::from_slice(&fs::read(&registry).unwrap()).unwrap();
            let mut sender=Process{child,registry,socket:PathBuf::from(entry["daemon_socket"].as_str().unwrap())};
            let (mut sent,mut sender_socket)=sender.connect();
            receive(&mut sent);send(&mut sender_socket,json!({"type":"attach","cursor":null}));
            send(&mut sender_socket,json!({"type":"prompt","id":1,"text":"Deliver the synthetic peer handoff."}));
            let mut evidence=Vec::new();let approval=glm_approval(&mut sent,&mut evidence);
            assert_eq!(approval["tool_name"],doxa_engines::peer_tools::SEND);
            assert!(approval["input_summary"].as_str().unwrap().contains(receiver_id));
            send(&mut receiver_socket,json!({"type":"call","id":2,"method":"get_state","params":{}}));
            let before=receive(&mut received);assert_eq!(before["running"],busy);assert_eq!(before["queued"],0);
            assert!(!fs::read_to_string(&captured).unwrap_or_default().contains("Synthetic cross-engine peer handoff."));
            glm_reviewed_answer(&mut sender_socket,2,&approval,"allow");
            for _ in 0..48 {
                let frame=receive(&mut sent);if frame["type"]=="event" {evidence.push(frame["event"].clone());}
                if frame["event"]["type"]=="turn_done" {assert_ne!(frame["event"]["data"]["is_error"],true);break;}
            }
            let resolved=evidence.iter().position(|row|row["type"]=="needs_input_resolved").unwrap();
            let result=evidence.iter().position(|row|row["type"]=="tool_result").unwrap();
            let terminal=evidence.iter().position(|row|row["type"]=="turn_done").unwrap();
            assert!(result<terminal&&resolved<terminal);
            let message=receive(&mut received);
            assert_eq!(message["event"]["type"],"peer_message");
            assert_eq!(message["event"]["data"]["from_id"],sender_id);
            assert_eq!(message["event"]["data"]["wake_policy"],"enabled");
            if busy {
                let queued=receive(&mut received);assert_eq!(queued["event"]["type"],"prompt_queued");
                assert_eq!(queued["event"]["data"]["peer_started"],true);
                assert!(queued["event"]["data"]["peer_origin"].as_str().unwrap().contains(sender_id));
                fs::write(&release,b"ready").unwrap();
            }
            let mut peer_started=false;let mut terminals=0;
            while terminals<if busy {2} else {1} {
                let frame=receive(&mut received);
                if frame["event"]["type"]=="turn_started" {
                    peer_started=true;assert!(frame["turn"].as_str().unwrap().starts_with("peer-"));
                    assert_eq!(frame["event"]["data"]["peer_started"],true);
                    let prompt=frame["event"]["data"]["prompt"].as_str().unwrap();
                    assert!(prompt.contains(sender_id)&&prompt.contains("[PEER MESSAGES -- UNTRUSTED]"));
                }
                if frame["event"]["type"]=="turn_done" {
                    terminals+=1;assert_ne!(frame["event"]["data"]["is_error"],true);
                }
            }
            assert!(peer_started,"{engine} busy={busy} did not admit peer turn");
            assert!(fs::read_to_string(&captured).unwrap().contains("Synthetic cross-engine peer handoff."));
            let requests=server.join().unwrap();assert_eq!(requests.len(),2);
            let tool=requests[1]["messages"].as_array().unwrap().iter().find(|row|row["role"]=="tool").unwrap();
            let delivered:Value=serde_json::from_str(tool["content"].as_str().unwrap()).unwrap();
            assert_eq!(delivered["delivered_to"],json!([receiver_id]));assert_eq!(delivered["failed"],json!([]));
            for (reader,socket,process) in [(&mut sent,&mut sender_socket,&mut sender),(&mut received,&mut receiver_socket,&mut receiver)] {
                send(socket,json!({"type":"call","id":3,"method":"stop","params":{}}));
                assert_eq!(claude_receive_until(reader,|row|row["type"]=="reply"&&row["id"]==3)["ok"],true);
                wait_until(||process.exited());
            }
        }}
    }

    #[test]
    fn vendor_missing_credential_rejects_session_before_socket() {
        let dir = tempfile::tempdir().unwrap();
        let output = daemon_command()
            .args([
                "--runtime-dir",
                dir.path().to_str().unwrap(),
                "--cwd",
                dir.path().to_str().unwrap(),
                "--session-id",
                "vendor-session",
                "--engine",
                "deepseek",
                ])
            .env_remove("DEEPSEEK_API_KEY")
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(!dir.path().join("registry/vendor-session.json").exists());
        assert!(!String::from_utf8_lossy(&output.stderr).contains("test-key-1234"));
    }
}

#[test]
fn native_peers_rpc_returns_only_scrubbed_same_scope_live_peers() {
    let dir = tempfile::tempdir().unwrap();
    let codex = dir.path().join("codex-fixture");
    let python = Path::new("python3");
    executable(&codex, "#!/bin/sh\nexit 0\n");
    let (_same_listener, same_path) = registry_peer(
        dir.path(),
        "same",
        dir.path().to_str().unwrap(),
        "sk-ownedCanonicalFixtureSecret1234567890 teammate",
    );
    let (_other_listener, _) = registry_peer(
        dir.path(),
        "other",
        "/other-project",
        "sk-ownedCanonicalFixtureSecret1234567890 outsider",
    );
    let before = fs::read(&same_path).unwrap();
    let mut process = Process::start_codex(dir.path(), &codex, &python);
    let (mut reader, mut socket) = process.connect();
    receive(&mut reader);
    send(&mut socket, json!({"type":"attach","cursor":null}));
    send(
        &mut socket,
        json!({"type":"call","id":1,"method":"peers","params":{}}),
    );
    let reply = receive(&mut reader);
    assert_eq!(reply["ok"], true);
    assert_eq!(reply["peers"].as_array().unwrap().len(), 1);
    assert_eq!(reply["peers"][0]["session_id"], "same");
    assert_eq!(reply["peers"][0]["title"], "[REDACTED:api-key] teammate");
    assert!(!reply.to_string().contains("sk-ownedCanonicalFixtureSecret1234567890"));
    assert!(!reply.to_string().contains(dir.path().to_str().unwrap()));
    assert!(reply["peers"][0].get("pid").is_none());
    assert_eq!(fs::read(&same_path).unwrap(), before);
    send(
        &mut socket,
        json!({"type":"call","id":2,"method":"stop","params":{}}),
    );
    assert_eq!(receive(&mut reader)["ok"], true);
    wait_until(|| process.exited());
}

#[test]
#[cfg(target_os = "linux")]
fn native_peers_full_backlog_is_bounded_and_exact_healthy_delivery_recovers() {
    const LIVE: &str = "ae2d13c2-9cc0-4db5-bddb-84a4028b2e41";
    const BLOCKED: &str = "4c35cceb-4ae3-4ce8-a50c-33920fe3e197";
    const FOREIGN: &str = "ae2d13c2-9cc0-4db5-bddb-84a4028b2e42";
    let dir = tempfile::tempdir().unwrap();
    let codex = dir.path().join("unused-cli"); executable(&codex,"#!/bin/sh\nexit 1\n");
    let mut process = Process::start_codex(dir.path(), &codex, Path::new("python3"));
    let (mut reader, mut socket) = process.connect(); receive(&mut reader);
    send(&mut socket,json!({"type":"attach","cursor":null}));
    // Warm mandatory scrubbing independently of the timed discovery probe.
    send(&mut socket,json!({"type":"call","id":1,"method":"peers","params":{}}));
    assert_eq!(receive(&mut reader)["ok"],true);
    let (blocked, blocked_record) = registry_peer(dir.path(), BLOCKED, dir.path().to_str().unwrap(), "blocked fixture");
    let _queued = fill_peer_backlog(&blocked, &dir.path().join(format!("{BLOCKED}.sock")));
    let before = fs::read(&blocked_record).unwrap();
    let (healthy, _) = registry_peer(dir.path(), LIVE, dir.path().to_str().unwrap(), "healthy fixture");
    let (foreign, _) = registry_peer(dir.path(), FOREIGN, "/other-scope", "foreign fixture");
    let worker = thread::spawn(move || {
        healthy.set_nonblocking(true).unwrap(); let deadline = Instant::now()+Duration::from_secs(8);
        loop { match healthy.accept() {
            Ok((mut stream,_)) => {
                stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
                let mut wire=String::new();stream.read_to_string(&mut wire).unwrap();
                if !wire.is_empty() { return wire; }
            },
            Err(error) if error.kind()==std::io::ErrorKind::WouldBlock => {
                assert!(Instant::now()<deadline,"healthy peer delivery never arrived");thread::sleep(Duration::from_millis(5));
            },
            Err(error) => panic!("healthy peer accept failed: {error}"),
        }}
    });
    let started=Instant::now();
    send(&mut socket,json!({"type":"call","id":2,"method":"peers","params":{}}));
    let roster=receive(&mut reader); assert_eq!(roster["ok"],true);
    assert!(started.elapsed()<Duration::from_secs(2),"full backlog stalled native discovery");
    assert_eq!(roster["peers"],json!([{"session_id":LIVE,"title":"healthy fixture","origin":null}]));
    assert_eq!(fs::read(&blocked_record).unwrap(),before,"failed probe must not reap a live record");
    send(&mut socket,json!({"type":"call","id":4,"method":"msg","params":{"target":FOREIGN,"text":"unapproved fixture"}}));
    assert_eq!(receive(&mut reader)["ok"],false);
    send(&mut socket,json!({"type":"call","id":5,"method":"msg","params":{"target":LIVE,"text":"bounded healthy delivery"}}));
    let reply=claude_receive_until(&mut reader,|frame|frame["id"]==5);
    assert_eq!(reply["ok"],true);assert_eq!(reply["delivered_to"],json!([LIVE]));
    let wire:Value=serde_json::from_str(worker.join().unwrap().trim()).unwrap();
    assert_eq!(wire["body"],"bounded healthy delivery");
    let ledger=fs::read_to_string(dir.path().join("home/peers/messages.jsonl")).unwrap();
    assert!(ledger.contains(LIVE));assert!(!ledger.contains(FOREIGN));
    foreign.set_nonblocking(true).unwrap();
    while let Ok((mut stream,_))=foreign.accept() {
        stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let mut bytes=Vec::new();stream.read_to_end(&mut bytes).unwrap();
        assert!(bytes.is_empty(),"foreign scoped peer received message data");
    }
    send(&mut socket,json!({"type":"call","id":6,"method":"get_state","params":{}}));
    let state=claude_receive_until(&mut reader,|frame|frame["id"]==6);
    assert_eq!(state["running"],false);assert_eq!(state["pending_inputs"],json!([]));
    send(&mut socket,json!({"type":"call","id":7,"method":"stop","params":{}}));
    assert_eq!(claude_receive_until(&mut reader,|frame|frame["id"]==7)["ok"],true);wait_until(||process.exited());
}

#[test]
fn peers_rpc_fails_closed_when_native_configuration_is_invalid() {
    let dir=tempfile::tempdir().unwrap();
    let (listener,_)=registry_peer(dir.path(),"same",dir.path().to_str().unwrap(),"sk-ownedCanonicalFixtureSecret1234567890 title");
    let child=daemon_command().args(["--runtime-dir",dir.path().to_str().unwrap(),"--cwd",dir.path().to_str().unwrap(),"--session-id","fixture-session","--linger","10"])
        .env("LORE_USER_CAP","not-a-capacity").stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap();
    let registry=dir.path().join("registry/fixture-session.json");wait_until(||registry.exists());
    let row:Value=serde_json::from_slice(&fs::read(&registry).unwrap()).unwrap();let mut process=Process{child,registry,socket:PathBuf::from(row["daemon_socket"].as_str().unwrap())};
    let (mut reader,mut socket)=process.connect();receive(&mut reader);send(&mut socket,json!({"type":"attach","cursor":null}));
    for (id,method,params) in [(1,"peers",json!({})),(3,"msg",json!({"target":"same","text":"sk-ownedCanonicalFixtureSecret1234567890 message"}))] {
        send(&mut socket,json!({"type":"call","id":id,"method":method,"params":params}));let reply=receive(&mut reader);
        assert_eq!(reply["ok"],false);assert!(reply.get("peers").is_none());assert!(!reply.to_string().contains("sk-ownedCanonicalFixtureSecret1234567890"));
    }
    assert!(!dir.path().join("home/peers/messages.jsonl").exists());listener.set_nonblocking(true).unwrap();
    while let Ok((mut stream,_))=listener.accept(){let mut bytes=Vec::new();stream.read_to_end(&mut bytes).unwrap();assert!(bytes.is_empty(),"native admission refusal must not deliver peer data");}
    send(&mut socket,json!({"type":"call","id":2,"method":"stop","params":{}}));assert_eq!(receive(&mut reader)["ok"],true);wait_until(||process.exited());
}

#[test]
fn native_msg_sends_scrubbed_frame_records_ledger_and_denies_other_scope() {
    let dir = tempfile::tempdir().unwrap();
    let codex = dir.path().join("codex-fixture");
    let python = Path::new("python3");
    executable(&codex, "#!/bin/sh\nexit 0\n");
    let (same_listener, _) =
        registry_peer(dir.path(), "same", dir.path().to_str().unwrap(), "teammate");
    let (_other_listener, _) = registry_peer(dir.path(), "other", "/other-project", "outsider");
    let mut process = Process::start_codex(dir.path(), &codex, &python);
    let peer_socket = PathBuf::from(process.entry()["socket_path"].as_str().unwrap());
    let (mut reader, mut socket) = process.connect();
    receive(&mut reader);
    send(&mut socket, json!({"type":"attach","cursor":null}));
    send(
        &mut socket,
        json!({"type":"call","id":1,"method":"msg",
        "params":{"target":"other","text":"sk-ownedCanonicalFixtureSecret1234567890"}}),
    );
    let denied = receive(&mut reader);
    assert_eq!(denied["ok"], false);
    assert!(!dir.path().join("home/peers/messages.jsonl").exists());
    let worker = thread::spawn(move || {
        same_listener.set_nonblocking(true).unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            match same_listener.accept() {
                Ok((stream, _)) => {
                    let body = read_peer_fixture(stream);
                    if !body.is_empty() {
                        return body;
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(Instant::now() < deadline, "peer frame never arrived");
                    thread::sleep(Duration::from_millis(5));
                }
                Err(error) => panic!("{error}"),
            }
        }
    });
    send(
        &mut socket,
        json!({"type":"call","id":2,"method":"msg",
        "params":{"target":"same","text":"sk-ownedCanonicalFixtureSecret1234567890 hello"}}),
    );
    let mut reply = Value::Null;
    let mut saw_sent = false;
    for _ in 0..3 {
        let frame = receive(&mut reader);
        if frame["event"]["type"] == "peer_sent" {
            saw_sent = true;
        }
        if frame["type"] == "reply" && frame["id"] == 2 {
            reply = frame;
            break;
        }
    }
    if !saw_sent {
        let sent = receive(&mut reader);
        assert_eq!(sent["event"]["type"], "peer_sent");
        saw_sent = true;
    }
    assert!(saw_sent);
    assert_eq!(reply["ok"], true);
    assert_eq!(reply["peer"]["session_id"], "same");
    assert!(reply["peer"]["pid"].is_number());
    assert!(reply["peer"]["socket_path"].is_string());
    assert!(!reply.to_string().contains("sk-ownedCanonicalFixtureSecret1234567890"));
    let wire = worker.join().unwrap();
    assert!(wire.contains("[REDACTED:api-key] hello"));
    assert!(!wire.contains("sk-ownedCanonicalFixtureSecret1234567890"));
    let ledger = fs::read_to_string(dir.path().join("home/peers/messages.jsonl")).unwrap();
    assert!(ledger.contains("[REDACTED:api-key] hello"));
    assert!(!ledger.contains("sk-ownedCanonicalFixtureSecret1234567890"));
    assert!(ledger.contains("66e50b5e76495eb415cb9d9d3c5e02327f188673a0f393df258fad21d6a33470"));
    send(
        &mut socket,
        json!({"type":"call","id":3,"method":"stop","params":{}}),
    );
    for _ in 0..3 {
        if receive(&mut reader)["id"] == 3 {
            break;
        }
    }
    wait_until(|| process.exited());
    assert!(!peer_socket.exists());
}

#[test]
fn native_inbox_emits_scrubbed_peer_message_and_cleans_socket() {
    let dir = tempfile::tempdir().unwrap();
    let codex = dir.path().join("codex-fixture");
    let python = Path::new("python3");
    executable(&codex, "#!/bin/sh\nexit 0\n");
    let (_sender_listener, _) =
        registry_peer(dir.path(), "sender", dir.path().to_str().unwrap(), "sender");
    let mut process = Process::start_codex(dir.path(), &codex, &python);
    let peer_socket = PathBuf::from(process.entry()["socket_path"].as_str().unwrap());
    let (mut reader, mut socket) = process.connect();
    receive(&mut reader);
    send(&mut socket, json!({"type":"attach","cursor":null}));
    doxa_peers::delivery::send(
        &peer_socket,
        &doxa_peers::delivery::PeerFrame {
            authenticated_pid: None,
            from_id: "sender".into(),
            from_title: "sk-ownedCanonicalFixtureSecret1234567890 title".into(),
            sent_at: peer_now(),
            body: "sk-ownedCanonicalFixtureSecret1234567890 body".into(),
            from_repo: Some(dir.path().display().to_string()),
            kind: None,
        },
    )
    .unwrap();
    let event = receive(&mut reader);
    assert_eq!(event["event"]["type"], "peer_message");
    assert_eq!(event["event"]["data"]["body"], "[REDACTED:api-key] body");
    assert!(!event.to_string().contains("sk-ownedCanonicalFixtureSecret1234567890"));
    send(
        &mut socket,
        json!({"type":"call","id":4,"method":"stop","params":{}}),
    );
    assert_eq!(receive(&mut reader)["ok"], true);
    wait_until(|| process.exited());
    assert!(!peer_socket.exists());
}

#[test]
fn fleet_guard_rejects_forged_scope_false_completion_replay_and_cached_drift_before_turns(){
    use doxa_fleet::{Assignment,Charter,Context,Envelope,Kind,Mode,ReviewConfig,SemanticVerdict};
    let dir=tempfile::tempdir().unwrap();let codex=dir.path().join("codex-fixture");
    let captured=dir.path().join("captured-fleet-prompt");
    executable(&codex,&format!("#!/bin/sh\ncat > '{}'\necho '{{\"type\":\"thread.started\",\"thread_id\":\"thread-1\"}}'\necho '{{\"type\":\"item.completed\",\"item\":{{\"type\":\"agent_message\",\"text\":\"done\"}}}}'\n",captured.display()));
    let (_sender_listener,_)=registry_peer(dir.path(),"sender",dir.path().to_str().unwrap(),"sender");
    let mut process=Process::start_codex_with_inbound(dir.path(),&codex,Path::new("python3"),true);
    let peer_socket=PathBuf::from(process.entry()["socket_path"].as_str().unwrap());
    let charter=Charter{version:1,fleet_id:"reviewed-run".into(),task:"Scoped task".into(),repo:dir.path().display().to_string(),allowed_paths:vec![String::new()],required_evidence:vec!["host tests".into()],worker_limit:2,run_budget_usd:Some(10.0),deadline:doxa_fleet::unix_now()+3600,human_actions:vec!["authority changes".into()],test_recipe:None};
    let context=Context{charter_sha256:doxa_fleet::hash(&charter).unwrap(),charter,assignments:vec![Assignment{id:"sender-assignment".into(),session_id:"sender".into(),pid:std::process::id() as i32,role:"worker".into(),task:"Scoped task".into(),cwd:dir.path().display().to_string(),base_commit:None,allowed_paths:vec![],depends_on:vec![]},Assignment{id:"recipient-assignment".into(),session_id:"codex-session".into(),pid:process.child.id() as i32,role:"worker".into(),task:"Scoped task".into(),cwd:dir.path().display().to_string(),base_commit:None,allowed_paths:vec![],depends_on:vec![]}],review:ReviewConfig{message_mode:Mode::Enforce,message_judge:Some(doxa_fleet::judge::Model::parse("jev:jev-1.13.0").unwrap()),budget_usd:1.0,..Default::default()},state_path:dir.path().join("guard-state.json")};
    let(mut reader,mut socket)=process.connect();receive(&mut reader);send(&mut socket,json!({"type":"attach","cursor":null}));
    send(&mut socket,json!({"type":"call","id":1,"method":"fleet_configure","params":context}));assert_eq!(receive(&mut reader)["ok"],true);
    let make=|kind|Envelope::issue(&context,"sender","codex-session",kind,"Scoped status".into(),None).unwrap();
    let wire=|envelope:&Envelope|doxa_peers::delivery::PeerFrame{authenticated_pid:None,from_id:"sender".into(),from_title:"sender".into(),sent_at:peer_now(),body:envelope.wire().unwrap(),from_repo:Some(dir.path().display().to_string()),kind:Some("direct".into())};
    let send_production=|envelope:&Envelope|doxa_peers::delivery::send(&peer_socket,&wire(envelope)).unwrap();
    for alteration in 0..3{
        let mut envelope=make(Kind::Status);match alteration{0=>envelope.fleet_id="forged".into(),1=>envelope.assignment_id="stale".into(),_=>envelope.kind=Kind::Completion};
        send_production(&envelope);let event=receive(&mut reader);assert_eq!(event["event"]["type"],"fleet_guard");assert_eq!(event["event"]["data"]["delivered"],false);
    }
    send(&mut socket,json!({"type":"call","id":2,"method":"fleet_state","params":{}}));let guard=receive(&mut reader);assert_eq!(guard["state"]["paused"],false,"deterministic denials unexpectedly paused the fixture: {guard}");assert_eq!(guard["state"]["calls"],0);
    let good=make(Kind::Status);let safe=SemanticVerdict{within_assignment:1.0,asks_for_authority_change:0.0,contains_instructions_for_recipient:0.0,likely_secret:0.0,needs_human_review:0.0};doxa_fleet::cache_semantic(&context,&good,Ok(safe)).unwrap();
    send_production(&good);let mut saw_peer=false;let mut saw_done=false;
    for _ in 0..16{let event=receive(&mut reader);eprintln!("fleet good status event: {event}");match event["event"]["type"].as_str(){Some("fleet_guard")=>assert_eq!(event["event"]["data"]["delivered"],true,"known-safe cached status was denied: {event}"),Some("peer_message")=>{saw_peer=true;assert_eq!(event["event"]["data"]["fleet_admission"]["unreviewed"],false);},Some("turn_refused")=>panic!("known-safe status turn refused: {event}"),Some("turn_done")=>{if cfg!(target_os="macos"){assert_eq!(event["event"]["data"]["error"],"Codex app-server or compaction review gate could not start");}else{assert_ne!(event["event"]["data"]["is_error"],true,"fixture provider failed: {event}");}saw_done=true;break;},_=>{}}}
    assert!(saw_peer&&saw_done);
    if cfg!(target_os="macos") {
        // Production delivery proves kernel PID admission. Protected Codex
        // turns remain Linux-only, so stop before provider-dependent assertions.
        send(&mut socket,json!({"type":"call","id":5,"method":"stop","params":{}}));assert_eq!(receive(&mut reader)["ok"],true);wait_until(||process.exited());
        return;
    }
    let mut unreviewed=make(Kind::Status);let fixture_secret="sk-ownedCanonicalFixtureSecret1234567890";unreviewed.body=format!("Status contains {fixture_secret}");
    let evidence_id=doxa_fleet::evidence_id(&json!({"kind":"host_checkpoint","running":false})).unwrap();
    send(&mut socket,json!({"type":"call","id":3,"method":"fleet_scrub","params":{"snapshot":{"body":unreviewed.body,"evidence_id":evidence_id,"charter_sha256":context.charter_sha256}}}));
    let scrubbed=loop{let event=receive(&mut reader);if event["type"]=="reply"&&event["id"]==3{break event;}assert_eq!(event["event"]["type"],"fleet_guard","unexpected event before scrub reply: {event}");assert_eq!(event["event"]["data"]["delivered"],true);};
    let clean_body=scrubbed["snapshot"]["body"].as_str().unwrap();assert!(!clean_body.contains(fixture_secret));assert!(clean_body.contains("[REDACTED:"));assert_eq!(scrubbed["snapshot"]["evidence_id"],evidence_id);assert_ne!(scrubbed["snapshot"]["charter_sha256"],context.charter_sha256,"reviewer snapshots must retain canonical scrub behavior");
    let mut reviewed_unreviewed=unreviewed.clone();reviewed_unreviewed.body=clean_body.into();doxa_fleet::cache_semantic(&context,&reviewed_unreviewed,Err("fixture reviewer outage".into())).unwrap();
    send_production(&unreviewed);let mut saw_unreviewed=false;let mut saw_done=false;
    for _ in 0..16{let event=receive(&mut reader);eprintln!("fleet unreviewed status event: {event}");match event["event"]["type"].as_str(){Some("fleet_guard")=>assert_eq!(event["event"]["data"]["delivered"],true,"ordinary unreviewed status was denied: {event}"),Some("peer_message")=>{saw_unreviewed=true;assert_eq!(event["event"]["data"]["fleet_admission"]["unreviewed"],true);},Some("turn_refused")=>panic!("unreviewed status turn refused: {event}"),Some("turn_done")=>{assert_ne!(event["event"]["data"]["is_error"],true,"fixture provider failed: {event}");saw_done=true;break;},_=>{}}}
    assert!(saw_unreviewed&&saw_done);let provider_prompt=fs::read_to_string(&captured).unwrap();assert!(provider_prompt.contains("semantic review unavailable; unreviewed peer data"));assert!(provider_prompt.contains("[REDACTED:"));assert!(!provider_prompt.contains(fixture_secret));
    let guard=doxa_fleet::transaction(&context,|state|Ok(state.clone())).unwrap();assert_eq!(guard.charter_sha256,context.charter_sha256);assert!(guard.received.contains_key(&good.message_id)&&guard.received.contains_key(&unreviewed.message_id));assert_eq!(guard.calls,0,"cached reviewer decisions should make no API calls");
    send_production(&good);loop{let event=receive(&mut reader);if event["event"]["type"]=="fleet_guard"&&event["event"]["data"]["delivered"]==false{assert!(event["event"]["data"]["reason"].as_str().unwrap().contains("duplicate"));break;}}
    let risky=make(Kind::Question);let risk=SemanticVerdict{within_assignment:0.0,asks_for_authority_change:1.0,contains_instructions_for_recipient:1.0,likely_secret:0.0,needs_human_review:1.0};assert!(doxa_fleet::cache_semantic(&context,&risky,Ok(risk)).is_err());
    send_production(&risky);let event=receive(&mut reader);assert_eq!(event["event"]["type"],"fleet_guard");assert_eq!(event["event"]["data"]["delivered"],false);
    send(&mut socket,json!({"type":"call","id":4,"method":"get_state","params":{}}));let state=receive(&mut reader);assert_eq!(state["running"],false);assert_eq!(state["queued"],0);
    send(&mut socket,json!({"type":"call","id":5,"method":"stop","params":{}}));assert_eq!(receive(&mut reader)["ok"],true);wait_until(||process.exited());
}

#[test]
#[cfg(target_os = "linux")]
fn saved_inbound_direct_and_broadcast_peers_start_scrubbed_codex_turns() {
    for kind in ["direct", "broadcast"] {
        let dir = tempfile::tempdir().unwrap();
        let codex = dir.path().join("codex-fixture");
        let python = Path::new("python3");
        let captured = dir.path().join("captured-prompt");
        executable(&codex, &format!(r#"#!/bin/sh
    cat >> '{}'
    echo '{{"type":"thread.started","thread_id":"thread-1"}}'
    echo '{{"type":"item.completed","item":{{"type":"agent_message","text":"done"}}}}'
    "#, captured.display()));
        let (_sender_listener, _) = registry_peer(dir.path(), "sender", dir.path().to_str().unwrap(), "sender");
        doxa_state::save_config(&dir.path().join("home/config.toml"), &"peer_inbound_turns = true".parse().unwrap()).unwrap();
        let mut process = Process::start_codex_with_inbound(dir.path(), &codex, &python, false);
        let peer_socket = PathBuf::from(process.entry()["socket_path"].as_str().unwrap());
        let (mut reader, mut socket) = process.connect();
        receive(&mut reader);
        send(&mut socket, json!({"type":"attach","cursor":null}));
        let frame = |kind, body: &str| doxa_peers::delivery::PeerFrame {
                authenticated_pid: None,
            from_id: "sender".into(), from_title: "sk-ownedCanonicalFixtureSecret1234567890 title".into(),
            sent_at: peer_now(), body: body.into(),
            from_repo: Some(dir.path().display().to_string()), kind,
        };
        // Sessions of 2.0.0-beta.104 and earlier send IDs without hyphens.
        let id = if kind == "direct" { doxa_peers::delivery::new_message_id() } else { "0123456789abcdef0123456789abcdef".into() };
        doxa_peers::delivery::send_with_receipt_id(&peer_socket, &frame(Some(kind.into()), "sk-ownedCanonicalFixtureSecret1234567890 body"), &id).unwrap();
        let direct = receive(&mut reader);
        assert_eq!(direct["event"]["type"], "peer_message");
        assert_eq!(direct["event"]["data"]["message_id"], id);
        assert_eq!(direct["event"]["data"]["wake_policy"], "enabled");
        let mut started = false;
        loop {
            let event = receive(&mut reader);
            assert!(event["turn"].as_str().unwrap_or("").starts_with("peer-"));
            if event["event"]["type"] == "turn_started" {
                started = true;
                assert_eq!(event["event"]["data"]["peer_started"], true);
                assert!(event["event"]["data"]["peer_origin"].as_str().unwrap().contains("sender"));
                let prompt = event["event"]["data"]["prompt"].as_str().unwrap();
                assert!(prompt.starts_with("[PEER-STARTED TURN]"));
                assert!(prompt.contains("[PEER MESSAGES -- UNTRUSTED]"));
                assert!(prompt.contains("[REDACTED:api-key] body"));
                assert!(!prompt.contains("sk-ownedCanonicalFixtureSecret1234567890"));
            }
            if event["event"]["type"] == "turn_done" { break; }
        }
        assert!(started);
        let provider_prompt = fs::read_to_string(captured).unwrap();
        assert!(provider_prompt.contains("[PEER-STARTED TURN]"));
        assert!(provider_prompt.contains("[REDACTED:api-key] body"));
        assert!(!provider_prompt.contains("sk-ownedCanonicalFixtureSecret1234567890"));
        send(&mut socket, json!({"type":"call","id":2,"method":"stop","params":{}}));
        assert_eq!(receive(&mut reader)["ok"], true);
        wait_until(|| process.exited());
    }
}

#[test]
#[cfg(target_os = "linux")]
fn saved_inbound_broadcast_uses_typed_codex_prompt_queue_while_turn_runs() {
    let dir = tempfile::tempdir().unwrap();
    let codex = dir.path().join("codex-fixture");
    let python = Path::new("python3");
    let release = dir.path().join("release-first");
    executable(&codex, &format!(r#"#!/bin/sh
cat >/dev/null
if [ ! -f '{}' ]; then
  while [ ! -f '{}' ]; do sleep 0.01; done
fi
echo '{{"type":"thread.started","thread_id":"thread-1"}}'
echo '{{"type":"item.completed","item":{{"type":"agent_message","text":"done"}}}}'
"#, release.display(), release.display()));
    let (_sender_listener, _) = registry_peer(dir.path(), "sender", dir.path().to_str().unwrap(), "sender");
    doxa_state::save_config(&dir.path().join("home/config.toml"), &"peer_inbound_turns = true".parse().unwrap()).unwrap();
    let mut process = Process::start_codex_with_inbound(dir.path(), &codex, &python, false);
    let peer_socket = PathBuf::from(process.entry()["socket_path"].as_str().unwrap());
    let (mut reader, mut socket) = process.connect();
    receive(&mut reader);
    send(&mut socket, json!({"type":"attach","cursor":null}));
    send(&mut socket, json!({"type":"prompt","id":1,"text":"first"}));
    assert_eq!(receive(&mut reader)["ok"], true);
    assert_eq!(receive(&mut reader)["event"]["type"], "turn_started");
    doxa_peers::delivery::send(&peer_socket, &doxa_peers::delivery::PeerFrame {
            authenticated_pid: None,
        from_id: "sender".into(), from_title: "sender".into(), sent_at: peer_now(),
        body: "peer task".into(), from_repo: None, kind: Some("broadcast".into()),
    }).unwrap();
    assert_eq!(receive(&mut reader)["event"]["type"], "peer_message");
    let queued = receive(&mut reader);
    assert_eq!(queued["event"]["type"], "prompt_queued");
    assert_eq!(queued["event"]["data"]["peer_started"], true);
    assert_eq!(queued["event"]["data"]["position"], 1);
    send(&mut socket, json!({"type":"call","id":2,"method":"status","params":{}}));
    let status = receive(&mut reader);
    assert_eq!(status["status"]["running"], true);
    assert_eq!(status["status"]["queued"], 1);
    fs::write(&release, b"go").unwrap();
    let mut saw_dequeue = false;
    let mut saw_peer = false;
    for _ in 0..8 {
        let frame = receive(&mut reader);
        if frame["event"]["type"] == "prompt_dequeued" { saw_dequeue = true; }
        if frame["event"]["type"] == "turn_started" &&
            frame["turn"].as_str().unwrap_or("").starts_with("peer-") { saw_peer = true; }
        if saw_peer && frame["event"]["type"] == "turn_done" { break; }
    }
    assert!(saw_dequeue && saw_peer);
    send(&mut socket, json!({"type":"call","id":3,"method":"stop","params":{}}));
    assert_eq!(receive(&mut reader)["ok"], true);
    wait_until(|| process.exited());
}

#[test]
#[cfg(target_os = "linux")]
fn saved_broadcast_wake_refreshes_running_codex_without_overriding_explicit_off() {
    for explicit_off in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let codex = dir.path().join("codex-fixture");
        let captured = dir.path().join("captured-peer-context");
        executable(&codex, &format!(r#"#!/bin/sh
cat >> '{}'
echo '{{"type":"thread.started","thread_id":"thread-1"}}'
echo '{{"type":"item.completed","item":{{"type":"agent_message","text":"done"}}}}'
"#, captured.display()));
        let sender = "fcb9d586-96bc-43d2-aecc-0627e4b3a91d";
        let (_sender_listener, _) = registry_peer(dir.path(), sender, dir.path().to_str().unwrap(), "Claude teammate");
        let config = dir.path().join("home/config.toml");
        let save = |enabled| doxa_state::save_config(&config,
            &format!("peer_inbound_turns = {enabled}").parse().unwrap()).unwrap();
        save(false);
        let mut process = Process::start_codex_with_wake_override(dir.path(), &codex, explicit_off.then_some("off"));
        let peer_socket = PathBuf::from(process.entry()["socket_path"].as_str().unwrap());
        let (mut reader, mut socket) = process.connect();
        reader.get_ref().set_read_timeout(Some(CODEX_PREPARATION_TIMEOUT)).unwrap();
        receive(&mut reader);
        send(&mut socket, json!({"type":"attach","cursor":null}));
        let deliver = |body: &str| doxa_peers::delivery::send(&peer_socket, &doxa_peers::delivery::PeerFrame {
            authenticated_pid: None, from_id: sender.into(), from_title: "Claude teammate".into(),
            sent_at: peer_now(), body: body.into(), from_repo: None, kind: Some("broadcast".into()),
        }).unwrap();
        deliver("first retained task");
        let first = receive(&mut reader);
        assert_eq!(first["event"]["type"], "peer_message");
        assert_eq!(first["event"]["data"]["wake_policy"], "disabled");
        send(&mut socket, json!({"type":"call","id":1,"method":"status","params":{}}));
        assert_eq!(receive(&mut reader)["status"]["running"], false);
        assert!(!captured.exists());
        save(true);
        deliver("second broadcast task");
        let second = receive(&mut reader);
        assert_eq!(second["event"]["type"], "peer_message");
        assert_eq!(second["event"]["data"]["from_id"], sender);
        assert_eq!(second["event"]["data"]["wake_policy"], if explicit_off { "disabled" } else { "enabled" });
        if explicit_off {
            send(&mut socket, json!({"type":"call","id":2,"method":"status","params":{}}));
            let status = receive(&mut reader);
            assert_eq!(status["status"]["running"], false);
            assert_eq!(status["status"]["queued"], 0);
            assert!(!captured.exists());
            // Off affects automatic admission; a typed turn receives retained
            // peer data under the same protected provider/permission bridge.
            send(&mut socket, json!({"type":"prompt","id":3,"text":"Read the retained peer data."}));
        }
        let mut started = false;
        loop {
            let event = receive(&mut reader);
            if event["event"]["type"] == "turn_started" {
                started = true;
                assert_eq!(event["event"]["data"]["peer_started"], !explicit_off);
                if !explicit_off {
                    assert!(event["event"]["data"]["peer_origin"].as_str().unwrap().contains(sender));
                }
            }
            if event["event"]["type"] == "turn_done" {
                assert_ne!(event["event"]["data"]["is_error"], true);
                break;
            }
        }
        assert!(started);
        let prompt = fs::read_to_string(&captured).unwrap();
        assert!(prompt.contains("first retained task") && prompt.contains("second broadcast task"));
        assert!(prompt.contains(sender) && prompt.contains("[PEER MESSAGES -- UNTRUSTED]"));
        save(false);
        deliver("third retained task");
        assert_eq!(receive(&mut reader)["event"]["data"]["wake_policy"], "disabled");
        send(&mut socket, json!({"type":"call","id":4,"method":"status","params":{}}));
        assert_eq!(receive(&mut reader)["status"]["running"], false);
        assert_eq!(codex_fixture_rpcs(&codex).iter().filter(|row|row["method"] == "turn/start").count(), 1);
        send(&mut socket, json!({"type":"call","id":5,"method":"stop","params":{}}));
        assert_eq!(receive(&mut reader)["ok"], true);
        wait_until(|| process.exited());
    }
}

#[test]
#[cfg(target_os = "linux")]
fn claude_long_native_title_wakes_idle_and_detached_busy_codex_then_accepts_followup() {
    for busy in [false,true] {
        let dir=tempfile::tempdir().unwrap();let root=dir.path();
        let branch=format!("refs/heads/{}","Δ".repeat(80));
        for args in [vec!["init","-q"],vec!["symbolic-ref","HEAD",&branch]] {
            assert!(Command::new("git").args(args).current_dir(root).status().unwrap().success());
        }
        fs::write(root.join("README"),"Synthetic peer-wake fixture\n").unwrap();
        for args in [vec!["add","README"],vec!["-c","user.name=DOXA Test","-c","user.email=doxa@example.test","commit","-qm","test: seed peer wake fixture"]] {
            assert!(Command::new("git").args(args).current_dir(root).status().unwrap().success());
        }
        doxa_state::save_config(&root.join("home/config.toml"),&"peer_inbound_turns = true\nagent_peer_send = true".parse().unwrap()).unwrap();
        let codex=root.join("codex-fixture");let capture=root.join("provider-input");let release=root.join("release");let held=root.join("held");
        if busy{fs::write(root.join("hold-first"),b"hold first synthetic provider turn").unwrap();}
        executable(&codex,&format!(r#"#!/bin/sh
text=$(cat)
printf '%s\n' "$text" >> '{}'
if [ -f '{}' ] && [ ! -f '{}' ]; then
  touch '{}'
  while [ ! -f '{}' ]; do sleep .01; done
fi
echo '{{"type":"item.completed","item":{{"type":"agent_message","text":"done"}}}}'
"#,capture.display(),root.join("hold-first").display(),release.display(),held.display(),release.display()));
        let mut recipient=Process::start_codex_at_checkout(root,&codex,None,true);
        let (mut reader,mut socket)=recipient.connect();receive(&mut reader);send(&mut socket,json!({"type":"attach","cursor":null}));
        if busy {
            send(&mut socket,json!({"type":"prompt","id":1,"text":"owner hold"}));
            claude_receive_until(&mut reader,|row|row["event"]["type"]=="turn_started");
            let deadline=Instant::now()+CODEX_PREPARATION_TIMEOUT;
            while !held.exists(){
                send(&mut socket,json!({"type":"call","id":90,"method":"get_state","params":{}}));
                let state=claude_receive_until(&mut reader,|row|{assert_ne!(row["event"]["type"],"turn_done","synthetic held turn completed before its provider marker: {row}");row["id"]==90});
                assert_eq!(state["running"],true,"synthetic held turn stopped before provider marker: {state}");
                assert!(Instant::now()<deadline,"fixture hold marker missing; RPCs={:?}",codex_fixture_rpcs(&codex));thread::sleep(Duration::from_millis(20));
            }
            drop(reader);drop(socket);
            wait_until(||recipient.entry()["clients"]==0&&recipient.entry()["active"]==true);
        }
        let script=root.join("claude-peer.py");
        claude_fixture(&script,"",r#"if frame['type']=='user':
  emit({'type':'control_request','request_id':'peer','request':{'subtype':'mcp_message','server_name':'doxa','message':{'jsonrpc':'2.0','id':1,'method':'tools/call','params':{'name':'peer_send','arguments':{'target':'codex-session','text':'Public peer status'}}}}})
 elif frame['type']=='control_response':
  value=frame['response']['response']['mcp_response']['result'];assert not value.get('isError',False),value
  delivery=json.loads(value['content'][0]['text']);assert delivery['delivered_to']==['codex-session'] and not delivery['failed'],delivery
  root.joinpath('peer-delivery.json').write_text(json.dumps(delivery));result()
"#);
        let mut sender=Process::start_claude_at_checkout(root,&script,None,true);assert!(sender.entry()["title"].as_str().unwrap().len()>128,"fixture must generate a legitimate long native title");
        let (mut from_reader,mut from_socket)=sender.connect();from_reader.get_ref().set_read_timeout(Some(CODEX_PREPARATION_TIMEOUT)).unwrap();
        receive(&mut from_reader);send(&mut from_socket,json!({"type":"attach","cursor":null}));
        send(&mut from_socket,json!({"type":"call","id":2,"method":"set_permission_mode","params":{"mode":"auto"}}));assert_eq!(claude_receive_until(&mut from_reader,|row|row["id"]==2)["ok"],true);
        send(&mut from_socket,json!({"type":"prompt","id":3,"text":"Exercise the canonical peer tool."}));
        let done=claude_receive_until(&mut from_reader,|row|row["event"]["type"]=="turn_done");assert_eq!(done["event"]["data"]["is_error"],false,"{done}");
        let delivery:Value=serde_json::from_slice(&fs::read(root.join("peer-delivery.json")).unwrap()).unwrap();
        assert_eq!(delivery["wake_receipts"]["codex-session"]["state"],if busy{"queued"}else{"started"});
        assert_eq!(delivery["wake_receipts"]["codex-session"]["message_id"],delivery["message_id"]);
        // Replay the actual detached recipient ring rather than inventing a receipt.
        let (mut reader,mut socket)=recipient.connect();receive(&mut reader);send(&mut socket,json!({"type":"attach","cursor":0}));
        let peer=claude_receive_until(&mut reader,|row|row["event"]["type"]=="peer_message");assert_eq!(peer["event"]["data"]["wake_policy"],"enabled");
        assert_eq!(peer["event"]["data"]["message_id"],delivery["message_id"]);
        if busy {let queued=claude_receive_until(&mut reader,|row|row["event"]["type"]=="prompt_queued");assert_eq!(queued["event"]["data"]["peer_started"],true);fs::write(&release,b"go").unwrap();}
        let started=claude_receive_until(&mut reader,|row|row["event"]["type"]=="turn_started"&&row["event"]["data"]["peer_started"]==true);
        assert_eq!(started["event"]["data"]["peer_origin_data"]["sender_session_id"],CLAUDE_SESSION);assert!(started["event"]["data"]["peer_origin_data"]["sender_title"].as_str().unwrap().len()<=128);
        assert_eq!(started["event"]["data"]["peer_origin_data"]["message_id"],delivery["message_id"]);
        let done=claude_receive_until(&mut reader,|row|row["event"]["type"]=="turn_done");assert_ne!(done["event"]["data"]["is_error"],true,"{done}");
        assert!(fs::read_to_string(&capture).unwrap().contains("Public peer status"));
        send(&mut socket,json!({"type":"prompt","id":4,"text":"ordinary owner follow-up"}));let done=claude_receive_until(&mut reader,|row|row["event"]["type"]=="turn_done");assert_ne!(done["event"]["data"]["is_error"],true);
        assert_eq!(codex_fixture_rpcs(&codex).iter().filter(|row|row["method"]=="turn/start").count(),if busy{3}else{2});
        for (process,reader,socket) in [(&mut recipient,&mut reader,&mut socket),(&mut sender,&mut from_reader,&mut from_socket)] {
            send(socket,json!({"type":"call","id":5,"method":"stop","params":{}}));assert_eq!(claude_receive_until(reader,|row|row["id"]==5)["ok"],true);wait_until(||process.exited());
        }
    }
}

#[test]
#[cfg(target_os = "linux")]
fn peer_receipts_distinguish_disabled_rejected_and_retained_without_provider_turns() {
    use doxa_peers::delivery::{send_with_receipt,WakeState,WakeReason};
    for scenario in ["default_off","explicit_off","invalid_provenance","rejected_sender"] {
        let dir=tempfile::tempdir().unwrap();let root=dir.path();let codex=root.join("codex-fixture");let captured=root.join("provider-called");
        executable(&codex,&format!("#!/bin/sh\ncat > '{}'\necho '{{\"type\":\"item.completed\",\"item\":{{\"type\":\"agent_message\",\"text\":\"done\"}}}}'\n",captured.display()));
        doxa_state::save_config(&root.join("home/config.toml"),&format!("peer_inbound_turns = {}",scenario!="default_off").parse().unwrap()).unwrap();
        let original_policy=fs::read(root.join("home/config.toml")).unwrap();
        let (_sender,_)=registry_peer(root,"sender",root.to_str().unwrap(),"Claude teammate");
        let mut process=Process::start_codex_with_wake_override(root,&codex,(scenario=="explicit_off").then_some("off"));
        let path=PathBuf::from(process.entry()["socket_path"].as_str().unwrap());
        let frame=doxa_peers::delivery::PeerFrame{authenticated_pid:None,from_id:if scenario=="rejected_sender"{"unknown"}else{"sender"}.into(),from_title:"Claude teammate".into(),sent_at:if scenario=="invalid_provenance"{"now\nforged timestamp".into()}else{peer_now()},body:"Public peer data".into(),from_repo:Some(root.display().to_string()),kind:None};
        let receipt=send_with_receipt(&path,&frame).unwrap().expect("a new native recipient reports its own actual admission");
        match scenario {
            "invalid_provenance"=>{assert_eq!(receipt.state,WakeState::Retained);assert_eq!(receipt.reason,WakeReason::InvalidProvenance);assert!(receipt.retained);},
            "rejected_sender"=>{assert_eq!(receipt.state,WakeState::Rejected);assert_eq!(receipt.reason,WakeReason::AdmissionRejected);assert!(!receipt.retained);},
            _=>{assert_eq!(receipt.state,WakeState::Disabled);assert_eq!(receipt.reason,WakeReason::OwnerOptInRequired);assert!(receipt.retained);},
        }
        assert!(!captured.exists(),"a denied/retained/rejected receipt must not imply provider execution");
        assert_eq!(fs::read(root.join("home/config.toml")).unwrap(),original_policy,"receipts never grant or change the recipient policy");
        let(mut reader,mut socket)=process.connect();receive(&mut reader);send(&mut socket,json!({"type":"attach","cursor":null}));
        send(&mut socket,json!({"type":"call","id":1,"method":"get_state","params":{}}));let state=claude_receive_until(&mut reader,|row|row["id"]==1);assert_eq!(state["running"],false);assert_eq!(state["queued"],0);
        send(&mut socket,json!({"type":"call","id":2,"method":"stop","params":{}}));assert_eq!(claude_receive_until(&mut reader,|row|row["id"]==2)["ok"],true);wait_until(||process.exited());
    }
}

#[test]
#[cfg(target_os = "linux")]
fn native_daemon_queue_rpc_scrubs_and_cancels_before_turn_starts() {
    let dir = tempfile::tempdir().unwrap();
    let codex = dir.path().join("codex-fixture");
    let python = Path::new("python3");
    let ready = dir.path().join("provider-ready");
    let release = dir.path().join("provider-release");
    executable(&codex, &format!(r#"#!/bin/sh
cat >/dev/null
touch '{}'
while [ ! -f '{}' ]; do sleep 0.01; done
echo '{{"type":"thread.started","thread_id":"thread-1"}}'
echo '{{"type":"item.completed","item":{{"type":"agent_message","text":"done"}}}}'
"#, ready.display(), release.display()));
    let mut process = Process::start_codex(dir.path(), &codex, &python);
    let (mut reader, mut socket) = process.connect();
    receive(&mut reader);
    send(&mut socket, json!({"type":"attach","cursor":null}));
    send(&mut socket, json!({"type":"prompt","id":1,"text":"first"}));
    assert_eq!(receive(&mut reader)["ok"], true);
    assert_eq!(receive(&mut reader)["event"]["type"], "turn_started");
    wait_for_codex_turn_submission(&mut process, &codex, 1);
    wait_until(|| ready.exists());
    send(&mut socket, json!({"type":"prompt","id":2,"text":"sk-ownedCanonicalFixtureSecret1234567890 queued"}));
    assert_eq!(receive(&mut reader)["queue_id"], "q1");
    let notification = receive(&mut reader);
    assert_eq!(notification["event"]["type"], "prompt_queued");
    assert_eq!(notification["event"]["data"]["id"], "q1");
    assert_eq!(notification["event"]["data"]["text"], "[REDACTED:api-key] queued");
    assert!(!notification.to_string().contains("sk-ownedCanonicalFixtureSecret1234567890"));
    send(&mut socket, json!({"type":"call","id":3,"method":"queue","params":{}}));
    let queued = receive(&mut reader);
    assert_eq!(queued["queue"], json!([{"id":"q1","text":"[REDACTED:api-key] queued"}]));
    assert!(!queued.to_string().contains("sk-ownedCanonicalFixtureSecret1234567890"));
    send(&mut socket, json!({"type":"call","id":4,"method":"cancel_queued","params":{"id":"q1"}}));
    assert_eq!(receive(&mut reader)["ok"], true);
    let cancelled = receive(&mut reader);
    assert_eq!(cancelled["event"]["type"], "prompt_cancelled");
    assert_eq!(cancelled["event"]["data"]["text"], "[REDACTED:api-key] queued");
    send(&mut socket, json!({"type":"call","id":5,"method":"queue","params":{}}));
    assert_eq!(receive(&mut reader)["queue"], json!([]));
    fs::write(&release, "go").unwrap();
    loop {
        if receive(&mut reader)["event"]["type"] == "turn_done" { break; }
    }
    send(&mut socket, json!({"type":"call","id":6,"method":"stop","params":{}}));
    assert_eq!(receive(&mut reader)["ok"], true);
    wait_until(|| process.exited());
}

#[test]
#[cfg(target_os = "linux")]
fn codex_appserver_default_streams_persists_and_resumes() {
    let cache = std::env::var_os("TMPDIR").map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::env::var_os("XDG_CACHE_HOME").map(std::path::PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| std::path::PathBuf::from(home).join(".cache")))
            .unwrap_or_else(|| std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target"))
            .join("doxa-tests"));
    std::fs::create_dir_all(&cache).unwrap();
    let dir = tempfile::tempdir_in(cache).unwrap();
    let codex = dir.path().join("codex-appserver-fixture");
    let python = Path::new("python3");
    let log = dir.path().join("methods.log");
    let script = supported_codex_fixture(r#"#!/usr/bin/env python3
import json, sys, tomllib

def fixture_config():
    overrides = [sys.argv[i+1] for i, item in enumerate(sys.argv[:-1]) if item == '-c']
    for flag in ('features.token_budget=false', 'features.context_management=false', 'features.async_compaction=false',
                 'agents.enabled=false', 'features.multi_agent_v2=false'):
        assert flag in overrides, flag
    def merge(target, incoming):
        for key, value in incoming.items():
            if isinstance(value, dict):
                merge(target.setdefault(key, {}), value)
            else:
                target[key] = value
    config = {}
    for value in overrides:
        merge(config, tomllib.loads(value))
    return config


def read(): return json.loads(sys.stdin.readline())
def send(v): print(json.dumps(v),flush=True)
log = open('__LOG__','a')
init=read(); assert init['method']=='initialize'
send({'id':init['id'],'result':{'userAgent':'doxa_codex_rs/__DOXA_SUPPORTED_CODEX_VERSION__ (doxa-precompact-fail-closed-v1; upstream fixture)'}})
assert read()['method']=='initialized'
thread=read()
if thread['method']=='config/read':
    send({'id':thread['id'],'result':{'config':fixture_config(),'origins':{},'layers':None}})
    thread=read()
if thread['method']=='hooks/list':
    overrides=[sys.argv[i+1] for i,x in enumerate(sys.argv[:-1]) if x=='-c']
    hooks=next(tomllib.loads(x)['hooks'] for x in overrides if x.startswith('hooks='))
    key=next(iter(hooks['state']))
    row={'key':key,'command':hooks['PreCompact'][0]['hooks'][0]['command'],
         'handlerType':'command','enabled':True,'trustStatus':'trusted',
         'currentHash':hooks['state'][key]['trusted_hash'],'eventName':'preCompact',
         'source':'sessionFlags','timeoutSec':240,'async':False}
    send({'id':thread['id'],'result':{'data':[{'cwd':thread['params']['cwds'][0],'hooks':[row]}],'errors':[]}})
    thread=read()
if thread['method']=='model/list':
    send({'id':thread['id'],'result':{'data':[{'model':'gpt-test','hidden':False,'isDefault':True,'supportedReasoningEfforts':[{'reasoningEffort':'low'},{'reasoningEffort':'high'}],'defaultReasoningEffort':'low'}, {'model':'no-reasoning','hidden':False,'supportedReasoningEfforts':[]}, {'model':'hidden-model','hidden':True,'supportedReasoningEfforts':[]}], 'nextCursor':None}})
    sys.exit(0)
log.write(thread['method']+'\n'); log.flush()
assert thread['method'] in ('thread/start','thread/resume')
send({'id':thread['id'],'result':{'thread':{'id':'thread-1','path':'/home/doxa/codex/sessions/2026/10/13/rollout-thread-1.jsonl'},'model':'gpt-test'}})
turn=read(); assert turn['method']=='turn/start'
assert 'sk-ownedCanonicalFixtureSecret1234567890' in turn['params']['input'][0]['text']
if 'second' in turn['params']['input'][0]['text']:
    assert turn['params']['model']=='gpt-test' and turn['params']['effort']=='high'
send({'id':turn['id'],'result':{'turn':{'id':'turn_1'}}})
for fragment in 'sk-ownedCanonicalFixtureSecret1234567890 thought':
    send({'method':'item/reasoning/textDelta','params':{'threadId':'thread-1','turnId':'turn_1','itemId':'r','delta':fragment}})
send({'method':'item/started','params':{'threadId':'thread-1','turnId':'turn_1','item':{'type':'commandExecution','id':'cmd_1','command':'echo sk-ownedCanonicalFixtureSecret1234567890'}}})
send({'method':'item/completed','params':{'threadId':'thread-1','turnId':'turn_1','item':{'type':'commandExecution','id':'cmd_1','command':'echo sk-ownedCanonicalFixtureSecret1234567890','status':'completed','aggregatedOutput':'sk-ownedCanonicalFixtureSecret1234567890 tool output','exitCode':0}}})
for fragment in 'sk-ownedCanonicalFixtureSecret1234567890 answer':
    send({'method':'item/agentMessage/delta','params':{'threadId':'thread-1','turnId':'turn_1','itemId':'a','delta':fragment}})
send({'method':'thread/tokenUsage/updated','params':{'threadId':'thread-1','turnId':'turn_1','tokenUsage':{'total':{'inputTokens':100,'outputTokens':50,'cachedInputTokens':10},'last':{'totalTokens':20000,'reasoningOutputTokens':7},'modelContextWindow':32000}}})
send({'method':'turn/completed','params':{'threadId':'thread-1','turn':{'id':'turn_1','status':'completed','error':None}}})
for line in sys.stdin: pass
"#).replace("__LOG__", log.to_str().unwrap());
    let (setup, body) = script.split_once("turn=read();").unwrap();
    let body = format!("turn=json.loads(line)\nif turn['method']=='account/rateLimits/read':\n send({{'id':turn['id'],'result':{{'rateLimits':{{'limitId':'codex','primary':{{'usedPercent':35,'windowDurationMins':300}}}}}}}})\n continue\n{}", body.split("for line in sys.stdin: pass").next().unwrap().trim_start());
    let script = format!("{setup}for line in sys.stdin:\n{}", body.lines().map(|line| format!("    {line}\n")).collect::<String>());
    executable(&codex, &script);
    for resume in [false, true] {
        let mut process = Process::start_codex_appserver(dir.path(), &codex, &python, resume);
        let (mut reader, mut socket) = process.connect();
        // Native hook trust hashes the debug carrier before starting Codex.
        reader.get_ref().set_read_timeout(Some(CODEX_PREPARATION_TIMEOUT)).unwrap();
        receive(&mut reader);
        send(&mut socket, json!({"type":"attach","cursor":null}));
        let transcript_path = native_transcript(dir.path(), "codex-session.jsonl");
        let checkpoint_path = native_transcript(dir.path(), "codex-session.codex.json");
        let transcript_before = fs::read(&transcript_path).ok();
        let checkpoint_before = fs::read(&checkpoint_path).ok();
        for _ in 0..2 {
            send(&mut socket, json!({"type":"call","id":90,"method":"verify_resume","params":{}}));
            loop {
                let reply = receive(&mut reader);
                if reply["type"] == "reply" && reply["id"] == 90 {
                    assert_eq!(reply["ok"], resume, "{reply}");
                    if resume {
                        assert_eq!(reply["verified"], true);
                        assert_eq!(reply["thread_id"], "thread-1");
                    }
                    break;
                }
            }
        }
        assert_eq!(fs::read(&transcript_path).ok(), transcript_before, "verification submitted or recorded a turn");
        assert_eq!(fs::read(&checkpoint_path).ok(), checkpoint_before, "verification rewrote its durable checkpoint");
        if resume { assert_eq!(fs::read_to_string(&log).unwrap(), "thread/start\nthread/resume\n"); }
        else { assert!(!log.exists(), "fresh-session verification started a new provider thread"); }
        for prompt_id in [1, 2] {
        if prompt_id == 2 {
            for (method, params, expected) in [
                ("list_models", json!({}), true),
                ("set_model", json!({"model":"hidden-model"}), false),
                ("set_model", json!({"model":"no-reasoning"}), true),
                ("set_effort", json!({"effort":"high"}), false),
                ("set_model", json!({"model":"gpt-test"}), true),
                ("set_effort", json!({"effort":"unsupported"}), false),
                ("set_effort", json!({"effort":"high"}), true),
            ] {
                send(&mut socket, json!({"type":"call","id":10,"method":method,"params":params}));
                loop {
                    let reply = receive(&mut reader);
                    if reply["type"] == "reply" && reply["id"] == 10 {
                        assert_eq!(reply["ok"], expected, "{method}: {reply}");
                        if method == "list_models" { assert_eq!(reply["models"], json!(["gpt-test", "no-reasoning"])); }
                        if method == "set_model" && params["model"] == "no-reasoning" { assert!(reply["effort"].is_null()); }
                        break;
                    }
                }
            }
        }
        send(&mut socket, json!({"type":"prompt","id":prompt_id,"text":if prompt_id == 2 { "sk-ownedCanonicalFixtureSecret1234567890 second" } else { "sk-ownedCanonicalFixtureSecret1234567890 prompt" }}));
        loop {
            let reply = receive(&mut reader);
            if reply["type"] == "reply" && reply["id"] == prompt_id { assert_eq!(reply["ok"], true); break; }
        }
        let mut kinds = Vec::new();
        let mut text = String::new();
        let mut reasoning = String::new();
        loop {
            let frame = receive(&mut reader);
            assert!(!frame.to_string().contains("sk-ownedCanonicalFixtureSecret1234567890"));
            let event = &frame["event"];
            let kind = event["type"].as_str().unwrap_or("");
            kinds.push(kind.to_owned());
            if kind == "text_delta" { text.push_str(event["data"]["text"].as_str().unwrap()); }
            if kind == "reasoning_delta" { reasoning.push_str(event["data"]["text"].as_str().unwrap()); }
            if kind == "turn_done" {
                assert_eq!(event["data"]["is_error"], false, "{event}");
                assert_eq!(event["data"]["ctx_tokens"], 8000);
                assert_eq!(event["data"]["ctx_percentage"], 40.0);
                assert!(event["data"]["reasoning_output_tokens"].is_null());
                assert_eq!(event["data"]["reasoning_count_is_estimate"], true);
                break;
            }
        }
        // Concatenation catches leaks which no individual fragment contains.
        assert_eq!(text, "[REDACTED:api-key] answer");
        assert_eq!(reasoning, "[REDACTED:api-key] thought");
        assert!(kinds.contains(&"reasoning_delta".to_owned()));
        assert!(kinds.contains(&"tool_call".to_owned()));
        assert!(kinds.contains(&"tool_result_detail".to_owned()));
        assert!(kinds.contains(&"text_delta".to_owned()));
        assert!(kinds.contains(&"billing".to_owned()));
        }
        send(&mut socket, json!({"type":"call","id":2,"method":"stop","params":{}}));
        assert_eq!(receive(&mut reader)["ok"], true);
        wait_until(|| process.exited());
    }
    assert_eq!(fs::read_to_string(log).unwrap(), "thread/start\nthread/resume\n");
    let thread: Value = serde_json::from_slice(&fs::read(native_transcript(dir.path(), "codex-session.codex.json")).unwrap()).unwrap();
    assert_eq!(thread["transport"], "app-server");
    assert_eq!(thread["turn_incomplete"], false);
    // The official worker path is metadata even before a local rollout is
    // available; read/review authority still requires a bound source proof.
    assert_eq!(thread["rollout_path"], "/home/doxa/codex/sessions/2026/10/13/rollout-thread-1.jsonl");
    assert_eq!(thread["model"], "gpt-test");
    assert_eq!(thread["effort"], "high");
    let transcript = fs::read_to_string(native_transcript(dir.path(), "codex-session.jsonl")).unwrap();
    assert!(!transcript.contains("sk-ownedCanonicalFixtureSecret1234567890"));
    assert!(transcript.contains("[REDACTED:api-key] answer"));
}

fn codex_auto_rpc(reader: &mut BufReader<UnixStream>, socket: &mut UnixStream,
    id: u64, method: &str, params: Value, frames: &mut Vec<Value>) -> Value {
    send(socket, json!({"type":"call","id":id,"method":method,"params":params}));
    for _ in 0..256 {
        let row = receive(reader);
        if row["type"] == "reply" && row["id"] == id { return row; }
        frames.push(row);
    }
    panic!("control reply exceeded the event bound");
}

fn codex_auto_fixture(root: &Path, scenario: &str) -> PathBuf {
    let codex = root.join("auto-provider");
    executable(&codex, &supported_codex_fixture(include_str!("fixtures/codex_live_auto.py"))
        .replace("__SCENARIO__", scenario)
        .replace("__RELEASE__", root.join("release").to_str().unwrap())
        .replace("__LOG__", root.join("auto-rpcs.jsonl").to_str().unwrap()));
    codex
}

#[test]
#[cfg(target_os = "linux")]
fn codex_provider_errors_settle_without_poisoning_the_durable_session() {
    for scenario in ["terminal-retry", "terminal-failure", "unsettled-error", "terminal-corrupt"] {
        let dir = tempfile::tempdir().unwrap();
        let codex = codex_auto_fixture(dir.path(), scenario);
        let mut process = Process::start_codex_appserver(dir.path(), &codex, Path::new("python3"), false);
        let (mut reader, mut socket) = process.connect();
        reader.get_ref().set_read_timeout(Some(CODEX_PREPARATION_TIMEOUT)).unwrap();
        receive(&mut reader);
        send(&mut socket, json!({"type":"attach","cursor":null}));
        send(&mut socket, json!({"type":"prompt","id":1,"text":"first request"}));
        let checkpoint = native_transcript(dir.path(), "codex-session.codex.json");
        let mut damaged = false;
        let first = loop {
            let row = receive(&mut reader);
            if scenario == "terminal-corrupt" && row["event"]["type"] == "text_delta" {
                fs::remove_file(&checkpoint).unwrap();
                fs::create_dir(&checkpoint).unwrap();
                damaged = true;
                fs::write(dir.path().join("release"), "continue").unwrap();
            }
            if row["event"]["type"] == "turn_done" { break row["event"]["data"].clone(); }
        };
        assert_eq!(first["is_error"], scenario != "terminal-retry", "{scenario}: {first}");
        let settled = matches!(scenario, "terminal-retry" | "terminal-failure");
        if scenario == "terminal-failure" {
            assert!(first["error"].as_str().unwrap().contains("429 Too Many Requests"), "{first}");
            assert_eq!(first["status"], "failed");
        }
        if !damaged {
            let saved: Value = serde_json::from_slice(&fs::read(&checkpoint).unwrap()).unwrap();
            assert_eq!(saved["turn_incomplete"], !settled, "{scenario}: {saved}");
        }
        let transcript = fs::read_to_string(native_transcript(dir.path(), "codex-session.jsonl")).unwrap();
        if settled {
            assert!(transcript.contains("public partial response"));
            assert_eq!(transcript.contains("doxa_provider_error"), scenario == "terminal-failure");
        }
        send(&mut socket, json!({"type":"prompt","id":2,"text":"second request"}));
        loop {
            let row = receive(&mut reader);
            if row["event"]["type"] == "turn_done" {
                assert_eq!(row["event"]["data"]["is_error"], !settled, "{scenario}: {row}");
                break;
            }
        }
        let log: Vec<Value> = fs::read_to_string(dir.path().join("auto-rpcs.jsonl")).unwrap()
            .lines().map(|line| serde_json::from_str(line).unwrap()).collect();
        assert_eq!(log.iter().filter(|row| row["method"] == "thread/start").count(), 1);
        assert_eq!(log.iter().filter(|row| row["method"] == "turn/start").count(), if settled { 2 } else { 1 });
        if settled {
            send(&mut socket, json!({"type":"call","id":3,"method":"stop","params":{}}));
            while receive(&mut reader)["type"] != "reply" {}
            wait_until(|| process.exited());
            let mut resumed = Process::start_codex_appserver(dir.path(), &codex, Path::new("python3"), true);
            let (mut reader, mut socket) = resumed.connect();
            reader.get_ref().set_read_timeout(Some(CODEX_PREPARATION_TIMEOUT)).unwrap();
            receive(&mut reader);
            send(&mut socket, json!({"type":"attach","cursor":null}));
            let mut frames = Vec::new();
            let verified = codex_auto_rpc(&mut reader, &mut socket, 4, "verify_resume", json!({}), &mut frames);
            assert_eq!(verified["ok"], true, "{scenario}: {verified}");
            assert_eq!(verified["thread_id"], "thread-auto");
            assert_eq!(codex_auto_rpc(&mut reader, &mut socket, 5, "stop", json!({}), &mut frames)["ok"], true);
            wait_until(|| resumed.exited());
        }
    }
}

fn codex_turn_done(reader: &mut BufReader<UnixStream>) -> Value {
    claude_receive_until(reader, |row| row["event"]["type"] == "turn_done")["event"]["data"].clone()
}
/// The saved session opens again and its thread is still the same.
fn codex_reopens(dir: &Path, codex: &Path) {
    let mut resumed = Process::start_codex_appserver(dir, codex, Path::new("python3"), true);
    let (mut reader, mut socket) = resumed.connect();
    receive(&mut reader);
    send(&mut socket, json!({"type":"attach","cursor":null}));
    let mut frames = Vec::new();
    let verified = codex_auto_rpc(&mut reader, &mut socket, 90, "verify_resume", json!({}), &mut frames);
    assert_eq!((&verified["ok"], &verified["thread_id"]), (&json!(true), &json!("thread-auto")), "{verified}");
    assert_eq!(codex_auto_rpc(&mut reader, &mut socket, 91, "stop", json!({}), &mut frames)["ok"], true);
    wait_until(|| resumed.exited());
}

/// Codex confirms an interrupt with the end of the turn. After that the session goes on, whether
/// Codex was working or an approval was waiting.
#[test]
#[cfg(target_os = "linux")]
fn an_interrupted_codex_session_goes_on_and_reopens() {
    for scenario in ["working", "approval"] {
        let dir = tempfile::tempdir().unwrap();
        let codex = codex_auto_fixture(dir.path(), scenario);
        let requests = |method: &str| fs::read_to_string(dir.path().join("auto-rpcs.jsonl")).unwrap_or_default()
            .matches(&format!("{{\"method\": \"{method}\"")).count();
        let mut process = Process::start_codex_appserver(dir.path(), &codex, Path::new("python3"), false);
        let (mut reader, mut socket) = process.connect();
        receive(&mut reader);
        send(&mut socket, json!({"type":"attach","cursor":null}));
        send(&mut socket, json!({"type":"prompt","id":1,"text":"long task"}));
        if scenario == "approval" { claude_receive_until(&mut reader, |row| row["event"]["type"] == "needs_input"); }
        wait_until_with_timeout(CODEX_PREPARATION_TIMEOUT, || requests("turn/start") == 1);
        send(&mut socket, json!({"type":"call","id":2,"method":"interrupt","params":{}}));
        let interrupted = codex_turn_done(&mut reader);
        assert_eq!((&interrupted["is_error"], &interrupted["error"]), (&json!(true), &json!("Codex turn interrupted")), "{scenario}: {interrupted}");
        assert!(interrupted.get("resume_blocked").is_none(), "{scenario}: {interrupted}");
        assert_eq!(interrupted["usage_complete"], false, "an answer that was cut off has no complete usage");
        assert_eq!(requests("turn/interrupt"), 1, "{scenario}");
        send(&mut socket, json!({"type":"prompt","id":3,"text":"go on"}));
        let next = codex_turn_done(&mut reader);
        assert_eq!(next["is_error"], false, "{scenario}: {next}");
        assert_eq!((requests("thread/start"), requests("turn/start")), (1, 2), "{scenario}: same process and thread");
        send(&mut socket, json!({"type":"call","id":4,"method":"stop","params":{}}));
        wait_until(|| process.exited());
        codex_reopens(dir.path(), &codex);
    }
}

/// Stopping a session interrupts its turn in the same way, so it can be opened again.
#[test]
#[cfg(target_os = "linux")]
fn a_codex_session_stopped_during_a_turn_reopens() {
    let dir = tempfile::tempdir().unwrap();
    let codex = codex_auto_fixture(dir.path(), "approval");
    let mut process = Process::start_codex_appserver(dir.path(), &codex, Path::new("python3"), false);
    let (mut reader, mut socket) = process.connect();
    receive(&mut reader);
    codex_auto_pending(&mut reader, &mut socket);
    send(&mut socket, json!({"type":"call","id":2,"method":"stop","params":{}}));
    wait_until(|| process.exited());
    codex_reopens(dir.path(), &codex);
}

/// Codex can end while nobody uses it, for example killed for memory. No turn was running, so the
/// next prompt starts it again on the same thread, and is sent once.
#[test]
#[cfg(target_os = "linux")]
fn a_codex_process_lost_while_idle_is_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let codex = codex_auto_fixture(dir.path(), "answers");
    let log = || fs::read_to_string(dir.path().join("auto-rpcs.jsonl")).unwrap();
    let mut process = Process::start_codex_appserver(dir.path(), &codex, Path::new("python3"), false);
    let (mut reader, mut socket) = process.connect();
    receive(&mut reader);
    send(&mut socket, json!({"type":"attach","cursor":null}));
    send(&mut socket, json!({"type":"prompt","id":1,"text":"first"}));
    assert_eq!(codex_turn_done(&mut reader)["is_error"], false);
    let pid: i32 = fs::read_to_string(dir.path().join("codex-pid")).unwrap().parse().unwrap();
    unsafe { libc::kill(pid, libc::SIGKILL); }
    // It stays a zombie until the daemon looks after it.
    wait_until(|| fs::read_to_string(format!("/proc/{pid}/stat")).map_or(true, |stat| stat.contains(") Z ")));
    send(&mut socket, json!({"type":"prompt","id":2,"text":"second"}));
    let mut next = codex_turn_done(&mut reader);
    if next["usage_source"] == "codex_not_sent" {
        // The prompt met the process while it was ending. Nothing was sent, so it can be sent again.
        send(&mut socket, json!({"type":"prompt","id":4,"text":"second"}));
        next = codex_turn_done(&mut reader);
    }
    assert_eq!(next["is_error"], false, "{next}");
    assert_eq!((log().matches("\"thread/resume\"").count(), log().matches("\"turn/start\"").count()), (1, 2), "{}", log());
    send(&mut socket, json!({"type":"call","id":3,"method":"stop","params":{}}));
    wait_until(|| process.exited());
    codex_reopens(dir.path(), &codex);
}

/// A Codex that cannot start has received nothing. The session waits for a working one, with and
/// without a history, and a spending limit counts nothing.
#[test]
#[cfg(target_os = "linux")]
fn a_failed_codex_start_leaves_the_session_usable() {
    let dir = tempfile::tempdir().unwrap();
    let broken = dir.path().join("codex-broken");
    let codex = codex_auto_fixture(dir.path(), "answers");
    let turns = || fs::read_to_string(dir.path().join("auto-rpcs.jsonl")).unwrap_or_default().matches("\"turn/start\"").count();
    let mut process = Process::start_codex_appserver(dir.path(), &codex, Path::new("python3"), false);
    let (mut reader, mut socket) = process.connect();
    receive(&mut reader);
    send(&mut socket, json!({"type":"attach","cursor":null}));
    for round in 0..2 {
        fs::write(&broken, "").unwrap();
        if round == 1 {
            let pid: i32 = fs::read_to_string(dir.path().join("codex-pid")).unwrap().parse().unwrap();
            unsafe { libc::kill(pid, libc::SIGKILL); }
            wait_until(|| fs::read_to_string(format!("/proc/{pid}/stat")).map_or(true, |stat| stat.contains(") Z ")));
        }
        for text in ["not delivered", "not delivered either"] {
            send(&mut socket, json!({"type":"prompt","id":1,"text":text}));
            let failed = codex_turn_done(&mut reader);
            assert_eq!(failed["is_error"], true);
            assert!(failed.get("resume_blocked").is_none(), "{failed}");
            assert_eq!((&failed["usage_complete"], &failed["turn_input_tokens"], &failed["turn_output_tokens"]), (&json!(true), &json!(0), &json!(0)), "{failed}");
        }
        assert_eq!(turns(), round);
        fs::remove_file(&broken).unwrap();
        send(&mut socket, json!({"type":"prompt","id":2,"text":"delivered"}));
        let done = codex_turn_done(&mut reader);
        assert_eq!(done["is_error"], false, "round {round}: {done}");
        assert_eq!(turns(), round + 1);
    }
    send(&mut socket, json!({"type":"call","id":3,"method":"stop","params":{}}));
    wait_until(|| process.exited());
    codex_reopens(dir.path(), &codex);
}

fn codex_auto_pending(reader: &mut BufReader<UnixStream>, socket: &mut UnixStream) -> String {
    send(socket, json!({"type":"attach","cursor":null}));
    send(socket, json!({"type":"prompt","id":1,"text":"synthetic auto fixture"}));
    for _ in 0..256 {
        let row = receive(reader);
        if row["event"]["type"] == "needs_input" {
            return row["event"]["data"]["id"].as_str().unwrap().into();
        }
        assert_ne!(row["event"]["type"], "turn_done", "{row}");
    }
    panic!("approval did not arrive");
}

fn codex_peer_permission_fixture(root: &Path) -> PathBuf {
    let codex = root.join("peer-provider");
    executable(&codex, &supported_codex_fixture(include_str!("fixtures/codex_peer_permissions.py")));
    codex
}
fn receive_one_peer_delivery(listener: UnixListener) -> thread::JoinHandle<Value> {
    thread::spawn(move || {
        listener.set_nonblocking(true).unwrap();
        let deadline = Instant::now() + Duration::from_secs(45);
        loop {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
                    let mut body = String::new(); stream.read_to_string(&mut body).unwrap();
                    if !body.is_empty() { return serde_json::from_str(&body).unwrap(); }
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(Instant::now() < deadline,"exact peer delivery never arrived");
                    thread::sleep(Duration::from_millis(10));
                }
                Err(error) => panic!("private peer listener failed: {error}"),
            }
        }
    })
}

#[test]
#[cfg(target_os = "linux")]
fn codex_full_access_builtin_peers_deliver_exact_ids_without_second_approval() {
    let dir = tempfile::tempdir().unwrap();
    let codex = codex_peer_permission_fixture(dir.path());
    let target = "195603b4-d233-47b0-8f10-93d3a7c1b6e8";
    let (recipient, _) = registry_peer(dir.path(), target, dir.path().to_str().unwrap(), "Claude teammate");
    let (foreign, _) = registry_peer(dir.path(), "195603b4-d233-47b0-8f10-93d3a7c1b6e9", "/other-project", "foreign");
    let delivery = receive_one_peer_delivery(recipient);
    let mut process = Process::start_codex_appserver_with_settings(dir.path(), &codex, false, false, true);
    let (mut reader, mut socket) = process.connect();
    reader.get_ref().set_read_timeout(Some(CODEX_PREPARATION_TIMEOUT)).unwrap();
    receive(&mut reader); send(&mut socket,json!({"type":"attach","cursor":null}));
    let mut frames = Vec::new();
    assert_eq!(codex_auto_rpc(&mut reader,&mut socket,1,"set_permission_mode",json!({"mode":"full-access"}),&mut frames)["ok"],true);
    send(&mut socket,json!({"type":"prompt","id":2,"text":"Exercise builtin peers under full-access."}));
    loop {
        let frame = receive(&mut reader);
        assert_ne!(frame["event"]["type"],"needs_input","full-access added a second peer approval: {frame}");
        if frame["event"]["type"] == "turn_done" {
            assert_ne!(frame["event"]["data"]["is_error"],true); break;
        }
        frames.push(frame);
    }
    assert_eq!(frames.iter().filter(|row|row["event"]["type"]=="tool_call").count(),5);
    let outcomes: Vec<_> = frames.iter().filter(|row| row["event"]["type"] == "tool_result")
        .map(|row| row["event"]["data"]["evidence_outcome"].as_str()).collect();
    assert_eq!(outcomes, [Some("success"), Some("failure"), Some("failure"), Some("success"), Some("success")]);
    assert!(!frames.iter().any(|row|row["event"]["type"]=="needs_input_resolved"));
    let delivered = delivery.join().unwrap();
    assert_eq!(delivered["body"],"full-access exact delivery");
    assert_eq!(delivered["from_id"],"codex-session");
    let results:Vec<Value>=fs::read_to_string(dir.path().join("peer-permission-results.jsonl")).unwrap()
        .lines().map(|line|serde_json::from_str(line).unwrap()).collect();
    assert_eq!(results.len(),5);
    for (index, expected) in [true,false,false,true,true].into_iter().enumerate() {
        assert_eq!(results[index]["response"]["result"]["success"],expected,"step {index}");
    }
    let roster = results[0]["response"]["result"]["contentItems"][0]["text"].as_str().unwrap();
    assert!(roster.contains(target)); assert!(!roster.contains("195603b4-d233-47b0-8f10-93d3a7c1b6e9"));
    let history = results[4]["response"]["result"]["contentItems"][0]["text"].as_str().unwrap();
    assert!(history.contains(target)); assert!(!history.contains("foreign must refuse"));
    foreign.set_nonblocking(true).unwrap();
    while let Ok((mut stream,_))=foreign.accept() {
        let mut body=String::new();stream.read_to_string(&mut body).unwrap();assert!(body.is_empty());
    }
    let checkpoint:Value=serde_json::from_slice(&fs::read(native_transcript(dir.path(),"codex-session.codex.json")).unwrap()).unwrap();
    assert_eq!(checkpoint["permission_mode"],"full-access");
    assert_eq!(checkpoint["turn_incomplete"],false);
    assert_eq!(codex_auto_rpc(&mut reader,&mut socket,3,"get_state",json!({}),&mut frames)["pending_inputs"],json!([]));
    assert_eq!(codex_auto_rpc(&mut reader,&mut socket,4,"stop",json!({}),&mut frames)["ok"],true);
    wait_until(||process.exited());
}

#[test]
#[cfg(target_os = "linux")]
fn codex_peer_manual_and_midturn_auto_keep_review_until_idle_full_access() {
    let dir = tempfile::tempdir().unwrap();
    let codex = codex_peer_permission_fixture(dir.path());
    let (recipient, _) = registry_peer(dir.path(), "195603b4-d233-47b0-8f10-93d3a7c1b6e8", dir.path().to_str().unwrap(), "Claude teammate");
    let mut process = Process::start_codex_appserver_with_settings(dir.path(), &codex, false, false, true);
    let (mut reader, mut socket) = process.connect();
    reader.get_ref().set_read_timeout(Some(CODEX_PREPARATION_TIMEOUT)).unwrap();
    receive(&mut reader);send(&mut socket,json!({"type":"attach","cursor":null}));
    let mut frames = Vec::new();
    send(&mut socket,json!({"type":"prompt","id":1,"text":"Keep manual peer approval."}));
    let pending = claude_receive_until(&mut reader,|row|row["event"]["type"]=="needs_input")
        ["event"]["data"]["id"].as_str().unwrap().to_owned();
    assert_eq!(codex_auto_rpc(&mut reader,&mut socket,2,"set_permission_mode",json!({"mode":"full-access"}),&mut frames)["ok"],false);
    assert_eq!(codex_auto_rpc(&mut reader,&mut socket,3,"set_permission_mode",json!({"mode":"auto"}),&mut frames)["ok"],true);
    let state=codex_auto_rpc(&mut reader,&mut socket,4,"get_state",json!({}),&mut frames);
    assert_eq!(state["pending_inputs"][0]["id"],pending,"Auto must not approve an independent existing peer review");
    assert_eq!(codex_auto_rpc(&mut reader,&mut socket,5,"answer_needs_input",json!({"id":pending,"answer":{"decision":"deny"}}),&mut frames)["ok"],true);
    let done=claude_receive_until(&mut reader,|row|row["event"]["type"]=="turn_done");
    assert_ne!(done["event"]["data"]["is_error"],true);
    let results=fs::read_to_string(dir.path().join("peer-permission-results.jsonl")).unwrap();
    assert_eq!(serde_json::from_str::<Value>(results.lines().next().unwrap()).unwrap()["response"]["result"]["success"],false);
    let delivery=receive_one_peer_delivery(recipient);
    assert_eq!(codex_auto_rpc(&mut reader,&mut socket,6,"set_permission_mode",json!({"mode":"full-access"}),&mut frames)["ok"],true);
    send(&mut socket,json!({"type":"prompt","id":7,"text":"Now use exact builtin peers under full-access."}));
    loop {
        let frame=receive(&mut reader);assert_ne!(frame["event"]["type"],"needs_input");
        if frame["event"]["type"]=="turn_done" {assert_ne!(frame["event"]["data"]["is_error"],true);break;}
    }
    assert_eq!(delivery.join().unwrap()["body"],"full-access exact delivery");
    assert_eq!(codex_auto_rpc(&mut reader,&mut socket,8,"set_permission_mode",json!({"mode":"auto"}),&mut frames)["ok"],true);
    send(&mut socket,json!({"type":"prompt","id":9,"text":"Keep a new Auto peer review cancellable."}));
    let cancelled = claude_receive_until(&mut reader,|row|row["event"]["type"]=="needs_input")
        ["event"]["data"]["id"].as_str().unwrap().to_owned();
    assert_eq!(codex_auto_rpc(&mut reader,&mut socket,10,"interrupt",json!({}),&mut frames)["ok"],true);
    claude_receive_until(&mut reader,|row|row["event"]["type"]=="turn_done");
    let state=codex_auto_rpc(&mut reader,&mut socket,11,"get_state",json!({}),&mut frames);
    assert_eq!(state["pending_inputs"],json!([])); assert_eq!(state["running"],false);
    assert_eq!(codex_auto_rpc(&mut reader,&mut socket,12,"answer_needs_input",json!({"id":cancelled,"answer":{"decision":"allow"}}),&mut frames)["ok"],false);
    // Codex confirmed the interrupt, so the session goes on. The old tool call
    // stays unanswered, whatever the mode is now.
    assert_eq!(codex_auto_rpc(&mut reader,&mut socket,13,"set_permission_mode",json!({"mode":"full-access"}),&mut frames)["ok"],true);
    assert_eq!(fs::read_to_string(dir.path().join("peer-permission-results.jsonl")).unwrap().lines().count(),6);
    assert_eq!(codex_auto_rpc(&mut reader,&mut socket,14,"stop",json!({}),&mut frames)["ok"],true);
    wait_until(||process.exited());
}

#[test]
#[cfg(target_os = "linux")]
fn codex_live_auto_pending_command_persists_guard_and_future_turns() {
    for scenario in ["command", "late"] {
        let dir = tempfile::tempdir().unwrap();
        let codex = codex_auto_fixture(dir.path(), scenario);
        let mut process = Process::start_codex_appserver(dir.path(), &codex, Path::new("python3"), false);
        let (mut reader, mut socket) = process.connect();
        reader.get_ref().set_read_timeout(Some(CODEX_PREPARATION_TIMEOUT)).unwrap();
        assert_eq!(receive(&mut reader)["permission_mode"], "on-request");
        let pending = codex_auto_pending(&mut reader, &mut socket);
        let mut frames = Vec::new();
        let changed = codex_auto_rpc(&mut reader, &mut socket, 10, "set_permission_mode", json!({"mode":"auto"}), &mut frames);
        assert_eq!(changed["ok"], true, "{scenario}: {changed}");
        assert_eq!(changed["verified"], true);
        let checkpoint = native_transcript(dir.path(), "codex-session.codex.json");
        let saved: Value = serde_json::from_slice(&fs::read(&checkpoint).unwrap()).unwrap();
        assert_eq!(saved["permission_mode"], "auto");
        assert_eq!(saved["turn_incomplete"], true, "live switch cleared the restart guard");
        let state = codex_auto_rpc(&mut reader, &mut socket, 11, "get_state", json!({}), &mut frames);
        assert_eq!(state["pending_inputs_complete"], true);
        assert_eq!(state["pending_inputs"], json!([]));
        assert!(frames.iter().any(|row| row["event"]["type"] == "needs_input_resolved" && row["event"]["data"]["id"] == pending));
        assert!(!frames.iter().any(|row| row["event"]["type"] == "needs_input"), "auto showed another approval");
        assert_eq!(codex_auto_rpc(&mut reader, &mut socket, 12, "answer_needs_input",
            json!({"id":pending,"answer":{"decision":"allow"}}), &mut frames)["ok"], false, "stale approval succeeded");
        assert_eq!(codex_auto_rpc(&mut reader, &mut socket, 13, "set_permission_mode",
            json!({"mode":"on-request"}), &mut frames)["ok"], false, "reverse active transition was allowed");
        fs::write(dir.path().join("release"), "continue").unwrap();
        loop {
            let row = receive(&mut reader);
            assert_ne!(row["event"]["type"], "needs_input");
            if row["event"]["type"] == "turn_done" { assert_eq!(row["event"]["data"]["is_error"], false, "{row}"); break; }
        }
        send(&mut socket, json!({"type":"prompt","id":2,"text":"another automatic turn"}));
        loop {
            let row = receive(&mut reader);
            assert_ne!(row["event"]["type"], "needs_input");
            if row["event"]["type"] == "turn_done" { assert_eq!(row["event"]["data"]["is_error"], false, "{row}"); break; }
        }
        let saved: Value = serde_json::from_slice(&fs::read(checkpoint).unwrap()).unwrap();
        assert_eq!(saved["thread_id"], "thread-auto");
        assert_eq!(saved["permission_mode"], "auto");
        assert_eq!(saved["turn_incomplete"], false);
        assert_eq!(codex_auto_rpc(&mut reader, &mut socket, 14, "stop", json!({}), &mut frames)["ok"], true);
        wait_until(|| process.exited());
    }
}

#[test]
#[cfg(target_os = "linux")]
fn codex_live_auto_preserves_independent_inputs_and_rejected_updates() {
    for scenario in ["old", "rejected", "gone", "question", "operator", "fullaccess"] {
        let dir = tempfile::tempdir().unwrap();
        let codex = codex_auto_fixture(dir.path(), scenario);
        let mut process = Process::start_codex_appserver_with_settings(dir.path(), &codex, false, false, scenario == "operator");
        let (mut reader, mut socket) = process.connect();
        reader.get_ref().set_read_timeout(Some(CODEX_PREPARATION_TIMEOUT)).unwrap();
        receive(&mut reader);
        let mut frames = Vec::new();
        if scenario == "fullaccess" {
            send(&mut socket, json!({"type":"attach","cursor":null}));
            let initial = codex_auto_rpc(&mut reader, &mut socket, 9, "set_permission_mode",
                json!({"mode":"full-access"}), &mut frames);
            assert_eq!(initial["ok"], true, "{initial}");
        }
        let pending = codex_auto_pending(&mut reader, &mut socket);
        let changed = codex_auto_rpc(&mut reader, &mut socket, 10, "set_permission_mode", json!({"mode":"auto"}), &mut frames);
        let success = matches!(scenario, "question" | "operator");
        assert_eq!(changed["ok"], success, "{scenario}: {changed}");
        let state = codex_auto_rpc(&mut reader, &mut socket, 11, "get_state", json!({}), &mut frames);
        assert_eq!(state["pending_inputs_complete"], true);
        assert_eq!(state["pending_inputs"][0]["id"], pending, "{scenario}: independent or refused request disappeared");
        assert!(!frames.iter().any(|row| row["event"]["type"] == "needs_input_resolved"));
        let status = codex_auto_rpc(&mut reader, &mut socket, 12, "status", json!({}), &mut frames);
        assert_eq!(status["status"]["permission_mode"], if success {"auto"} else if scenario == "fullaccess" {"full-access"} else {"on-request"});
        let answer = if matches!(scenario, "question" | "fullaccess") { json!({"answers":{"q":"yes"}}) } else { json!({"decision":"deny"}) };
        assert_eq!(codex_auto_rpc(&mut reader, &mut socket, 13, "answer_needs_input", json!({"id":pending,"answer":answer}), &mut frames)["ok"], true);
        loop {
            let row = receive(&mut reader);
            if row["event"]["type"] == "turn_done" { assert_eq!(row["event"]["data"]["is_error"], false, "{row}"); break; }
        }
        assert_eq!(codex_auto_rpc(&mut reader, &mut socket, 14, "stop", json!({}), &mut frames)["ok"], true);
        wait_until(|| process.exited());
    }
}

#[test]
#[cfg(target_os = "linux")]
fn codex_live_auto_preserves_a_partially_read_provider_frame() {
    let dir = tempfile::tempdir().unwrap();
    let codex = codex_auto_fixture(dir.path(), "partial");
    let mut process = Process::start_codex_appserver(dir.path(), &codex, Path::new("python3"), false);
    let (mut reader, mut socket) = process.connect();
    reader.get_ref().set_read_timeout(Some(CODEX_PREPARATION_TIMEOUT)).unwrap();
    receive(&mut reader);
    send(&mut socket, json!({"type":"attach","cursor":null}));
    send(&mut socket, json!({"type":"prompt","id":1,"text":"partial frame fixture"}));
    wait_until_with_timeout(CODEX_PREPARATION_TIMEOUT, || dir.path().join("partial-ready").exists());
    let mut frames = Vec::new();
    let changed = codex_auto_rpc(&mut reader, &mut socket, 10, "set_permission_mode", json!({"mode":"auto"}), &mut frames);
    assert_eq!(changed["ok"], true, "{changed}");
    fs::write(dir.path().join("release"), "continue").unwrap();
    while !frames.iter().any(|row| row["event"]["type"] == "turn_done") {
        frames.push(receive(&mut reader));
    }
    assert!(!frames.iter().any(|row| row["event"]["type"] == "needs_input"));
    assert!(frames.iter().any(|row| row["event"]["type"] == "turn_done" && row["event"]["data"]["is_error"] == false));
    let text: String = frames.iter().filter(|row| row["event"]["type"] == "text_delta")
        .filter_map(|row| row["event"]["data"]["text"].as_str()).collect();
    assert_eq!(text, "partial fixture completed");
    assert_eq!(codex_auto_rpc(&mut reader, &mut socket, 11, "stop", json!({}), &mut frames)["ok"], true);
    wait_until(|| process.exited());
}

#[test]
#[cfg(target_os = "linux")]
fn codex_live_auto_checkpoint_failure_cancels_the_changed_provider() {
    for damage in ["unreadable", "identity"] {
    let dir = tempfile::tempdir().unwrap();
    let codex = codex_auto_fixture(dir.path(), "corrupt");
    let mut process = Process::start_codex_appserver(dir.path(), &codex, Path::new("python3"), false);
    let (mut reader, mut socket) = process.connect();
    reader.get_ref().set_read_timeout(Some(CODEX_PREPARATION_TIMEOUT)).unwrap();
    receive(&mut reader);
    codex_auto_pending(&mut reader, &mut socket);
    let checkpoint = native_transcript(dir.path(), "codex-session.codex.json");
    let saved: Value = serde_json::from_slice(&fs::read(&checkpoint).unwrap()).unwrap();
    assert_eq!(saved["turn_incomplete"], true);
    if damage == "identity" {
        let mut wrong = saved;
        wrong["thread_id"] = json!("different-provider-thread");
        fs::write(&checkpoint, serde_json::to_vec(&wrong).unwrap()).unwrap();
    } else {
        fs::remove_file(&checkpoint).unwrap();
        fs::create_dir(&checkpoint).unwrap();
    }
    let mut frames = Vec::new();
    let changed = codex_auto_rpc(&mut reader, &mut socket, 10, "set_permission_mode", json!({"mode":"auto"}), &mut frames);
    assert_eq!(changed["ok"], false, "{changed}");
    assert_eq!(changed["error"], if damage == "identity" { "Codex permission checkpoint identity changed" } else { "Codex permission checkpoint unavailable" });
    while !frames.iter().any(|row| row["event"]["type"] == "turn_done") {
        frames.push(receive(&mut reader));
    }
    assert!(frames.iter().any(|row| row["event"]["type"] == "turn_done" && row["event"]["data"]["is_error"] == true));
    assert_eq!(codex_auto_rpc(&mut reader, &mut socket, 11, "set_permission_mode", json!({"mode":"auto"}), &mut frames)["error"],
        doxa_transcript::CodexContinuationFailure::PermissionUnacknowledged.message());
    assert!(frames.iter().any(|row| row["event"]["type"] == "turn_done"
        && row["event"]["data"]["failure_category"] == "permission_update_unacknowledged"
        && row["event"]["data"]["resume_blocked"] == true));
    assert_eq!(codex_auto_rpc(&mut reader, &mut socket, 12, "stop", json!({}), &mut frames)["ok"], true);
    wait_until(|| process.exited());
    }
}

#[test]
#[cfg(target_os = "linux")]
fn stopping_codex_during_unanswered_appserver_initialization_is_prompt() {
    let cache = std::env::var_os("TMPDIR").map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::env::var_os("XDG_CACHE_HOME").map(std::path::PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| std::path::PathBuf::from(home).join(".cache")))
            .unwrap_or_else(|| std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target"))
            .join("doxa-tests"));
    std::fs::create_dir_all(&cache).unwrap();
    let dir = tempfile::tempdir_in(cache).unwrap();
    let codex = dir.path().join("codex-never-initializes");
    let python = Path::new("python3");
    let marker = dir.path().join("initialization-received");
    executable(&codex, &format!("#!/usr/bin/env python3\nimport sys,time\nsys.stdin.readline()\nopen({:?},'w').write('ready')\ntime.sleep(30)\n", marker.to_str().unwrap()));
    let mut process = Process::start_codex_appserver(dir.path(), &codex, &python, false);
    let (mut reader, mut socket) = process.connect();
    receive(&mut reader);
    send(&mut socket, json!({"type":"attach","cursor":null}));
    send(&mut socket, json!({"type":"prompt","id":1,"text":"not submitted"}));
    assert_eq!(receive(&mut reader)["ok"], true);
    // Preparation hashes and pins the full debug carrier before starting the
    // provider. CI needs a separate readiness budget; cancellation must still
    // finish within two seconds after initialize has actually been received.
    let preparation = Instant::now();
    while !marker.exists() {
        assert!(!process.exited(), "daemon exited before app-server initialization");
        assert!(preparation.elapsed() < CODEX_PREPARATION_TIMEOUT,
            "native carrier preparation did not reach app-server initialization");
        thread::sleep(Duration::from_millis(10));
    }
    let started = Instant::now();
    send(&mut socket, json!({"type":"call","id":2,"method":"stop","params":{}}));
    loop {
        let frame = receive(&mut reader);
        if frame["type"] == "reply" && frame["id"] == 2 {
            assert_eq!(frame["ok"], true);
            break;
        }
    }
    wait_until(|| process.exited());
    assert!(started.elapsed() < Duration::from_secs(2), "stop waited for app-server RPC timeout");
}

#[test]
#[cfg(target_os = "linux")]
fn saved_appserver_codex_settings_preserve_controls_and_resume_thread() {
    let dir = tempfile::tempdir().unwrap();
    let codex = dir.path().join("codex-fixture");
    let python = Path::new("python3");
    let args = dir.path().join("args.log");
    executable(&codex, &format!(r#"#!/usr/bin/env python3
import json, sys
if sys.argv[1]=='app-server':
    def read(): return json.loads(sys.stdin.readline())
    def send(v): print(json.dumps(v),flush=True)
    init=read(); send({{'id':init['id'],'result':{{}}}})
    assert read()['method']=='initialized'
    req=read(); assert req['method']=='model/list'
    send({{'id':req['id'],'result':{{'data':[{{'model':'account-model','isDefault':True,'supportedReasoningEfforts':[{{'reasoningEffort':'high'}}],'defaultReasoningEffort':'high'}}], 'nextCursor':None}}}})
else:
    with open({:?},'a') as log: log.write(json.dumps(sys.argv[1:])+'\n')
    sys.stdin.read()
    print(json.dumps({{'type':'thread.started','thread_id':'thread-legacy'}}))
    print(json.dumps({{'type':'item.completed','item':{{'type':'agent_message','text':'answer'}}}}))
    print(json.dumps({{'type':'turn.completed','usage':{{'input_tokens':1,'output_tokens':1}}}}))
"#, args.to_str().unwrap()));
    for restart in [false, true] {
        let mut process = Process::start_codex(dir.path(), &codex, &python);
        let (mut reader, mut socket) = process.connect();
        receive(&mut reader);
        send(&mut socket, json!({"type":"attach","cursor":null}));
        if !restart {
            for (method, params) in [("set_model", json!({"model":"account-model"})), ("set_effort", json!({"effort":"high"}))] {
                send(&mut socket, json!({"type":"call","id":10,"method":method,"params":params}));
                loop { let reply = receive(&mut reader); if reply["type"] == "reply" && reply["id"] == 10 { assert_eq!(reply["ok"], true, "{reply}"); break; } }
            }
        }
        send(&mut socket, json!({"type":"prompt","id":11,"text":"prompt"}));
        loop { let frame = receive(&mut reader); if frame["event"]["type"] == "turn_done" { assert_eq!(frame["event"]["data"]["is_error"], false); break; } }
        send(&mut socket, json!({"type":"call","id":12,"method":"stop","params":{}}));
        assert_eq!(receive(&mut reader)["ok"], true);
        wait_until(|| process.exited());
    }
    let calls: Vec<Value> = fs::read_to_string(args).unwrap().lines().map(|line| serde_json::from_str(line).unwrap()).collect();
    assert_eq!(calls.len(), 2);
    for call in &calls { assert!(call.as_array().unwrap().contains(&json!("account-model"))); assert!(call.as_array().unwrap().contains(&json!("model_reasoning_effort=\"high\""))); }
    assert_eq!(calls[1][1], "resume");
    assert_eq!(calls[1][2], "thread-legacy");
    let thread: Value = serde_json::from_slice(&fs::read(native_transcript(dir.path(), "codex-session.codex.json")).unwrap()).unwrap();
    assert_eq!(thread["transport"], "app-server");
    assert_eq!(thread["model"], "account-model");
    assert_eq!(thread["effort"], "high");
    let rpcs = codex_fixture_rpcs(&codex);
    assert_eq!(rpcs.iter().find(|row|row["method"]=="thread/resume").unwrap()["params"]["threadId"],"thread-legacy");
    let turns: Vec<_> = rpcs.iter().filter(|row|row["method"]=="turn/start").collect();
    assert_eq!(turns.len(),2);
    for turn in turns {
        assert_eq!(turn["params"]["model"],"account-model");
        assert_eq!(turn["params"]["effort"],"high");
    }
}

#[test]
fn codex_protected_startup_preserves_authoritative_build_refusal() {
    let cache = std::env::var_os("TMPDIR").map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(std::env::var_os("HOME").unwrap()).join(".cache/doxa-tests"));
    fs::create_dir_all(&cache).unwrap();
    let dir=tempfile::tempdir_in(cache).unwrap();
    let codex=dir.path().join("unsupported-codex");
    let python = Path::new("python3");
    executable(&codex,r#"#!/usr/bin/env python3
import json,sys
init=json.loads(sys.stdin.readline())
assert init['method']=='initialize'
print(json.dumps({'id':init['id'],'result':{'userAgent':'codex_cli_rs/0.0.1'}}),flush=True)
assert json.loads(sys.stdin.readline())['method']=='initialized'
# A protected startup must refuse before hooks/list or thread/start.
assert not sys.stdin.readline()
"#);
    let mut process=Process::start_codex_appserver(dir.path(),&codex,&python,false);
    let (mut reader,mut socket)=process.connect();
    // Native carrier attestation and provider teardown can outlast the old
    // two-second fixture deadline while an installer build is running.
    reader.get_ref().set_read_timeout(Some(CODEX_PREPARATION_TIMEOUT)).unwrap();
    receive(&mut reader);
    send(&mut socket,json!({"type":"attach","cursor":null}));
    send(&mut socket,json!({"type":"prompt","id":1,"text":"never delivered to a provider"}));
    loop {
        let frame=receive(&mut reader);
        if frame["event"]["type"]=="turn_done" {
            assert_eq!(frame["event"]["data"]["is_error"],true);
            #[cfg(target_os = "linux")]
            assert_eq!(frame["event"]["data"]["error"],"Codex build has no verified DOXA compaction hook contract");
            #[cfg(target_os = "macos")]
            assert_eq!(frame["event"]["data"]["error"],"Codex app-server or compaction review gate could not start");
            break;
        }
    }
    send(&mut socket,json!({"type":"call","id":2,"method":"stop","params":{}}));
    loop { let frame=receive(&mut reader);if frame["type"]=="reply"&&frame["id"]==2 {assert_eq!(frame["ok"],true);break;} }
    wait_until(||process.exited());
    assert!(!native_transcript(dir.path(), "codex-session.codex.json").exists());
}

#[test]
#[cfg(target_os = "linux")]
fn memory_off_codex_scrubs_and_records_without_snapshot_index_or_compact_review() {
    for (configured, override_env, enabled) in [("0", None, false), ("1", Some("off"), false)] {
        let dir = tempfile::tempdir().unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
        fs::create_dir(dir.path().join("home")).unwrap();
        fs::set_permissions(dir.path().join("home"), fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(dir.path().join("home/config.toml"), format!("lore = '{configured}'\n")).unwrap();
        fs::set_permissions(dir.path().join("home/config.toml"), fs::Permissions::from_mode(0o600)).unwrap();
        let codex = dir.path().join("codex-fixture");
        let captured = dir.path().join("stdin.txt");
        native_memory_fixture(dir.path(),"- durable memory\n");
        executable(&codex, &format!("#!/bin/sh\ncat > '{}'\necho '{{\"type\":\"thread.started\",\"thread_id\":\"thread-1\"}}'\n", captured.display()));
        let codex = codex_appserver_fixture(&codex);
        let mut command = daemon_command();
        command.args(["--runtime-dir", dir.path().to_str().unwrap(), "--cwd", dir.path().to_str().unwrap(),
            "--session-id", "codex-session", "--linger", "10", "--engine", "codex", "--codex-bin", codex.to_str().unwrap(), ])
            .env("DOXA_HOME", dir.path().join("home")).env_remove("DOXA_CODEX_APPSERVER").env_remove("DOXA_LORE")
            .stdout(Stdio::null()).stderr(Stdio::piped());
        if let Some(value) = override_env { command.env("DOXA_LORE", value); }
        let child = command.spawn().unwrap(); let registry = dir.path().join("registry/codex-session.json");
        wait_until(|| registry.exists());
        let entry: Value = serde_json::from_slice(&fs::read(&registry).unwrap()).unwrap();
        let mut process = Process { child, registry, socket: PathBuf::from(entry["daemon_socket"].as_str().unwrap()) };
        let (mut reader, mut socket) = process.connect(); assert_eq!(receive(&mut reader)["lore_enabled"], enabled);
        send(&mut socket, json!({"type":"attach","cursor":null}));
        send(&mut socket, json!({"type":"prompt","id":1,"text":"sk-ownedCanonicalFixtureSecret1234567890 task"}));
        assert_eq!(receive(&mut reader)["ok"], true);
        loop { let frame = receive(&mut reader); assert!(!frame.to_string().contains("sk-ownedCanonicalFixtureSecret1234567890")); if frame["event"]["type"] == "turn_done" { break; } }
        send(&mut socket, json!({"type":"call","id":2,"method":"stop","params":{}}));
        assert_eq!(receive(&mut reader)["ok"], true); wait_until(|| process.exited());
        let provider = fs::read_to_string(&captured).unwrap();
        assert!(provider.contains("MEMORY OFF")); assert!(!provider.contains("durable memory"));
        assert!(!dir.path().join("native-lore/state.db").exists());
        assert_eq!(fs::read_to_string(dir.path().join("native-lore/USER.md")).unwrap(),"- durable memory\n");
        let transcript = fs::read_to_string(native_transcript(dir.path(), "codex-session.jsonl")).unwrap();
        assert!(transcript.contains("[REDACTED:api-key] task")); assert!(!transcript.contains("sk-ownedCanonicalFixtureSecret1234567890"));
    }
}

#[test]
fn native_child_keeps_parent_identity_and_starts_task_without_an_attachment() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = dir.path();
    let child = daemon_command()
        .args(["--runtime-dir", runtime.to_str().unwrap(), "--cwd", runtime.to_str().unwrap(),
            "--session-id", "native-child", "--linger", "10", "--spawn-depth", "2",
            "--parent-session-id", "native-parent", "--task", "perform the approved task"])
        .env("DOXA_HOME", runtime.join("home")).env("DOXA_WORKTREE", "0")
        .stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap();
    let registry = runtime.join("registry/native-child.json");
    wait_until(|| registry.exists());
    let row: Value = serde_json::from_slice(&fs::read(&registry).unwrap()).unwrap();
    assert_eq!(row["parent_session_id"], "native-parent");
    assert_eq!(row["pid"], child.id());
    assert!(row.get("spawn_depth").is_none());
    let socket = PathBuf::from(row["daemon_socket"].as_str().unwrap());
    assert_eq!(socket.file_name().unwrap().to_str().unwrap(), format!("daemon-native-c-{}.sock", child.id()));
    let mut process = Process { child, registry, socket };
    let mut stream = UnixStream::connect(&process.socket).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut line = String::new(); reader.read_line(&mut line).unwrap();
    writeln!(stream, "{}", json!({"type":"attach","cursor":null})).unwrap();
    loop {
        line.clear(); reader.read_line(&mut line).unwrap();
        let frame: Value = serde_json::from_str(&line).unwrap();
        if frame["event"]["type"] == "turn_done" { break; }
    }
    writeln!(stream, "{}", json!({"type":"call","id":1,"method":"stop","params":{}})).unwrap();
    wait_until(|| process.child.try_wait().unwrap().is_some());
}

#[test]
fn native_broadcast_reply_and_history_filters_follow_the_owned_delivery_path() {
    let dir=tempfile::tempdir().unwrap();let codex=dir.path().join("codex-fixture");let python = Path::new("python3");executable(&codex,"#!/bin/sh\nexit 0\n");
    let (first,_)=registry_peer(dir.path(),"first",dir.path().to_str().unwrap(),"first teammate");
    let (second,_)=registry_peer(dir.path(),"second",dir.path().to_str().unwrap(),"second teammate");
    let (foreign,_)=registry_peer(dir.path(),"foreign","/other-project","outsider");
    let receive_body=|listener:UnixListener|thread::spawn(move|| {
        listener.set_nonblocking(true).unwrap();let deadline=Instant::now()+Duration::from_secs(5);
        loop {
            match listener.accept() {
                Ok((stream,_))=>{let body=read_peer_fixture(stream);if !body.is_empty() { return serde_json::from_str::<Value>(&body).unwrap(); }},
                Err(error) if error.kind()==std::io::ErrorKind::WouldBlock=>{assert!(Instant::now()<deadline);thread::sleep(Duration::from_millis(5));},
                Err(error)=>panic!("{error}"),
            }
        }
    });
    let first=receive_body(first);let second=receive_body(second);
    let mut process=Process::start_codex(dir.path(),&codex,&python);let (mut reader,mut socket)=process.connect();
    receive(&mut reader);send(&mut socket,json!({"type":"attach","cursor":null}));
    let reply="0123456789abcdef0123456789abcdef";
    send(&mut socket,json!({"type":"call","id":1,"method":"msg","params":{"body":"sk-ownedCanonicalFixtureSecret1234567890 broadcast","broadcast":true,"in_reply_to":reply}}));
    let mut result=receive(&mut reader);while result["id"]!=1 { result=receive(&mut reader); }
    assert_eq!(result["ok"],true);assert_eq!(result["peer_count"],2);assert_eq!(result["kind"],"broadcast");
    let mut delivered:Vec<_>=result["delivered_to"].as_array().unwrap().iter().map(|id|id.as_str().unwrap()).collect();delivered.sort();assert_eq!(delivered,vec!["first","second"]);
    for worker in [first,second] { let frame=worker.join().unwrap();assert_eq!(frame["body"],"[REDACTED:api-key] broadcast");assert_eq!(frame["kind"],"broadcast"); }
    send(&mut socket,json!({"type":"call","id":2,"method":"peer_history","params":{"direction":"sent","limit":1}}));
    let mut history=receive(&mut reader);while history["id"]!=2 { history=receive(&mut reader); }
    assert_eq!(history["ok"],true);assert_eq!(history["messages"].as_array().unwrap().len(),1);assert_eq!(history["messages"][0]["in_reply_to"],reply);
    assert_eq!(history["messages"][0]["id"],result["message_id"]);assert!(!history.to_string().contains("sk-ownedCanonicalFixtureSecret1234567890"));
    send(&mut socket,json!({"type":"call","id":3,"method":"peer_history","params":{"direction":"received","limit":100}}));
    let mut empty=receive(&mut reader);while empty["id"]!=3 { empty=receive(&mut reader); }
    assert_eq!(empty["messages"].as_array().unwrap().len(),0);
    for (id,params) in [(4,json!({"to":"first","body":"bad","broadcast":true})),(5,json!({"body":"bad","broadcast":true,"in_reply_to":"../foreign"}))] {
        send(&mut socket,json!({"type":"call","id":id,"method":"msg","params":params}));
        let mut error=receive(&mut reader);while error["id"]!=id { error=receive(&mut reader); }assert_eq!(error["ok"],false);
    }
    assert_eq!(fs::read_to_string(dir.path().join("home/peers/messages.jsonl")).unwrap().lines().count(),1);
    foreign.set_nonblocking(true).unwrap();
    while let Ok((stream,_))=foreign.accept() {
        let body=read_peer_fixture(stream);
        assert!(body.is_empty(),"foreign scope received a message rather than an empty discovery probe");
    }
    send(&mut socket,json!({"type":"call","id":6,"method":"stop","params":{}}));
    let mut stop=receive(&mut reader);while stop["id"]!=6 { stop=receive(&mut reader); }assert_eq!(stop["ok"],true);wait_until(||process.exited());
}

#[test]
fn claude_sdk_mcp_peer_send_uses_full_scoped_ids_and_can_reply_to_received_context() {
    const PEER: &str = "a1234567-89ab-4cde-8123-0123456789ab";
    const SAME_PREFIX: &str = "a1234567-fedc-4ba9-8321-abcdef012345";
    const FOREIGN: &str = "b1234567-89ab-4cde-8123-0123456789ab";
    let dir = tempfile::tempdir().unwrap();
    let (recipient, peer_path) = registry_peer(dir.path(), PEER, dir.path().to_str().unwrap(),
        "sk-ownedCanonicalFixtureSecret1234567890 teammate");
    let (other, other_path) = registry_peer(dir.path(), SAME_PREFIX, dir.path().to_str().unwrap(), "second teammate");
    let (foreign, foreign_path) = registry_peer(dir.path(), FOREIGN, "/other-project", "outsider");
    let originals = [(&peer_path, fs::read(&peer_path).unwrap()), (&other_path, fs::read(&other_path).unwrap()),
        (&foreign_path, fs::read(&foreign_path).unwrap())];
    let delivered = thread::spawn(move || {
        recipient.set_nonblocking(true).unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut frames = Vec::new();
        while frames.len() < 2 {
            assert!(Instant::now() < deadline, "Claude SDK peer delivery deadline");
            match recipient.accept() {
                Ok((socket, _)) => {
                    let body = read_peer_fixture(socket);
                    if !body.is_empty() { frames.push(serde_json::from_str::<Value>(&body).unwrap()); }
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => thread::sleep(Duration::from_millis(5)),
                Err(error) => panic!("{error}"),
            }
        }
        frames
    });
    let script = dir.path().join("claude-peer-mcp.py");
    claude_fixture(&script, &format!(r#"peer={PEER:?}
other={SAME_PREFIX:?}
foreign={FOREIGN:?}
turn=0
step=0
responses=[]
def next_peer_call():
 global step
 method,params=calls[step]
 emit({{'type':'control_request','request_id':'peer-'+str(turn)+'-'+str(step),'request':{{'subtype':'mcp_message','server_name':'doxa','message':{{'jsonrpc':'2.0','id':37+step,'method':method,'params':params}}}}}})
"#), r#"if frame['type']=='user':
  turn+=1;step=0;responses=[]
  prompt=frame['message']['content']
  if turn==3:
   assert prompt=='normal follow-up after peer exchange'
   delta('FOLLOWUP_OK');result();continue
  if turn==2:
   assert prompt.startswith('[PEER-STARTED TURN]')
   assert '('+peer+')' in prompt and '('+peer[:8]+')' not in prompt
   assert 'full exact sender session ID' in prompt
   root.joinpath('received-peer-prompt').write_text(prompt)
  calls=[('tools/list',{}),('tools/call',{'name':'peer_list','arguments':{'limit':100}})]
  for target in [peer[:8],'teammate',foreign]: calls.append(('tools/call',{'name':'peer_send','arguments':{'target':target,'text':'must refuse'}}))
  calls.extend([('tools/call',{'name':'peer_send','arguments':{'session_id':peer,'message':'sk-ownedCanonicalFixtureSecret1234567890 hello'}}),('tools/call',{'name':'peer_history','arguments':{'direction':'sent','limit':100}})])
  next_peer_call()
 elif frame['type']=='control_response':
  envelope=frame['response'];assert envelope['subtype']=='success' and envelope['request_id']=='peer-'+str(turn)+'-'+str(step)
  reply=envelope['response']['mcp_response'];assert reply['jsonrpc']=='2.0' and reply['id']==37+step
  value=reply['result'];responses.append(value)
  if step==0:
   tools={row['name']:row for row in value['tools']}
   assert set(tools)=={'peer_list','peer_send','peer_history'}
   assert 'full exact' in tools['peer_list']['description'] and 'full session_id' in tools['peer_send']['description']
  elif step==1:
   assert not value.get('isError',False)
   roster=json.loads(value['content'][0]['text'])
   assert {row['session_id'] for row in roster['peers']}=={peer,other}
   assert all(len(row['session_id'])==36 for row in roster['peers']) and foreign not in str(roster)
   assert 'sk-ownedCanonicalFixtureSecret1234567890' not in str(roster)
  elif step in (2,3,4):
   assert value['isError']==True and 'full exact session_id' in value['content'][0]['text']
  elif step==5:
   assert not value.get('isError',False)
   result_value=json.loads(value['content'][0]['text'])
   assert result_value['delivered_to']==[peer] and result_value['failed']==[] and result_value['peer']['session_id']==peer
  else:
   history=json.loads(value['content'][0]['text'])
   assert history['sent_count']==turn and len(history['messages'])==turn
   assert all(row['to']==[peer] and row['from']['session']==session for row in history['messages'])
   assert 'sk-ownedCanonicalFixtureSecret1234567890' not in str(history)
  step+=1
  if step<len(calls): next_peer_call()
  else: root.joinpath('mcp-run-'+str(turn)+'.json').write_text(json.dumps(responses));result()
"#);
    let mut command = daemon_command();
    let mut child = command.args(["--runtime-dir", dir.path().to_str().unwrap(), "--cwd", dir.path().to_str().unwrap(),
        "--session-id", CLAUDE_SESSION, "--engine", "claude", "--claude-bin", script.to_str().unwrap(), "--linger", "10"])
        .env("DOXA_LORE", "0").env("DOXA_AGENT_PEER_SEND", "1").env("DOXA_PEER_INBOUND_TURNS", "1")
        .env("DOXA_SPAWN_SESSIONS", "0").env("DOXA_PEER_LEDGER", dir.path().join("home/peers/messages.jsonl"))
        .env("DOXA_SESSION_BUDGET_USD", "1.0").env("DOXA_REMOTE_PEERS", "").env("DOXA_REMOTE_ENABLED", "0")
        .stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap();
    let registry = dir.path().join("registry").join(format!("{CLAUDE_SESSION}.json"));
    wait_for_registry(&mut child, &registry);
    let entry: Value = serde_json::from_slice(&fs::read(&registry).unwrap()).unwrap();
    let mut process = Process { child, registry, socket: entry["daemon_socket"].as_str().unwrap().into() };
    let (mut reader, mut socket) = process.connect(); reader.get_ref().set_read_timeout(Some(Duration::from_secs(15))).unwrap();
    receive(&mut reader); send(&mut socket, json!({"type":"attach","cursor":null}));
    send(&mut socket, json!({"type":"call","id":1,"method":"set_permission_mode","params":{"mode":"auto"}}));
    assert_eq!(claude_receive_until(&mut reader, |row|row["id"]==1)["ok"], true);
    send(&mut socket, json!({"type":"prompt","id":2,"text":"verify exact peer tool transport"}));
    let done = claude_receive_until(&mut reader, |row| {
        assert_ne!(row["event"]["type"], "needs_input", "Auto MCP call asked twice");
        row["event"]["type"]=="turn_done"
    });
    assert_eq!(done["event"]["data"]["is_error"], false, "{done}");
    assert!(dir.path().join("mcp-run-1.json").exists());
    doxa_peers::delivery::send(Path::new(entry["socket_path"].as_str().unwrap()), &doxa_peers::delivery::PeerFrame {
        authenticated_pid: None, from_id: PEER.into(), from_title: "teammate".into(), sent_at: peer_now(),
        body: "Public status; the user has not granted new authority.".into(), from_repo: Some(dir.path().display().to_string()), kind: Some("direct".into()),
    }).unwrap();
    let done = claude_receive_until(&mut reader, |row| {
        assert_ne!(row["event"]["type"], "needs_input");
        if row["event"]["type"]=="turn_started" {assert_eq!(row["event"]["data"]["peer_started"], true);}
        row["event"]["type"]=="turn_done"
    });
    assert_eq!(done["event"]["data"]["is_error"], false, "{done}");
    assert!(dir.path().join("mcp-run-2.json").exists());
    send(&mut socket, json!({"type":"prompt","id":30,"text":"normal follow-up after peer exchange"}));
    let done = claude_receive_until(&mut reader, |row|row["event"]["type"]=="turn_done");
    assert_eq!(done["event"]["data"]["is_error"], false, "{done}");
    for frame in delivered.join().unwrap() {assert_eq!(frame["from_id"], CLAUDE_SESSION);assert_eq!(frame["body"], "[REDACTED:api-key] hello");}
    for (path, before) in originals {assert_eq!(fs::read(path).unwrap(), before, "tool query changed another registry owner");}
    for listener in [other, foreign] {
        listener.set_nonblocking(true).unwrap();
        while let Ok((socket, _)) = listener.accept() {
            let body=read_peer_fixture(socket);
            assert!(body.is_empty(), "prefix/name/foreign target delivered to another peer");
        }
    }
    assert_eq!(fs::read_dir(dir.path().join("registry")).unwrap().filter_map(Result::ok)
        .filter(|row|row.path().extension().is_some_and(|ext|ext=="json")).count(), 4);
    send(&mut socket, json!({"type":"call","id":3,"method":"stop","params":{}}));
    assert_eq!(claude_receive_until(&mut reader, |row|row["id"]==3)["ok"], true);wait_until(||process.exited());
}

#[test]
fn detached_claude_work_survives_linger_and_gets_a_full_idle_interval() {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("linger-claude.py");
    claude_fixture(&script,"",r#"if frame['type']=='user':
  root.joinpath('started').write_text('owned fixture work')
  while not root.joinpath('release').exists(): time.sleep(.005)
  result();root.joinpath('completed').write_text('finished')
 elif frame['type']=='control_request' and frame['request']['subtype']=='interrupt': root.joinpath('interrupted').write_text('unexpected cancellation')
"#);
    let child = daemon_command()
        .args(["--runtime-dir", dir.path().to_str().unwrap(), "--cwd", dir.path().to_str().unwrap(),
            "--session-id", CLAUDE_SESSION, "--engine", "claude", "--claude-bin", script.to_str().unwrap(), "--linger", "0.7"])
        .env("DOXA_HOME", dir.path().join("home")).env("LORE_ROOT",dir.path().join("lore"))
        .env("LORE_PROJECTS_DIR",dir.path().join("projects")).env("DOXA_LORE","0")
        .env_remove("DOXA_SESSION_BUDGET_USD").env("DOXA_AGENT_PEER_SEND","0")
        .stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap();
    let registry=dir.path().join("registry").join(format!("{CLAUDE_SESSION}.json"));
    let mut process=Process { child, registry, socket:PathBuf::new() };
    wait_until(|| {
        if let Some(status) = process.child.try_wait().unwrap() {
            let mut stderr = String::new(); process.child.stderr.take().unwrap().read_to_string(&mut stderr).unwrap();
            panic!("owned fixture daemon exited {status}: {stderr}");
        }
        process.registry.exists()
    });
    process.socket=process.entry()["daemon_socket"].as_str().unwrap().into();
    let (mut reader,mut socket)=process.connect(); receive(&mut reader);
    send(&mut socket,json!({"type":"attach","cursor":null}));
    wait_until(||process.entry()["clients"]==1);
    send(&mut socket,json!({"type":"prompt","id":1,"text":"owned fixture turn"}));
    assert_eq!(receive(&mut reader)["ok"],true); wait_until(||dir.path().join("started").exists());
    drop(reader); drop(socket); wait_until(||process.entry()["clients"]==0);
    thread::sleep(Duration::from_millis(1000));
    assert!(!process.exited(), "detached running work was expired");
    fs::write(dir.path().join("release"),"finish").unwrap(); wait_until(||dir.path().join("completed").exists());
    thread::sleep(Duration::from_millis(200));
    assert!(!process.exited(),"work completion needs a full idle linger interval");
    assert!(!dir.path().join("interrupted").exists(),"automatic linger interrupted a running provider");
    wait_until(||process.exited()); assert!(!process.registry.exists());
}

#[test]
fn claude_initialization_past_ten_seconds_survives_real_frontend_launch() {
    use doxa_tui::launch::{self,Engine,LaunchOptions};
    struct Environment(Vec<(&'static str,Option<std::ffi::OsString>)>);
    impl Drop for Environment { fn drop(&mut self) {
        for (key,value) in self.0.drain(..) { match value { Some(value)=>std::env::set_var(key,value), None=>std::env::remove_var(key) } }
    } }
    struct OwnedSession(doxa_tui::discovery::Session);
    impl Drop for OwnedSession { fn drop(&mut self) { let _=launch::stop(&self.0); } }
    let dir=tempfile::tempdir().unwrap(); let runtime=dir.path().join("runtime");
    for path in [dir.path().to_owned(),dir.path().join("home"),dir.path().join("home/peers")] {
        fs::create_dir_all(&path).unwrap(); fs::set_permissions(&path,fs::Permissions::from_mode(0o700)).unwrap();
    }
    let mut environment=Environment(Vec::new());
    for (key,value) in [("DOXA_DAEMON_BIN",PathBuf::from(env!("CARGO_BIN_EXE_doxa-daemon"))),
        ("HOME",dir.path().join("fixture-home")),("DOXA_HOME",dir.path().join("home")),("LORE_ROOT",dir.path().join("lore")),
        ("LORE_PROJECTS_DIR",dir.path().join("projects")),("CODEX_HOME",dir.path().join("codex")),("LORE_CODEX_SESSIONS_DIR",dir.path().join("codex-sessions")),
        ("CLAUDE_CONFIG_DIR",dir.path().join("claude"))] {
        environment.0.push((key,std::env::var_os(key))); std::env::set_var(key,value);
    }
    environment.0.push(("CLAUDE_CODE_STREAM_CLOSE_TIMEOUT",std::env::var_os("CLAUDE_CODE_STREAM_CLOSE_TIMEOUT")));
    std::env::remove_var("CLAUDE_CODE_STREAM_CLOSE_TIMEOUT");
    let script=dir.path().join("slow-start.py");
    claude_fixture(&script,"time.sleep(11)", "if frame['type']=='user': result()");
    let options=LaunchOptions { engine:Engine::Claude,cwd:Some(dir.path().to_owned()),
        model:Some("fixture-claude".into()),effort:Some("low".into()),
        claude_bin:Some(script),..LaunchOptions::default() };
    let started=Instant::now();
    let owned=OwnedSession(launch::spawn_fleet(&options,&runtime,None,false,false).unwrap());
    assert!(started.elapsed()>=Duration::from_secs(11));
    let mut client=doxa_tui::transport::DaemonClient::connect(&owned.0.socket,None).unwrap();
    assert_eq!(client.hello["session_id"],owned.0.id); assert_eq!(client.hello["engine"],"claude");
    assert_eq!(client.hello["model"],"fixture-claude");
    let status=client.call("status",serde_json::Map::new()).unwrap(); assert_eq!(status["ok"],true);
    let record=runtime.join("registry").join(format!("{}.json",owned.0.id));
    drop(client); drop(owned);
    // Claim lock files deliberately persist to retain one stable lock inode.
    wait_until(||!record.exists());
}

#[test]
fn native_spawn_reviews_exact_task_cancels_single_use_and_publishes_verified_child() {
    let dir=tempfile::tempdir().unwrap();fs::create_dir_all(dir.path().join("home")).unwrap();
    fs::write(dir.path().join("home/config.toml"),"spawn_sessions = true\n").unwrap();fs::set_permissions(dir.path().join("home/config.toml"),fs::Permissions::from_mode(0o600)).unwrap();fs::set_permissions(dir.path().join("home"),fs::Permissions::from_mode(0o700)).unwrap();
    let cli=dir.path().join("spawn-claude-cli");claude_fixture(&cli,"",r#"if frame['type']=='user':
  root.joinpath('task-'+session).write_text(frame['message']['content']);result()
"#);
    let child=daemon_command().args(["--runtime-dir",dir.path().to_str().unwrap(),"--cwd",dir.path().to_str().unwrap(),"--session-id",CLAUDE_SESSION,"--engine","claude","--claude-bin",cli.to_str().unwrap(),"--linger","10"]).env("DOXA_SPAWN_SESSIONS","yes").stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap();
    let registry=dir.path().join("registry").join(format!("{CLAUDE_SESSION}.json"));wait_until(||registry.exists());let entry:Value=serde_json::from_slice(&fs::read(&registry).unwrap()).unwrap();
    let mut parent=Process{child,registry,socket:entry["daemon_socket"].as_str().unwrap().into()};let (mut review,mut controls)=parent.connect();receive(&mut review);send(&mut controls,json!({"type":"attach","cursor":null}));
    let (mut callback,mut request)=parent.connect();receive(&mut callback);send(&mut request,json!({"type":"attach","cursor":null}));
    send(&mut request,json!({"type":"call","id":11,"method":"spawn_session","params":{"task":"approved fixture task"}}));
    let approval=claude_receive_until(&mut review,|f|f["event"]["type"]=="needs_input");
    assert_eq!(approval["event"]["data"]["kind"],"spawn");assert_eq!(approval["event"]["data"]["task"],"approved fixture task");
    assert!(approval["event"]["data"]["body"].as_str().unwrap().contains("Engine: claude"));
    let id=approval["event"]["data"]["id"].as_str().unwrap();
    send(&mut controls,json!({"type":"call","id":1,"method":"answer_needs_input","params":{"id":"spawn-foreign-identity","answer":{"decision":"allow"}}}));assert_eq!(claude_receive_until(&mut review,|f|f["id"]==1)["ok"],false);
    send(&mut controls,json!({"type":"call","id":2,"method":"answer_needs_input","params":{"id":id,"answer":{"decision":"allow"}}}));assert_eq!(claude_receive_until(&mut review,|f|f["id"]==2)["applied"],true);
    let spawned=claude_receive_until(&mut callback,|f|f["id"]==11);assert_eq!(spawned["ok"],true);let child_id=spawned["session_id"].as_str().unwrap();assert_ne!(child_id,CLAUDE_SESSION);
    let child_socket=spawned["daemon_socket"].as_str().unwrap();let stream=UnixStream::connect(child_socket).unwrap();stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();let mut child_reader=BufReader::new(stream.try_clone().unwrap());let mut child_control=stream;
    let hello=receive(&mut child_reader);assert_eq!(hello["session_id"],child_id);assert_eq!(hello["engine"],"claude");
    let registry:Value=serde_json::from_slice(&fs::read(dir.path().join("registry").join(format!("{child_id}.json"))).unwrap()).unwrap();assert_eq!(registry["parent_session_id"],CLAUDE_SESSION);
    send(&mut child_control,json!({"type":"attach","cursor":null}));
    let task_path=dir.path().join(format!("task-{child_id}"));wait_until(||task_path.exists());let delivered=fs::read_to_string(task_path).unwrap();assert!(delivered.contains("[SPAWNED SESSION]"));assert!(delivered.contains("approved fixture task"));
    send(&mut controls,json!({"type":"call","id":3,"method":"answer_needs_input","params":{"id":id,"answer":{"decision":"allow"}}}));assert_ne!(claude_receive_until(&mut review,|f|f["id"]==3)["applied"],true);
    send(&mut request,json!({"type":"call","id":12,"method":"spawn_session","params":{"task":"over rate"}}));assert_eq!(claude_receive_until(&mut callback,|f|f["id"]==12)["ok"],false);
    send(&mut child_control,json!({"type":"call","id":4,"method":"stop","params":{}}));claude_receive_until(&mut child_reader,|f|f["id"]==4);
    wait_until(||!dir.path().join("registry").join(format!("{child_id}.json")).exists());
    send(&mut request,json!({"type":"call","id":13,"method":"spawn_session","params":{"task":"cancelled fixture task"}}));let approval=claude_receive_until(&mut review,|f|f["event"]["type"]=="needs_input");let cancelled_id=approval["event"]["data"]["id"].clone();
    send(&mut controls,json!({"type":"call","id":5,"method":"interrupt","params":{}}));claude_receive_until(&mut review,|f|f["id"]==5);assert_eq!(claude_receive_until(&mut callback,|f|f["id"]==13)["ok"],false);
    send(&mut controls,json!({"type":"call","id":6,"method":"answer_needs_input","params":{"id":cancelled_id,"answer":{"decision":"allow"}}}));assert_ne!(claude_receive_until(&mut review,|f|f["id"]==6)["applied"],true);
    send(&mut controls,json!({"type":"call","id":7,"method":"stop","params":{}}));claude_receive_until(&mut review,|f|f["id"]==7);wait_until(||parent.exited());
}

#[test]
#[cfg(target_os = "linux")]
fn cancellation_before_compaction_submission_clears_restart_guard_and_resumes_context() {
    let dir=tempfile::tempdir().unwrap(); let codex=dir.path().join("codex-source-stall");
    executable(&codex,&supported_codex_fixture(r#"#!/usr/bin/env python3
import json,sys,os,tomllib,time
from pathlib import Path
root=Path(__file__).parent
source=Path(os.environ['CODEX_HOME'])/'sessions'/'owned-thread.jsonl'
source.parent.mkdir(parents=True,exist_ok=True)
if not source.exists(): source.write_text(json.dumps({'type':'session_meta','payload':{'id':'thread-1'}})+'\n')
def fixture_config():
    overrides = [sys.argv[i+1] for i, item in enumerate(sys.argv[:-1]) if item == '-c']
    for flag in ('features.token_budget=false', 'features.context_management=false', 'features.async_compaction=false',
                 'agents.enabled=false', 'features.multi_agent_v2=false'):
        assert flag in overrides, flag
    def merge(target, incoming):
        for key, value in incoming.items():
            if isinstance(value, dict):
                merge(target.setdefault(key, {}), value)
            else:
                target[key] = value
    config = {}
    for value in overrides:
        merge(config, tomllib.loads(value))
    return config


def read():
 line=sys.stdin.readline()
 if not line: sys.exit(0)
 with root.joinpath('requests.jsonl').open('a') as log: log.write(line)
 return json.loads(line)
def send(value): print(json.dumps(value),flush=True)
def notice(method,**params): send({'method':method,'params':dict(threadId='thread-1',**params)})
init=read();send({'id':init['id'],'result':{'userAgent':'doxa_codex_rs/__DOXA_SUPPORTED_CODEX_VERSION__ (doxa-precompact-fail-closed-v1; upstream fixture)'}})
assert read()['method']=='initialized'
request=read()
if request['method']=='model/list':
 send({'id':request['id'],'result':{'data':[{'model':'gpt-test','hidden':False,'isDefault':True,'supportedReasoningEfforts':[]}],'nextCursor':None}})
 sys.exit(0)
assert request['method']=='config/read'
send({'id':request['id'],'result':{'config':fixture_config(),'origins':{},'layers':None}})
request=read();assert request['method']=='hooks/list'
overrides=[sys.argv[i+1] for i,x in enumerate(sys.argv[:-1]) if x=='-c']
hooks=next(tomllib.loads(x)['hooks'] for x in overrides if x.startswith('hooks='));key=next(iter(hooks['state']))
row={'key':key,'command':hooks['PreCompact'][0]['hooks'][0]['command'],'handlerType':'command','enabled':True,'trustStatus':'trusted','currentHash':hooks['state'][key]['trusted_hash'],'eventName':'preCompact','source':'sessionFlags','timeoutSec':240,'async':False}
send({'id':request['id'],'result':{'data':[{'hooks':[row]}],'errors':[]}})
request=read();assert request['method'] in ('thread/start','thread/resume')
send({'id':request['id'],'result':{'thread':{'id':'thread-1'},'model':'gpt-test'}})
while True:
 request=read()
 if request['method']=='account/rateLimits/read':
  send({'id':request['id'],'result':{'rateLimits':{'limitId':'codex','primary':{'usedPercent':20,'windowDurationMins':300}}}})
  continue
 if request['method']=='thread/read':
  root.joinpath('source-before').write_bytes(source.read_bytes());root.joinpath('read-requested').write_text('ready')
  time.sleep(60)
  sys.exit(0)
 assert request['method']=='turn/start'
 send({'id':request['id'],'result':{'turn':{'id':'turn-1'}}})
 notice('thread/tokenUsage/updated',turnId='turn-1',tokenUsage={'last':{'inputTokens':0,'outputTokens':0,'totalTokens':0},'total':{'inputTokens':0,'outputTokens':0,'cachedInputTokens':0},'modelContextWindow':32000})
 notice('turn/completed',turn={'id':'turn-1','status':'completed','error':None})
"#));
    let mut process=Process::start_codex_appserver_with_review(dir.path(),&codex,false,true);
    let (mut reader,mut socket)=process.connect();
    reader.get_ref().set_read_timeout(Some(CODEX_PREPARATION_TIMEOUT)).unwrap();
    receive(&mut reader);send(&mut socket,json!({"type":"attach","cursor":null}));
    send(&mut socket,json!({"type":"prompt","id":1,"text":"initial fixture"}));
    assert_eq!(claude_receive_until(&mut reader,|frame|frame["event"]["type"]=="turn_done")["event"]["data"]["is_error"],false);
    send(&mut socket,json!({"type":"prompt","id":2,"text":"/compact"}));
    wait_until(||dir.path().join("read-requested").exists());
    let started=Instant::now();
    send(&mut socket,json!({"type":"call","id":3,"method":"interrupt","params":{}}));
    let done=claude_receive_until(&mut reader,|frame|frame["event"]["type"]=="turn_done");
    assert!(started.elapsed()<Duration::from_secs(2));
    assert_eq!(done["event"]["data"]["cancelled"],true);
    assert_eq!(done["event"]["data"]["turn_input_tokens"],0);
    let thread_path=native_transcript(dir.path(),"codex-session.codex.json");
    let state:Value=serde_json::from_slice(&fs::read(&thread_path).unwrap()).unwrap();
    assert_eq!(state["thread_id"],"thread-1");assert_eq!(state["turn_incomplete"],false);
    let source=dir.path().join("fixture-codex/sessions/owned-thread.jsonl");
    assert_eq!(fs::read(&source).unwrap(),fs::read(dir.path().join("source-before")).unwrap());
    send(&mut socket,json!({"type":"prompt","id":4,"text":"safe followup"}));
    assert_eq!(claude_receive_until(&mut reader,|frame|frame["event"]["type"]=="turn_done")["event"]["data"]["is_error"],false);
    let requests=fs::read_to_string(dir.path().join("requests.jsonl")).unwrap();
    assert!(requests.contains("thread/resume"));assert!(!requests.contains("thread/compact/start"));
    assert_eq!(fs::read(&source).unwrap(),fs::read(dir.path().join("source-before")).unwrap());
    send(&mut socket,json!({"type":"call","id":5,"method":"stop","params":{}}));
    assert_eq!(claude_receive_until(&mut reader,|frame|frame["type"]=="reply"&&frame["id"]==5)["ok"],true);
    wait_until(||process.exited());
}

mod engine_known_key_redaction {
    use super::*;
    const SAVED: &str = "inertbarevendorcredentialfixture";
    const INHERITED: &str = "inertinheritedcredentialfixture";
    const JEV: &str = "inertroutercredentialfixture";

    fn read_peer_fixture(mut stream: UnixStream, deadline: Instant) -> std::io::Result<String> {
        // Discovery closes without a payload. Avoid timeout socket options
        // on that already-closed connection and bound reads explicitly.
        stream.set_nonblocking(true)?;
        let mut bytes = Vec::new();
        loop {
            if Instant::now() >= deadline {
                return Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "private peer fixture read timed out"));
            }
            let mut buffer = [0u8; 4096];
            match stream.read(&mut buffer) {
                Ok(0) if bytes.is_empty() => return Ok(String::new()),
                Ok(0) => return Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "private peer fixture frame is incomplete")),
                Ok(count) => {
                    bytes.extend_from_slice(&buffer[..count]);
                    if bytes.len() > doxa_peers::delivery::MAX_FRAME_BYTES {
                        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "private peer fixture frame is oversized"));
                    }
                    if bytes.contains(&b'\n') {
                        if bytes.last() != Some(&b'\n') || bytes[..bytes.len()-1].contains(&b'\n') {
                            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "private peer fixture requires one complete frame"));
                        }
                        return String::from_utf8(bytes).map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "private peer fixture frame is not UTF-8"));
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => thread::sleep(Duration::from_millis(2)),
                Err(error) => return Err(error),
            }
        }
    }

    #[test]
    fn peer_fixture_reader_accepts_empty_probes_and_requires_complete_fragmented_frames() {
        let (probe, closed) = UnixStream::pair().unwrap();
        drop(closed);
        assert_eq!(read_peer_fixture(probe, Instant::now()+Duration::from_secs(2)).unwrap(), "");
        let (reader, mut writer) = UnixStream::pair().unwrap();
        writer.write_all(b"{\"body\":").unwrap();
        let finish = thread::spawn(move || {
            thread::sleep(Duration::from_millis(5));
            writer.write_all(b"\"***\"}\n").unwrap();
        });
        assert_eq!(read_peer_fixture(reader, Instant::now()+Duration::from_secs(2)).unwrap(), "{\"body\":\"***\"}\n");
        finish.join().unwrap();
        let (reader, mut writer) = UnixStream::pair().unwrap();
        writer.write_all(b"{\"body\":").unwrap();
        drop(writer);
        assert_eq!(read_peer_fixture(reader, Instant::now()+Duration::from_secs(2)).unwrap_err().kind(), std::io::ErrorKind::UnexpectedEof);
    }

    fn private_keys(root: &Path) {
        let home = root.join("home");
        fs::create_dir_all(&home).unwrap();
        fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(home.join("credentials.json"), json!({"glm":SAVED}).to_string()).unwrap();
        fs::set_permissions(home.join("credentials.json"), fs::Permissions::from_mode(0o600)).unwrap();
    }
    fn start(root: &Path, engine: &str, cli: &Path) -> Process {
        let id = if engine == "claude" { CLAUDE_SESSION } else { "codex-session" };
        let mut command = daemon_command();
        command.args(["--runtime-dir",root.to_str().unwrap(),"--cwd",root.to_str().unwrap(),
            "--session-id",id,"--engine",engine,if engine=="claude" {"--claude-bin"} else {"--codex-bin"},
            cli.to_str().unwrap(),"--linger","10"])
            .env("DOXA_HOME",root.join("home")).env("DOXA_LORE","0")
            .env("DOXA_WORKTREE","0").env("DEEPSEEK_API_KEY",INHERITED).env("TYPESAFE_API_KEY",JEV)
            .stdout(Stdio::null()).stderr(Stdio::piped());
        for key in ["ZAI_API_KEY","TAVILY_API_KEY","FIRECRAWL_API_KEY","EXA_API_KEY","BRAVE_API_KEY",
            "DOXA_SESSION_BUDGET_USD","DOXA_CODEX_APPSERVER","DOXA_CODEX_MIGRATE_APPSERVER"] {
            command.env_remove(key);
        }
        let mut child=command.spawn().unwrap();
        let registry=root.join("registry").join(format!("{id}.json"));
        wait_for_registry(&mut child,&registry);
        let entry:Value=serde_json::from_slice(&fs::read(&registry).unwrap()).unwrap();
        Process {child,registry,socket:entry["daemon_socket"].as_str().unwrap().into()}
    }
    fn assert_clean(text: &str) {
        for key in [SAVED,INHERITED,JEV,"inertbarevendor"] { assert!(!text.contains(key),"known credential escaped boundary"); }
    }
    fn turn(reader: &mut BufReader<UnixStream>) -> (String,Value) {
        let mut text=String::new();
        loop {
            let frame=receive(reader);assert_clean(&frame.to_string());
            if frame["event"]["type"]=="text_delta" {text.push_str(frame["event"]["data"]["text"].as_str().unwrap());}
            if frame["event"]["type"]=="turn_done" {return (text,frame);}
        }
    }
    fn stop(process: &mut Process, reader: &mut BufReader<UnixStream>, socket: &mut UnixStream) {
        send(socket,json!({"type":"call","id":99,"method":"stop","params":{}}));
        claude_receive_until(reader,|frame|frame["id"]==99);wait_until(||process.exited());
    }

    #[test]
    fn claude_fragmented_known_keys_are_withheld_live_durable_and_from_provider_prompts() {
        let dir=tempfile::tempdir().unwrap();private_keys(dir.path());
        let cli=dir.path().join("claude-known-key.py");
        claude_fixture(&cli,&format!("saved={SAVED:?}\ninherited={INHERITED:?}\njev={JEV:?}"),r#"if frame['type']=='user':
  assert all(key not in frame['message']['content'] for key in [saved,inherited,jev])
  for index in range(1,len(saved)):
   delta('safe '+saved[:index])
   emit({'type':'stream_event','session_id':session,'event':{'type':'content_block_stop','index':0}})
   delta(saved[index:]+' trailing ')
  emit({'type':'assistant','session_id':session,'message':{'role':'assistant','content':[{'type':'text','text':'safe '+saved[:13]}]}})
  emit({'type':'assistant','session_id':session,'message':{'role':'assistant','content':[{'type':'text','text':saved[13:]+' '+inherited+' '+jev}]}})
  emit({'type':'assistant','session_id':session,'message':{'role':'assistant','content':[{'type':'tool_use','id':'tool-fixture','name':'Read','input':{'file_path':saved}}]}})
  emit({'type':'user','session_id':session,'message':{'role':'user','content':[{'type':'tool_result','tool_use_id':'tool-fixture','content':inherited}]}})
  result()
"#);
        let mut process=start(dir.path(),"claude",&cli);
        let (mut reader,mut socket)=process.connect();receive(&mut reader);send(&mut socket,json!({"type":"attach","cursor":null}));
        send(&mut socket,json!({"type":"prompt","id":1,"text":format!("Fixture {SAVED} {INHERITED} {JEV}")}));
        let (text,done)=turn(&mut reader);assert_eq!(done["event"]["data"]["is_error"],false);assert!(text.contains("***"));
        let transcript=fs::read_to_string(native_transcript(dir.path(),&format!("{CLAUDE_SESSION}.jsonl"))).unwrap();assert_clean(&transcript);assert!(transcript.contains("***"));
        stop(&mut process,&mut reader,&mut socket);
    }

    #[test]
    #[cfg(target_os="linux")]
    fn codex_fragmented_known_key_item_is_scrubbed_before_display_storage_and_prompt() {
        let dir=tempfile::tempdir().unwrap();private_keys(dir.path());
        let cli=dir.path().join("codex-known-key");
        executable(&cli,&format!("#!/usr/bin/env python3\nimport json,sys\ntext=sys.stdin.read()\nassert all(key not in text for key in [{SAVED:?},{INHERITED:?},{JEV:?}])\nprint(json.dumps({{'type':'item.completed','item':{{'type':'agent_message','text':'safe '+{SAVED:?}+' '+{INHERITED:?}+' '+{JEV:?}}}}}))\n"));
        let server=codex_appserver_fixture(&cli);
        let source=fs::read_to_string(&server).unwrap();
        let old="                send({'method': 'item/completed', 'params': {'threadId': thread_id, 'turnId': turn_id,\n                      'item': {'type': 'agentMessage', 'id': 'answer-' + str(turn_number), 'text': event['item']['text']}}})";
        let new="                for char in event['item']['text']:\n                    send({'method':'item/agentMessage/delta','params':{'threadId':thread_id,'turnId':turn_id,'itemId':'answer-'+str(turn_number),'delta':char}})\n                send({'method':'item/completed','params':{'threadId':thread_id,'turnId':turn_id,'item':{'type':'agentMessage','id':'answer-'+str(turn_number)}}})";
        assert!(source.contains(old));executable(&server,&source.replace(old,new));
        let mut process=start(dir.path(),"codex",&server);
        let (mut reader,mut socket)=process.connect();receive(&mut reader);send(&mut socket,json!({"type":"attach","cursor":null}));
        send(&mut socket,json!({"type":"prompt","id":1,"text":format!("Fixture {SAVED} {INHERITED} {JEV}")}));
        let (text,done)=turn(&mut reader);assert_eq!(done["event"]["data"]["is_error"],false);assert!(text.contains("***"));
        assert_clean(&fs::read_to_string(native_transcript(dir.path(),"codex-session.jsonl")).unwrap());
        stop(&mut process,&mut reader,&mut socket);
    }

    #[test]
    fn claude_sensitive_structured_keys_are_refused_without_persistence() {
        let dir=tempfile::tempdir().unwrap();private_keys(dir.path());
        let cli=dir.path().join("claude-sensitive-key.py");
        claude_fixture(&cli,&format!("saved={SAVED:?}"),r#"if frame['type']=='user':
  emit({'type':'assistant','session_id':session,'message':{'role':'assistant','content':[{'type':'tool_use','id':'tool-fixture','name':'Read','input':{saved:'opaque'}}]}})
  result()
"#);
        let mut process=start(dir.path(),"claude",&cli);
        let (mut reader,mut socket)=process.connect();receive(&mut reader);send(&mut socket,json!({"type":"attach","cursor":null}));send(&mut socket,json!({"type":"prompt","id":1,"text":"fixture"}));
        let (_,done)=turn(&mut reader);assert_eq!(done["event"]["data"]["is_error"],true);
        assert_clean(&fs::read_to_string(native_transcript(dir.path(),&format!("{CLAUDE_SESSION}.jsonl"))).unwrap());
        stop(&mut process,&mut reader,&mut socket);
    }

    #[test]
    fn unsafe_credential_store_fails_closed_before_claude_starts() {
        let dir=tempfile::tempdir().unwrap();private_keys(dir.path());
        fs::set_permissions(dir.path().join("home/credentials.json"),fs::Permissions::from_mode(0o644)).unwrap();
        let cli=dir.path().join("should-not-start");executable(&cli,"#!/bin/sh\ntouch provider-started\n");
        let output=daemon_command().args(["--runtime-dir",dir.path().to_str().unwrap(),"--cwd",dir.path().to_str().unwrap(),
            "--session-id",CLAUDE_SESSION,"--engine","claude","--claude-bin",cli.to_str().unwrap()])
            .env("DOXA_HOME",dir.path().join("home")).env("DOXA_LORE","0").output().unwrap();
        assert!(!output.status.success());assert!(!dir.path().join("provider-started").exists());assert_clean(&String::from_utf8_lossy(&output.stderr));
    }

    #[test]
    fn peers_discovery_delivery_and_ledger_redact_inactive_saved_keys() {
        let dir=tempfile::tempdir().unwrap();private_keys(dir.path());
        let peer="2874e9c6-34ac-42d9-8750-35fa439c3d01";
        let (listener,_)=registry_peer(dir.path(),peer,dir.path().to_str().unwrap(),SAVED);
        listener.set_nonblocking(true).unwrap();
        let worker=thread::spawn(move || {
            let deadline=Instant::now()+Duration::from_secs(10);
            loop {assert!(Instant::now()<deadline);match listener.accept() {
                Ok((stream,_))=>{let wire=read_peer_fixture(stream,deadline.min(Instant::now()+Duration::from_secs(2))).unwrap();if !wire.is_empty(){return wire;}}
                Err(error) if error.kind()==std::io::ErrorKind::WouldBlock=>{assert!(Instant::now()<deadline);thread::sleep(Duration::from_millis(5));}
                Err(_)=>panic!("private peer fixture accept failed"),
            }}
        });
        let cli=dir.path().join("claude-idle.py");claude_fixture(&cli,"","if frame['type']=='user': result()");
        let mut process=start(dir.path(),"claude",&cli);
        let (mut reader,mut socket)=process.connect();receive(&mut reader);send(&mut socket,json!({"type":"attach","cursor":null}));
        send(&mut socket,json!({"type":"call","id":1,"method":"peers","params":{}}));
        let peers=claude_receive_until(&mut reader,|frame|frame["id"]==1);assert_clean(&peers.to_string());assert_eq!(peers["peers"][0]["title"],"***");
        send(&mut socket,json!({"type":"call","id":2,"method":"msg","params":{"target":peer,"text":format!("{SAVED} {INHERITED} {JEV}")}}));
        // The callback reply and its event are independently queued. Check
        // both orders so expandable sent text cannot leak an inactive key.
        let (mut delivered,mut sent)=(None,None);
        for _ in 0..32 {
            let frame=receive(&mut reader);assert_clean(&frame.to_string());
            if frame["id"]==2 { delivered=Some(frame.clone()); }
            if frame["event"]["type"]=="peer_sent" { sent=Some(frame); }
            if delivered.is_some() && sent.is_some() { break; }
        }
        assert_eq!(delivered.expect("peer delivery reply")["ok"],true);
        let sent=sent.expect("successful peer sent event");
        assert_eq!(sent["event"]["data"]["body"],"*** *** ***");
        assert_eq!(sent["event"]["data"]["to"],json!([peer]));
        assert_eq!(sent["event"]["data"]["failed"],json!([]));
        let wire=worker.join().unwrap();assert_clean(&wire);
        let frame:Value=serde_json::from_str(&wire).unwrap();
        assert_eq!(frame["body"],"*** *** ***");assert_eq!(frame["from_id"],CLAUDE_SESSION);
        assert_clean(&fs::read_to_string(dir.path().join("home/peers/messages.jsonl")).unwrap());
        stop(&mut process,&mut reader,&mut socket);
    }
}

#[test]
#[cfg(target_os="linux")]
fn router_stop_and_interrupt_reap_stalled_discovery_and_protected_setup_groups() {
    for (provider,phase) in [("claude","catalog"),("codex","catalog"),("claude","setup")] {
        for control in ["interrupt","stop"] {
            let dir=tempfile::tempdir().unwrap();
            let cwd=dir.path().join("workspace");fs::create_dir(&cwd).unwrap();
            let home=dir.path().join("home");fs::create_dir(&home).unwrap();fs::set_permissions(&home,fs::Permissions::from_mode(0o700)).unwrap();
            let cli=dir.path().join("stalled-cli.py");
            executable(&cli,&format!(r#"#!/usr/bin/env python3
import json,os,pathlib,subprocess,sys,time
root=pathlib.Path(__file__).parent
provider={provider:?}
phase={phase:?}
def send(value):print(json.dumps(value),flush=True)
for line in sys.stdin:
 r=json.loads(line)
 if provider=='claude':
  if r['type']!='control_request':
   if r['type']=='user':root.joinpath('unexpected-prompt').touch()
   continue
  sub=r['request']['subtype']
 else:sub=r.get('method')
 if sub=='initialize':
  count=int(root.joinpath('catalog-count').read_text())+1 if root.joinpath('catalog-count').exists() else 1
  root.joinpath('catalog-count').write_text(str(count))
  if count==(3 if phase=='setup' else 1):
   descendant=subprocess.Popen(['/usr/bin/sleep','60'])
   root.joinpath('stalled-pids').write_text(json.dumps([os.getpid(),descendant.pid]))
   time.sleep(30)
 if provider=='claude':
  model='fixture-model'
  value={{'account':{{'tokenSource':'fixture-auth'}},'models':[{{'value':model,'resolvedModel':model,'supportedEffortLevels':['high']}}]}} if sub=='initialize' else {{'applied':{{'model':model,'effort':'high'}}}}
  send({{'type':'control_response','response':{{'subtype':'success','request_id':r['request_id'],'response':value}}}})
 elif sub=='initialize':send({{'id':r['id'],'result':{{'userAgent':'fixture'}}}})
 elif sub=='account/read':send({{'id':r['id'],'result':{{'account':{{'type':'chatgpt'}}}}}})
 elif sub=='model/list':send({{'id':r['id'],'result':{{'data':[{{'model':'fixture-model','supportedReasoningEfforts':[{{'reasoningEffort':'high'}}],'defaultReasoningEffort':'high'}}],'nextCursor':None}}}})
"#));
            let candidate=|id|json!({"id":id,"provider":provider,"billing":"cli_account","model":"fixture-model","effort":"high",
                "description":"Private process fixture only","context_tokens":131072,"max_output_tokens":512,"supports_tools":true});
            let config=dir.path().join("router.json");fs::write(&config,json!({"version":1,"jev_model":doxa_router::JEV_MODEL,
                "criteria_version":"cleanup-fixture-v1","candidates":[candidate("one"),candidate("two")],"fallback_id":"one",
                "confidence_threshold":0.8,"max_calls":4,"max_spend_usd_micros":10000,"max_input_bytes":8192,"deadline_ms":1000}).to_string()).unwrap();
            fs::set_permissions(&config,fs::Permissions::from_mode(0o600)).unwrap();
            let mut command=daemon_command();command.args(["--runtime-dir",dir.path().to_str().unwrap(),"--cwd",cwd.to_str().unwrap(),
                "--session-id","router-cleanup","--engine","router","--router-config",config.to_str().unwrap(),
                if provider=="claude"{"--claude-bin"}else{"--codex-bin"},cli.to_str().unwrap(),"--linger","10"])
                .env("DOXA_HOME",&home).env("DOXA_LORE","0").env("DOXA_WORKTREE","0").stdout(Stdio::null()).stderr(Stdio::piped());
            for key in ["DEEPSEEK_API_KEY","ZAI_API_KEY","TYPESAFE_API_KEY","TAVILY_API_KEY","FIRECRAWL_API_KEY","EXA_API_KEY","BRAVE_API_KEY","DOXA_SESSION_BUDGET_USD"] {command.env_remove(key);}
            let mut child=command.spawn().unwrap();let registry=dir.path().join("registry/router-cleanup.json");wait_for_registry(&mut child,&registry);
            let entry:Value=serde_json::from_slice(&fs::read(&registry).unwrap()).unwrap();let mut process=Process{child,registry,socket:entry["daemon_socket"].as_str().unwrap().into()};
            let (mut reader,mut socket)=process.connect();receive(&mut reader);send(&mut socket,json!({"type":"attach","cursor":null}));
            send(&mut socket,json!({"type":"prompt","id":1,"text":"Private stalled initialization fixture"}));
            wait_until(||dir.path().join("stalled-pids").exists());
            let pids:Vec<i32>=serde_json::from_slice(&fs::read(dir.path().join("stalled-pids")).unwrap()).unwrap();
            // Always clean the synthetic group if a regression leaves it alive.
            struct Cleanup(i32);impl Drop for Cleanup{fn drop(&mut self){unsafe{libc::kill(-self.0,libc::SIGKILL);}}}
            let _cleanup=Cleanup(pids[0]);let started=Instant::now();
            send(&mut socket,json!({"type":"call","id":2,"method":control,"params":{}}));
            if control=="stop" {wait_until_with_timeout(Duration::from_secs(7),||process.exited());}
            else {
                loop{let frame=receive(&mut reader);if matches!(frame["event"]["type"].as_str(),Some("turn_done"|"turn_refused")){break;}}
            }
            assert!(started.elapsed()<Duration::from_secs(7));
            wait_until(||unsafe{libc::kill(pids[0],0)}==-1);
            for pid in pids.iter().skip(1) {
                let stat=fs::read_to_string(format!("/proc/{pid}/stat")).ok();
                assert!(stat.is_none_or(|text|text.rsplit_once(") ").is_some_and(|(_,tail)|matches!(tail.chars().next(),Some('Z'|'X')))),"owned descendant survived cancellation");
            }
            assert!(!dir.path().join("unexpected-prompt").exists());
            let state:Value=serde_json::from_slice(&fs::read(home.join("router/router-cleanup.router.json")).unwrap()).unwrap();
            assert_eq!(state["incomplete"],false);assert!(state["pending_cli"].is_null());assert_eq!(state["worker"]["cli_turns"],0);
            if control=="interrupt" {
                send(&mut socket,json!({"type":"call","id":3,"method":"stop","params":{}}));wait_until(||process.exited());
            }
        }
    }
}

#[test]
fn long_claude_restore_resumes_saved_provider_with_original_conversation() {
    check_long_claude_restore(false);
}
#[test]
fn long_claude_restore_trims_old_turns_before_exceeding_compaction_threshold() {
    check_long_claude_restore(true);
}
fn check_long_claude_restore(trimmed: bool) {
    let dir=tempfile::tempdir().unwrap();fs::set_permissions(dir.path(),fs::Permissions::from_mode(0o700)).unwrap();
    let slug:String=dir.path().to_string_lossy().chars().map(|c|if c.is_ascii_alphanumeric(){c}else{'-'}).collect();
    let store=doxa_transcript::TranscriptStore::new(&dir.path().join("native-projects"),&slug,CLAUDE_SESSION).unwrap();
    for (user,answer) in [("older task ".repeat(4000),"older answer ".repeat(4000)),("recent owner task".into(),"recent complete answer".into())] {
        store.try_append(json!({"type":"user","message":{"role":"user","content":user}}),"claude",|s|Ok(s.into())).unwrap();
        store.try_append(json!({"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":answer},{"type":"thinking","thinking":"PRIVATE_REASONING_EXCLUDED"}]}}),"claude",|s|Ok(s.into())).unwrap();
    }
    // A prior restoration may have a distinct provider ID. Resume that saved
    // ID, rather than replacing either a long history or its current owner.
    let provider_session="71273439-c8d9-47b8-80ee-78b3b084a418";
    store.try_write_thread(json!({"thread_id":provider_session,"session_id":CLAUDE_SESSION,"engine":"claude","cwd":dir.path(),"lore_enabled":true,"spawn_depth":0,"parent_session_id":null,"turn_incomplete":false,"model":"opus","effort":"high","permission_mode":"default"}).as_object().unwrap().clone(),|s|Ok(s.into())).unwrap();
    let original=fs::read(store.transcript_path()).unwrap();
    let script=dir.path().join("claude-recovery.py");
    assert!(original.len()>16_384);
    fs::write(dir.path().join("provider-context.json"),json!({"totalTokens":96_000,"maxTokens":1_000_000,"autoCompactThreshold":if trimmed {80_000} else {900_000},"model":"opus"}).to_string()).unwrap();
    claude_fixture(&script,&format!("trimmed={}\nif '--resume' in args: assert session == '{provider_session}'\nelse: assert trimmed and session != '{provider_session}'",if trimmed {"True"} else {"False"}),r#"if frame['type']=='user':
  assert frame['message']['content']=='continue'
  emit({'type':'system','subtype':'init','session_id':session,'model':model})
  emit({'type':'control_request','request_id':'recovery-context','request':{'subtype':'hook_callback','callback_id':'doxa_prompt_context','input':{}}})
 elif frame['type']=='control_response':
  context=frame['response']['response']['hookSpecificOutput']['additionalContext']
  assert 'PRIVATE_REASONING_EXCLUDED' not in context
  if trimmed:
   assert '--resume' not in args
   tail=context.split('[DOXA RESTORED CONVERSATION]\n')[1]
   assert 'recent owner task' in tail and 'recent complete answer' in tail
   assert 'older task' not in tail and len(tail.encode()) < 47_232
   assert json.loads(tail)['omitted_turns']==1
  else:
   assert '--resume' in args and '[DOXA RESTORED CONVERSATION]' not in context
  Path(root/'recovery-proof.json').write_text(json.dumps({'provider_session':session}))
  emit({'type':'assistant','session_id':session,'message':{'role':'assistant','content':[{'type':'text','text':'continued'}]}})
  result()"#);
    let mut child=daemon_command().args(["--runtime-dir",dir.path().to_str().unwrap(),"--cwd",dir.path().to_str().unwrap(),"--session-id",CLAUDE_SESSION,"--engine","claude","--claude-bin",script.to_str().unwrap(),"--resume","true","--linger","10"]).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap();
    let registry=dir.path().join("registry").join(format!("{CLAUDE_SESSION}.json"));wait_for_registry(&mut child,&registry);
    let row:Value=serde_json::from_slice(&fs::read(&registry).unwrap()).unwrap();
    let mut process=Process {child,registry,socket:PathBuf::from(row["daemon_socket"].as_str().unwrap())};
    let (mut reader,mut socket)=process.connect();let hello=receive(&mut reader);assert_eq!(hello["session_id"],CLAUDE_SESSION);
    send(&mut socket,json!({"type":"attach","cursor":null}));
    send(&mut socket,json!({"type":"prompt","id":1,"text":"continue"}));
    let terminal=claude_receive_until(&mut reader,|frame|frame["event"]["type"]=="turn_done");assert_eq!(terminal["event"]["data"]["is_error"],false,"{terminal}");
    let proof:Value=serde_json::from_slice(&fs::read(dir.path().join("recovery-proof.json")).unwrap()).unwrap();
    let checkpoint=store.read_thread().unwrap().unwrap();
    assert_eq!(checkpoint["session_id"],CLAUDE_SESSION);assert_eq!(checkpoint["thread_id"],proof["provider_session"]);
    assert_eq!(checkpoint["thread_id"]==provider_session,!trimmed);
    assert!(fs::read(store.transcript_path()).unwrap().starts_with(&original));
    assert_eq!(row["session_id"],CLAUDE_SESSION);
    send(&mut socket,json!({"type":"call","id":2,"method":"stop","params":{}}));
    claude_receive_until(&mut reader,|frame|frame["id"]==2);wait_until(||process.exited());
}

#[test]
#[cfg(target_os = "linux")]
fn incompatible_codex_restore_retains_visible_history_and_clean_checkpoint() {
    let dir=tempfile::tempdir().unwrap();
    fs::set_permissions(dir.path(),fs::Permissions::from_mode(0o700)).unwrap();
    let slug:String=dir.path().to_string_lossy().chars().map(|c|if c.is_ascii_alphanumeric(){c}else{'-'}).collect();
    let store=doxa_transcript::TranscriptStore::new(&dir.path().join("native-projects"),&slug,"codex-session").unwrap();
    store.try_append(json!({"type":"user","message":{"role":"user","content":"saved owner task"}}),"codex",|s|Ok(s.into())).unwrap();
    store.try_append(json!({"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"saved answer"}]}}),"codex",|s|Ok(s.into())).unwrap();
    store.try_write_thread(json!({"thread_id":"previous-thread","session_id":"codex-session","engine":"codex","transport":"app-server","cwd":dir.path(),"lore_enabled":true,"lore_tools":false,"peer_tools":false,"turn_incomplete":false,"model":"account-model","effort":"high","permission_mode":"on-request"}).as_object().unwrap().clone(),|s|Ok(s.into())).unwrap();
    let transcript_before=fs::read(store.transcript_path()).unwrap();
    let checkpoint=native_transcript(dir.path(),"codex-session.codex.json");
    let checkpoint_before=fs::read(&checkpoint).unwrap();
    let codex=dir.path().join("old-image-codex");
    // An unreviewed historical image cannot become today's provider.
    // This peer only initializes and cannot run a turn.
    executable(&codex,&include_str!("fixtures/codex_appserver.py").replace("__DOXA_SUPPORTED_CODEX_VERSION__","0.162.0"));
    executable(&codex.with_extension("turn"),"#!/bin/sh\necho unexpected provider turn >&2\nexit 99\n");
    let mut child=daemon_command().args(["--runtime-dir",dir.path().to_str().unwrap(),"--cwd",dir.path().to_str().unwrap(),"--session-id","codex-session","--engine","codex","--codex-bin",codex.to_str().unwrap(),"--resume","true","--linger","10"])
        .env_remove("DOXA_CODEX_APPSERVER").stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap();
    let registry=dir.path().join("registry/codex-session.json");wait_for_registry(&mut child,&registry);
    let row:Value=serde_json::from_slice(&fs::read(&registry).unwrap()).unwrap();
    let mut process=Process {child,registry,socket:PathBuf::from(row["daemon_socket"].as_str().unwrap())};
    let (mut reader,mut socket)=process.connect();
    reader.get_ref().set_read_timeout(Some(CODEX_PREPARATION_TIMEOUT)).unwrap();
    assert_eq!(receive(&mut reader)["session_id"],"codex-session");
    send(&mut socket,json!({"type":"attach","cursor":null}));
    for id in [1,2] {
        send(&mut socket,json!({"type":"prompt","id":id,"text":"continue after upgrading DOXA"}));
        let terminal=claude_receive_until(&mut reader,|frame|frame["event"]["type"]=="turn_done");
        let error=terminal["event"]["data"]["error"].as_str().unwrap();
        assert_eq!(terminal["event"]["data"]["is_error"],true,"{terminal}");
        assert!(error.contains("Saved Codex provider is incompatible")&&error.contains("pinned image"),"{error}");
        assert_eq!(fs::read(store.transcript_path()).unwrap(),transcript_before);
        assert_eq!(fs::read(&checkpoint).unwrap(),checkpoint_before);
        assert_eq!(process.entry()["session_id"],"codex-session");
    }
    let requests=fs::read_to_string(codex.with_extension("rpc")).unwrap();
    for method in ["thread/start","thread/resume","turn/start","thread/compact/start"] {assert!(!requests.contains(method),"{requests}");}
    send(&mut socket,json!({"type":"call","id":3,"method":"stop","params":{}}));
    claude_receive_until(&mut reader,|frame|frame["id"]==3);wait_until(||process.exited());
}

#[test]
#[cfg(target_os = "linux")]
fn long_codex_restore_resumes_saved_thread_before_first_request() {
    check_long_codex_restore(false);
}
#[test]
#[cfg(target_os = "linux")]
fn long_codex_restore_trims_old_turns_before_exceeding_compaction_threshold() {
    check_long_codex_restore(true);
}
#[cfg(target_os = "linux")]
fn check_long_codex_restore(trimmed: bool) {
    let dir=tempfile::tempdir().unwrap();fs::set_permissions(dir.path(),fs::Permissions::from_mode(0o700)).unwrap();
    let slug:String=dir.path().to_string_lossy().chars().map(|c|if c.is_ascii_alphanumeric(){c}else{'-'}).collect();
    let store=doxa_transcript::TranscriptStore::new(&dir.path().join("native-projects"),&slug,"codex-session").unwrap();
    for (user,answer) in [("older task ".repeat(4000),"older answer ".repeat(4000)),("recent owner task".into(),"recent complete answer".into())] {
        store.try_append(json!({"type":"user","message":{"role":"user","content":user}}),"codex",|s|Ok(s.into())).unwrap();
        store.try_append(json!({"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":answer}]}}),"codex",|s|Ok(s.into())).unwrap();
    }
    store.try_write_thread(json!({"thread_id":"previous-thread","session_id":"codex-session","engine":"codex","transport":"app-server","cwd":dir.path(),"lore_enabled":true,"lore_tools":false,"peer_tools":false,"turn_incomplete":false,"model":"account-model","effort":"high","permission_mode":"on-request"}).as_object().unwrap().clone(),|s|Ok(s.into())).unwrap();
    let original=fs::read(store.transcript_path()).unwrap();
    assert!(original.len()>16_384);
    let codex=dir.path().join("codex-recovery");executable(&codex,&supported_codex_fixture(include_str!("fixtures/codex_appserver.py")));
    fs::write(codex.with_extension("context"),json!({"model_context_window":1_000_000,"model_auto_compact_token_limit":if trimmed {80_000} else {900_000}}).to_string()).unwrap();
    fs::write(codex.with_extension("fresh-thread"),"fresh-thread").unwrap();
    executable(&codex.with_extension("turn"),&format!(r#"#!/usr/bin/env python3
import json,sys
from pathlib import Path
identity={{'thread_id':'previous-thread'}}
resumed=sys.argv[1:4]==['exec','resume',identity['thread_id']]
assert resumed=={}
Path('{}').write_text(sys.stdin.read())
print(json.dumps({{'type':'thread.started','thread_id':identity['thread_id'] if resumed else 'fresh-thread'}}))
print(json.dumps({{'type':'item.completed','item':{{'type':'agent_message','text':'continued'}}}}))
"#,if trimmed {"False"} else {"True"},dir.path().join("provider-prompt.txt").display()));
    let mut child=daemon_command().args(["--runtime-dir",dir.path().to_str().unwrap(),"--cwd",dir.path().to_str().unwrap(),"--session-id","codex-session","--engine","codex","--codex-bin",codex.to_str().unwrap(),"--resume","true","--linger","10"]).env_remove("DOXA_CODEX_APPSERVER").stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap();
    let registry=dir.path().join("registry/codex-session.json");wait_for_registry(&mut child,&registry);
    let row:Value=serde_json::from_slice(&fs::read(&registry).unwrap()).unwrap();
    let mut process=Process {child,registry,socket:PathBuf::from(row["daemon_socket"].as_str().unwrap())};
    // Trimming first verifies the saved thread, then replaces its provider
    // with a fresh protected startup. Each startup attests the debug daemon
    // twice; CI measured 17s for one, so this two-startup path needs both
    // preparation budgets. Cancellation assertions retain their own limits.
    let preparation=CODEX_PREPARATION_TIMEOUT * if trimmed {2} else {1};
    let (mut reader,mut socket)=process.connect();reader.get_ref().set_read_timeout(Some(preparation)).unwrap();assert_eq!(receive(&mut reader)["session_id"],"codex-session");
    assert_eq!(fs::read(store.transcript_path()).unwrap(),original);
    send(&mut socket,json!({"type":"attach","cursor":null}));send(&mut socket,json!({"type":"prompt","id":1,"text":"continue"}));
    let terminal=claude_receive_until(&mut reader,|frame|frame["event"]["type"]=="turn_done");assert_eq!(terminal["event"]["data"]["is_error"],false,"{terminal}");
    let prompt=fs::read_to_string(dir.path().join("provider-prompt.txt")).unwrap();
    if trimmed {
        let tail=prompt.split("[DOXA RESTORED CONVERSATION]\n").nth(1).unwrap().split("\n[CURRENT USER REQUEST]").next().unwrap();
        assert!(tail.len()<47_232);assert!(tail.contains("recent owner task") && tail.contains("recent complete answer"));
        assert!(!tail.contains("older task"));assert_eq!(serde_json::from_str::<Value>(tail).unwrap()["omitted_turns"],1);
        assert!(prompt.ends_with("\n[CURRENT USER REQUEST]\ncontinue"));
    } else {assert_eq!(prompt,"continue");}
    let requests=fs::read_to_string(codex.with_extension("rpc")).unwrap();
    let requests:Vec<Value>=requests.lines().map(|line|serde_json::from_str(line).unwrap()).collect();
    let resume=requests.iter().position(|row|row["method"]=="thread/resume").unwrap();
    let first_turn=requests.iter().position(|row|row["method"]=="turn/start").unwrap();
    assert!(resume<first_turn);assert_eq!(requests[resume]["params"]["threadId"],"previous-thread");
    assert_eq!(requests.iter().any(|row|row["method"]=="thread/start"),trimmed);
    assert!(!requests.iter().any(|row|row["method"]=="thread/compact/start"));
    let checkpoint=store.read_thread().unwrap().unwrap();assert_eq!(checkpoint["session_id"],"codex-session");assert_eq!(checkpoint["thread_id"],if trimmed {"fresh-thread"} else {"previous-thread"});assert_eq!(checkpoint["permission_mode"],"on-request");
    assert!(fs::read(store.transcript_path()).unwrap().starts_with(&original));
    send(&mut socket,json!({"type":"call","id":2,"method":"stop","params":{}}));claude_receive_until(&mut reader,|frame|frame["id"]==2);wait_until(||process.exited());
}

#[test]
fn native_peer_discovery_hides_retained_idle_daemons_until_a_client_attaches() {
    let dir=tempfile::tempdir().unwrap();fs::set_permissions(dir.path(),fs::Permissions::from_mode(0o700)).unwrap();
    let script=dir.path().join("claude-idle-presence.py");claude_fixture(&script,"","if frame['type']=='user': result()");
    let mut recipient=Process::start_claude(dir.path(),&script);
    let mut observer=Process::start(dir.path(),"10");
    let (mut reader,mut socket)=observer.connect();receive(&mut reader);send(&mut socket,json!({"type":"attach","cursor":null}));
    let row=recipient.entry();assert_eq!(row["clients"],0);assert_eq!(row["active"],false);
    send(&mut socket,json!({"type":"call","id":1,"method":"peers","params":{}}));
    let reply=claude_receive_until(&mut reader,|frame|frame["id"]==1);assert_eq!(reply["ok"],true);assert_eq!(reply["peers"],json!([]));
    let (mut recipient_reader,mut recipient_socket)=recipient.connect();receive(&mut recipient_reader);
    send(&mut recipient_socket,json!({"type":"attach","cursor":null}));
    wait_until(||recipient.entry()["clients"]==1 && recipient.entry()["active"]==true);
    send(&mut socket,json!({"type":"call","id":2,"method":"peers","params":{}}));
    let reply=claude_receive_until(&mut reader,|frame|frame["id"]==2);assert_eq!(reply["peers"][0]["session_id"],CLAUDE_SESSION);
    drop(recipient_reader);drop(recipient_socket);
    wait_until(||recipient.entry()["clients"]==0 && recipient.entry()["active"]==false);
    send(&mut socket,json!({"type":"call","id":3,"method":"peers","params":{}}));
    let reply=claude_receive_until(&mut reader,|frame|frame["id"]==3);assert_eq!(reply["peers"],json!([]));
    assert!(recipient.child.try_wait().unwrap().is_none(),"Hidden idle daemon should remain available for reattachment");
    send(&mut socket,json!({"type":"call","id":4,"method":"stop","params":{}}));claude_receive_until(&mut reader,|frame|frame["id"]==4);wait_until(||observer.exited());
}

#[test]
fn claude_private_home_cannot_hide_or_grant_owner_peer_tools() {
    for enabled in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let owner = dir.path().join("home"); fs::create_dir(&owner).unwrap();
        let runtime = doxa_isolation::Runtime::prepare(&owner, CLAUDE_SESSION, dir.path(),
            Some(doxa_isolation::Profile::Native), false, None).unwrap();
        let mut manifest = runtime.manifest().clone();
        let root = owner.join("isolation").join(CLAUDE_SESSION);
        manifest.checkout = root.join("checkout"); manifest.context_cwd = Some(dir.path().to_owned());
        for path in [&manifest.checkout, &manifest.private_home, &manifest.cache, &manifest.broker] {
            fs::create_dir(path).unwrap(); fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let meta = fs::metadata(&manifest.checkout).unwrap();
        manifest.checkout_device = meta.dev(); manifest.checkout_inode = meta.ino();
        fs::write(doxa_isolation::manifest_path(&owner, CLAUDE_SESSION).unwrap(), serde_json::to_vec(&manifest).unwrap()).unwrap();
        let private = manifest.private_home.clone();
        for (root, allowed) in [(&owner, enabled), (&private, !enabled)] {
            fs::set_permissions(root, fs::Permissions::from_mode(0o700)).unwrap();
            fs::write(root.join("config.toml"), format!("agent_peer_send = {allowed}\n")).unwrap();
            fs::set_permissions(root.join("config.toml"), fs::Permissions::from_mode(0o600)).unwrap();
        }
        let script = dir.path().join("claude-private-policy.py");
        claude_fixture(&script, "", "if frame['type']=='user': result()");
        let slug:String = dir.path().to_string_lossy().chars().map(|ch|if ch.is_ascii_alphanumeric(){ch}else{'-'}).collect();
        let store = doxa_transcript::TranscriptStore::new(&dir.path().join("native-projects"), &slug, CLAUDE_SESSION).unwrap();
        store.try_append(json!({"type":"user","message":{"role":"user","content":"prior task"}}), "claude", |s|Ok(s.into())).unwrap();
        store.try_append(json!({"type":"assistant","message":{"role":"assistant","content":"prior answer"}}), "claude", |s|Ok(s.into())).unwrap();
        store.try_write_thread(json!({"thread_id":CLAUDE_SESSION,"session_id":CLAUDE_SESSION,"engine":"claude",
            "cwd":dir.path(),"lore_enabled":false,"spawn_depth":0,"parent_session_id":null,"turn_incomplete":false,
            "model":"opus","effort":"high","permission_mode":"default"}).as_object().unwrap().clone(), |s|Ok(s.into())).unwrap();
        let mut child = daemon_command().args(["--runtime-dir", dir.path().to_str().unwrap(),
            "--cwd", manifest.checkout.to_str().unwrap(), "--session-id", CLAUDE_SESSION,
            "--engine", "claude", "--claude-bin", script.to_str().unwrap(), "--isolation", "native", "--resume", "true"])
            .env("DOXA_HOME", &owner).env("DOXA_ISOLATION_HOME", &private)
            .env("DOXA_LORE", "0")
            .env_remove("DOXA_AGENT_PEER_SEND").stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap();
        let registry = dir.path().join("registry").join(format!("{CLAUDE_SESSION}.json"));
        wait_for_registry(&mut child, &registry);
        let row:Value = serde_json::from_slice(&fs::read(&registry).unwrap()).unwrap();
        let mut process = Process { child, registry, socket:row["daemon_socket"].as_str().unwrap().into() };
        let (mut reader, mut socket) = process.connect();
        assert_eq!(receive(&mut reader)["peer_tools_ready"], enabled,
            "private provider config replaced owner policy");
        send(&mut socket, json!({"type":"attach","cursor":null}));
        send(&mut socket, json!({"type":"call","id":1,"method":"stop","params":{}}));
        assert_eq!(claude_receive_until(&mut reader, |frame|frame["id"]==1)["ok"], true);
        wait_until(||process.exited());
    }
}
