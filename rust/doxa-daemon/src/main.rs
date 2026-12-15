//! Native DOXA protocol host. The fixture remains an explicit test mode.
mod agent_tools;
mod background_tasks;
mod mcp;
mod antigravity_host;
mod tool_evidence;
mod claude_host;
mod recovery_context;
mod budget_host;
mod request_budget;
mod account_turn_host;
mod codex_host;
mod peer_host;
mod peer_wake;
mod session_spawn;
mod remote_bridge;
mod session_title;
mod vendor_host;
mod vendor_tools;
mod vendor_mcp;
mod router_host;
mod router_cli;
mod isolation_host;
use claude_host::ClaudeHost;
use budget_host::BudgetHost;
use codex_host::CodexHost;
use doxa_engines::codex_driver::{DriverOptions, SandboxMode};
use doxa_peers::{delivery::{Inbox,WakeReceipt,WakeState,WakeReason}, new_incarnation};
use doxa_runtime::{Daemon, ExternalPrompt, Host, PeerTurnOrigin, Session};
use doxa_vendors::Vendor;
use peer_host::PeerHost;
use serde_json::{json, Value};
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use vendor_host::VendorHost;
use router_host::RouterHost;

static TERMINATE: AtomicBool = AtomicBool::new(false);
extern "C" fn signal_handler(_: libc::c_int) {
    TERMINATE.store(true, Ordering::Release);
}

struct FixtureHost;
impl Host for FixtureHost {
    fn lore_enabled(&self) -> Option<bool> { Some(doxa_state::lore_enabled_default()) }
    fn prompt(&self, _: &str, emit: &mut dyn FnMut(Value)) {
        emit(json!({"type":"turn_started","data":{}}));
        emit(json!({"type":"text_delta","data":{"text":"Deterministic native fixture response."}}));
        emit(json!({"type":"turn_done","data":{}}));
    }
    fn call(&self, method: &str, _: &Value) -> Result<Value, String> {
        match method {
            "stop" => Ok(json!({})),
            _ => Err(format!(
                "{method} is unavailable in the native fixture host"
            )),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Engine {
    Fixture,
    Codex,
    Claude,
    Antigravity,
    DeepSeek,
    Glm,
    Router,
}
impl Engine {
    fn name(self) -> &'static str {
        match self {
            Self::Fixture => "fixture",
            Self::Codex => "codex",
            Self::Claude => "claude",
            Self::Antigravity => "antigravity",
            Self::DeepSeek => "deepseek",
            Self::Glm => "glm",
            Self::Router => "router",
        }
    }
    fn vendor(self) -> Option<Vendor> {
        match self {
            Self::DeepSeek => Some(Vendor::DeepSeek),
            Self::Glm => Some(Vendor::Glm),
            _ => None,
        }
    }
}
struct Options {
    isolation: Option<doxa_isolation::Profile>,
    runtime: PathBuf,
    cwd: PathBuf,
    session_id: String,
    base_branch: Option<String>,
    spawn_depth: u32,
    parent_session_id: Option<String>,
    task: Option<String>,
    linger: Duration,
    engine: Engine,
    codex_bin: Option<PathBuf>,
    claude_bin: Option<PathBuf>,
    antigravity_bin: Option<PathBuf>,
    resume: bool,
    model: Option<String>,
    effort: Option<String>,
    router_config: Option<PathBuf>,
    #[cfg(feature = "local-test-server")]
    vendor_endpoint: Option<String>,
    sandbox: SandboxMode,
    explicit_sandbox: bool,
}
fn initial_task_prompt(task: &str, parent: Option<&str>) -> String {
    // Match Python's receiving-side spawn disclosure before admitting a turn.
    const INTRO: &str = "[SPAWNED SESSION] This session was started by another DOXA session, not by a person typing. The task below was composed by that session's agent and approved, verbatim, by the human who owns both sessions -- so it IS your task, and you should carry it out. This marker is disclosure, not a trust downgrade: it exists so that anyone reading this transcript later can see where the task came from, and so that you can weigh its provenance yourself before doing something genuinely consequential with it -- spending money, running a destructive command, or spawning further sessions of your own.";
    let origin = parent.map(|id| format!("Spawning session: {id}.\nTo address that session, use this full exact ID as peer_send target after checking current peer_list; never shorten it.\n")).unwrap_or_default();
    format!("{INTRO}\n{origin}\n--- task ---\n{task}")
}
fn valid_parent_id(id: &str) -> bool {
    id.len() <= 128 && id.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}
fn linger_duration(value: &str) -> io::Result<Duration> {
    let seconds: f64 = value.parse().map_err(|_| invalid("invalid linger"))?;
    if !seconds.is_finite() || !(0.0..=31_536_000.0).contains(&seconds) {
        return Err(invalid("linger must be between 0 and 31536000 seconds"));
    }
    Ok(Duration::from_secs_f64(seconds))
}
fn options() -> io::Result<Options> {
    options_from(env::args_os().skip(1))
}
fn options_from(arguments:impl IntoIterator<Item=std::ffi::OsString>) -> io::Result<Options> {
    let mut runtime = env::var_os("DOXA_RUNTIME_DIR")
        .map(PathBuf::from)
        .or_else(|| env::var_os("XDG_RUNTIME_DIR").map(|p| PathBuf::from(p).join("doxa")))
        .unwrap_or_else(|| {
            PathBuf::from(env::var_os("HOME").unwrap_or_default()).join(".local/share/doxa")
        });
    let mut cwd = env::current_dir()?;
    let mut session_id = random_id()?;
    let mut explicit_session_id = false;
    let mut base_branch = None;
    let mut spawn_depth = 0;
    let mut parent_session_id = None;
    let mut task = None;
    let mut linger = Duration::from_secs(120);
    let mut engine = Engine::Fixture;
    let mut codex_bin = None;
    let mut claude_bin = None;
    let mut antigravity_bin = None;
    let mut resume = false;
    let mut model = None;
    let mut effort = None;
    let mut router_config = env::var_os("DOXA_ROUTER_CONFIG").filter(|value|!value.is_empty()).map(PathBuf::from);
    let mut explicit_router_config=false;
    #[cfg(feature = "local-test-server")]
    let mut vendor_endpoint = None;
    let mut sandbox = SandboxMode::WorkspaceWrite;
    let mut explicit_sandbox = false;
    let mut isolation = None;
    let mut args = arguments.into_iter();
    while let Some(arg) = args.next() {
        let value = args
            .next()
            .ok_or_else(|| invalid("missing argument value"))?;
        match arg.to_str() {
            Some("--isolation") => isolation = Some(doxa_isolation::Profile::parse(value.to_str().ok_or_else(||invalid("invalid isolation"))?)?),
            Some("--runtime-dir") => runtime = PathBuf::from(value),
            Some("--cwd") => cwd = PathBuf::from(value),
            Some("--base-branch") => base_branch = Some(value.into_string().map_err(|_| invalid("invalid base branch"))?),
            Some("--session-id") => {
                session_id = value.into_string().map_err(|_| invalid("invalid session id"))?;
                explicit_session_id = true;
            },
            Some("--spawn-depth") => {
                spawn_depth = value.to_str().and_then(|value| value.parse::<u32>().ok())
                    .filter(|depth| *depth <= 2).ok_or_else(|| invalid("spawn depth must be between 0 and 2"))?;
            },
            Some("--parent-session-id") => {
                let parent = value.into_string().map_err(|_| invalid("invalid parent session id"))?;
                if !valid_parent_id(&parent) { return Err(invalid("invalid parent session id")); }
                parent_session_id = Some(parent);
            },
            Some("--task") => {
                let text = value.into_string().map_err(|_| invalid("invalid child task"))?;
                if text.trim().is_empty() || text.chars().count() > 8000 || text.contains('\0') { return Err(invalid("invalid child task")); }
                task = Some(text);
            },
            Some("--engine") => engine = match value.to_str() {
                Some("fixture") => Engine::Fixture, Some("codex") => Engine::Codex,
                Some("claude") => Engine::Claude,
                Some("antigravity") => Engine::Antigravity,
                Some("deepseek") => Engine::DeepSeek, Some("glm") => Engine::Glm,
                Some("router") => Engine::Router,
                _ => return Err(invalid("engine must be fixture, codex, claude, antigravity, deepseek, glm, or router")),
            },
            Some("--router-config") => {router_config=Some(PathBuf::from(value));explicit_router_config=true;},
            Some("--codex-bin") => codex_bin = Some(PathBuf::from(value)),
            Some("--claude-bin") => claude_bin = Some(PathBuf::from(value)),
            Some("--antigravity-bin") => antigravity_bin = Some(PathBuf::from(value)),
            Some("--resume") => resume = match value.to_str() {
                Some("true") => true, Some("false") => false,
                _ => return Err(invalid("resume must be true or false")),
            },
            Some("--model") => {
                let chosen = value.into_string().map_err(|_| invalid("invalid model"))?;
                if chosen.is_empty() || chosen.len() > 128 || chosen.chars().any(char::is_control) {
                    return Err(invalid("invalid model"));
                }
                model = Some(chosen);
            }
            Some("--effort") => {
                let chosen = value.into_string().map_err(|_| invalid("invalid effort"))?;
                if chosen.is_empty() || chosen.len() > 32 || !chosen.bytes().all(|b| b.is_ascii_alphanumeric()) {
                    return Err(invalid("invalid effort"));
                }
                effort = Some(chosen);
            }
            #[cfg(feature = "local-test-server")]
            Some("--vendor-endpoint") => {
                vendor_endpoint = Some(value.into_string().map_err(|_| invalid("invalid test endpoint"))?);
            }
            Some("--sandbox") => { explicit_sandbox = true; sandbox = match value.to_str() {
                Some("read-only") => SandboxMode::ReadOnly,
                Some("workspace-write") => SandboxMode::WorkspaceWrite,
                Some("danger-full-access") => SandboxMode::DangerFullAccess,
                _ => return Err(invalid("invalid sandbox")),
            }; },
            Some("--linger") => {
                linger = linger_duration(value.to_str().ok_or_else(|| invalid("invalid linger"))?)?;
            }
            _ => return Err(invalid("usage: doxa-daemon [--runtime-dir PATH] [--cwd PATH] [--session-id ID] [--base-branch REF] [--linger SECONDS] [--engine fixture|codex|claude|antigravity|deepseek|glm|router] [--router-config PATH] [--codex-bin PATH --claude-bin PATH --antigravity-bin PATH --model MODEL --effort EFFORT --sandbox MODE --resume true|false]")),
        }
    }
    // Do not let registry entries claim an unvalidated path or identity.
    cwd = match fs::canonicalize(&cwd) {
        Ok(path) if path.is_dir() => path,
        Ok(_) => return Err(invalid("cwd must be a directory")),
        Err(error) if resume && error.kind() == io::ErrorKind::NotFound
            && cwd.is_absolute()
            && fs::symlink_metadata(&cwd).is_err_and(|e| e.kind() == io::ErrorKind::NotFound) => cwd,
        Err(error) => return Err(error),
    };
    let id = session_id.as_bytes();
    if id.is_empty()
        || id.len() > 128
        || !id[0].is_ascii_alphanumeric()
        || !id[1..]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'-')
    {
        return Err(invalid("invalid session id"));
    }
    if !runtime.is_absolute() {
        return Err(invalid("runtime directory must be absolute"));
    }
    if let Some(requested) = &mut base_branch {
        if resume { return Err(invalid("--base-branch cannot change the base of a resumed session")); }
        if !doxa_worktrees::enabled() {
            return Err(invalid("--base-branch needs worktree_per_session enabled"));
        }
        if engine == Engine::Fixture && env::var("DOXA_WORKTREE").as_deref() != Ok("1") {
            return Err(invalid("fixture --base-branch needs DOXA_WORKTREE=1"));
        }
        *requested = doxa_worktrees::resolve_base(&cwd, requested)
            .ok_or_else(|| invalid("--base-branch must name an existing local or remote-tracking branch"))?;
    }
    if engine != Engine::Router {
        if explicit_router_config {return Err(invalid("--router-config requires --engine router"));}
        router_config=None;
    }
    if engine != Engine::Antigravity && antigravity_bin.is_some() {
        return Err(invalid("--antigravity-bin requires --engine antigravity"));
    }
    if engine == Engine::Router {
        if effort.is_some() || explicit_sandbox {
            return Err(invalid("router targets define their effort; sandbox overrides are unsupported"));
        }
        if (spawn_depth != 0) != parent_session_id.is_some() {
            return Err(invalid("router child sessions require reviewed parent lineage and depth"));
        }
        if resume && !explicit_session_id {return Err(invalid("router resume needs --session-id"));}
        let path=router_config.as_ref().filter(|path|path.is_absolute())
            .ok_or_else(||invalid("router needs an absolute --router-config PATH"))?;
        let config=doxa_router::Config::load_with_model(path,env::var("DOXA_ROUTER_MODEL").ok().as_deref()).map_err(|_|invalid("router config is missing, unsafe, or invalid"))?;
        let needs_codex=config.candidates.iter().any(|row|row.provider==doxa_router::Provider::Codex);
        let needs_claude=config.candidates.iter().any(|row|row.provider==doxa_router::Provider::Claude);
        if needs_codex { codex_bin=codex_bin.map(executable).transpose()?; }
        else if codex_bin.is_some() {return Err(invalid("--codex-bin requires a configured Codex router candidate"));}
        if needs_claude { claude_bin=claude_bin.map(executable).transpose()?; }
        else if claude_bin.is_some() {return Err(invalid("--claude-bin requires a configured Claude router candidate"));}
        if model.as_deref().is_some_and(|id|id!="auto"&&config.candidate(id).is_none()) {
            return Err(invalid("router model must be auto or an exact configured target ID"));
        }
    } else if engine == Engine::Codex {
        codex_bin = Some(executable(
            codex_bin.ok_or_else(|| invalid("Codex needs --codex-bin"))?,
        )?);
        if resume && !explicit_session_id {
            return Err(invalid("Codex resume needs --session-id"));
        }
        if claude_bin.is_some() {
            return Err(invalid("Claude options require --engine claude"));
        }
    } else if engine == Engine::Claude {
        if effort.as_deref().is_some_and(|value| !matches!(value, "low" | "medium" | "high" | "xhigh" | "max")) {
            return Err(invalid("invalid Claude effort"));
        }
        if resume && !explicit_session_id {
            return Err(invalid("Claude resume needs --session-id"));
        }
        claude_bin = Some(executable(claude_bin.ok_or_else(||invalid("Claude needs --claude-bin"))?)?);
        if codex_bin.is_some() || sandbox != SandboxMode::WorkspaceWrite {
            return Err(invalid("Codex options require --engine codex"));
        }
    } else if engine == Engine::Antigravity {
        if !cfg!(target_os = "linux") || isolation.is_some_and(doxa_isolation::Profile::docker)
            || parent_session_id.is_some() || spawn_depth != 0 || task.is_some()
            || explicit_sandbox || codex_bin.is_some() || claude_bin.is_some()
        {
            return Err(invalid("Antigravity requires a standalone native Linux session and its own terminal sandbox"));
        }
        if resume && !explicit_session_id {
            return Err(invalid("Antigravity resume needs --session-id"));
        }
        antigravity_bin = Some(executable(antigravity_bin.ok_or_else(|| invalid("Antigravity needs --antigravity-bin"))?)?);
    } else if let Some(vendor) = engine.vendor() {
        if codex_bin.is_some()
            || claude_bin.is_some()
            || sandbox != SandboxMode::WorkspaceWrite
        {
            return Err(invalid("unsupported option for vendor engine"));
        }
        if resume && !explicit_session_id {
            return Err(invalid("vendor resume needs --session-id"));
        }
        let chosen_model = model.get_or_insert_with(|| vendor.default_model().to_owned());
        let chosen_effort = effort.get_or_insert_with(|| "high".to_owned());
        doxa_vendors::request_body(vendor, chosen_model, &[], chosen_effort)
            .map_err(|_| invalid("invalid vendor effort"))?;
    } else if codex_bin.is_some()
        || claude_bin.is_some()
        || resume
        || model.is_some()
        || effort.is_some()
        || sandbox != SandboxMode::WorkspaceWrite
    {
        return Err(invalid("Codex options require --engine codex"));
    }
    Ok(Options {
        isolation,
        runtime,
        cwd,
        session_id,
        base_branch,
        spawn_depth,
        parent_session_id,
        task,
        linger,
        engine,
        codex_bin,
        claude_bin,
        antigravity_bin,
        resume,
        model,
        effort,
        router_config,
        #[cfg(feature = "local-test-server")]
        vendor_endpoint,
        sandbox, explicit_sandbox,
    })
}
fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}
fn executable(path: PathBuf) -> io::Result<PathBuf> {
    if !path.is_absolute() {
        return Err(invalid("executable path must be absolute"));
    }
    let path = fs::canonicalize(path)?;
    let meta = fs::metadata(&path)?;
    if !meta.is_file() || meta.permissions().mode() & 0o111 == 0 {
        return Err(invalid("executable path must name an executable file"));
    }
    Ok(path)
}
fn random_id() -> io::Result<String> {
    let mut bytes = [0u8; 16];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    Ok(format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..]))
}
fn iso_now() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let sec = now.as_secs() as libc::time_t;
    unsafe {
        libc::gmtime_r(&sec, &mut tm);
    }
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:06}Z",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec,
        now.subsec_micros()
    )
}
fn owned_directory(path: &Path) -> io::Result<()> {
    if !path.exists() {
        fs::create_dir_all(path)?;
    }
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_dir() || meta.file_type().is_symlink() || meta.uid() != unsafe { libc::geteuid() } {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "registry directory must be owned and real",
        ));
    }
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
}
/// A stable, private lock inode prevents two daemon processes from opening
/// the same conversation state. Keep the file: unlinking a held lock would let
/// another process create and lock a different inode before shutdown finishes.
struct SessionClaim { _file: File }
/// A Claude process whose daemon was killed keeps the claim until it has ended:
/// about a second, at most four.
const ORPHAN_WAIT: Duration = Duration::from_secs(8);
/// Remove what a killed daemon left behind. Only an entry that names this
/// session and a process that no longer exists is a leftover. Everything else
/// stays, and the start is refused.
fn clear_dead_registration(runtime: &Path, path: &Path, session_id: &str) -> bool {
    let Some(entry) = doxa_state::read_registry_entry(path, true).ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok()) else { return false; };
    let Some(pid) = entry["pid"].as_i64().and_then(|pid| i32::try_from(pid).ok()).filter(|pid| *pid > 0) else { return false; };
    let gone = unsafe { libc::kill(pid, 0) } != 0 && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
    if entry["session_id"] != session_id || !gone { return false; }
    for kind in ["daemon", "peer"] {
        use std::os::unix::fs::FileTypeExt;
        // The names carry the dead process's ID, so they are nobody else's.
        let socket = runtime.join(format!("{kind}-{}-{pid}.sock", &session_id[..session_id.len().min(8)]));
        if fs::symlink_metadata(&socket).is_ok_and(|meta| meta.file_type().is_socket()) { let _ = fs::remove_file(socket); }
    }
    fs::remove_file(path).is_ok()
}
impl SessionClaim {
    fn acquire(runtime: &Path, session_id: &str) -> io::Result<Self> {
        owned_directory(runtime)?;
        let dir = runtime.join("registry");
        owned_directory(&dir)?;
        let path = dir.join(format!("{session_id}.lock"));
        let file = OpenOptions::new().read(true).write(true).create(true).mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK).open(path)?;
        let meta = file.metadata()?;
        if !meta.is_file() || meta.uid() != unsafe { libc::geteuid() }
            || meta.nlink() != 1 || meta.permissions().mode() & 0o077 != 0 {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "unsafe session claim file"));
        }
        let entry = dir.join(format!("{session_id}.json"));
        let deadline = Instant::now() + ORPHAN_WAIT;
        while unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::WouldBlock { return Err(error); }
            // With a live daemon there is nothing to wait for.
            let live = doxa_state::read_registry_entry(&entry, true).ok()
                .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
                .and_then(|entry| entry["pid"].as_i64()).and_then(|pid| i32::try_from(pid).ok())
                .is_some_and(|pid| pid > 0 && unsafe { libc::kill(pid, 0) } == 0);
            if live || Instant::now() >= deadline {
                return Err(io::Error::new(io::ErrorKind::AlreadyExists, "session is already active"));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        doxa_claude::cli::hold_session_lock(file.as_raw_fd());
        // An older daemon may already own this ID without participating in
        // the new claim protocol. Refuse before opening its saved host state.
        // Any other entry, including a dangling symlink, also preserves the
        // old fail-closed behavior for unsafe registry paths.
        match fs::symlink_metadata(&entry) {
            Ok(_) if clear_dead_registration(runtime, &entry, session_id) => {},
            Ok(_) => return Err(io::Error::new(io::ErrorKind::AlreadyExists,
                "session registry entry already exists")),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {},
            Err(error) => return Err(error),
        }
        Ok(Self { _file: file })
    }
}
struct Registry {
    path: PathBuf,
    identity: Option<(u64, u64)>,
    // Keep the owned inode allocated even if another process unlinks the path.
    // Otherwise an immediate replacement can reuse its inode number and pass
    // the ownership check below (an ABA race).
    owned_file: Option<File>,
    started_at: String,
    incarnation: String,
    repo_root: Option<String>,
    cwd: String,
    session_id: String,
    socket: String,
    daemon_socket: String,
    engine: Engine,
    title: String,
    parent_session_id: Option<String>,
}
impl Registry {
    fn new(options: &Options, socket: &Path, daemon_socket: &Path,
        title: String, repo_root: Option<String>) -> io::Result<Self> {
        let dir = options.runtime.join("registry");
        owned_directory(&dir)?;
        let path = dir.join(format!("{}.json", options.session_id));
        if fs::symlink_metadata(&path).is_ok() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "session registry entry already exists",
            ));
        }
        Ok(Self {
            path,
            identity: None,
            owned_file: None,
            started_at: iso_now(),
            incarnation: new_incarnation(),
            repo_root,
            cwd: options.cwd.to_string_lossy().into_owned(),
            session_id: options.session_id.clone(),
            socket: socket.to_string_lossy().into_owned(),
            daemon_socket: daemon_socket.to_string_lossy().into_owned(),
            engine: options.engine,
            title,
            parent_session_id: options.parent_session_id.clone(),
        })
    }
    fn write(&mut self, clients: usize, active: bool) -> io::Result<()> {
        let entry = json!({"session_id":self.session_id,"pid":std::process::id(),
            "socket_path":self.socket,"daemon_socket":self.daemon_socket,"cwd":self.cwd,
            "repo_root":self.repo_root,"title":self.title,
            "started_at":self.started_at,"incarnation":self.incarnation,
            "heartbeat_at":iso_now(),"clients":clients,"active":active,
            "engine":self.engine.name(),"parent_session_id":self.parent_session_id});
        let tmp = self
            .path
            .with_extension(format!("json.{}.tmp", std::process::id()));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        let result = (|| -> io::Result<()> {
            serde_json::to_writer(&mut file, &entry).map_err(io::Error::other)?;
            file.flush()?;
            file.sync_all()?;
            // Refuse to overwrite another process's registry entry.
            if let Ok(meta) = fs::symlink_metadata(&self.path) {
                if Some((meta.dev(), meta.ino())) != self.identity {
                    return Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        "registry entry replaced",
                    ));
                }
            } else if self.identity.is_some() {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "registry entry removed",
                ));
            }
            let meta = file.metadata()?;
            fs::rename(&tmp, &self.path)?;
            self.identity = Some((meta.dev(), meta.ino()));
            self.owned_file = Some(file);
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        result
    }
}
impl Drop for Registry {
    fn drop(&mut self) {
        if let (Some(identity), Ok(meta)) = (self.identity, fs::symlink_metadata(&self.path)) {
            if (meta.dev(), meta.ino()) == identity {
                let _ = fs::remove_file(&self.path);
            }
        }
    }
}
fn run() -> io::Result<()> {
    let mut options = options()?;
    // Acquire before constructing a host: vendor and Claude resume open the
    // saved conversation state during host startup, before registry publish.
    let _claim = SessionClaim::acquire(&options.runtime, &options.session_id)?;
    // Match Python 1.19's explicit-truthy switch. The native registry owns
    // delivery/admission for every real host, including Claude.
    let inbound_policy = peer_wake::Policy::from_environment();
    let inbound_turns = inbound_policy.enabled();
    if inbound_turns && options.engine == Engine::Fixture {
        return Err(invalid("native inbound peer turns require an engine with LORE scrub"));
    }
    let ceiling = match env::var("DOXA_SESSION_BUDGET_USD") {
        Ok(raw) if !raw.trim().is_empty() => {
            let value: f64 = raw.trim().parse().map_err(|_| invalid("invalid session budget"))?;
            if !value.is_finite() || value <= 0.0 { return Err(invalid("invalid session budget")); }
            if options.engine == Engine::Codex {
                let model = options.model.as_deref().ok_or_else(|| invalid("budgeted Codex session requires a priced model"))?;
                if !budget_host::priced_vendor_model("codex", model) { return Err(invalid("no complete native budget rate bound for selected Codex model")); }
            }
            if let Some(vendor) = options.engine.vendor() {
                let model = options.model.as_deref().ok_or_else(|| invalid("budgeted vendor session requires a model"))?;
                if !budget_host::priced_vendor_model(vendor.engine_id(), model) {
                    return Err(invalid(&format!("no native budget price for {}:{model}", vendor.engine_id())));
                }
            }
            Some(value)
        }
        _ => None,
    };
    if options.engine == Engine::Antigravity && ceiling.is_some() {
        return Err(invalid("Antigravity uses provider-managed billing and cannot enforce a DOXA dollar ceiling"));
    }
    let account_turn_limit=env::var("DOXA_ACCOUNT_TURN_LIMIT").ok().filter(|value|!value.trim().is_empty())
        .map(|value|value.parse::<u64>().map_err(|_|invalid("invalid account turn limit"))).transpose()?;
    if account_turn_limit.is_some_and(|limit|!(1..=32).contains(&limit)||options.engine!=Engine::Codex||ceiling.is_some()
        ||env::var("DOXA_ACCOUNT_TURN_SCOPE").ok().as_deref()!=Some("fleet_supervisor")){
        return Err(invalid("account turn allowance requires an explicit native Codex fleet supervisor outside the API dollar budget"));
    }
    let router_ceiling=if options.engine==Engine::Router {
        env::var("DOXA_SESSION_BUDGET_USD").ok().filter(|raw|!raw.trim().is_empty())
            .map(|raw|doxa_router::usd_micros(&raw)).transpose()?
    }else{None};
    let budget_home = env::var_os("DOXA_HOME").filter(|value| !value.is_empty()).map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env::var_os("HOME").unwrap_or_default()).join(".doxa"));
    if !budget_home.is_absolute() { return Err(invalid("DOXA home must be absolute")); }
    let budget_path = budget_home.join("budgets").join(format!("{}.json", options.session_id));
    if let Some(model)=account_turn_host::preflight(&budget_home.join("account-turns").join(format!("{}.json",options.session_id)),account_turn_limit,options.resume,&options.session_id,options.model.as_deref())? {
        // Historical resumes without --model retain the journal's exact model
        // before the Codex driver or provider thread can be initialized.
        options.model=Some(model);
    }
    if ceiling.is_none() && fs::symlink_metadata(&budget_path).is_ok() {
        return Err(invalid("session has durable budget accounting; resume requires the original session budget"));
    }
    // Fixture sessions normally retain the exact cwd named by tests. An
    // explicit DOXA_WORKTREE=1 opts the fixture into lifecycle testing.
    let manage_fixture = options.engine == Engine::Fixture
        && env::var("DOXA_WORKTREE").is_ok_and(|value| value == "1");
    let isolation_home = doxa_isolation::home()?;
    let mut router_config=if options.engine==Engine::Router {Some(doxa_router::Config::load_with_model(options.router_config.as_deref().expect("validated Router config"),env::var("DOXA_ROUTER_MODEL").ok().as_deref()).map_err(|_|invalid("router config is missing, unsafe, or invalid"))?)}else{None};
    let router_config_hash=router_config.as_ref().map(doxa_router::Config::hash).transpose()?;
    let recorded_isolation = if options.resume {
        let path = doxa_isolation::manifest_path(&isolation_home, &options.session_id)?;
        if path.exists() { Some(doxa_isolation::read_manifest(&path)?.profile) } else { None }
    } else { None };
    let profile = options.isolation.or(recorded_isolation).unwrap_or(doxa_isolation::configured_profile(&isolation_home)?);
    if recorded_isolation.is_some_and(|saved| saved != profile) { return Err(invalid("resume isolation differs from saved manifest")); }
    if options.engine == Engine::Antigravity && profile.docker() {
        return Err(invalid("Antigravity requires native Linux isolation"));
    }
    let mut isolation = if profile.docker() {
        let runtime = doxa_isolation::Runtime::prepare(&isolation_home, &options.session_id, &options.cwd,
            Some(profile), options.resume, options.base_branch.as_deref())?;
        options.cwd = runtime.checkout().to_owned();
        if let Some(config)=&router_config {
            let families:Vec<String> = [(doxa_router::Provider::Claude,"claude"),(doxa_router::Provider::Codex,"codex")]
                .into_iter().filter(|(provider,_)|config.candidates.iter().any(|row|row.provider==*provider))
                .map(|(_,family)|family.to_owned()).collect();
            runtime.prepare_providers(&families)?;
        } else {runtime.prepare_provider(options.engine.name())?;}
        runtime.activate(); Some(runtime)
    } else { None };
    let retained_private_checkout = recorded_isolation.is_some() && doxa_isolation::read_manifest(
        &doxa_isolation::manifest_path(&isolation_home,&options.session_id)?)?.context_cwd.is_some();
    let use_worktrees = !profile.docker() && !retained_private_checkout && (options.engine != Engine::Fixture || manage_fixture);
    let mut managed = if use_worktrees && options.resume && !options.cwd.exists() {
        Some(doxa_worktrees::recover_missing(&options.cwd, &options.session_id)
            .map_err(|message| invalid(&format!("managed worktree recovery refused: {message}")))?)
    } else if use_worktrees {
        doxa_worktrees::create_from(&options.cwd, &options.session_id, options.base_branch.as_deref())
    } else { None };
    if !profile.docker() && options.base_branch.is_some() && managed.is_none() {
        return Err(invalid("requested branch could not be opened in a managed worktree; inspect conflicting doxa/ branches and worktree metadata; original checkout was not changed"));
    }
    if use_worktrees && managed.is_none() && doxa_worktrees::enabled()
        && doxa_worktrees::is_supported_checkout(&options.cwd) {
        return Err(invalid(&format!(
            "managed worktree unavailable for {}; inspect conflicting doxa/ branches and DOXA_HOME/worktrees, or explicitly set DOXA_WORKTREE=0 to use this checkout",
            options.cwd.display()
        )));
    }
    if options.resume {
        if let Some(tree) = &managed {
            match doxa_worktrees::repo_status(tree.path()) {
                Some(doxa_worktrees::RepoStatus::Repository {
                    checked_out: Some(ref checked_out), worktree: Some(ref branch), ..
                }) if checked_out == branch => {},
                _ => return Err(invalid("managed worktree branch changed; resume refused")),
            }
        }
    }
    if let Some(tree) = &managed { options.cwd = tree.path().to_path_buf(); }
    if isolation.is_none() && options.engine != Engine::Fixture {
        let runtime = doxa_isolation::Runtime::prepare(&isolation_home, &options.session_id, &options.cwd,
            Some(profile), options.resume, None)?;
        options.cwd=runtime.checkout().to_owned();
        runtime.activate(); isolation = Some(runtime);
    }
    // Fixture native launches never inherit a worker manifest from another
    // process. They keep baseline test behavior without durable user writes.
    if options.engine == Engine::Fixture && !profile.docker() {
        env::remove_var(doxa_isolation::ACTIVE_MANIFEST); env::remove_var("DOXA_ISOLATION_HOME");
        env::remove_var(doxa_isolation::SESSION_MANIFEST);
    }
    let isolation = isolation.map(|runtime| Arc::new(std::sync::Mutex::new(runtime)));
    // Codex exec tools receive only this native parent runtime; the helper
    // verifies the scoped registry and live daemon handshake before delegation.
    env::set_var("DOXA_MCP_RUNTIME", &options.runtime);
    #[cfg(target_os = "linux")]
    if matches!(options.engine, Engine::DeepSeek | Engine::Glm | Engine::Router)
        && profile != doxa_isolation::Profile::DockerHardened
    {
        // Prevent non-hardened child processes (e.g. Bash) from reading /proc/$PPID/environ or ptrace-attaching.
        unsafe {
            libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0);
        }
    }
    let mut codex_host = None;
    let mut claude_host = None;
    let mut antigravity_host = None;
    let mut vendor_host = None;
    let mut router_host = None;
    let host: Arc<dyn Host> = match options.engine {
        Engine::Fixture => Arc::new(FixtureHost),
        Engine::Codex => {
            let mut driver = DriverOptions::new(options.cwd.clone());
            driver.executable = options
                .codex_bin
                .clone()
                .expect("validated Codex executable");
            driver.model = options.model.clone();
            driver.effort = options.effort.clone();
            driver.sandbox = options.sandbox;driver.sandbox_explicit=options.explicit_sandbox;
            let host = Arc::new(
                CodexHost::new(
                    driver,
                    &options.session_id,
                    options.resume,
                )
                .map_err(io::Error::other)?,
            );
            options.sandbox=match host.call("codex_sandbox_policy",&json!({})).map_err(|_|invalid("Codex sandbox policy unavailable"))?["configured_sandbox"].as_str(){Some("read-only")=>SandboxMode::ReadOnly,Some("workspace-write")=>SandboxMode::WorkspaceWrite,Some("danger-full-access")=>SandboxMode::DangerFullAccess,_=>return Err(invalid("Codex sandbox policy unavailable"))};
            codex_host = Some(host.clone());
            host
        }
        Engine::Claude => {
            let host = Arc::new(
                ClaudeHost::new(
                    options.claude_bin.as_ref().expect("validated Claude executable"),
                    &options.cwd,
                    &options.session_id,
                    options.resume,
                    options.model.as_deref(),
                    options.effort.as_deref(),
                    &options.runtime,
                    options.spawn_depth,
                    options.parent_session_id.as_deref(),
                )
                .map_err(io::Error::other)?,
            );
            claude_host = Some(host.clone());
            host
        }
        Engine::Antigravity => {
            let host = Arc::new(antigravity_host::AntigravityHost::new(
                options.antigravity_bin.as_ref().expect("validated Antigravity executable"),
                &options.cwd, &options.session_id, options.resume,
                options.model.as_deref(), options.effort.as_deref(),
            )?);
            options.model = host.initial_model();
            antigravity_host = Some(host.clone());
            host
        }
        Engine::DeepSeek | Engine::Glm => {
            let host = Arc::new(
                VendorHost::new(
                    options.engine.vendor().expect("vendor engine"),
                    options.model.clone().expect("validated model"),
                    options.effort.clone().expect("validated effort"),
                    &options.cwd,
                    &options.session_id,
                    options.resume,
                    #[cfg(feature = "local-test-server")]
                    options.vendor_endpoint.clone(),
                )
                .map_err(io::Error::other)?,
            );
            vendor_host = Some(host.clone());
            host
        }
        Engine::Router => {
            let config=router_config.take().expect("validated Router configuration");
            let host=Arc::new(RouterHost::new_with_cli(config,&options.cwd,&options.session_id,options.resume,router_ceiling,
                router_cli::CliOptions {claude:options.claude_bin.clone(),codex:options.codex_bin.clone()},
                options.parent_session_id.as_deref(),
                #[cfg(feature="local-test-server")] options.vendor_endpoint.clone()).map_err(io::Error::other)?);
            host.record_config_path(options.router_config.as_deref().expect("validated Router configuration path")).map_err(io::Error::other)?;
            if let Some(model)=options.model.as_deref() {
                if !options.resume && options.parent_session_id.is_some() && host.initial_model().as_deref()!=Some(model) {
                    return Err(invalid("Router child target differs from the reviewed parent allocation"));
                }
                host.call("set_model",&json!({"model":model})).map_err(io::Error::other)?;
            }
            options.model = host.initial_model();
            router_host=Some(host.clone());host
        }
    };
    let host: Arc<dyn Host> = match &isolation {
        Some(runtime) => Arc::new(isolation_host::IsolationHost::new(host, runtime.clone(),json!({
            "engine":options.engine.name(),"runtime":options.runtime,"linger":options.linger.as_secs_f64(),
            "router_config":options.router_config,"router_config_sha256":router_config_hash,
            "home":isolation_home,"environment":(["DOXA_HOME","DOXA_PEER_LEDGER","DOXA_AGENT_PEER_SEND","LORE_STORE_DIR","LORE_DATA_DIR","LORE_RUNTIME_DIR","DOXA_ACCOUNT_TURN_LIMIT","DOXA_ACCOUNT_TURN_SCOPE"].into_iter().filter_map(|key|env::var(key).ok().map(|value|(key.to_owned(),json!(value)))).collect::<serde_json::Map<_,_>>()),
            "claude_home":doxa_claude::isolation::config_dir(),
            "codex_bin":options.codex_bin,"claude_bin":options.claude_bin,"sandbox":if options.engine==Engine::Codex {Some(match options.sandbox {
                SandboxMode::ReadOnly=>"read-only",SandboxMode::WorkspaceWrite=>"workspace-write",SandboxMode::DangerFullAccess=>"danger-full-access"})}else{None},
            "spawn_depth":options.spawn_depth,"parent_session_id":options.parent_session_id,
            "inbound":inbound_turns,"ceiling":ceiling,"account_turn_limit":account_turn_limit,"lore":doxa_state::lore_enabled_default()}))),
        None => host,
    };
    let host: Arc<dyn Host> = match ceiling.filter(|_|options.engine!=Engine::Router) {
        Some(value) => {
            let budget = if options.engine.vendor().is_some() || options.engine == Engine::Codex {
            BudgetHost::new_priced(host, value, options.engine.name(), options.model.as_deref().expect("validated budget model"))
                .map_err(|error| invalid(&error))?
            } else { BudgetHost::new(host, value) };
            let identity = json!({"session_id":options.session_id,"engine":options.engine.name(),
                "model":options.model,"cwd":doxa_isolation::context_cwd(&options.cwd)?,"ceiling_usd":value});
            Arc::new(budget.durable(budget_path, identity, options.resume)?)
        },
        None => host,
    };
    let host:Arc<dyn Host>=if let Some(limit)=account_turn_limit {
        let identity=json!({"session_id":options.session_id,"engine":"codex","role":"coordinator","model":options.model,"cwd":doxa_isolation::context_cwd(&options.cwd)?});
        Arc::new(account_turn_host::AccountTurnHost::new(host,budget_home.join("account-turns").join(format!("{}.json",options.session_id)),identity,limit,options.resume)?)
    }else{host};

    let repo_root = if profile.docker() || retained_private_checkout { Some(doxa_peers::scope_for_cwd(&options.cwd)?) }
        else { session_title::repo_root(&options.cwd) };
    let base_title = session_title::base(host.initial_model().as_deref().or(options.model.as_deref()),
        options.engine.name(), &options.cwd, repo_root.as_deref().map(Path::new));
    let title_lock = session_title::TitleLock::acquire(&options.runtime)?;
    let title = session_title::from_registry(&options.runtime, &options.session_id, &base_title)?;
    let (event_tx, event_rx) = mpsc::sync_channel(256);
    let evidence = tool_evidence::Recorder::configured(options.engine.name(),
        host.lore_enabled().unwrap_or_else(doxa_state::lore_enabled_default));
    let mut peer_host = PeerHost::new(
        host,
        options.runtime.clone(),
        &options.cwd,
        options.session_id.clone(),
        title.clone(),
        event_tx,
    )?;
    peer_host.tool_evidence = evidence;
    let peer_host = Arc::new(peer_host);
    let mut provider_args=Vec::new();
    provider_args.extend(["--isolation".into(), profile.key().into()]);
    #[cfg(feature="local-test-server")]
    if let Some(endpoint)=&options.vendor_endpoint {provider_args.extend(["--vendor-endpoint".into(),endpoint.clone()]);}
    if options.engine==Engine::Codex { if let Some(path)=&options.codex_bin {
        provider_args.extend(["--codex-bin".into(),path.to_str().ok_or_else(||invalid("Codex executable must be UTF-8 for child launch"))?.into()]);
        let sandbox=match options.sandbox {SandboxMode::ReadOnly=>"read-only",SandboxMode::WorkspaceWrite=>"workspace-write",SandboxMode::DangerFullAccess=>"danger-full-access"};
        provider_args.extend(["--sandbox".into(),sandbox.into()]);
    } }
    if let Some(path)=&options.claude_bin {
        provider_args.extend(["--claude-bin".into(),path.to_str().ok_or_else(||invalid("Claude executable must be UTF-8 for child launch"))?.into()]);
    }
    if options.engine==Engine::Router {
        provider_args.extend(["--router-config".into(),options.router_config.as_ref().expect("validated Router config").to_str().ok_or_else(||invalid("Router config path must be UTF-8 for child launch"))?.into()]);
        if let Some(path)=&options.codex_bin {provider_args.extend(["--codex-bin".into(),path.to_str().ok_or_else(||invalid("Codex executable must be UTF-8 for child launch"))?.into()]);}
    }
    if options.engine != Engine::Antigravity {
        peer_host.configure_spawner(session_spawn::SpawnConfig {
            executable:env::current_exe()?,engine:options.engine.name().into(),
            runtime:options.runtime.clone(),cwd:options.cwd.clone(),
            session_id:options.session_id.clone(),depth:options.spawn_depth,provider_args,
        })?;
        peer_host.connect_provider_tools();
    }
    let host: Arc<dyn Host> = peer_host.clone();
    let session = Session {
        session_id: options.session_id.clone(),
        cwd: options.cwd.to_string_lossy().into_owned(),
        model: options.model.clone(),
        engine: options.engine.name().into(),
        doxa_version: env!("CARGO_PKG_VERSION").into(),
    };
    let mut handle = Daemon::bind(&options.runtime, session, host)?.start();
    let inbox = Inbox::bind(&options.runtime, &options.session_id)?;
    let mut registry = Registry::new(&options, inbox.path(), handle.socket_path(), title, repo_root)?;
    registry.write(0, false)?;
    drop(title_lock);
    let mut remote_bridge = match remote_bridge::Bootstrap::request(&options.runtime) {
        Ok(bootstrap) => bootstrap,
        Err(_) => { handle.publish(json!({"type":"remote_peer_bridge","data":{"state":"startup_failed"}})); None }
    };
    if let Some(task) = &options.task {
        let sender = options.parent_session_id.as_deref().unwrap_or("child-task");
        let origin = PeerTurnOrigin::new(sender.to_owned(),
            (if options.parent_session_id.is_some() { "Parent session" } else { "Parent task" }).into(),
            Some(doxa_peers::delivery::new_message_id()), None, None, None, "child_task".into())
            .map_err(io::Error::other)?;
        let framed_task = initial_task_prompt(task, options.parent_session_id.as_deref());
        if handle.enqueue_peer_prompt_with_origin(framed_task, origin).map_err(io::Error::other)? != ExternalPrompt::Started {
            return Err(io::Error::other("child task was not admitted"));
        }
    }
    unsafe {
        libc::signal(
            libc::SIGTERM,
            signal_handler as *const () as libc::sighandler_t,
        );
        libc::signal(
            libc::SIGINT,
            signal_handler as *const () as libc::sighandler_t,
        );
    }
    let mut had_client = false;
    let mut empty_since = Instant::now();
    let mut last_beat = Instant::now();
    let mut previous_clients = 0;
    let mut previous_active = false;
    let result = loop {
        if let Some(bootstrap) = remote_bridge.as_mut() {
            if let Some(ok) = bootstrap.poll() {
                handle.publish(json!({"type":"remote_peer_bridge","data":{"state":if ok {"bootstrap_complete"} else {"startup_failed"}}}));
                remote_bridge = None;
            }
        }
        while let Ok(event) = event_rx.try_recv() {
            handle.publish(event);
        }
        if let Ok(Some(received)) = inbox.poll_receive_with_receipt(&|s: &str| s.to_owned()) {
            let receipt=if let Ok(mut event) = peer_host.inbound_event(received.frame.clone(),received.message_id.as_deref()) {
                let wake_enabled = !matches!(options.engine, Engine::Fixture | Engine::Antigravity) && inbound_policy.enabled();
                event["data"]["wake_policy"] = json!(if wake_enabled { "enabled" } else { "disabled" });
                handle.publish(event.clone());
                let (state,reason) = if wake_enabled {
                    match PeerHost::peer_prompt(&event) {
                        Some((prompt, origin)) => match handle.enqueue_peer_prompt_with_origin(prompt, origin) {
                            Ok(ExternalPrompt::Started) => (WakeState::Started,WakeReason::Admitted),
                            Ok(ExternalPrompt::Queued) => (WakeState::Queued,WakeReason::Admitted),
                            Ok(ExternalPrompt::Full) => (WakeState::Retained,WakeReason::QueueFull),
                            Err(_) => (WakeState::Retained,WakeReason::AdmissionUnavailable),
                        },
                        None => (WakeState::Retained,WakeReason::InvalidProvenance),
                    }
                } else { (WakeState::Disabled,WakeReason::OwnerOptInRequired) };
                let accepted=matches!(state,WakeState::Started|WakeState::Queued);
                let message_id=event["data"]["message_id"].as_str().map(str::to_owned);
                let retained=!accepted&&peer_host.retain_pending(event);
                if !accepted && !retained {
                    handle.publish(json!({"type":"peer_pending_full","data":{
                        "message":"Peer message was shown but could not be retained for a later turn"}}));
                }
                if state==WakeState::Retained {
                    handle.publish(json!({"type":"peer_wake_error","data":{"state":state,"reason":reason,"message_id":message_id,
                        "message":"Peer message did not start or queue a turn; inspect recipient admission and retained messages"}}));
                }
                WakeReceipt{state:if !accepted&&!retained{WakeState::Dropped}else{state},reason:if !accepted&&!retained{WakeReason::PendingFull}else{reason},retained,message_id}
            } else {WakeReceipt{state:WakeState::Rejected,reason:WakeReason::AdmissionRejected,retained:false,message_id:received.message_id.clone()}};
            let _=received.acknowledge(receipt);
        }
        if TERMINATE.load(Ordering::Acquire) || handle.is_stopping() {
            break Ok(());
        }
        let clients = handle.attached_clients();
        let active_work = handle.has_active_work();
        let active = clients > 0 || active_work;
        if clients > 0 {
            had_client = true;
            empty_since = Instant::now();
        } else if previous_clients > 0 || active_work {
            // Detached work is still claimed. Give it a full idle interval
            // after completion, rather than canceling at a detach deadline.
            empty_since = Instant::now();
        }
        let delay = if had_client {
            options.linger
        } else {
            options.linger.max(Duration::from_secs(120))
        };
        if clients == 0 && empty_since.elapsed() >= delay {
            if handle.expire_if_detached_idle() { break Ok(()); }
            // An attach/admission raced the earlier snapshot. The runtime
            // owns the final decision under its admission lock.
            empty_since = Instant::now();
        }
        if clients != previous_clients || active != previous_active || last_beat.elapsed() >= Duration::from_secs(15) {
            if let Err(error) = registry.write(clients, active) {
                break Err(error);
            }
            last_beat = Instant::now();
        }
        previous_clients = clients;
        previous_active = active;
        thread::sleep(Duration::from_millis(20));
    };
    peer_host.cancel_spawns(true);
    if let Some(host) = &codex_host {
        if !host.shutdown() {
            eprintln!("doxa-daemon: Codex process did not finish after cancellation");
        }
    }
    if let Some(host) = &claude_host {
        if !host.shutdown() {
            eprintln!("doxa-daemon: Claude CLI host did not finalize cleanly");
        }
    }
    if let Some(host) = &antigravity_host {
        host.shutdown();
    }
    if let Some(host) = &vendor_host {
        host.shutdown();
    }
    if let Some(host)=&router_host {host.shutdown();}
    handle.shutdown();
    if let Some(runtime) = &isolation { runtime.lock().unwrap().stop()?; }
    let preserve_checkout=isolation.as_ref().is_some_and(|runtime|runtime.lock().unwrap().preserves_native_checkout());
    if let Some(tree) = managed.as_mut() {
        if preserve_checkout { tree.preserve(); }
        else {
            let note = tree.finish();
            if !note.is_empty() { eprintln!("doxa-daemon: {note}"); }
        }
    }
    result
}
fn main() {
    let args:Vec<String>=std::env::args().skip(1).collect();
    let helper=match args.as_slice() {
        [mode] if mode=="__mcp"=>Some(mcp::serve()),
        [mode,runtime] if mode=="__peernet-ensure"=>Some(doxa_engines::review_worker::own_executable().and_then(|executable|doxa_peers::peernet::ensure(&executable,Path::new(runtime)))),
        [mode,runtime] if mode=="__peernet-serve"=>Some(remote_bridge::serve(Path::new(runtime))),
        [mode,manifest,digest] if mode=="__codex-precompact"=>{
            println!("{}",doxa_engines::compact_hook::hook_main(Path::new(manifest),digest));return;
        },
        [mode,engine,metadata,timeout] if mode=="__review-supervisor"=>Some((||{
            if doxa_lore::review_disabled().map_err(|_| invalid("LORE review settings unavailable"))? {
                return Err(io::Error::other("LORE review is disabled"));
            }
            let value=serde_json::from_str(metadata).map_err(|_|invalid("invalid review metadata"))?;
            let millis=timeout.parse::<u64>().ok().filter(|n|*n<=180000).ok_or_else(||invalid("invalid review timeout"))?;
            let timeout = Duration::from_millis(millis);
            let environment = doxa_lore::carrier_root().map_err(|_| invalid("invalid LORE carrier root"))?
                .map(|root| vec![(std::ffi::OsString::from("LORE_ROOT"), root.into_os_string())]).unwrap_or_default();
            if doxa_engines::review_worker::supervise_with_env(&value,engine,timeout,&environment)? {
                println!("{}", doxa_engines::review_worker::approval_receipt(&value,engine,timeout)?);
                Ok(())
            } else { Err(io::Error::other("review did not complete")) }
        })()),
        _=>None,
    };
    if let Some(result)=helper {if let Err(error)=result{eprintln!("doxa-daemon helper: {error}");std::process::exit(1);}return;}
    if let Err(error) = run() {
        eprintln!("doxa-daemon: {error}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args:&[&str])->io::Result<Options> {
        options_from(args.iter().map(std::ffi::OsString::from))
    }
    #[test]
    fn spawned_task_preserves_full_parent_peer_address() {
        let id = "a1234567-89ab-4cde-8123-0123456789ab";
        let prompt = initial_task_prompt("Reviewed task", Some(id));
        assert!(prompt.contains(&format!("Spawning session: {id}.")));
        assert!(!prompt.contains("Spawning session: a1234567."));
        assert!(prompt.contains("after checking current peer_list"));
    }
    #[test]
    fn router_cli_refuses_unsupported_combinations_before_loading_private_config() {
        for (flag,value,expected) in [
            ("--effort","high","targets define their effort"),
            ("--sandbox","workspace-write","sandbox overrides"),
            ("--spawn-depth","1","parent lineage"),
            ("--parent-session-id","parent-1","parent lineage"),
            ("--resume","true","resume needs --session-id"),
        ] {
            let error=parse(&["--engine","router","--router-config","/missing/private.json",flag,value]).err().unwrap().to_string();
            assert!(error.contains(expected),"{flag}: {error}");
        }
        assert!(parse(&["--engine","fixture","--router-config","/missing/private.json"]).err().unwrap().to_string().contains("requires --engine router"));
        assert!(parse(&["--engine","router","--router-config","relative.json"]).err().unwrap().to_string().contains("absolute --router-config"));
    }
    #[test]
    fn router_cli_validates_config_target_and_same_session_resume() {
        let dir=tempfile::tempdir().unwrap();
        let path=dir.path().join("router.json");
        let fixture=json!({"version":1,"jev_model":"jev-1.13.0","criteria_version":"fixture-v1",
            "fallback_id":"ds-fixture","confidence_threshold":0.5,"max_calls":2,
            "max_spend_usd_micros":1000,"max_input_bytes":2048,"deadline_ms":1000,
            "candidates":[
                {"id":"ds-fixture","provider":"deepseek","model":"deepseek-flash","effort":"high","description":"fixture only","context_tokens":65536,"max_output_tokens":1024,"supports_tools":true,"input_usd_micros_per_million":1000000,"output_usd_micros_per_million":2000000},
                {"id":"glm-fixture","provider":"glm","model":"glm-5.3-flash","effort":"high","description":"fixture only","context_tokens":65536,"max_output_tokens":1024,"supports_tools":true,"input_usd_micros_per_million":1000000,"output_usd_micros_per_million":2000000}
            ]});
        fs::write(&path,serde_json::to_vec(&fixture).unwrap()).unwrap();
        fs::set_permissions(&path,fs::Permissions::from_mode(0o600)).unwrap();
        let path=path.to_str().unwrap();
        for target in ["auto","ds-fixture"] {
            let options=parse(&["--engine","router","--router-config",path,"--model",target,"--isolation","native"]).unwrap();
            assert!(options.engine==Engine::Router);
            assert_eq!(options.model.as_deref(),Some(target));
            assert!(options.codex_bin.is_none() && options.claude_bin.is_none() && options.effort.is_none());
        }
        assert!(parse(&["--engine","router","--router-config",path,"--model","deepseek-flash"]).err().unwrap().to_string().contains("exact configured target ID"));
        let options=parse(&["--engine","router","--router-config",path,"--session-id","saved-1","--resume","true"]).unwrap();
        assert_eq!(options.session_id,"saved-1");assert!(options.resume);
        fs::write(path,b"private malformed input").unwrap();
        assert_eq!(parse(&["--engine","router","--router-config",path]).err().unwrap().to_string(),"router config is missing, unsafe, or invalid");
    }

    #[test]
    fn generated_session_id_is_canonical_uuid_v4() {
        let id = random_id().unwrap();
        assert_eq!(id.len(), 36);
        assert_eq!(&id[14..15], "4");
        assert!(matches!(&id[19..20], "8" | "9" | "a" | "b"));
        assert_eq!(id.split('-').map(str::len).collect::<Vec<_>>(), [8, 4, 4, 4, 12]);
    }


    #[test]
    fn linger_rejects_values_that_would_overflow_or_stall_shutdown() {
        assert_eq!(linger_duration("31536000").unwrap(), Duration::from_secs(31_536_000));
        assert!(linger_duration("1e308").is_err());
        assert!(linger_duration("31536001").is_err());
        assert!(linger_duration("NaN").is_err());
    }


}
