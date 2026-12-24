//! Bounded, read-only syntax queries over the bytes in one Git worktree.
//! No persistent index exists: each answer names the exact bytes it parsed.
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::Read;
use std::ffi::CString;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{mpsc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use syn::spanned::Spanned;
use syn::visit::{self, Visit};

pub mod semantic_evidence;
pub mod semantic_producer;
pub mod semantic_runtime;
#[cfg(target_os = "linux")]
pub mod semantic_attested;
pub mod cache;
mod index;
mod rust_bounds;
#[cfg(target_os = "linux")]
mod whole_scan;
#[cfg(target_os = "linux")]
mod semantic_broker;
#[cfg(test)]
mod worktree_git_tests;

const MAX_FILES: usize = 20_000;
const MAX_PATH_BYTES: usize = 4_096;
const MAX_LIST_BYTES: usize = 4 * 1024 * 1024;
const MAX_GIT_STDERR_BYTES: usize = 16 * 1024;
const MAX_GIT_TIME: Duration = Duration::from_secs(10);
const MAX_SOURCE_BYTES: u64 = 1024 * 1024;
const MAX_TOTAL_SOURCE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_PYTHON_NODES: usize = 200_000;
const MAX_PYTHON_SCOPE_DEPTH: usize = 128;
const MAX_PYTHON_PARSE_TIME: Duration = Duration::from_secs(2);
const MAX_PYTHON_SCAN_TIME: Duration = Duration::from_secs(10);
const MAX_FINAL_REHASH_TIME: Duration = Duration::from_secs(10);
const MAX_SOURCE_READ_TIME: Duration = Duration::from_secs(2);
const MAX_PYTHON_MODULE_IMPORTS: usize = 10_000;
const MAX_PYTHON_CALL_TARGET_BYTES: usize = 4 * 1024;
const MAX_PYTHON_RETAINED_CALL_TEXT_BYTES: usize = 32 * 1024;
const MAX_ROWS: usize = 100;
const MAX_ISSUE_EXAMPLES: usize = 20;
const MAX_REPLY_BYTES: usize = 64 * 1024;
const MAX_CALL_SITES: usize = 10_000;
const MAX_CANDIDATE_SYMBOLS: usize = 100_000;
const MAX_EDGE_CANDIDATES: usize = 8;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Query { File(String), Symbol(String), Imports(String), Calls(String), Modules(String) }

impl Query {
    pub fn file_scope(&self) -> Option<(&'static str, &str)> {
        match self {
            Self::File(path) => Some(("file", path)),
            Self::Imports(path) => Some(("imports", path)),
            Self::Calls(path) => Some(("calls", path)),
            Self::Modules(path) => Some(("modules", path)),
            Self::Symbol(_) => None,
        }
    }
}

pub fn parse_cli(args: &[String]) -> Result<(PathBuf, Query), String> {
    let (root, rest) = if args.first().is_some_and(|arg| arg == "--root") {
        let path = args.get(1).ok_or("missing --root path")?;
        (PathBuf::from(path), &args[2..])
    } else { (PathBuf::from("."), args) };
    let request = match rest {
        [kind, value] if kind == "file" => Query::File(value.clone()),
        [kind, value] if kind == "symbol" => Query::Symbol(value.clone()),
        [kind, value] if kind == "imports" => Query::Imports(value.clone()),
        [kind, value] if kind == "calls" => Query::Calls(value.clone()),
        [kind, value] if kind == "modules" => Query::Modules(value.clone()),
        _ => return Err("usage: doxa codegraph [--root WORKTREE] file PATH | symbol NAME | imports PATH | calls PATH | modules PATH".into()),
    };
    Ok((root, request))
}

pub fn query_cli(args: &[String]) -> Result<Answer, String> {
    let (root, request) = parse_cli(args)?;
    query(&root, request)
}

#[derive(Clone, Debug, Serialize)]
pub struct Answer {
    pub scope: String,
    pub query: &'static str,
    pub value: String,
    pub observed_unix_ms: u128,
    /// Parsed bytes of the specifically requested source file, including an
    /// empty file with no rows or module declarations.
    pub requested_source_sha256: Option<String>,
    pub requested_source_read_unix_ms: Option<u128>,
    /// Digest of every listed Rust path and parsed source digest. Absent when
    /// any Rust input was skipped or failed to parse. This is a scan-input
    /// inventory, not proof of compiler bindings or an atomic filesystem view.
    pub scan_input_sha256: Option<String>,
    /// Digest of every listed, readable, parseable Python source path and
    /// digest. Absent if any Python input was skipped or failed to parse.
    pub python_scan_input_sha256: Option<String>,
    pub status: String,
    pub coverage: Coverage,
    pub rows: Vec<Row>,
    pub omitted_rows: usize,
    pub edges: Vec<CallEdge>,
    pub omitted_edges: usize,
    pub module_edges: Vec<ModuleEdge>,
    pub omitted_module_edges: usize,
    pub skipped_nested_modules: usize,
    pub note: &'static str,
    pub fallback: Option<&'static str>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Coverage {
    pub enumerated_files: usize,
    pub parsed_rust_files: usize,
    pub parsed_python_files: usize,
    pub rust_skipped_files: usize,
    pub rust_unparseable_files: usize,
    pub python_skipped_files: usize,
    pub python_unparseable_files: usize,
    pub unsupported_languages: BTreeMap<String, usize>,
    pub other_files: usize,
    pub unparseable: Issues,
    pub skipped: Issues,
    pub macro_items: usize,
    pub unsupported_syntax: usize,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Issues { pub count: usize, pub examples: Vec<Issue> }
#[derive(Clone, Debug, Serialize)]
pub struct Issue { pub file: String, pub reason: String }
impl Issues {
    fn add(&mut self, file: &str, reason: impl Into<String>) {
        self.count += 1;
        if self.examples.len() < MAX_ISSUE_EXAMPLES {
            self.examples.push(Issue { file: file.to_owned(), reason: reason.into() });
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Row {
    pub kind: &'static str,
    pub file: String,
    pub line: usize,
    pub name: String,
    pub qualified: String,
    pub alias: Option<String>,
    pub glob: bool,
    pub sha256: String,
    pub read_unix_ms: u128,
}

#[derive(Clone, Debug, Serialize)]
pub struct CallEdge {
    pub file: String,
    pub line: usize,
    pub column: usize,
    pub caller: String,
    pub target: String,
    pub form: &'static str,
    pub binding: &'static str,
    pub reason: &'static str,
    pub candidates: Vec<CallCandidate>,
    pub omitted_candidates: usize,
    pub sha256: String,
    pub read_unix_ms: u128,
}

#[derive(Clone, Debug, Serialize)]
pub struct CallCandidate {
    pub file: String,
    pub line: usize,
    pub qualified: String,
    pub sha256: String,
    pub read_unix_ms: u128,
}

#[derive(Clone, Debug, Serialize)]
pub struct ModuleEdge {
    pub source: String,
    pub line: usize,
    pub column: usize,
    pub module: String,
    pub target: Option<String>,
    /// A unique file observed for a cfg-gated declaration. It is never a
    /// verified target because this query does not evaluate compilation cfg.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conditional_candidate: Option<String>,
    /// Unique worktree layout match for a Python import spelling, never a
    /// runtime import target or a resolved binding.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub structural_candidate: Option<String>,
    pub resolution: &'static str,
    pub reason: &'static str,
    pub source_sha256: String,
    pub source_read_unix_ms: u128,
    pub target_sha256: Option<String>,
    pub target_read_unix_ms: Option<u128>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conditional_candidate_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conditional_candidate_read_unix_ms: Option<u128>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub structural_candidate_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub structural_candidate_read_unix_ms: Option<u128>,
}

const NOTE: &str = "Rust and Python syntax only; semantic binding is unknown. Rust call candidates match a final name segment, not bindings; even one candidate is unverified. Imports are declarations. Rust module edges resolve file layout only, not compilation reachability; cfg-gated files are candidates, never verified targets. Python calls are lexical sites with unknown binding, including indirect expression calls. Python module edges are import spellings with unknown runtime targets; unique local layout matches are unverified structural candidates. cfg predicates, cfg_attr, macro expansion, and runtime import resolution are not evaluated.";

fn source_language(path: &str) -> Option<&'static str> {
    match Path::new(path).extension().and_then(|s| s.to_str()) {
        Some("rs") => Some("rust"), Some("py") => Some("python"),
        Some("js" | "jsx" | "mjs" | "cjs") => Some("javascript"),
        Some("ts" | "tsx") => Some("typescript"),
        Some("go") => Some("go"), Some("c" | "h") => Some("c"),
        Some("cc" | "cpp" | "cxx" | "hpp") => Some("cpp"),
        Some("java") => Some("java"), Some("kt" | "kts") => Some("kotlin"),
        Some("swift") => Some("swift"), Some("sh" | "bash") => Some("shell"),
        _ => None,
    }
}

/// The checkout of a Docker session that contains `path`, if there is one.
/// A ROOT-hardened session is not listed: its worker never sees the host
/// checkout, which is a private mirror that only the owner writes.
fn container_checkout(path: &Path) -> Result<Option<PathBuf>, String> {
    let manifest = doxa_isolation::workspace::manifest_for(path)
        .map_err(|e| format!("session isolation: {e}"))?;
    Ok(manifest.filter(|manifest| manifest.profile.docker()
        && manifest.profile != doxa_isolation::Profile::DockerHardened)
        .map(|manifest| manifest.checkout))
}

/// The only place this crate starts Git. Git reads settings from the worktree
/// it inspects, and some of them name programs to run. A Docker session can
/// write its checkout, so that Git runs in the session's container or not at
/// all. For every other worktree the settings below outrank the repository:
/// no fsmonitor, no hooks and no fetch of missing objects. The owner's global
/// configuration stays in effect because excludes and safe.directory live there.
fn worktree_git(root: &Path, args: &[&str], max_stdout: usize) -> Result<Vec<u8>, String> {
    let mut command = Command::new("git");
    command.args(["-c", "core.fsmonitor=false", "-c", "core.hooksPath=/dev/null"])
        .args(args).current_dir(root)
        // Older Git ignores the first variable; the second refuses every transport.
        .env("GIT_NO_LAZY_FETCH", "1").env("GIT_ALLOW_PROTOCOL", "")
        // Untranslated messages, so that an error report is recognized.
        .env("LC_ALL", "C");
    for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_COMMON_DIR", "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY", "GIT_ALTERNATE_OBJECT_DIRECTORIES"] {
        command.env_remove(name);
    }
    if container_checkout(root)?.is_some() {
        command = doxa_isolation::workspace::command(command).map_err(|e| e.to_string())?;
    }
    bounded_git_output(command, max_stdout, MAX_GIT_TIME)
}

pub fn worktree_root(path: &Path) -> Result<PathBuf, String> {
    let requested = fs::canonicalize(path).map_err(|e| format!("worktree path: {e}"))?;
    let named = std::path::absolute(path).map_err(|e| format!("worktree path: {e}"))?;
    if container_checkout(&named)?.is_some_and(|checkout| !requested.starts_with(checkout)) {
        return Err("worktree path leaves its session checkout".into());
    }
    let checkout = container_checkout(&requested)?;
    let output = worktree_git(&requested, &["rev-parse", "--show-toplevel"], MAX_PATH_BYTES)
        .map_err(|e| format!("Git root lookup: {e}"))?;
    let reported = String::from_utf8(output).map_err(|_| "non-UTF-8 Git root")?;
    let reported = reported.strip_suffix('\n').ok_or("invalid Git root reply")?;
    let reported = match &checkout {
        // Container Git names its own mount point, never a host directory.
        Some(checkout) => Path::new(reported).strip_prefix("/workspace").ok()
            .map(|relative| checkout.join(relative)),
        None => Some(fs::canonicalize(reported).map_err(|e| format!("Git root: {e}"))?),
    };
    // `core.worktree` can name any directory. Accept only the one that holds
    // the repository Git found above the requested path.
    let root = requested.ancestors()
        .take_while(|directory| checkout.as_ref().is_none_or(|checkout| directory.starts_with(checkout)))
        .find(|directory| {
            let entry = directory.join(".git");
            entry.is_file() || entry.join("HEAD").symlink_metadata().is_ok()
        });
    match root {
        Some(root) if reported.as_deref() == Some(root) => Ok(root.to_path_buf()),
        _ => Err("Git reports a worktree root other than the requested checkout; \
            a core.worktree setting that points elsewhere is refused".into()),
    }
}

fn listed_files(root: &Path) -> Result<BTreeSet<String>, String> {
    let output = worktree_git(root,
        &["ls-files", "--cached", "--others", "--exclude-standard", "-z"], MAX_LIST_BYTES)
        .map_err(|e| format!("Git worktree enumeration {e}; no partial answer"))?;
    let mut paths = BTreeSet::new();
    if output.last().is_some_and(|byte| *byte != 0) {
        return Err("Git worktree enumeration ended with an incomplete path; no partial answer".into());
    }
    for bytes in output.split(|byte| *byte == 0).filter(|bytes| !bytes.is_empty()) {
        if bytes.len() > MAX_PATH_BYTES { return Err("file path exceeds limit; no partial answer".into()); }
        let path = String::from_utf8(bytes.to_vec()).map_err(|_| "non-UTF-8 file path; no partial answer")?;
        if Path::new(&path).is_absolute() || Path::new(&path).components().any(|part| matches!(part, std::path::Component::ParentDir)) {
            return Err("unsafe Git file path; no partial answer".into());
        }
        paths.insert(path);
        if paths.len() > MAX_FILES { return Err("file count exceeds limit; no partial answer".into()); }
    }
    Ok(paths)
}

// `Command::output` buffers arbitrarily much data and waits without a deadline.
// Git enumeration is part of every complete-inventory claim, including stored
// snapshot readback, so failure here must end without returning a partial set.
fn bounded_git_output(mut command: Command, max_stdout: usize,
    timeout: Duration) -> Result<Vec<u8>, String> {
    command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() < 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) }
        });
    }
    let mut child = command.spawn().map_err(|e| format!("could not start: {e}"))?;
    let mut group_id_reserved = true;
    let result = (|| {
        let mut stdout = child.stdout.take().ok_or("missing stdout")?;
        let mut stderr = child.stderr.take().ok_or("missing stderr")?;
        for fd in [stdout.as_raw_fd(), stderr.as_raw_fd()] {
            let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
            if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
                return Err("could not make Git pipe nonblocking".into());
            }
        }
        let deadline = Instant::now() + timeout;
        let mut output = Vec::new();
        let mut diagnostics = Vec::new();
        let mut stdout_open = true;
        let mut stderr_open = true;
        while stdout_open || stderr_open {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() { return Err("exceeded deadline".into()); }
            let mut fds = [
                libc::pollfd { fd: if stdout_open { stdout.as_raw_fd() } else { -1 },
                    events: libc::POLLIN, revents: 0 },
                libc::pollfd { fd: if stderr_open { stderr.as_raw_fd() } else { -1 },
                    events: libc::POLLIN, revents: 0 },
            ];
            let ready = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t,
                remaining.as_millis().min(50) as i32) };
            if ready < 0 {
                if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted { continue; }
                return Err("pipe poll failed".into());
            }
            for index in 0..2 {
                if fds[index].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) == 0 { continue; }
                let mut buf = [0u8; 8192];
                let read = if index == 0 { stdout.read(&mut buf) } else { stderr.read(&mut buf) };
                match read {
                    Ok(0) => { if index == 0 { stdout_open = false; } else { stderr_open = false; } }
                    Ok(n) if index == 0 => {
                        if n > max_stdout.saturating_sub(output.len()) {
                            return Err("exceeded output byte limit".into());
                        }
                        output.extend_from_slice(&buf[..n]);
                    }
                    Ok(n) => {
                        diagnostics.extend_from_slice(&buf[..n]);
                        if diagnostics.len() > MAX_GIT_STDERR_BYTES {
                            return Err("exceeded stderr byte limit".into());
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock
                        || e.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(_) => return Err("pipe read failed".into()),
                }
            }
        }
        // Closed pipes do not imply the child exited: it may have closed its
        // descriptors and continued running. Keep the same wall-clock bound.
        loop {
            let exited = match git_child_exited_without_reaping(child.id()) {
                Ok(exited) => exited,
                Err(error) => {
                    // Another process waiter could have reaped this child.
                    // In that case its numeric process-group ID is no longer
                    // reserved and must not be signaled.
                    if error.raw_os_error() == Some(libc::ECHILD) { group_id_reserved = false; }
                    return Err(format!("nonreaping wait failed: {error}"));
                }
            };
            if let Some(success) = exited {
                if !success { return Err("failed".into()); }
                // Git can report an unreadable object, leave its paths out of
                // the listing and still exit with success.
                if diagnostics.split(|byte| *byte == b'\n').any(|line| line.starts_with(b"error:")) {
                    return Err("reported an error".into());
                }
                return Ok(output);
            }
            if Instant::now() >= deadline { return Err("exceeded deadline".into()); }
            std::thread::sleep(Duration::from_millis(1));
        }
    })();
    if group_id_reserved {
        // `waitid(WNOWAIT)` leaves the leader unreaped, reserving its numeric
        // process-group ID until this signal is sent. This also cleans up a
        // descendant that closed its pipes before the leader exited.
        unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL); }
        let _ = child.kill();
    }
    let _ = child.wait();
    result
}

fn git_child_exited_without_reaping(pid: u32) -> std::io::Result<Option<bool>> {
    let mut info = unsafe { std::mem::zeroed::<libc::siginfo_t>() };
    let waited = unsafe { libc::waitid(libc::P_PID, pid as libc::id_t, &mut info,
        libc::WEXITED | libc::WNOHANG | libc::WNOWAIT) };
    if waited < 0 { return Err(std::io::Error::last_os_error()); }
    let observed = unsafe { info.si_pid() };
    if observed == 0 { return Ok(None); }
    if observed != pid as libc::pid_t {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData,
            "nonreaping wait returned a different child"));
    }
    Ok(Some(info.si_code == libc::CLD_EXITED && unsafe { info.si_status() } == 0))
}

fn require_stable_listing(root: &Path, initial: &BTreeSet<String>) -> Result<(), String> {
    if initial != &listed_files(root)? {
        return Err("Git worktree listing changed during codegraph scan; no partial answer".into());
    }
    Ok(())
}

fn verify_parsed_source_hashes<'a>(root: &Path, language: &str, started: Instant,
    sources: impl Iterator<Item = (&'a str, &'a str)>) -> Result<(), String> {
    let mut total = 0u64;
    for (path, expected) in sources {
        if started.elapsed() >= MAX_FINAL_REHASH_TIME {
            return Err(format!("{language} final source rehash exceeded ten-second limit; no partial answer"));
        }
        let (content, actual, _) = file_bytes(root, path)
            .map_err(|reason| format!("{language} source uncheckable during final rehash: {path}: {reason}; no partial answer"))?;
        total = total.saturating_add(content.len() as u64);
        if total > MAX_TOTAL_SOURCE_BYTES {
            return Err(format!("{language} final source rehash exceeded 64 MiB; no partial answer"));
        }
        if actual != expected {
            return Err(format!("{language} source changed during codegraph scan: {path}; no partial answer"));
        }
    }
    if started.elapsed() >= MAX_FINAL_REHASH_TIME {
        return Err(format!("{language} final source rehash exceeded ten-second limit; no partial answer"));
    }
    Ok(())
}

type SourceBytes = (String, String, u128);
type RawBytes = (Vec<u8>, String, u128, u32);

struct SourceReadRequest {
    root: PathBuf,
    relative: String,
    max_bytes: u64,
    reply: mpsc::Sender<Result<RawBytes, String>>,
    pause: Option<Duration>,
}

// A regular-file open/read can block inside the kernel (notably on a remote or
// userspace filesystem). O_NONBLOCK and the scan's between-file clock checks
// do not bound that call. One process-local worker prevents a timed-out read
// from spawning an unbounded number of stranded threads. After a timeout the
// worker is permanently disabled: its outstanding read may still be blocked.
struct SourceReader {
    requests: mpsc::SyncSender<SourceReadRequest>,
    disabled: bool,
}

impl SourceReader {
    fn new() -> Result<Self, String> {
        let (requests, incoming) = mpsc::sync_channel::<SourceReadRequest>(1);
        std::thread::Builder::new().name("doxa-codegraph-source-reader".into())
            .spawn(move || {
                for request in incoming {
                    if let Some(pause) = request.pause { std::thread::sleep(pause); }
                    let result = read_file_bytes(&request.root, &request.relative, request.max_bytes);
                    let _ = request.reply.send(result);
                }
            }).map_err(|e| format!("source reader start: {e}"))?;
        Ok(Self { requests, disabled: false })
    }

    #[cfg(test)]
    fn read(&mut self, root: &Path, relative: &str, deadline: Duration) -> Result<SourceBytes, String> {
        let (bytes, sha, time, _) = self.read_request(root, relative, MAX_SOURCE_BYTES, deadline, None)?;
        let content = String::from_utf8(bytes).map_err(|_| "non-UTF-8 source")?;
        Ok((content, sha, time))
    }

    fn read_request(&mut self, root: &Path, relative: &str, max_bytes: u64,
        deadline: Duration, pause: Option<Duration>) -> Result<RawBytes, String> {
        if self.disabled { return Err("source reader disabled after a failed or timed-out read".into()); }
        let started = Instant::now();
        let (reply, received) = mpsc::channel();
        let request = SourceReadRequest { root: root.to_path_buf(), relative: relative.into(), max_bytes, reply, pause };
        if self.requests.try_send(request).is_err() {
            self.disabled = true;
            return Err("source reader unavailable; subsequent source reads disabled".into());
        }
        // recv_timeout accepts an already queued reply even if the caller was
        // descheduled past its budget. Count dispatch time and reject a late
        // reply before returning source bytes, independently of channel timing.
        match received.recv_timeout(deadline.saturating_sub(started.elapsed())) {
            Ok(result) if started.elapsed() < deadline => result,
            Ok(_) | Err(mpsc::RecvTimeoutError::Timeout) => {
                self.disabled = true;
                Err("source open/read exceeded two-second deadline; subsequent source reads disabled".into())
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                self.disabled = true;
                Err("source reader stopped; subsequent source reads disabled".into())
            }
        }
    }
}

static SOURCE_READER: OnceLock<Result<Mutex<SourceReader>, String>> = OnceLock::new();

fn file_bytes(root: &Path, relative: &str) -> Result<SourceBytes, String> {
    file_bytes_observed(root, relative).map(|(content, sha, time, _)| (content, sha, time))
}

fn file_bytes_observed(root: &Path, relative: &str) -> Result<(String, String, u128, u32), String> {
    let deadline = Instant::now() + MAX_SOURCE_READ_TIME;
    let reader = SOURCE_READER.get_or_init(|| SourceReader::new().map(Mutex::new))
        .as_ref().map_err(Clone::clone)?;
    let mut reader = loop {
        match reader.try_lock() {
            Ok(reader) => break reader,
            Err(std::sync::TryLockError::Poisoned(_)) => {
                return Err("source reader lock poisoned".into());
            }
            Err(std::sync::TryLockError::WouldBlock) => {
                if Instant::now() >= deadline {
                    return Err("source reader busy for two seconds; no partial source read".into());
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    };
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err("source reader wait exceeded two-second deadline; no partial source read".into());
    }
    let (bytes, sha, time, mode) = reader.read_request(root, relative, MAX_SOURCE_BYTES, remaining, None)?;
    let content = String::from_utf8(bytes).map_err(|_| "non-UTF-8 source")?;
    Ok((content, sha, time, mode))
}

#[cfg(target_os = "linux")]
fn file_digest(root: &Path, relative: &str, max_bytes: u64) -> Result<(String, u64), String> {
    let deadline = Instant::now() + MAX_SOURCE_READ_TIME;
    let reader = SOURCE_READER.get_or_init(|| SourceReader::new().map(Mutex::new))
        .as_ref().map_err(Clone::clone)?;
    let mut reader = loop {
        match reader.try_lock() {
            Ok(reader) => break reader,
            Err(std::sync::TryLockError::Poisoned(_)) => return Err("source reader lock poisoned".into()),
            Err(std::sync::TryLockError::WouldBlock) => {
                if Instant::now() >= deadline { return Err("source reader busy for two seconds".into()); }
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    };
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() { return Err("source reader wait exceeded two-second deadline".into()); }
    let (bytes, digest, _, _) = reader.read_request(root, relative, max_bytes, remaining, None)?;
    Ok((digest, bytes.len() as u64))
}

fn open_source_file(directory: File, parts: &[CString]) -> Result<File, String> {
    #[cfg(target_os = "linux")]
    if let Some(file) = linux_source_open(&directory, parts)? { return Ok(file); }
    walk_source_file(directory, parts)
}

// Linux can resolve the entire validated relative path in one syscall while
// refusing symlinks in every component. Unsupported/filtered syscalls retain
// the descriptor walk; source deadlines, byte caps and rereads are unchanged.
#[cfg(target_os = "linux")]
fn linux_source_open(directory: &File, parts: &[CString]) -> Result<Option<File>, String> {
    let mut path = Vec::new();
    for part in parts {
        if !path.is_empty() { path.push(b'/'); }
        path.extend_from_slice(part.as_bytes());
    }
    let path = CString::new(path).map_err(|_| "NUL in Git file path")?;
    linux_open_without_links(directory.as_raw_fd(), &path, libc::O_NOFOLLOW | libc::O_NONBLOCK, true)
        .map_err(|error| format!("file open: {error}"))
}

/// `Ok(None)` means this kernel or its filter lacks the call, not a refusal.
#[cfg(target_os = "linux")]
fn linux_open_without_links(directory: i32, path: &std::ffi::CStr, flags: i32,
    beneath: bool) -> std::io::Result<Option<File>> {
    #[repr(C)]
    struct OpenHow { flags: u64, mode: u64, resolve: u64 }
    const RESOLVE_NO_SYMLINKS: u64 = 0x04;
    const RESOLVE_BENEATH: u64 = 0x08;
    let how = OpenHow {
        flags: (libc::O_RDONLY | libc::O_CLOEXEC | flags) as u64,
        mode: 0,
        resolve: RESOLVE_NO_SYMLINKS | if beneath { RESOLVE_BENEATH } else { 0 },
    };
    let fd = unsafe { libc::syscall(libc::SYS_openat2, directory, path.as_ptr(),
        &how as *const OpenHow, std::mem::size_of::<OpenHow>()) };
    if fd >= 0 { return Ok(Some(unsafe { File::from_raw_fd(fd as i32) })); }
    let error = std::io::Error::last_os_error();
    // The bounded relative path may reach PATH_MAX without its terminating
    // NUL. Resolving each validated component still supports that path.
    if matches!(error.raw_os_error(), Some(libc::ENOSYS | libc::EINVAL | libc::EPERM | libc::ENAMETOOLONG)) {
        return Ok(None);
    }
    Err(error)
}

/// Open a worktree root that was resolved before. A link found in it now was
/// put there since, by whoever can write a directory above a nested worktree.
fn open_worktree(root: &Path) -> std::io::Result<File> {
    #[cfg(target_os = "linux")]
    {
        let path = CString::new(root.as_os_str().as_bytes())?;
        if let Some(file) = linux_open_without_links(libc::AT_FDCWD, &path, libc::O_DIRECTORY, false)? {
            return Ok(file);
        }
    }
    open_worktree_by_name(root)
}

/// For systems without `openat2`. On Linux, where sessions can own a checkout,
/// this still refuses a link that is in place; it cannot rule out one that
/// comes and goes during the open.
fn open_worktree_by_name(root: &Path) -> std::io::Result<File> {
    let directory = fs::OpenOptions::new().read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC).open(root)?;
    if cfg!(target_os = "linux") && fs::canonicalize(root)? != root {
        return Err(std::io::Error::other("a link replaced a directory above the worktree"));
    }
    Ok(directory)
}

fn walk_source_file(mut directory: File, parts: &[CString]) -> Result<File, String> {
    for (index, part) in parts.iter().enumerate() {
        let last = index + 1 == parts.len();
        let flags = libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW
            | if last { libc::O_NONBLOCK } else { libc::O_DIRECTORY };
        let fd = unsafe { libc::openat(directory.as_raw_fd(), part.as_ptr(), flags) };
        if fd < 0 { return Err(format!("file open: {}", std::io::Error::last_os_error())); }
        let opened = unsafe { File::from_raw_fd(fd) };
        if last { return Ok(opened); }
        directory = opened;
    }
    Err("empty Git file path".into())
}

fn read_file_bytes(root: &Path, relative: &str, max_bytes: u64) -> Result<RawBytes, String> {
    // Anchor each component to an opened worktree descriptor. A repository
    // writer may replace a symlink between path validation and File::open;
    // canonicalize + symlink_metadata followed by a pathname open leaks the
    // target's bytes in that race.
    let expected_root = fs::metadata(root).map_err(|e| format!("worktree metadata: {e}"))?;
    let directory = open_worktree(root).map_err(|e| format!("worktree open: {e}"))?;
    let opened_root = directory.metadata().map_err(|e| format!("worktree descriptor: {e}"))?;
    if (expected_root.dev(), expected_root.ino()) != (opened_root.dev(), opened_root.ino()) {
        return Err("worktree changed during open".into());
    }
    let parts = Path::new(relative).components().map(|part| match part {
        std::path::Component::Normal(name) => CString::new(name.as_bytes())
            .map_err(|_| "NUL in Git file path".to_owned()),
        _ => Err("unsafe Git file path".to_owned()),
    }).collect::<Result<Vec<_>, _>>()?;
    if parts.is_empty() { return Err("empty Git file path".into()); }
    let mut file = open_source_file(directory, &parts)?;
    let metadata = file.metadata().map_err(|e| format!("file metadata: {e}"))?;
    if !metadata.is_file() { return Err("not a regular file (symlinks are skipped)".into()); }
    if metadata.len() > max_bytes { return Err("file exceeds read limit".into()); }
    let mut bytes = Vec::new();
    file.by_ref().take(max_bytes + 1).read_to_end(&mut bytes).map_err(|e| format!("file read: {e}"))?;
    let after = file.metadata().map_err(|e| format!("file metadata after read: {e}"))?;
    if bytes.len() as u64 > max_bytes || metadata.len() != after.len()
        || metadata.modified().ok() != after.modified().ok() || metadata.mode() != after.mode()
        || metadata.dev() != after.dev() || metadata.ino() != after.ino() {
        return Err("file changed during read or exceeded read limit".into());
    }
    let sha = format!("{:x}", Sha256::digest(&bytes));
    let read_unix_ms = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis();
    Ok((bytes, sha, read_unix_ms, metadata.mode() & 0o7777))
}

/// Recheck one recorded Rust or Python source without following symlinks in any path
/// component. This uses the same 1 MiB, descriptor-anchored read as queries.
/// `root` must be the resolved path that `worktree_root` returns.
pub fn source_sha256(root: &Path, relative: &str) -> Result<String, String> {
    file_bytes(root, relative).map(|(_, sha, _)| sha)
}

fn scan_digest<'a>(domain: &[u8], entries: impl IntoIterator<Item = (&'a str, &'a str)>) -> String {
    let mut hasher = Sha256::new();
    hasher.update(domain);
    for (path, digest) in entries {
        hasher.update((path.len() as u64).to_be_bytes());
        hasher.update(path.as_bytes());
        hasher.update(digest.as_bytes());
    }
    format!("{:x}", hasher.finalize())
}

/// Re-enumerate and hash all nonignored Git-listed Rust inputs. Any
/// uncheckable file or scan-budget breach fails closed. Callers compare this
/// with an answer's scan-input digest to detect edits, additions, and removals.
pub fn current_scan_input_sha256(root: &Path) -> Result<(String, usize), String> {
    current_scan_input_sha256_with_pre_rehash(root, |_| {})
}

fn current_scan_input_sha256_with_pre_rehash(root: &Path,
    before_rehash: impl FnOnce(&Path)) -> Result<(String, usize), String> {
    let root = worktree_root(root)?;
    let started = Instant::now();
    let paths = listed_files(&root)?;
    let mut entries = Vec::new();
    let mut total = 0u64;
    for path in paths.iter().filter(|path| source_language(path) == Some("rust")) {
        if started.elapsed() >= MAX_FINAL_REHASH_TIME {
            return Err("Rust source scan exceeded ten-second limit; no partial verification".into());
        }
        let (content, sha, _) = file_bytes(&root, path)?;
        total = total.saturating_add(content.len() as u64);
        if total > MAX_TOTAL_SOURCE_BYTES {
            return Err("Rust source scan exceeded 64 MiB; no partial verification".into());
        }
        entries.push((path.as_str(), sha));
    }
    if started.elapsed() >= MAX_FINAL_REHASH_TIME {
        return Err("Rust source scan exceeded ten-second limit; no partial verification".into());
    }
    // A stable path listing alone cannot detect an early source edit while
    // later files are being read. Recheck every observed byte digest before
    // returning a read-time inventory; this still is not an atomic snapshot.
    before_rehash(&root);
    verify_parsed_source_hashes(&root, "Rust", started, entries.iter()
        .map(|(path, sha)| (*path, sha.as_str())))?;
    require_stable_listing(&root, &paths)?;
    let count = entries.len();
    Ok((scan_digest(b"doxa-rust-scan-input-v1\0", entries.iter().map(|(path, sha)| (*path, sha.as_str()))), count))
}

/// Re-enumerate and rehash every nonignored Git-listed Python input. Any
/// unreadable input, changed listing, or scan-budget breach fails closed.
pub fn current_python_scan_input_sha256(root: &Path) -> Result<(String, usize), String> {
    current_python_scan_input_sha256_with_pre_rehash(root, |_| {})
}

fn current_python_scan_input_sha256_with_pre_rehash(root: &Path,
    before_rehash: impl FnOnce(&Path)) -> Result<(String, usize), String> {
    let root = worktree_root(root)?;
    let started = Instant::now();
    let paths = listed_files(&root)?;
    let mut entries = Vec::new();
    let mut total = 0u64;
    for path in paths.iter().filter(|path| source_language(path) == Some("python")) {
        if started.elapsed() >= MAX_PYTHON_SCAN_TIME {
            return Err("Python source scan exceeded ten-second limit; no partial verification".into());
        }
        let (content, sha, _) = file_bytes(&root, path)?;
        total = total.saturating_add(content.len() as u64);
        if total > MAX_TOTAL_SOURCE_BYTES {
            return Err("Python source scan exceeded 64 MiB; no partial verification".into());
        }
        entries.push((path.as_str(), sha));
    }
    if started.elapsed() >= MAX_PYTHON_SCAN_TIME {
        return Err("Python source scan exceeded ten-second limit; no partial verification".into());
    }
    before_rehash(&root);
    verify_parsed_source_hashes(&root, "Python", started, entries.iter()
        .map(|(path, sha)| (*path, sha.as_str())))?;
    require_stable_listing(&root, &paths)?;
    let count = entries.len();
    Ok((scan_digest(b"doxa-python-scan-input-v1\0", entries.iter().map(|(path, sha)| (*path, sha.as_str()))), count))
}

#[derive(Clone)]
struct ModuleDecl {
    name: String,
    line: usize,
    column: usize,
    inline: bool,
    attributes: ModuleAttributes,
}

#[derive(Clone)]
enum ModuleAttributes {
    Plain,
    Conditional,
    LiteralPath(PathBuf),
    ConditionalLiteralPath(PathBuf),
    Unresolved,
}

fn literal_module_path(value: &str) -> Option<PathBuf> {
    let path = Path::new(value);
    if value.is_empty() || value.len() > MAX_PATH_BYTES || value.chars().any(char::is_control)
        || path.extension().and_then(|extension| extension.to_str()) != Some("rs") {
        return None;
    }
    let components = path.components().collect::<Vec<_>>();
    if components.is_empty() || !components.iter().all(|part| matches!(part, std::path::Component::Normal(_))) {
        return None;
    }
    Some(components.iter().map(|part| part.as_os_str()).collect())
}

fn module_attributes(attrs: &[syn::Attribute]) -> ModuleAttributes {
    let mut conditional = false;
    let mut path = None;
    for attr in attrs {
        if attr.path().is_ident("cfg") && matches!(&attr.meta, syn::Meta::List(_)) {
            conditional = true;
        } else if attr.path().is_ident("path") {
            let syn::Meta::NameValue(meta) = &attr.meta else { return ModuleAttributes::Unresolved; };
            let syn::Expr::Lit(expr) = &meta.value else { return ModuleAttributes::Unresolved; };
            let syn::Lit::Str(value) = &expr.lit else { return ModuleAttributes::Unresolved; };
            let Some(value) = literal_module_path(&value.value()) else { return ModuleAttributes::Unresolved; };
            if path.replace(value).is_some() { return ModuleAttributes::Unresolved; }
        } else {
            // cfg_attr can insert or replace a path; arbitrary attributes may
            // be macros. Do not infer a target from either.
            return ModuleAttributes::Unresolved;
        }
    }
    match (conditional, path) {
        (false, None) => ModuleAttributes::Plain,
        (true, None) => ModuleAttributes::Conditional,
        (false, Some(path)) => ModuleAttributes::LiteralPath(path),
        (true, Some(path)) => ModuleAttributes::ConditionalLiteralPath(path),
    }
}

struct Parsed {
    symbols: Vec<Row>, imports: Vec<Row>, calls: Vec<CallEdge>,
    modules: Vec<ModuleDecl>, nested_modules: usize,
    macro_items: usize, unsupported_syntax: usize,
}

fn nested_module_count(items: &[syn::Item]) -> usize {
    items.iter().map(|item| match item {
        syn::Item::Mod(module) => 1 + module.content.as_ref()
            .map(|(_, children)| nested_module_count(children)).unwrap_or(0),
        _ => 0,
    }).sum()
}

struct CallCollector<'a> {
    file: &'a str,
    caller: &'a str,
    sha: &'a str,
    read_unix_ms: u128,
    calls: &'a mut Vec<CallEdge>,
}
impl CallCollector<'_> {
    fn push(&mut self, line: usize, column: usize, target: String, form: &'static str,
        reason: &'static str) {
        self.calls.push(CallEdge {
            file: self.file.into(), line, column, caller: self.caller.into(), target,
            form, binding: "unresolved", reason, candidates: Vec::new(),
            omitted_candidates: 0, sha256: self.sha.into(), read_unix_ms: self.read_unix_ms,
        });
    }
}
impl<'ast> Visit<'ast> for CallCollector<'_> {
    fn visit_expr_call(&mut self, node: &'ast syn::ExprCall) {
        if let syn::Expr::Path(path) = node.func.as_ref() {
            let target = path.path.segments.iter().map(|part| part.ident.to_string())
                .collect::<Vec<_>>().join("::");
            let target = if path.path.leading_colon.is_some() { format!("::{target}") } else { target };
            let at = node.func.span().start();
            self.push(at.line, at.column, target, "function_path",
                if path.qself.is_some() { "qualified_self_type_unknown" } else { "pending_name_match" });
        }
        visit::visit_expr_call(self, node);
    }

    fn visit_expr_method_call(&mut self, node: &'ast syn::ExprMethodCall) {
        let at = node.method.span().start();
        self.push(at.line, at.column, node.method.to_string(), "method_receiver",
            "receiver_type_unknown");
        visit::visit_expr_method_call(self, node);
    }

    // A nested item has its own lexical caller. It is outside this slice's
    // definition inventory, so do not attribute its calls to the outer item.
    fn visit_item(&mut self, _: &'ast syn::Item) {}
}

fn collect_calls(block: &syn::Block, caller: &str, file: &str, sha: &str,
    read_unix_ms: u128, parsed: &mut Parsed) {
    CallCollector { file, caller, sha, read_unix_ms, calls: &mut parsed.calls }.visit_block(block);
}
fn row(kind: &'static str, file: &str, line: usize, name: String, qualified: String,
    alias: Option<String>, glob: bool, sha: &str, read_unix_ms: u128) -> Row {
    Row { kind, file: file.into(), line, name, qualified, alias, glob, sha256: sha.into(), read_unix_ms }
}
fn qualified(scope: &str, name: &str) -> String {
    if scope.is_empty() { name.into() }
    else if scope == "::" { format!("::{name}") }
    else { format!("{scope}::{name}") }
}
fn rust_type(ty: &syn::Type) -> Option<String> {
    let syn::Type::Path(path) = ty else { return None; };
    if path.qself.is_some() || path.path.segments.iter().any(|segment| !matches!(segment.arguments, syn::PathArguments::None)) { return None; }
    Some(path.path.segments.iter().map(|segment| segment.ident.to_string()).collect::<Vec<_>>().join("::"))
}
fn flatten_use(tree: &syn::UseTree, prefix: &str, file: &str, scope: &str, line: usize,
    sha: &str, read_unix_ms: u128, rows: &mut Vec<Row>) {
    match tree {
        syn::UseTree::Path(path) => flatten_use(&path.tree, &qualified(prefix, &path.ident.to_string()), file, scope, line, sha, read_unix_ms, rows),
        syn::UseTree::Name(name) => {
            let path = qualified(prefix, &name.ident.to_string());
            rows.push(row("import", file, line, path.clone(), qualified(scope, &path), None, false, sha, read_unix_ms));
        }
        syn::UseTree::Rename(rename) => {
            let path = qualified(prefix, &rename.ident.to_string());
            rows.push(row("import", file, line, path.clone(), qualified(scope, &path), Some(rename.rename.to_string()), false, sha, read_unix_ms));
        }
        syn::UseTree::Glob(_) => {
            let path = qualified(prefix, "*");
            rows.push(row("import", file, line, path.clone(), qualified(scope, &path), None, true, sha, read_unix_ms));
        }
        syn::UseTree::Group(group) => for item in &group.items { flatten_use(item, prefix, file, scope, line, sha, read_unix_ms, rows); },
    }
}
fn add_symbol(parsed: &mut Parsed, kind: &'static str, ident: &syn::Ident, scope: &str,
    file: &str, sha: &str, read_unix_ms: u128) {
    let name = ident.to_string();
    parsed.symbols.push(row(kind, file, ident.span().start().line, name.clone(), qualified(scope, &name), None, false, sha, read_unix_ms));
}
fn walk_items(items: &[syn::Item], scope: &str, file: &str, sha: &str, read_unix_ms: u128,
    collect: bool, parsed: &mut Parsed) {
    for item in items {
        match item {
            syn::Item::Fn(value) => {
                add_symbol(parsed, "function", &value.sig.ident, scope, file, sha, read_unix_ms);
                if collect { collect_calls(&value.block, &qualified(scope, &value.sig.ident.to_string()), file, sha, read_unix_ms, parsed); }
            }
            syn::Item::Struct(value) => add_symbol(parsed, "struct", &value.ident, scope, file, sha, read_unix_ms),
            syn::Item::Enum(value) => add_symbol(parsed, "enum", &value.ident, scope, file, sha, read_unix_ms),
            syn::Item::Union(value) => add_symbol(parsed, "union", &value.ident, scope, file, sha, read_unix_ms),
            syn::Item::Type(value) => add_symbol(parsed, "type", &value.ident, scope, file, sha, read_unix_ms),
            syn::Item::Const(value) => add_symbol(parsed, "const", &value.ident, scope, file, sha, read_unix_ms),
            syn::Item::Static(value) => add_symbol(parsed, "static", &value.ident, scope, file, sha, read_unix_ms),
            syn::Item::Trait(value) => {
                add_symbol(parsed, "trait", &value.ident, scope, file, sha, read_unix_ms);
                let owner = qualified(scope, &value.ident.to_string());
                for child in &value.items {
                    if let syn::TraitItem::Fn(method) = child {
                        add_symbol(parsed, "trait_method", &method.sig.ident, &owner, file, sha, read_unix_ms);
                        if collect {
                            if let Some(body) = &method.default {
                                collect_calls(body, &qualified(&owner, &method.sig.ident.to_string()), file, sha, read_unix_ms, parsed);
                            }
                        }
                    }
                }
            }
            syn::Item::Mod(value) => {
                add_symbol(parsed, if value.content.is_some() { "inline_module" } else { "module_decl" }, &value.ident, scope, file, sha, read_unix_ms);
                if let Some((_, nested)) = &value.content {
                    let next = qualified(scope, &value.ident.to_string());
                    walk_items(nested, &next, file, sha, read_unix_ms, collect, parsed);
                }
            }
            syn::Item::Impl(value) => {
                if let Some(target) = rust_type(&value.self_ty) {
                    let owner = if let Some((_, path, _)) = &value.trait_ {
                        format!("impl[{} for {}]", path.segments.iter().map(|part| part.ident.to_string()).collect::<Vec<_>>().join("::"), target)
                    } else { format!("impl[{target}]") };
                    let owner = qualified(scope, &owner);
                    for child in &value.items {
                        if let syn::ImplItem::Fn(method) = child {
                            add_symbol(parsed, "method", &method.sig.ident, &owner, file, sha, read_unix_ms);
                            if collect { collect_calls(&method.block, &qualified(&owner, &method.sig.ident.to_string()), file, sha, read_unix_ms, parsed); }
                        }
                    }
                } else { parsed.unsupported_syntax += 1; }
            }
            syn::Item::Use(value) => {
                let prefix = if value.leading_colon.is_some() { "::" } else { "" };
                flatten_use(&value.tree, prefix, file, scope, value.use_token.span.start().line, sha, read_unix_ms, &mut parsed.imports);
            }
            syn::Item::ExternCrate(value) => {
                let path = value.ident.to_string();
                parsed.imports.push(row("extern_crate", file, value.ident.span().start().line, path.clone(), qualified(scope, &path), value.rename.as_ref().map(|(_, alias)| alias.to_string()), false, sha, read_unix_ms));
            }
            syn::Item::Macro(_) => parsed.macro_items += 1,
            _ => parsed.unsupported_syntax += 1,
        }
    }
}
fn parse_rust(content: &str, file: &str, sha: &str, read_unix_ms: u128,
    collect: bool) -> Result<Parsed, String> {
    rust_bounds::preflight(content)?;
    let syntax = syn::parse_file(content).map_err(|e| format!("Rust parse error: {e}"))?;
    let mut parsed = Parsed { symbols: Vec::new(), imports: Vec::new(), calls: Vec::new(),
        modules: Vec::new(), nested_modules: 0, macro_items: 0, unsupported_syntax: 0 };
    for item in &syntax.items {
        if let syn::Item::Mod(module) = item {
            let at = module.ident.span().start();
            parsed.modules.push(ModuleDecl {
                name: module.ident.to_string(), line: at.line, column: at.column,
                inline: module.content.is_some(), attributes: module_attributes(&module.attrs),
            });
            if let Some((_, children)) = &module.content {
                parsed.nested_modules += nested_module_count(children);
            }
        }
    }
    walk_items(&syntax.items, "", file, sha, read_unix_ms, collect, &mut parsed);
    parsed.calls.sort_by_key(|edge| (edge.line, edge.column));
    Ok(parsed)
}

fn python_text(node: tree_sitter::Node<'_>, source: &str) -> Result<String, String> {
    node.utf8_text(source.as_bytes())
        .map(|text| text.chars().filter(|ch| !ch.is_whitespace()).collect())
        .map_err(|_| "Python syntax node is outside source bytes".into())
}

fn python_import_name(node: tree_sitter::Node<'_>, source: &str)
    -> Result<(String, Option<String>), String> {
    if node.kind() == "aliased_import" {
        let name = node.child_by_field_name("name").ok_or("Python import lacks a name")?;
        let alias = node.child_by_field_name("alias").ok_or("Python import lacks an alias")?;
        Ok((python_text(name, source)?, Some(python_text(alias, source)?)))
    } else {
        Ok((python_text(node, source)?, None))
    }
}

fn python_imports(node: tree_sitter::Node<'_>, source: &str, file: &str, sha: &str,
    read_unix_ms: u128, rows: &mut Vec<Row>, modules: &mut Vec<ModuleEdge>,
    module_sites: &mut usize, collect_modules: bool) -> Result<(), String> {
    let module = if node.kind() == "import_from_statement" {
        Some(node.child_by_field_name("module_name")
            .ok_or("Python from-import lacks a module")?)
    } else { None };
    let prefix = if node.kind() == "future_import_statement" {
        "__future__".to_owned()
    } else if let Some(module) = module {
        python_text(module, source)?
    } else { String::new() };
    let mut cursor = node.walk();
    if collect_modules && node.kind() != "import_statement" {
        python_module_edge(node, file, &prefix, sha, read_unix_ms, modules, module_sites,
            "python_from_import_declaration")?;
    }
    for child in node.named_children(&mut cursor) {
        if module.is_some_and(|module| module.id() == child.id()) { continue; }
        if !matches!(child.kind(), "dotted_name" | "aliased_import" | "wildcard_import") {
            return Err(format!("unsupported Python import syntax: {}", child.kind()));
        }
        let glob = child.kind() == "wildcard_import";
        let (name, alias) = python_import_name(child, source)?;
        if collect_modules && node.kind() == "import_statement" {
            python_module_edge(child, file, &name, sha, read_unix_ms, modules, module_sites,
                "python_import_declaration")?;
        }
        let full = if prefix.is_empty() { name }
            else if prefix.ends_with('.') { format!("{prefix}{name}") }
            else { format!("{prefix}.{name}") };
        rows.push(row(if glob { "python_import_glob" } else { "python_import" }, file,
            child.start_position().row + 1, full.clone(), full, alias, glob, sha, read_unix_ms));
    }
    Ok(())
}

fn python_module_edge(node: tree_sitter::Node<'_>, file: &str, module: &str, sha: &str,
    read_unix_ms: u128, modules: &mut Vec<ModuleEdge>, module_sites: &mut usize,
    reason: &'static str)
    -> Result<(), String> {
    *module_sites += 1;
    if *module_sites > MAX_PYTHON_MODULE_IMPORTS {
        return Err("file contains more than 10,000 Python module declarations; no partial answer".into());
    }
    if modules.len() >= MAX_ROWS { return Ok(()); }
    modules.push(ModuleEdge {
        source: file.into(), line: node.start_position().row + 1,
        column: node.start_position().column + 1, module: module.into(),
        target: None, conditional_candidate: None, structural_candidate: None,
        resolution: "unknown", reason,
        source_sha256: sha.into(), source_read_unix_ms: read_unix_ms,
        target_sha256: None, target_read_unix_ms: None,
        conditional_candidate_sha256: None, conditional_candidate_read_unix_ms: None,
        structural_candidate_sha256: None, structural_candidate_read_unix_ms: None,
    });
    Ok(())
}

struct PythonParsed {
    symbols: Vec<Row>,
    imports: Vec<Row>,
    calls: Vec<CallEdge>,
    call_sites: usize,
    modules: Vec<ModuleEdge>,
    module_sites: usize,
}

fn parse_python(content: &str, file: &str, sha: &str, read_unix_ms: u128, budget: Duration,
    collect_calls: bool, collect_modules: bool)
    -> Result<PythonParsed, String> {
    if budget.is_zero() { return Err("Python parse deadline exceeded".into()); }
    let mut parser = tree_sitter::Parser::new();
    parser.set_language(&tree_sitter_python::LANGUAGE.into())
        .map_err(|e| format!("Python parser setup: {e}"))?;
    let started = Instant::now();
    let mut read = |offset, _: tree_sitter::Point| content.as_bytes().get(offset..).unwrap_or_default();
    let mut out_of_time = |_: &tree_sitter::ParseState| started.elapsed() >= budget.min(MAX_PYTHON_PARSE_TIME);
    let tree = parser.parse_with_options(&mut read, None,
        Some(tree_sitter::ParseOptions::new().progress_callback(&mut out_of_time)))
        .ok_or("Python parse deadline exceeded")?;
    if tree.root_node().has_error() {
        return Err("Python syntax error".into());
    }
    let mut symbols = Vec::new();
    let mut imports = Vec::new();
    let mut calls = Vec::new();
    let mut call_sites = 0usize;
    let mut retained_call_text_bytes = 0usize;
    let mut modules = Vec::new();
    let mut module_sites = 0usize;
    let mut stack = vec![(tree.root_node(), String::new(), false, 0usize)];
    let mut visited = 0usize;
    while let Some((node, scope, in_class, depth)) = stack.pop() {
        visited += 1;
        if visited % 256 == 0 && started.elapsed() >= budget {
            return Err("Python parse deadline exceeded".into());
        }
        if visited > MAX_PYTHON_NODES {
            return Err("Python syntax tree exceeds 200,000 nodes".into());
        }
        let mut child_scope = scope.clone();
        let mut child_in_class = in_class;
        let mut child_depth = depth;
        match node.kind() {
            "class_definition" | "function_definition" => {
                if depth >= MAX_PYTHON_SCOPE_DEPTH {
                    return Err("Python definition nesting exceeds 128 levels".into());
                }
                let name_node = node.child_by_field_name("name")
                    .ok_or("Python definition lacks a name")?;
                let name = python_text(name_node, content)?;
                let qualified = if scope.is_empty() { name.clone() }
                    else { format!("{scope}.{name}") };
                let is_class = node.kind() == "class_definition";
                symbols.push(row(if is_class { "class" } else if in_class { "method" } else { "function" },
                    file, name_node.start_position().row + 1, name, qualified.clone(),
                    None, false, sha, read_unix_ms));
                child_scope = qualified;
                child_in_class = is_class;
                child_depth += 1;
            }
            "import_statement" | "import_from_statement" | "future_import_statement" => {
                python_imports(node, content, file, sha, read_unix_ms, &mut imports,
                    &mut modules, &mut module_sites, collect_modules)?;
            }
            "call" if collect_calls => {
                call_sites += 1;
                if call_sites > MAX_CALL_SITES {
                    return Err("file contains more than 10,000 call sites; no partial answer".into());
                }
                if calls.len() < MAX_ROWS {
                    let function = node.child_by_field_name("function")
                        .ok_or("Python call lacks a function expression")?;
                    let target_bytes = function.byte_range().len();
                    if target_bytes > MAX_PYTHON_CALL_TARGET_BYTES {
                        return Err("Python call target expression exceeds 4 KiB; no partial answer".into());
                    }
                    retained_call_text_bytes += target_bytes;
                    if retained_call_text_bytes > MAX_PYTHON_RETAINED_CALL_TEXT_BYTES {
                        return Err("Python call target text exceeds 32 KiB; no partial answer".into());
                    }
                    let target = function.utf8_text(content.as_bytes())
                        .map_err(|_| "Python call target is outside source bytes")?.to_owned();
                    calls.push(CallEdge {
                        file: file.into(), line: node.start_position().row + 1,
                        column: node.start_position().column + 1,
                        caller: if scope.is_empty() { "<module>".into() } else { scope.clone() },
                        target,
                        form: match function.kind() {
                            "identifier" => "python_name", "attribute" => "python_attribute",
                            _ => "python_expression",
                        },
                        binding: "unresolved", reason: "python_binding_unknown",
                        candidates: Vec::new(), omitted_candidates: 0,
                        sha256: sha.into(), read_unix_ms,
                    });
                }
            }
            _ => {}
        }
        let mut cursor = node.walk();
        let children = node.named_children(&mut cursor).collect::<Vec<_>>();
        let body = if matches!(node.kind(), "class_definition" | "function_definition") {
            node.child_by_field_name("body")
        } else { None };
        for child in children.into_iter().rev() {
            if body.is_some_and(|body| body.id() == child.id()) {
                stack.push((child, child_scope.clone(), child_in_class, child_depth));
            } else {
                stack.push((child, scope.clone(), in_class, depth));
            }
        }
    }
    calls.sort_by_key(|edge| (edge.line, edge.column));
    modules.sort_by_key(|edge| (edge.line, edge.column));
    Ok(PythonParsed { symbols, imports, calls, call_sites, modules, module_sites })
}

enum SourceFact {
    Parsed { sha256: String, read_unix_ms: u128 },
    Skipped,
    Unparseable,
}

fn module_base(source: &str) -> PathBuf {
    let path = Path::new(source);
    let parent = path.parent().unwrap_or_else(|| Path::new(""));
    let name = path.file_name().and_then(|name| name.to_str()).unwrap_or_default();
    let cargo_root = parent.ends_with("src/bin")
        || ["tests", "examples", "benches"].iter().any(|segment| parent.ends_with(segment));
    if matches!(name, "lib.rs" | "main.rs" | "mod.rs" | "build.rs") || cargo_root {
        parent.to_path_buf()
    } else {
        parent.join(path.file_stem().unwrap_or_default())
    }
}

fn possible_unlisted_candidate(root: &Path, relative: &str) -> bool {
    // Only test for presence. Never read ignored files or follow a candidate's
    // symlinked parent: an unsafe/indeterminate path blocks a positive edge.
    let Ok(mut directory) = open_worktree(root) else { return true; };
    let parts = Path::new(relative).components().map(|part| match part {
        std::path::Component::Normal(name) => CString::new(name.as_bytes()).ok(),
        _ => None,
    }).collect::<Option<Vec<_>>>();
    let Some(parts) = parts else { return true; };
    let Some((last, parents)) = parts.split_last() else { return true; };
    for part in parents {
        let fd = unsafe { libc::openat(directory.as_raw_fd(), part.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC) };
        if fd < 0 {
            return std::io::Error::last_os_error().raw_os_error() != Some(libc::ENOENT);
        }
        directory = unsafe { File::from_raw_fd(fd) };
    }
    let mut metadata = std::mem::MaybeUninit::<libc::stat>::uninit();
    let status = unsafe { libc::fstatat(directory.as_raw_fd(), last.as_ptr(),
        metadata.as_mut_ptr(), libc::AT_SYMLINK_NOFOLLOW) };
    status == 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::ENOENT)
}

fn module_edges(root: &Path, source: &str, declarations: &[ModuleDecl],
    source_sha: &str, source_read_unix_ms: u128, listed: &BTreeSet<String>,
    facts: &BTreeMap<String, SourceFact>) -> (Vec<ModuleEdge>, usize) {
    let base = module_base(source);
    let source_parent = Path::new(source).parent().unwrap_or_else(|| Path::new(""));
    let mut counts = BTreeMap::<&str, usize>::new();
    for declaration in declarations { *counts.entry(&declaration.name).or_default() += 1; }
    let mut edges = Vec::new();
    for declaration in declarations {
        let mut edge = ModuleEdge {
            source: source.into(), line: declaration.line, column: declaration.column,
            module: declaration.name.clone(), target: None, conditional_candidate: None,
            structural_candidate: None,
            resolution: "unknown", reason: "no_listed_candidate",
            source_sha256: source_sha.into(), source_read_unix_ms,
            target_sha256: None, target_read_unix_ms: None,
            conditional_candidate_sha256: None, conditional_candidate_read_unix_ms: None,
            structural_candidate_sha256: None, structural_candidate_read_unix_ms: None,
        };
        if counts[declaration.name.as_str()] > 1 {
            edge.reason = "duplicate_declaration";
        } else if declaration.inline {
            edge.reason = "inline_module_skipped";
        } else if matches!(&declaration.attributes, ModuleAttributes::Unresolved) {
            edge.reason = "module_attribute_unresolved";
        } else {
            let (candidates, conditional, explicit_path) = match &declaration.attributes {
                ModuleAttributes::Plain | ModuleAttributes::Conditional => {
                    let direct = base.join(format!("{}.rs", declaration.name));
                    let directory = base.join(&declaration.name).join("mod.rs");
                    (vec![direct, directory], matches!(&declaration.attributes, ModuleAttributes::Conditional), false)
                }
                ModuleAttributes::LiteralPath(path) | ModuleAttributes::ConditionalLiteralPath(path) => {
                    (vec![source_parent.join(path)],
                        matches!(&declaration.attributes, ModuleAttributes::ConditionalLiteralPath(_)), true)
                }
                ModuleAttributes::Unresolved => unreachable!(),
            };
            let candidates = candidates.into_iter().map(|path| path.to_string_lossy().into_owned())
                .collect::<Vec<_>>();
            let present = candidates.iter().filter(|path| listed.contains(path.as_str()))
                .collect::<Vec<_>>();
            // An ignored or generated-on-disk sibling may change Rust's layout
            // choice, so a single listed candidate is not enough in that case.
            let unlisted_exists = candidates.iter().filter(|path| !listed.contains(path.as_str()))
                .any(|path| possible_unlisted_candidate(root, path));
            if present.len() > 1 {
                edge.reason = "ambiguous_layout";
            } else if unlisted_exists {
                edge.reason = "unlisted_candidate_exists";
            } else if let Some(target) = present.first() {
                match facts.get(target.as_str()) {
                    Some(SourceFact::Parsed { sha256, read_unix_ms }) => {
                        if conditional {
                            edge.conditional_candidate = Some((*target).clone());
                            edge.reason = if explicit_path { "cfg_literal_path_candidate" }
                                else { "cfg_layout_candidate" };
                            edge.conditional_candidate_sha256 = Some(sha256.clone());
                            edge.conditional_candidate_read_unix_ms = Some(*read_unix_ms);
                        } else {
                            edge.target = Some((*target).clone());
                            edge.resolution = "structural_only";
                            edge.reason = if explicit_path { "literal_path_file" }
                                else { "unique_plain_file_layout" };
                            edge.target_sha256 = Some(sha256.clone());
                            edge.target_read_unix_ms = Some(*read_unix_ms);
                        }
                    }
                    Some(SourceFact::Skipped) => edge.reason = "candidate_skipped",
                    Some(SourceFact::Unparseable) => edge.reason = "candidate_unparseable",
                    None => edge.reason = "candidate_not_scanned",
                }
            }
        }
        edges.push(edge);
    }
    let omitted = edges.len().saturating_sub(MAX_ROWS);
    edges.truncate(MAX_ROWS);
    (edges, omitted)
}

fn python_structural_candidates(root: &Path, edges: &mut [ModuleEdge],
    listed: &BTreeSet<String>, facts: &BTreeMap<String, (String, u128)>) {
    for edge in edges {
        // Relative imports need package context, and __future__ is a language
        // feature. Neither is a worktree-root module spelling.
        let module = edge.module.as_str();
        if module.starts_with('.') || module == "__future__" || module.len() > MAX_PATH_BYTES {
            continue;
        }
        let parts = module.split('.').collect::<Vec<_>>();
        if parts.is_empty() || !parts.iter().all(|part| {
            let mut chars = part.bytes();
            chars.next().is_some_and(|first| first.is_ascii_alphabetic() || first == b'_')
                && chars.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        }) { continue; }
        let mut parent = String::new();
        let mut blocked = false;
        for part in &parts[..parts.len() - 1] {
            if !parent.is_empty() { parent.push('/'); }
            parent.push_str(part);
            let package = format!("{parent}/__init__.py");
            let sibling = format!("{parent}.py");
            if listed.contains(&sibling) || possible_unlisted_candidate(root, &sibling) {
                edge.reason = "python_ambiguous_package_layout";
                blocked = true;
                break;
            }
            if !listed.contains(&package) || !facts.contains_key(&package) {
                edge.reason = "python_package_context_unknown";
                blocked = true;
                break;
            }
        }
        if blocked { continue; }
        let stem = parts.join("/");
        let candidates = [format!("{stem}.py"), format!("{stem}/__init__.py")];
        let present = candidates.iter().filter(|path| listed.contains(path.as_str()))
            .collect::<Vec<_>>();
        if present.len() > 1 {
            edge.reason = "python_ambiguous_layout";
            continue;
        }
        if candidates.iter().filter(|path| !listed.contains(path.as_str()))
            .any(|path| possible_unlisted_candidate(root, path)) {
            edge.reason = "python_unlisted_or_uncheckable_candidate";
            continue;
        }
        let Some(path) = present.first() else { continue; };
        let Some((sha, read_unix_ms)) = facts.get(path.as_str()) else {
            edge.reason = "python_candidate_uncheckable";
            continue;
        };
        edge.structural_candidate = Some((*path).clone());
        edge.structural_candidate_sha256 = Some(sha.clone());
        edge.structural_candidate_read_unix_ms = Some(*read_unix_ms);
        edge.reason = "python_unique_worktree_layout_candidate";
    }
}

pub fn query(root: &Path, request: Query) -> Result<Answer, String> {
    query_with_pre_rehash(root, request, |_| {})
}

fn query_with_pre_rehash(root: &Path, request: Query,
    before_rehash: impl FnOnce(&Path)) -> Result<Answer, String> {
    query_with_rehash_hooks(root, request, before_rehash, |_| {})
}

fn query_with_rehash_hooks(root: &Path, request: Query,
    before_rehash: impl FnOnce(&Path), between_rehashes: impl FnOnce(&Path)) -> Result<Answer, String> {
    query_with_index_and_hooks(root, request, None, before_rehash, between_rehashes)
}

fn query_with_index_and_hooks(root: &Path, request: Query,
    mut index: Option<&mut index::SyntaxIndex>,
    before_rehash: impl FnOnce(&Path), between_rehashes: impl FnOnce(&Path)) -> Result<Answer, String> {
    let root = worktree_root(root)?;
    let paths = listed_files(&root)?;
    let scan_started = Instant::now();
    if let Some(index) = index.as_deref_mut() { index.begin(&paths); }
    let (kind, value) = match request {
        Query::File(value) => ("file", value), Query::Symbol(value) => ("symbol", value),
        Query::Imports(value) => ("imports", value), Query::Calls(value) => ("calls", value),
        Query::Modules(value) => ("modules", value),
    };
    if value.is_empty() || value.len() > MAX_PATH_BYTES || value.chars().any(char::is_control) {
        return Err("invalid query value".into());
    }
    if kind != "symbol" && !paths.contains(&value) { return Err("file is not present in the worktree listing".into()); }
    let mut answer = Answer { scope: root.to_string_lossy().into_owned(), query: kind, value: value.clone(),
        observed_unix_ms: SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis(),
        requested_source_sha256: None, requested_source_read_unix_ms: None,
        scan_input_sha256: None, python_scan_input_sha256: None,
        status: "ok".into(), coverage: Coverage::default(), rows: Vec::new(), omitted_rows: 0,
        edges: Vec::new(), omitted_edges: 0,
        module_edges: Vec::new(), omitted_module_edges: 0, skipped_nested_modules: 0,
        note: NOTE, fallback: None };
    answer.coverage.enumerated_files = paths.len();
    let mut total = 0u64;
    let mut python_total = 0u64;
    let mut python_scan_started = None;
    let mut rust_scan_complete = true;
    let mut python_scan_complete = true;
    let mut python_facts = BTreeMap::<String, (String, u128)>::new();
    let mut candidates: BTreeMap<String, Vec<Row>> = BTreeMap::new();
    let mut candidate_count = 0usize;
    let mut source_facts = BTreeMap::<String, SourceFact>::new();
    let mut requested_modules = None;
    let rust_call_query = kind == "calls" && source_language(&value) == Some("rust");
    for path in &paths {
        if scan_started.elapsed() >= MAX_FINAL_REHASH_TIME {
            return Err("code graph parsing exceeded ten-second scan limit; no partial answer".into());
        }
        match source_language(&path) {
            Some("rust") => {
                let (content, sha, read_unix_ms, mode) = match file_bytes_observed(&root, &path) {
                    Ok(result) => result,
                    Err(reason) => { answer.coverage.skipped.add(&path, reason); answer.coverage.rust_skipped_files += 1; source_facts.insert(path.clone(), SourceFact::Skipped); rust_scan_complete = false; if path == &value { answer.status = "skipped".into(); } continue; }
                };
                total = total.saturating_add(content.len() as u64);
                if total > MAX_TOTAL_SOURCE_BYTES { return Err("Rust source scan exceeded 64 MiB; no partial answer".into()); }
                if let Some(index) = index.as_deref_mut() { index.observe(path, &sha, mode); }
                let collect_calls = kind == "calls" && path == &value;
                let cached = if !collect_calls && kind != "modules" {
                    index.as_deref_mut().and_then(|index| index.rust(path, &sha))
                } else { None };
                let tombstone = index.as_deref_mut().and_then(|index| index.error(path, &sha));
                let parsed = match tombstone.map(Err).or_else(|| cached.map(Ok)).unwrap_or_else(||
                    parse_rust(&content, &path, &sha, read_unix_ms, collect_calls)) {
                    Ok(result) => result,
                    Err(reason) => { if let Some(index) = index.as_deref_mut() { index.remember_error(path, &sha, &reason); } answer.coverage.unparseable.add(&path, reason); answer.coverage.rust_unparseable_files += 1; source_facts.insert(path.clone(), SourceFact::Unparseable); rust_scan_complete = false; if path == &value { answer.status = "unparseable".into(); } continue; }
                };
                if let Some(index) = index.as_deref_mut() {
                    index.remember(path, &sha, &parsed.symbols, &parsed.imports,
                        parsed.macro_items, parsed.unsupported_syntax);
                }
                source_facts.insert(path.clone(), SourceFact::Parsed { sha256: sha.clone(), read_unix_ms });
                if path == &value && kind != "symbol" {
                    answer.requested_source_sha256 = Some(sha.clone());
                    answer.requested_source_read_unix_ms = Some(read_unix_ms);
                }
                answer.coverage.parsed_rust_files += 1;
                answer.coverage.macro_items += parsed.macro_items;
                answer.coverage.unsupported_syntax += parsed.unsupported_syntax;
                if kind == "modules" {
                    if path == &value {
                        requested_modules = Some((parsed.modules, parsed.nested_modules, sha, read_unix_ms));
                    }
                    continue;
                }
                if kind == "calls" && rust_call_query {
                    for symbol in parsed.symbols.iter().filter(|row| matches!(row.kind,
                        "function" | "method" | "trait_method")) {
                        candidate_count += 1;
                        if candidate_count > MAX_CANDIDATE_SYMBOLS {
                            return Err("call candidate inventory exceeds 100,000; no partial answer".into());
                        }
                        candidates.entry(symbol.name.clone()).or_default().push(symbol.clone());
                    }
                    if path == &value {
                        if parsed.calls.len() > MAX_CALL_SITES {
                            return Err("file contains more than 10,000 supported call sites; no partial answer".into());
                        }
                        answer.omitted_edges = parsed.calls.len().saturating_sub(MAX_ROWS);
                        answer.edges = parsed.calls.into_iter().take(MAX_ROWS).collect();
                    }
                    continue;
                }
                if kind == "calls" { continue; }
                let relevant = if kind == "symbol" {
                    parsed.symbols.into_iter().filter(|row| row.name == value || row.qualified == value).collect::<Vec<_>>()
                } else if path == &value && kind == "imports" { parsed.imports }
                else if path == &value { parsed.symbols.into_iter().chain(parsed.imports).collect::<Vec<_>>() }
                else { Vec::new() };
                for row in relevant {
                    if answer.rows.len() < MAX_ROWS { answer.rows.push(row); } else { answer.omitted_rows += 1; }
                }
            }
            Some("python") => {
                let started = *python_scan_started.get_or_insert_with(Instant::now);
                let remaining = MAX_PYTHON_SCAN_TIME.saturating_sub(started.elapsed());
                if remaining.is_zero() { return Err("Python source scan exceeded ten-second limit; no partial answer".into()); }
                let (content, sha, read_unix_ms, mode) = match file_bytes_observed(&root, path) {
                    Ok(result) => result,
                    Err(reason) => {
                        answer.coverage.skipped.add(path, reason);
                        answer.coverage.python_skipped_files += 1;
                        python_scan_complete = false;
                        if path == &value { answer.status = "skipped".into(); }
                        continue;
                    }
                };
                python_total = python_total.saturating_add(content.len() as u64);
                if python_total > MAX_TOTAL_SOURCE_BYTES {
                    return Err("Python source scan exceeded 64 MiB; no partial answer".into());
                }
                if let Some(index) = index.as_deref_mut() { index.observe(path, &sha, mode); }
                let collect_calls = path == &value && kind == "calls";
                let collect_modules = path == &value && kind == "modules";
                let cached = if !collect_calls && !collect_modules {
                    index.as_deref_mut().and_then(|index| index.python(path, &sha))
                } else { None };
                let tombstone = index.as_deref_mut().and_then(|index| index.error(path, &sha));
                let parsed = match tombstone.map(Err).or_else(|| cached.map(Ok)).unwrap_or_else(||
                    parse_python(&content, path, &sha, read_unix_ms, remaining,
                        collect_calls, collect_modules)) {
                    Ok(result) => result,
                    Err(reason) => {
                        if started.elapsed() >= MAX_PYTHON_SCAN_TIME {
                            return Err("Python source scan exceeded ten-second limit; no partial answer".into());
                        }
                        if let Some(index) = index.as_deref_mut() { index.remember_error(path, &sha, &reason); }
                        answer.coverage.unparseable.add(path, reason);
                        answer.coverage.python_unparseable_files += 1;
                        python_scan_complete = false;
                        if path == &value { answer.status = "unparseable".into(); }
                        continue;
                    }
                };
                if let Some(index) = index.as_deref_mut() {
                    index.remember(path, &sha, &parsed.symbols, &parsed.imports, 0, 0);
                }
                answer.coverage.parsed_python_files += 1;
                python_facts.insert(path.clone(), (sha.clone(), read_unix_ms));
                if path == &value && kind != "symbol" {
                    answer.requested_source_sha256 = Some(sha);
                    answer.requested_source_read_unix_ms = Some(read_unix_ms);
                }
                if path == &value && kind == "calls" {
                    answer.omitted_edges = parsed.call_sites.saturating_sub(MAX_ROWS);
                    answer.edges = parsed.calls;
                    continue;
                }
                if path == &value && kind == "modules" {
                    answer.omitted_module_edges = parsed.module_sites.saturating_sub(MAX_ROWS);
                    answer.module_edges = parsed.modules;
                    continue;
                }
                let relevant = if kind == "symbol" {
                    parsed.symbols.into_iter().filter(|row| row.name == value || row.qualified == value)
                        .collect::<Vec<_>>()
                } else if path == &value && kind == "imports" { parsed.imports }
                else if path == &value && kind == "file" {
                    parsed.symbols.into_iter().chain(parsed.imports).collect::<Vec<_>>()
                } else { Vec::new() };
                for row in relevant {
                    if answer.rows.len() < MAX_ROWS { answer.rows.push(row); } else { answer.omitted_rows += 1; }
                }
            }
            Some(language) => {
                *answer.coverage.unsupported_languages.entry(language.into()).or_default() += 1;
                if path == &value { answer.status = format!("unsupported:{language}"); }
            }
            None => { answer.coverage.other_files += 1; if path == &value { answer.status = "unsupported:unknown".into(); } }
        }
    }
    if rust_scan_complete {
        answer.scan_input_sha256 = Some(scan_digest(b"doxa-rust-scan-input-v1\0", source_facts.iter().map(|(path, fact)| {
            let SourceFact::Parsed { sha256, .. } = fact else {
                unreachable!("complete scan has only parsed Rust sources")
            };
            (path.as_str(), sha256.as_str())
        })));
    }
    if python_scan_complete {
        answer.python_scan_input_sha256 = Some(scan_digest(b"doxa-python-scan-input-v1\0",
            python_facts.iter().map(|(path, (sha, _))| (path.as_str(), sha.as_str()))));
    }
    if kind == "modules" && source_language(&value) == Some("python") {
        python_structural_candidates(&root, &mut answer.module_edges, &paths, &python_facts);
    }
    if let Some((declarations, nested, sha, read_unix_ms)) = requested_modules {
        answer.skipped_nested_modules = nested;
        (answer.module_edges, answer.omitted_module_edges) = module_edges(
            &root, &value, &declarations, &sha, read_unix_ms, &paths, &source_facts);
    }
    if kind == "calls" {
        for edge in &mut answer.edges {
            if edge.reason != "pending_name_match" { continue; }
            let name = edge.target.rsplit("::").next().unwrap_or_default();
            let matches = candidates.get(name).map(Vec::as_slice).unwrap_or_default();
            edge.binding = match matches.len() {
                0 => "unresolved", 1 => "candidate_only", _ => "ambiguous",
            };
            edge.reason = match matches.len() {
                0 => "no_observed_name_match", 1 => "one_observed_name_match", _ => "multiple_observed_name_matches",
            };
            edge.omitted_candidates = matches.len().saturating_sub(MAX_EDGE_CANDIDATES);
            edge.candidates = matches.iter().take(MAX_EDGE_CANDIDATES).map(|row| CallCandidate {
                file: row.file.clone(), line: row.line, qualified: row.qualified.clone(),
                sha256: row.sha256.clone(), read_unix_ms: row.read_unix_ms,
            }).collect();
        }
    }
    if answer.rows.is_empty() && answer.edges.is_empty() && answer.module_edges.is_empty() && answer.status == "ok" {
        answer.fallback = Some("Search the live worktree with rg; query syntax excludes generated code and unsupported languages.");
    }
    if serde_json::to_vec(&answer).map_err(|e| e.to_string())?.len() > MAX_REPLY_BYTES {
        return Err("query reply exceeds 64 KiB; narrow the query".into());
    }
    // Check parsed bytes again after every candidate and edge was assembled.
    // The private hook makes a post-parse edit deterministic in tests; normal
    // queries pass a no-op. This still cannot provide an atomic worktree view.
    let final_started = Instant::now();
    before_rehash(&root);
    if let Some(index) = index.as_deref() { index.verify(&root, final_started)?; } else {
    verify_parsed_source_hashes(&root, "Rust", final_started, source_facts.iter().filter_map(|(path, fact)| {
        let SourceFact::Parsed { sha256, .. } = fact else { return None; };
        Some((path.as_str(), sha256.as_str()))
    }))?;
    verify_parsed_source_hashes(&root, "Python", final_started, python_facts.iter()
        .map(|(path, (sha, _))| (path.as_str(), sha.as_str())))?;
    }
    // An early Rust file can change while the later Python pass is reading,
    // and vice versa if a writer is racing the scan. Repeat the full supported
    // source set before returning; the result remains a non-atomic observation.
    between_rehashes(&root);
    if let Some(index) = index.as_deref() { index.verify(&root, final_started)?; } else {
    verify_parsed_source_hashes(&root, "Rust", final_started, source_facts.iter().filter_map(|(path, fact)| {
        let SourceFact::Parsed { sha256, .. } = fact else { return None; };
        Some((path.as_str(), sha256.as_str()))
    }))?;
    verify_parsed_source_hashes(&root, "Python", final_started, python_facts.iter()
        .map(|(path, (sha, _))| (path.as_str(), sha.as_str())))?;
    }
    // Check the complete Git inventory immediately before returning. A file
    // added or removed during parsing or candidate processing must not leave
    // a purportedly complete digest or candidate set in a successful answer.
    require_stable_listing(&root, &paths)?;
    if let Some(index) = index {
        index.finish(&paths, answer.coverage.rust_skipped_files == 0 && answer.coverage.python_skipped_files == 0);
    }
    Ok(answer)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};
    use tempfile::TempDir;

    fn worktree() -> TempDir {
        let root = tempfile::tempdir().unwrap();
        let status = Command::new("git").arg("init").arg("-q").arg(root.path()).status().unwrap();
        assert!(status.success());
        root
    }

    fn fake_git(root: &Path, body: &str) -> PathBuf {
        let script = root.join("fake-git");
        fs::write(&script, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
        script
    }

    fn bounded_output(program: &Path, root: &Path, args: &[&str], max_stdout: usize,
        timeout: Duration) -> Result<Vec<u8>, String> {
        let mut command = Command::new(program);
        command.arg("-C").arg(root).args(args);
        bounded_git_output(command, max_stdout, timeout)
    }

    #[test]
    fn git_inventory_command_bounds_output_and_time_before_accepting_it() {
        let root = tempfile::tempdir().unwrap();
        let good = fake_git(root.path(), "printf 'a.rs\\000b.py\\000'");
        let output = bounded_output(&good, root.path(), &["ls-files"], 10,
            Duration::from_secs(1)).unwrap();
        assert_eq!(output, b"a.rs\0b.py\0");

        let flood = fake_git(root.path(), "exec yes excess");
        let started = Instant::now();
        let error = bounded_output(&flood, root.path(), &["ls-files"], 1024,
            Duration::from_secs(1)).unwrap_err();
        assert!(error.contains("output byte limit"), "{error}");
        assert!(started.elapsed() < Duration::from_secs(2));

        let stderr_flood = fake_git(root.path(), "exec yes excess >&2");
        let error = bounded_output(&stderr_flood, root.path(), &["ls-files"], 1024,
            Duration::from_secs(1)).unwrap_err();
        assert!(error.contains("stderr byte limit"), "{error}");

        // Closing both pipes cannot make a successful verification if the
        // process keeps running without ever completing the enumeration.
        let closed_pipes = fake_git(root.path(), "exec 1>&- 2>&-; exec sleep 30");
        let started = Instant::now();
        let error = bounded_output(&closed_pipes, root.path(), &["ls-files"], 1024,
            Duration::from_millis(150)).unwrap_err();
        assert!(error.contains("deadline"), "{error}");
        assert!(started.elapsed() < Duration::from_secs(2));

        // A child can exit while its descendant keeps the output pipe open.
        // A completed inventory still needs EOF before it can be accepted.
        let inherited_pipe = fake_git(root.path(), "sleep 30 & exit 0");
        let error = bounded_output(&inherited_pipe, root.path(), &["ls-files"], 1024,
            Duration::from_millis(150)).unwrap_err();
        assert!(error.contains("deadline"), "{error}");

        let failed = fake_git(root.path(), "printf 'a.rs\\000'; exit 7");
        let error = bounded_output(&failed, root.path(), &["ls-files"], 1024,
            Duration::from_secs(1)).unwrap_err();
        assert!(error.contains("failed"), "{error}");
    }

    #[test]
    fn failed_git_kills_descendant_after_leader_exits_and_closes_pipes() {
        let root = tempfile::tempdir().unwrap();
        let program = fake_git(root.path(), concat!(
            "sh -c 'printf started > \"$1\"; sleep 0.2; printf leaked > \"$2\"' ",
            "sh \"$2/started\" \"$2/leaked\" >/dev/null 2>&1 &\n",
            "while [ ! -f \"$2/started\" ]; do sleep 0.01; done\n",
            "exit 7"));
        let error = bounded_output(&program, root.path(), &["ls-files"], 1024,
            Duration::from_secs(2)).unwrap_err();
        assert!(error.contains("failed"), "{error}");
        assert!(root.path().join("started").exists());
        std::thread::sleep(Duration::from_secs(1));
        assert!(!root.path().join("leaked").exists(), "failed Git left its descendant running");
    }

    #[test]
    fn complete_scan_rejects_a_changed_git_listing() {
        let root = worktree();
        fs::write(root.path().join("lib.rs"), "fn original() {}\n").unwrap();
        let initial = listed_files(root.path()).unwrap();
        require_stable_listing(root.path(), &initial).unwrap();

        fs::write(root.path().join("new.rs"), "fn added() {}\n").unwrap();
        assert!(require_stable_listing(root.path(), &initial).unwrap_err()
            .contains("listing changed"));
        fs::remove_file(root.path().join("new.rs")).unwrap();
        fs::remove_file(root.path().join("lib.rs")).unwrap();
        assert!(require_stable_listing(root.path(), &initial).unwrap_err()
            .contains("listing changed"));
    }

    #[test]
    fn fresh_query_rejects_post_parse_byte_edits_with_stable_listing() {
        let root = worktree();
        fs::write(root.path().join("lib.rs"), "fn caller() {}\n").unwrap();
        fs::write(root.path().join("other.rs"), "fn alpha() {}\n").unwrap();
        fs::write(root.path().join("service.py"), "def alpha(): pass\n").unwrap();
        assert!(query(root.path(), Query::File("lib.rs".into())).is_ok());

        let rust_error = query_with_pre_rehash(root.path(), Query::File("lib.rs".into()), |root| {
            fs::write(root.join("other.rs"), "fn omega() {}\n").unwrap();
        }).unwrap_err();
        assert!(rust_error.contains("Rust source changed during codegraph scan: other.rs"));
        fs::write(root.path().join("other.rs"), "fn alpha() {}\n").unwrap();

        let python_error = query_with_pre_rehash(root.path(), Query::File("lib.rs".into()), |root| {
            fs::write(root.join("service.py"), "def omega(): pass\n").unwrap();
        }).unwrap_err();
        assert!(python_error.contains("Python source changed during codegraph scan: service.py"));
    }

    #[test]
    fn fresh_query_rejects_edits_between_complete_rehash_passes() {
        let root = worktree();
        fs::write(root.path().join("early.rs"), "fn first() {}\n").unwrap();
        fs::write(root.path().join("late.py"), "def first(): pass\n").unwrap();
        let error = query_with_rehash_hooks(root.path(), Query::File("early.rs".into()),
            |_| {}, |root| fs::write(root.join("early.rs"), "fn changed() {}\n").unwrap())
            .unwrap_err();
        assert!(error.contains("Rust source changed during codegraph scan: early.rs"), "{error}");

        fs::write(root.path().join("early.rs"), "fn first() {}\n").unwrap();
        let error = query_with_rehash_hooks(root.path(), Query::File("early.rs".into()),
            |_| {}, |root| fs::write(root.join("late.py"), "def changed(): pass\n").unwrap())
            .unwrap_err();
        assert!(error.contains("Python source changed during codegraph scan: late.py"), "{error}");
    }

    #[test]
    fn stored_rust_inventory_rejects_early_file_edit_with_stable_listing() {
        let root = worktree();
        fs::write(root.path().join("a.rs"), "fn first() {}\n").unwrap();
        fs::write(root.path().join("z.rs"), "fn last() {}\n").unwrap();
        let paths = listed_files(root.path()).unwrap();
        let original = current_scan_input_sha256(root.path()).unwrap().0;
        let error = current_scan_input_sha256_with_pre_rehash(root.path(), |root| {
            fs::write(root.join("a.rs"), "fn changed() {}\n").unwrap();
        }).unwrap_err();
        assert!(error.contains("Rust source changed during codegraph scan: a.rs"), "{error}");
        assert_eq!(listed_files(root.path()).unwrap(), paths);
        assert_ne!(current_scan_input_sha256(root.path()).unwrap().0, original);
    }

    #[test]
    fn stored_python_inventory_rejects_early_file_edit_with_stable_listing() {
        let root = worktree();
        fs::write(root.path().join("a.py"), "def first(): pass\n").unwrap();
        fs::write(root.path().join("z.py"), "def last(): pass\n").unwrap();
        let paths = listed_files(root.path()).unwrap();
        let original = current_python_scan_input_sha256(root.path()).unwrap().0;
        let error = current_python_scan_input_sha256_with_pre_rehash(root.path(), |root| {
            fs::write(root.join("a.py"), "def changed(): pass\n").unwrap();
        }).unwrap_err();
        assert!(error.contains("Python source changed during codegraph scan: a.py"), "{error}");
        assert_eq!(listed_files(root.path()).unwrap(), paths);
        assert_ne!(current_python_scan_input_sha256(root.path()).unwrap().0, original);
    }

    #[test]
    fn complete_scan_digest_detects_edits_additions_and_removals() {
        let root = worktree();
        fs::write(root.path().join("lib.rs"), "fn first() {}\n").unwrap();
        let answer = query(root.path(), Query::File("lib.rs".into())).unwrap();
        let expected = answer.scan_input_sha256.unwrap();
        assert_eq!(current_scan_input_sha256(root.path()).unwrap(), (expected.clone(), 1));

        fs::write(root.path().join("lib.rs"), "fn second() {}\n").unwrap();
        assert_ne!(current_scan_input_sha256(root.path()).unwrap().0, expected);
        fs::write(root.path().join("lib.rs"), "fn first() {}\n").unwrap();
        fs::write(root.path().join("added.rs"), "fn added() {}\n").unwrap();
        assert_ne!(current_scan_input_sha256(root.path()).unwrap().0, expected);
        fs::remove_file(root.path().join("added.rs")).unwrap();
        assert_eq!(current_scan_input_sha256(root.path()).unwrap().0, expected);
        fs::remove_file(root.path().join("lib.rs")).unwrap();
        assert_ne!(current_scan_input_sha256(root.path()).unwrap().0, expected);
    }

    #[test]
    fn complete_python_scan_digest_detects_edits_additions_and_removals() {
        let root = worktree();
        fs::write(root.path().join("lib.rs"), "fn stable() {}\n").unwrap();
        fs::write(root.path().join("service.py"), "def first(): pass\n").unwrap();
        let answer = query(root.path(), Query::File("service.py".into())).unwrap();
        let expected = answer.python_scan_input_sha256.unwrap();
        assert_eq!(current_python_scan_input_sha256(root.path()).unwrap(), (expected.clone(), 1));
        fs::write(root.path().join("lib.rs"), "fn changed() {}\n").unwrap();
        assert_eq!(current_python_scan_input_sha256(root.path()).unwrap().0, expected);
        fs::write(root.path().join("service.py"), "def second(): pass\n").unwrap();
        assert_ne!(current_python_scan_input_sha256(root.path()).unwrap().0, expected);
        fs::write(root.path().join("service.py"), "def first(): pass\n").unwrap();
        fs::write(root.path().join("added.py"), "def added(): pass\n").unwrap();
        assert_ne!(current_python_scan_input_sha256(root.path()).unwrap().0, expected);
        fs::remove_file(root.path().join("added.py")).unwrap();
        assert_eq!(current_python_scan_input_sha256(root.path()).unwrap().0, expected);
        fs::remove_file(root.path().join("service.py")).unwrap();
        assert_ne!(current_python_scan_input_sha256(root.path()).unwrap().0, expected);
    }

    #[test]
    fn unparseable_or_uncheckable_python_input_has_no_complete_digest() {
        let root = worktree();
        fs::write(root.path().join("service.py"), "def good(): pass\n").unwrap();
        fs::write(root.path().join("broken.py"), "def broken(:\n").unwrap();
        let broken = query(root.path(), Query::File("service.py".into())).unwrap();
        assert!(broken.python_scan_input_sha256.is_none());
        assert_eq!(broken.coverage.python_unparseable_files, 1);
        fs::remove_file(root.path().join("broken.py")).unwrap();
        symlink(root.path().join("service.py"), root.path().join("linked.py")).unwrap();
        let linked = query(root.path(), Query::File("service.py".into())).unwrap();
        assert!(linked.python_scan_input_sha256.is_none());
        assert_eq!(linked.coverage.python_skipped_files, 1);
        assert!(current_python_scan_input_sha256(root.path()).is_err());
    }

    #[test]
    fn incomplete_or_uncheckable_scan_never_gets_a_digest() {
        let root = worktree();
        fs::write(root.path().join("lib.rs"), "fn first() {}\n").unwrap();
        fs::write(root.path().join("broken.rs"), "fn broken( {\n").unwrap();
        assert!(query(root.path(), Query::File("lib.rs".into())).unwrap()
            .scan_input_sha256.is_none());
        fs::remove_file(root.path().join("broken.rs")).unwrap();
        symlink(root.path().join("lib.rs"), root.path().join("link.rs")).unwrap();
        assert!(query(root.path(), Query::File("lib.rs".into())).unwrap()
            .scan_input_sha256.is_none());
        assert!(current_scan_input_sha256(root.path()).is_err());
    }

    #[test]
    fn syntax_queries_keep_same_name_candidates_imports_and_source_basis() {
        let root = worktree();
        fs::write(root.path().join("a.rs"), "use crate::foo::{Bar as B, baz, *};\nmod inner { pub fn duplicate() {} }\nfn duplicate() {}\n").unwrap();
        fs::write(root.path().join("b.rs"), "fn duplicate() {}\n").unwrap();
        fs::write(root.path().join("other.py"), "def duplicate(): pass\n").unwrap();
        let symbols = query(root.path(), Query::Symbol("duplicate".into())).unwrap();
        assert_eq!(symbols.rows.len(), 4);
        assert_eq!(symbols.coverage.parsed_python_files, 1);
        assert!(symbols.rows.iter().any(|row| row.qualified == "inner::duplicate" && row.line == 2));
        assert!(symbols.rows.iter().all(|row| row.sha256.len() == 64 && row.read_unix_ms > 0));
        let imports = query(root.path(), Query::Imports("a.rs".into())).unwrap();
        let paths = imports.rows.iter().map(|row| row.name.as_str()).collect::<Vec<_>>();
        assert_eq!(paths, ["crate::foo::Bar", "crate::foo::baz", "crate::foo::*"]);
        assert_eq!(imports.rows[0].alias.as_deref(), Some("B"));
        assert!(imports.rows[2].glob);
        let python = query(root.path(), Query::File("other.py".into())).unwrap();
        assert_eq!(python.status, "ok");
        assert_eq!(python.rows[0].qualified, "duplicate");
        assert!(python.requested_source_sha256.is_some());
    }

    #[test]
    fn python_definitions_and_imports_are_syntactic_and_source_hashed() {
        let root = worktree();
        fs::write(root.path().join("service.py"), concat!(
            "import os.path as osp, json\n",
            "from .helpers import one as first, two\n",
            "from pkg.api import *\n",
            "class Worker:\n",
            "    def run(self):\n",
            "        from .tasks import task\n",
            "        def nested(): pass\n",
            "def outer(): pass\n",
        )).unwrap();
        let file = query(root.path(), Query::File("service.py".into())).unwrap();
        assert_eq!(file.status, "ok");
        assert_eq!(file.coverage.parsed_python_files, 1);
        assert_eq!(file.rows.iter().filter(|row| row.kind == "class").count(), 1);
        let method = file.rows.iter().find(|row| row.qualified == "Worker.run").unwrap();
        assert_eq!(method.kind, "method");
        assert_eq!(method.line, 5);
        assert!(file.rows.iter().any(|row| row.qualified == "Worker.run.nested"));
        assert!(file.rows.iter().all(|row| row.sha256 == file.requested_source_sha256.clone().unwrap()
            && row.read_unix_ms > 0));
        let names = query(root.path(), Query::Symbol("Worker.run".into())).unwrap();
        assert_eq!(names.rows.len(), 1);
        assert_eq!(names.rows[0].name, "run");
        let imports = query(root.path(), Query::Imports("service.py".into())).unwrap();
        let names = imports.rows.iter().map(|row| row.name.as_str()).collect::<Vec<_>>();
        assert_eq!(names, ["os.path", "json", ".helpers.one", ".helpers.two", "pkg.api.*", ".tasks.task"]);
        assert_eq!(imports.rows[0].alias.as_deref(), Some("osp"));
        assert_eq!(imports.rows[2].alias.as_deref(), Some("first"));
        assert!(imports.rows[4].glob);
        assert_eq!(imports.rows[5].line, 6);
        let calls = query(root.path(), Query::Calls("service.py".into())).unwrap();
        assert_eq!(calls.status, "ok");
        assert!(calls.edges.is_empty());
        let modules = query(root.path(), Query::Modules("service.py".into())).unwrap();
        assert_eq!(modules.status, "ok");
        assert_eq!(modules.module_edges.iter().map(|edge| edge.module.as_str())
            .collect::<Vec<_>>(), ["os.path", "json", ".helpers", "pkg.api", ".tasks"]);
        assert!(modules.module_edges.iter().all(|edge| edge.target.is_none()
            && edge.resolution == "unknown" && edge.source_sha256 == file.requested_source_sha256.clone().unwrap()));
        fs::write(root.path().join("service.py"), "def replacement(): pass\n").unwrap();
        let changed = query(root.path(), Query::File("service.py".into())).unwrap();
        assert_ne!(file.requested_source_sha256, changed.requested_source_sha256);
        assert_eq!(changed.rows.len(), 1);
        assert_eq!(changed.rows[0].name, "replacement");
    }

    #[test]
    fn python_calls_report_lexical_sites_without_binding_claims() {
        let root = worktree();
        fs::write(root.path().join("service.py"), concat!(
            "top()\n",
            "factory[0]()\n",
            "class Worker:\n",
            "    def run(self):\n",
            "        helper()\n",
            "        self.send()\n",
            "        def nested():\n",
            "            inner()\n",
            "        nested()\n",
            "def helper(): pass\n",
        )).unwrap();
        let answer = query(root.path(), Query::Calls("service.py".into())).unwrap();
        let edges = &answer.edges;
        assert_eq!(edges.iter().map(|edge| (edge.caller.as_str(), edge.target.as_str()))
            .collect::<Vec<_>>(), [
                ("<module>", "top"), ("<module>", "factory[0]"),
                ("Worker.run", "helper"),
                ("Worker.run", "self.send"), ("Worker.run.nested", "inner"),
                ("Worker.run", "nested"),
            ]);
        assert_eq!(edges[1].form, "python_expression");
        assert_eq!(edges[2].form, "python_name");
        assert_eq!(edges[3].form, "python_attribute");
        assert!(edges.iter().all(|edge| edge.binding == "unresolved"
            && edge.reason == "python_binding_unknown" && edge.candidates.is_empty()
            && edge.omitted_candidates == 0 && edge.sha256 == answer.requested_source_sha256.clone().unwrap()
            && edge.read_unix_ms > 0));
        fs::write(root.path().join("service.py"), "replacement()\n").unwrap();
        let changed = query(root.path(), Query::Calls("service.py".into())).unwrap();
        assert_ne!(answer.requested_source_sha256, changed.requested_source_sha256);
        assert_eq!(changed.edges[0].target, "replacement");
    }

    #[test]
    fn python_call_targets_preserve_literal_whitespace_and_header_callers() {
        let root = worktree();
        fs::write(root.path().join("headers.py"), concat!(
            "registry[\"foo bar\"]()\n",
            "@register()\n",
            "def task(arg=default()):\n",
            "    body()\n",
            "class Child(base_factory()):\n",
            "    @class_decorator()\n",
            "    def method(self, arg=method_default()):\n",
            "        inside()\n",
        )).unwrap();
        let answer = query(root.path(), Query::Calls("headers.py".into())).unwrap();
        assert_eq!(answer.edges.iter().map(|edge| (edge.caller.as_str(), edge.target.as_str()))
            .collect::<Vec<_>>(), [
                ("<module>", "registry[\"foo bar\"]"),
                ("<module>", "register"), ("<module>", "default"),
                ("task", "body"), ("<module>", "base_factory"),
                ("Child", "class_decorator"), ("Child", "method_default"),
                ("Child.method", "inside"),
            ]);
        assert_eq!(answer.edges[0].form, "python_expression");
        assert_eq!(answer.edges[0].binding, "unresolved");
    }

    #[test]
    fn python_call_target_text_is_bounded_before_copy() {
        let root = worktree();
        let oversized = format!("registry[\"{}\"]()\n", "x".repeat(MAX_PYTHON_CALL_TARGET_BYTES));
        fs::write(root.path().join("oversized.py"), oversized).unwrap();
        let error = query(root.path(), Query::Calls("oversized.py".into())).unwrap();
        assert_eq!(error.status, "unparseable");
        assert!(error.coverage.unparseable.examples.iter().any(|issue|
            issue.reason.contains("target expression exceeds 4 KiB")));

        let target = format!("registry[\"{}\"]", "y".repeat(1900));
        fs::write(root.path().join("aggregate.py"),
            format!("{}()\n", target).repeat(20)).unwrap();
        let aggregate = query(root.path(), Query::Calls("aggregate.py".into())).unwrap();
        assert_eq!(aggregate.status, "unparseable");
        assert!(aggregate.coverage.unparseable.examples.iter().any(|issue|
            issue.reason.contains("target text exceeds 32 KiB")));
    }

    #[test]
    fn python_module_spellings_remain_unresolved_even_with_matching_files() {
        let root = worktree();
        fs::write(root.path().join("service.py"), concat!(
            "import os.path as osp, package.helper\n",
            "from .helpers import one, two as second\n",
            "from .. import parent\n",
            "from __future__ import annotations\n",
            "def load():\n",
            "    import importlib\n",
            "    importlib.import_module('dynamic')\n",
        )).unwrap();
        fs::create_dir(root.path().join("package")).unwrap();
        fs::write(root.path().join("package/helper.py"), "pass\n").unwrap();
        let answer = query(root.path(), Query::Modules("service.py".into())).unwrap();
        assert_eq!(answer.module_edges.iter().map(|edge| edge.module.as_str())
            .collect::<Vec<_>>(), ["os.path", "package.helper", ".helpers", "..", "__future__", "importlib"]);
        assert!(answer.module_edges.iter().all(|edge| edge.target.is_none()
            && edge.target_sha256.is_none() && edge.resolution == "unknown"
            && edge.source_sha256 == answer.requested_source_sha256.clone().unwrap()));
        assert!(answer.module_edges.iter().all(|edge| edge.module != "dynamic"));
    }

    #[test]
    fn python_module_layout_candidates_require_unambiguous_readable_packages() {
        let root = worktree();
        fs::create_dir(root.path().join("pkg")).unwrap();
        fs::write(root.path().join("service.py"),
            "import pkg.helper\nimport plain\nfrom . import relative\n").unwrap();
        fs::write(root.path().join("pkg/__init__.py"), "pass\n").unwrap();
        fs::write(root.path().join("pkg/helper.py"), "pass\n").unwrap();
        fs::write(root.path().join("plain.py"), "pass\n").unwrap();
        let first = query(root.path(), Query::Modules("service.py".into())).unwrap();
        assert_eq!(first.module_edges[0].structural_candidate.as_deref(), Some("pkg/helper.py"));
        assert_eq!(first.module_edges[1].structural_candidate.as_deref(), Some("plain.py"));
        assert!(first.module_edges[2].structural_candidate.is_none());
        assert!(first.module_edges.iter().all(|edge| edge.resolution == "unknown"
            && edge.target.is_none() && edge.target_sha256.is_none()));
        assert_eq!(first.module_edges[0].structural_candidate_sha256.as_deref(),
            Some(format!("{:x}", Sha256::digest(b"pass\n")).as_str()));

        fs::create_dir(root.path().join("pkg/helper")).unwrap();
        fs::write(root.path().join("pkg/helper/__init__.py"), "pass\n").unwrap();
        let collided = query(root.path(), Query::Modules("service.py".into())).unwrap();
        assert_eq!(collided.module_edges[0].reason, "python_ambiguous_layout");
        assert!(collided.module_edges[0].structural_candidate.is_none());
        fs::remove_file(root.path().join("pkg/helper/__init__.py")).unwrap();
        fs::write(root.path().join("pkg.py"), "pass\n").unwrap();
        let parent_collision = query(root.path(), Query::Modules("service.py".into())).unwrap();
        assert_eq!(parent_collision.module_edges[0].reason, "python_ambiguous_package_layout");
        assert!(parent_collision.module_edges[0].structural_candidate.is_none());

        fs::remove_file(root.path().join("pkg.py")).unwrap();
        fs::write(root.path().join("pkg/helper.py"), "def broken(:\n").unwrap();
        let unparseable = query(root.path(), Query::Modules("service.py".into())).unwrap();
        assert!(unparseable.module_edges[0].structural_candidate.is_none());
        assert_eq!(unparseable.module_edges[0].reason, "python_candidate_uncheckable");
        fs::remove_file(root.path().join("pkg/helper.py")).unwrap();
        symlink(root.path().join("plain.py"), root.path().join("pkg/helper.py")).unwrap();
        let linked = query(root.path(), Query::Modules("service.py".into())).unwrap();
        assert!(linked.module_edges[0].structural_candidate.is_none());

        fs::remove_file(root.path().join("pkg/helper.py")).unwrap();
        fs::create_dir(root.path().join("plain")).unwrap();
        fs::write(root.path().join(".gitignore"), "plain/__init__.py\n").unwrap();
        fs::write(root.path().join("plain/__init__.py"), "pass\n").unwrap();
        let ignored_collision = query(root.path(), Query::Modules("service.py".into())).unwrap();
        assert!(ignored_collision.module_edges[1].structural_candidate.is_none());
        assert_eq!(ignored_collision.module_edges[1].reason,
            "python_unlisted_or_uncheckable_candidate");
    }

    #[test]
    fn python_call_and_module_pages_keep_bounded_omission_counts() {
        let root = worktree();
        fs::write(root.path().join("calls.py"), "execute()\n".repeat(MAX_ROWS + 7)).unwrap();
        fs::write(root.path().join("imports.py"), "import package\n".repeat(MAX_ROWS + 9)).unwrap();
        let calls = query(root.path(), Query::Calls("calls.py".into())).unwrap();
        assert_eq!(calls.edges.len(), MAX_ROWS);
        assert_eq!(calls.omitted_edges, 7);
        let modules = query(root.path(), Query::Modules("imports.py".into())).unwrap();
        assert_eq!(modules.module_edges.len(), MAX_ROWS);
        assert_eq!(modules.omitted_module_edges, 9);
        assert!(serde_json::to_vec(&calls).unwrap().len() <= MAX_REPLY_BYTES);
        assert!(serde_json::to_vec(&modules).unwrap().len() <= MAX_REPLY_BYTES);
        let nested = (0..=MAX_ROWS).fold("0".to_owned(), |inner, _| format!("f({inner})"));
        fs::write(root.path().join("nested.py"), format!("{nested}\n")).unwrap();
        let nested = query(root.path(), Query::Calls("nested.py".into())).unwrap();
        assert_eq!(nested.edges.len(), MAX_ROWS);
        assert_eq!(nested.omitted_edges, 1);
    }

    #[test]
    fn python_errors_and_symlinks_do_not_change_rust_scan_digest() {
        let root = worktree();
        fs::write(root.path().join("lib.rs"), "fn stable() {}\n").unwrap();
        fs::write(root.path().join("broken.py"), "def broken(:\n").unwrap();
        let baseline = query(root.path(), Query::File("lib.rs".into())).unwrap();
        assert_eq!(baseline.coverage.unparseable.count, 1);
        let digest = baseline.scan_input_sha256.unwrap();
        assert_eq!(current_scan_input_sha256(root.path()).unwrap().0, digest);
        let broken = query(root.path(), Query::File("broken.py".into())).unwrap();
        assert_eq!(broken.status, "unparseable");
        assert!(broken.rows.is_empty());
        fs::write(root.path().join("broken.py"), "def fixed(): pass\n").unwrap();
        symlink(root.path().join("broken.py"), root.path().join("linked.py")).unwrap();
        let linked = query(root.path(), Query::File("linked.py".into())).unwrap();
        assert_eq!(linked.status, "skipped");
        assert!(linked.rows.is_empty());
        assert_eq!(linked.scan_input_sha256.as_deref(), Some(digest.as_str()));
        fs::write(root.path().join("oversized.py"), vec![b' '; MAX_SOURCE_BYTES as usize + 1]).unwrap();
        let oversized = query(root.path(), Query::File("oversized.py".into())).unwrap();
        assert_eq!(oversized.status, "skipped");
        assert!(oversized.coverage.skipped.examples.iter().any(|item| item.file == "oversized.py"));
        assert_eq!(oversized.scan_input_sha256.as_deref(), Some(digest.as_str()));
        fs::write(root.path().join("added.py"), "class Added: pass\n").unwrap();
        assert_eq!(query(root.path(), Query::File("lib.rs".into())).unwrap()
            .scan_input_sha256.as_deref(), Some(digest.as_str()));
    }

    #[test]
    fn python_rows_are_bounded_and_empty_file_retains_source_hash() {
        let root = worktree();
        fs::write(root.path().join("many.py"), "def repeated(): pass\n".repeat(MAX_ROWS + 7)).unwrap();
        let many = query(root.path(), Query::Symbol("repeated".into())).unwrap();
        assert_eq!(many.rows.len(), MAX_ROWS);
        assert_eq!(many.omitted_rows, 7);
        fs::write(root.path().join("empty.py"), "").unwrap();
        let empty = query(root.path(), Query::File("empty.py".into())).unwrap();
        assert_eq!(empty.status, "ok");
        assert!(empty.rows.is_empty());
        assert_eq!(empty.requested_source_sha256.as_deref(),
            Some(format!("{:x}", Sha256::digest(b"")).as_str()));
    }

    #[test]
    fn python_multiline_imports_and_decorated_definitions_exclude_text_lookalikes() {
        let root = worktree();
        fs::write(root.path().join("syntax.py"), concat!(
            "from __future__ import annotations\n",
            "from . import local\n",
            "from ..pkg import (\n",
            "    first as renamed,\n",
            "    second,\n",
            ")\n",
            "# def fake(): pass\n",
            "text = 'import ghost'\n",
            "@decorator\n",
            "def real(): pass\n",
        )).unwrap();
        let answer = query(root.path(), Query::File("syntax.py".into())).unwrap();
        assert_eq!(answer.status, "ok");
        let imports = answer.rows.iter().filter(|row| row.kind == "python_import")
            .map(|row| row.name.as_str()).collect::<Vec<_>>();
        assert_eq!(imports, ["__future__.annotations", ".local", "..pkg.first", "..pkg.second"]);
        assert!(answer.rows.iter().any(|row| row.kind == "function" && row.name == "real" && row.line == 10));
        assert!(!answer.rows.iter().any(|row| row.name == "fake" || row.name == "ghost"));
    }

    #[test]
    fn each_query_reads_current_bytes_and_reports_parse_failures() {
        let root = worktree();
        let source = root.path().join("changing.rs");
        fs::write(&source, "fn alpha() {}\n").unwrap();
        fs::write(root.path().join("broken.rs"), "fn broken( {\n").unwrap();
        let first = query(root.path(), Query::Symbol("alpha".into())).unwrap();
        assert_eq!(first.rows.len(), 1);
        assert_eq!(first.coverage.unparseable.count, 1);
        assert_eq!(first.coverage.unparseable.examples[0].file, "broken.rs");
        fs::write(&source, "fn bravo() {}\n").unwrap();
        let stale = query(root.path(), Query::Symbol("alpha".into())).unwrap();
        assert!(stale.rows.is_empty());
        assert!(stale.fallback.is_some());
        let fresh = query(root.path(), Query::Symbol("bravo".into())).unwrap();
        assert_eq!(fresh.rows.len(), 1);
        assert_ne!(first.rows[0].sha256, fresh.rows[0].sha256);
        let broken = query(root.path(), Query::File("broken.rs".into())).unwrap();
        assert_eq!(broken.status, "unparseable");
    }

    #[test]
    fn empty_requested_file_keeps_its_source_hash_for_snapshot_export() {
        let root = worktree();
        let source = root.path().join("empty.rs");
        fs::write(&source, "").unwrap();
        let empty = query(root.path(), Query::File("empty.rs".into())).unwrap();
        assert!(empty.rows.is_empty());
        assert_eq!(empty.requested_source_sha256.as_deref(), Some(format!("{:x}", Sha256::digest(b"")).as_str()));
        assert!(empty.requested_source_read_unix_ms.is_some());
        fs::write(&source, "fn later() {}\n").unwrap();
        let changed = query(root.path(), Query::File("empty.rs".into())).unwrap();
        assert_ne!(empty.requested_source_sha256, changed.requested_source_sha256);
    }

    #[test]
    fn symlinks_and_oversized_sources_are_named_as_skipped() {
        let root = worktree();
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("secret.rs"), "fn should_not_appear() {}\n").unwrap();
        symlink(outside.path().join("secret.rs"), root.path().join("linked.rs")).unwrap();
        fs::write(root.path().join("huge.rs"), vec![b' '; MAX_SOURCE_BYTES as usize + 1]).unwrap();
        let answer = query(root.path(), Query::Symbol("should_not_appear".into())).unwrap();
        assert!(answer.rows.is_empty());
        assert_eq!(answer.coverage.skipped.count, 2);
        assert!(answer.coverage.skipped.examples.iter().any(|item| item.file == "linked.rs"));
        assert!(answer.coverage.skipped.examples.iter().any(|item| item.file == "huge.rs"));
    }

    #[test]
    fn descriptor_walk_refuses_symlinked_final_and_parent_components() {
        let root = worktree();
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("secret.rs"), "fn secret() {}\n").unwrap();
        symlink(outside.path().join("secret.rs"), root.path().join("linked.rs")).unwrap();
        symlink(outside.path(), root.path().join("parent")).unwrap();
        assert!(file_bytes(root.path(), "linked.rs").is_err());
        assert!(file_bytes(root.path(), "parent/secret.rs").is_err());
        assert!(file_bytes(root.path(), "../secret.rs").is_err());
        fs::create_dir(root.path().join("safe")).unwrap();
        fs::write(root.path().join("safe/real.rs"), "fn visible() {}\n").unwrap();
        assert!(file_bytes(root.path(), "safe/real.rs").unwrap().0.contains("visible"));
    }

    #[test]
    fn optimized_and_portable_source_opens_read_same_bytes_and_refuse_symlinks() {
        let root = worktree();
        let outside = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join("safe/deep")).unwrap();
        fs::write(root.path().join("safe/deep/real.rs"), "fn visible() {}\n").unwrap();
        fs::write(outside.path().join("secret.rs"), "fn secret() {}\n").unwrap();
        symlink(outside.path().join("secret.rs"), root.path().join("linked.rs")).unwrap();
        symlink(outside.path(), root.path().join("parent")).unwrap();
        for open in [open_source_file, walk_source_file] {
            for (path, allowed) in [("safe/deep/real.rs", true), ("linked.rs", false),
                ("parent/secret.rs", false), ("missing.rs", false)]
            {
                let directory = fs::OpenOptions::new().read(true)
                    .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
                    .open(root.path()).unwrap();
                let parts = path.split('/').map(|part| CString::new(part).unwrap()).collect::<Vec<_>>();
                let result = open(directory, &parts);
                if allowed {
                    let mut content = String::new();
                    result.unwrap().read_to_string(&mut content).unwrap();
                    assert_eq!(content, "fn visible() {}\n");
                } else { assert!(result.is_err(), "opened unsafe/missing source {path}"); }
            }
        }
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn source_open_at_relative_path_limit_falls_back_without_weakening_read_guards() {
        use std::io::Write;
        let root = worktree();
        let mut directory = fs::OpenOptions::new().read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(root.path()).unwrap();
        let mut parts = vec!["d".repeat(250); 16];
        parts.push(format!("{}.rs", "f".repeat(77)));
        let relative = parts.join("/");
        assert_eq!(relative.len(), 4096);
        assert_eq!(relative.len(), MAX_PATH_BYTES);
        // Creating the fixture through an absolute pathname would itself hit
        // PATH_MAX. Each directory/name is valid and created from its parent.
        for part in &parts[..parts.len() - 1] {
            let part = CString::new(part.as_str()).unwrap();
            assert_eq!(unsafe { libc::mkdirat(directory.as_raw_fd(), part.as_ptr(), 0o700) }, 0,
                "descriptor-relative mkdir: {}", std::io::Error::last_os_error());
            let fd = unsafe { libc::openat(directory.as_raw_fd(), part.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC) };
            assert!(fd >= 0, "descriptor-relative open: {}", std::io::Error::last_os_error());
            directory = unsafe { File::from_raw_fd(fd) };
        }
        let name = CString::new(parts.last().unwrap().as_str()).unwrap();
        let fd = unsafe { libc::openat(directory.as_raw_fd(), name.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC, 0o600) };
        assert!(fd >= 0, "descriptor-relative create: {}", std::io::Error::last_os_error());
        let content = b"fn boundary() {}\n";
        let mut file = unsafe { File::from_raw_fd(fd) };
        file.write_all(content).unwrap();
        drop(file);
        let (bytes, digest, _, _) = read_file_bytes(root.path(), &relative, MAX_SOURCE_BYTES).unwrap();
        assert_eq!(bytes, content);
        assert_eq!(digest, format!("{:x}", Sha256::digest(content)));
        assert!(read_file_bytes(root.path(), &relative, content.len() as u64 - 1).is_err(),
            "long-path fallback bypassed the source byte cap");
        let outside = root.path().join("outside.rs");
        fs::write(&outside, "fn must_not_read() {}\n").unwrap();
        let outside = CString::new(outside.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::unlinkat(directory.as_raw_fd(), name.as_ptr(), 0) }, 0);
        assert_eq!(unsafe { libc::symlinkat(outside.as_ptr(), directory.as_raw_fd(), name.as_ptr()) }, 0);
        assert!(read_file_bytes(root.path(), &relative, MAX_SOURCE_BYTES).is_err(),
            "long-path fallback followed a source symlink");
    }

    #[test]
    fn timed_out_source_read_fails_closed_for_the_rest_of_the_process() {
        let root = worktree();
        fs::write(root.path().join("lib.rs"), "fn visible() {}\n").unwrap();
        let mut reader = SourceReader::new().unwrap();
        assert_eq!(reader.read(root.path(), "lib.rs", Duration::from_secs(1)).unwrap().0,
            "fn visible() {}\n");
        let started = Instant::now();
        let error = reader.read_request(root.path(), "lib.rs", MAX_SOURCE_BYTES, Duration::from_millis(30),
            Some(Duration::from_millis(150))).unwrap_err();
        assert!(error.contains("deadline"), "{error}");
        assert!(started.elapsed() < Duration::from_millis(500));
        // The worker may eventually finish its in-flight read, but the
        // process cannot silently reuse it after the timeout.
        std::thread::sleep(Duration::from_millis(170));
        let error = reader.read(root.path(), "lib.rs", Duration::from_secs(1)).unwrap_err();
        assert!(error.contains("disabled"), "{error}");
    }

    #[test]
    fn bounded_results_count_omissions_without_claiming_a_complete_page() {
        let root = worktree();
        fs::write(root.path().join("many.rs"), "fn repeated() {}\n".repeat(MAX_ROWS + 7)).unwrap();
        let answer = query(root.path(), Query::Symbol("repeated".into())).unwrap();
        assert_eq!(answer.rows.len(), MAX_ROWS);
        assert_eq!(answer.omitted_rows, 7);
        assert_eq!(answer.coverage.parsed_rust_files, 1);
    }

    #[test]
    fn call_edges_preserve_ambiguous_candidates_and_unresolved_receivers() {
        let root = worktree();
        fs::write(root.path().join("caller.rs"), "fn run(x: &str) { same(); only(); absent(); x.len(); }\nfn only() {}\n").unwrap();
        fs::write(root.path().join("left.rs"), "mod left { fn same() {} }\n").unwrap();
        fs::write(root.path().join("right.rs"), "mod right { fn same() {} }\n").unwrap();
        let answer = query(root.path(), Query::Calls("caller.rs".into())).unwrap();
        assert_eq!(answer.edges.len(), 4);
        let same = &answer.edges[0];
        assert_eq!(same.caller, "run");
        assert_eq!(same.target, "same");
        assert_eq!(same.binding, "ambiguous");
        assert_eq!(same.reason, "multiple_observed_name_matches");
        assert_eq!(same.candidates.len(), 2);
        assert_eq!(same.candidates[0].qualified, "left::same");
        assert_eq!(same.candidates[1].qualified, "right::same");
        assert_eq!(same.candidates[0].file, "left.rs");
        assert!(same.candidates.iter().all(|item| item.sha256.len() == 64 && item.read_unix_ms > 0));
        assert_eq!(answer.edges[1].binding, "candidate_only");
        assert_eq!(answer.edges[1].candidates[0].file, "caller.rs");
        assert_eq!(answer.edges[2].binding, "unresolved");
        assert_eq!(answer.edges[2].reason, "no_observed_name_match");
        assert_eq!(answer.edges[3].form, "method_receiver");
        assert_eq!(answer.edges[3].reason, "receiver_type_unknown");
        assert!(answer.edges[3].candidates.is_empty());
        assert!(answer.edges.iter().all(|edge| edge.file == "caller.rs" && edge.line == 1
            && edge.sha256.len() == 64 && edge.read_unix_ms > 0));
    }

    #[test]
    fn call_candidates_follow_renames_and_never_read_symlink_targets() {
        let root = worktree();
        let outside = tempfile::tempdir().unwrap();
        fs::write(root.path().join("caller.rs"), "fn run() { moved(); outside(); }\n").unwrap();
        fs::write(root.path().join("target.rs"), "fn moved() {}\n").unwrap();
        let first = query(root.path(), Query::Calls("caller.rs".into())).unwrap();
        assert_eq!(first.edges[0].candidates[0].file, "target.rs");
        fs::rename(root.path().join("target.rs"), root.path().join("renamed.rs")).unwrap();
        let renamed = query(root.path(), Query::Calls("caller.rs".into())).unwrap();
        assert_eq!(renamed.edges[0].candidates[0].file, "renamed.rs");
        assert_eq!(renamed.edges[0].candidates[0].sha256, first.edges[0].candidates[0].sha256);
        fs::write(outside.path().join("secret.rs"), "fn outside() {}\n").unwrap();
        symlink(outside.path().join("secret.rs"), root.path().join("linked.rs")).unwrap();
        let symlinked = query(root.path(), Query::Calls("caller.rs".into())).unwrap();
        assert_eq!(symlinked.edges[1].binding, "unresolved");
        assert!(symlinked.edges[1].candidates.is_empty());
        assert!(symlinked.coverage.skipped.examples.iter().any(|issue| issue.file == "linked.rs"));
        fs::remove_file(root.path().join("renamed.rs")).unwrap();
        symlink(outside.path().join("secret.rs"), root.path().join("renamed.rs")).unwrap();
        let replaced = query(root.path(), Query::Calls("caller.rs".into())).unwrap();
        assert_eq!(replaced.edges[0].binding, "unresolved");
        assert!(replaced.coverage.skipped.examples.iter().any(|issue| issue.file == "renamed.rs"));
    }

    #[test]
    fn nested_local_items_are_not_attributed_to_the_outer_caller() {
        let root = worktree();
        fs::write(root.path().join("local.rs"), "fn outer() { fn inner() { hidden(); } shown(); }\n").unwrap();
        let answer = query(root.path(), Query::Calls("local.rs".into())).unwrap();
        assert_eq!(answer.edges.len(), 1);
        assert_eq!(answer.edges[0].target, "shown");
        assert_eq!(answer.edges[0].caller, "outer");
    }

    #[test]
    fn call_pages_and_candidate_fanout_report_omissions() {
        let root = worktree();
        let mut caller = "fn run() { many();\n".to_owned();
        caller.push_str(&"missing();\n".repeat(MAX_ROWS + 2));
        caller.push_str("}\n");
        fs::write(root.path().join("caller.rs"), caller).unwrap();
        for number in 0..MAX_EDGE_CANDIDATES + 1 {
            fs::write(root.path().join(format!("candidate_{number}.rs")), "fn many() {}\n").unwrap();
        }
        let answer = query(root.path(), Query::Calls("caller.rs".into())).unwrap();
        assert_eq!(answer.edges.len(), MAX_ROWS);
        assert_eq!(answer.omitted_edges, 3);
        assert_eq!(answer.edges[0].binding, "ambiguous");
        assert_eq!(answer.edges[0].candidates.len(), MAX_EDGE_CANDIDATES);
        assert_eq!(answer.edges[0].omitted_candidates, 1);
    }

    #[test]
    fn modules_resolve_plain_root_mod_rs_and_child_layout_with_hashes() {
        let root = worktree();
        fs::create_dir_all(root.path().join("src/folder")).unwrap();
        fs::create_dir_all(root.path().join("src/direct")).unwrap();
        fs::write(root.path().join("src/lib.rs"), "mod direct;\nmod folder;\n").unwrap();
        fs::write(root.path().join("src/direct.rs"), "mod leaf;\n").unwrap();
        fs::write(root.path().join("src/direct/leaf.rs"), "pub fn leaf() {}\n").unwrap();
        fs::write(root.path().join("src/folder/mod.rs"), "mod nested;\n").unwrap();
        fs::write(root.path().join("src/folder/nested.rs"), "pub fn nested() {}\n").unwrap();
        let root_answer = query(root.path(), Query::Modules("src/lib.rs".into())).unwrap();
        assert_eq!(root_answer.module_edges.len(), 2);
        assert_eq!(root_answer.module_edges[0].target.as_deref(), Some("src/direct.rs"));
        assert_eq!(root_answer.module_edges[1].target.as_deref(), Some("src/folder/mod.rs"));
        assert!(root_answer.module_edges.iter().all(|edge| edge.resolution == "structural_only"
            && edge.source_sha256.len() == 64 && edge.target_sha256.as_ref().is_some_and(|sha| sha.len() == 64)
            && edge.source_read_unix_ms > 0 && edge.target_read_unix_ms.is_some_and(|time| time > 0)));
        let direct = query(root.path(), Query::Modules("src/direct.rs".into())).unwrap();
        assert_eq!(direct.module_edges[0].target.as_deref(), Some("src/direct/leaf.rs"));
        let mod_rs = query(root.path(), Query::Modules("src/folder/mod.rs".into())).unwrap();
        assert_eq!(mod_rs.module_edges[0].target.as_deref(), Some("src/folder/nested.rs"));
    }

    #[test]
    fn modules_keep_cfg_candidates_distinct_from_literal_path_targets_and_unknown_declarations() {
        let root = worktree();
        fs::create_dir_all(root.path().join("src/both")).unwrap();
        fs::write(root.path().join("src/lib.rs"), "mod both;\nmod repeat;\nmod repeat;\n#[cfg(unix)] mod conditional;\n#[path = \"elsewhere.rs\"] mod routed;\nmod inline { mod hidden; }\n").unwrap();
        fs::write(root.path().join("src/both.rs"), "").unwrap();
        fs::write(root.path().join("src/both/mod.rs"), "").unwrap();
        fs::write(root.path().join("src/repeat.rs"), "").unwrap();
        fs::write(root.path().join("src/conditional.rs"), "").unwrap();
        fs::write(root.path().join("src/elsewhere.rs"), "").unwrap();
        let answer = query(root.path(), Query::Modules("src/lib.rs".into())).unwrap();
        assert_eq!(answer.module_edges.len(), 6);
        assert_eq!(answer.module_edges[0].reason, "ambiguous_layout");
        assert_eq!(answer.module_edges[1].reason, "duplicate_declaration");
        assert_eq!(answer.module_edges[2].reason, "duplicate_declaration");
        assert_eq!(answer.module_edges[3].reason, "cfg_layout_candidate");
        assert_eq!(answer.module_edges[3].resolution, "unknown");
        assert!(answer.module_edges[3].target.is_none());
        assert_eq!(answer.module_edges[3].conditional_candidate.as_deref(), Some("src/conditional.rs"));
        assert!(answer.module_edges[3].conditional_candidate_sha256.is_some());
        assert_eq!(answer.module_edges[4].reason, "literal_path_file");
        assert_eq!(answer.module_edges[4].resolution, "structural_only");
        assert_eq!(answer.module_edges[4].target.as_deref(), Some("src/elsewhere.rs"));
        assert_eq!(answer.module_edges[5].reason, "inline_module_skipped");
        assert_eq!(answer.skipped_nested_modules, 1);
        assert!([0, 1, 2, 5].iter().all(|index| answer.module_edges[*index].resolution == "unknown"
            && answer.module_edges[*index].target.is_none()
            && answer.module_edges[*index].conditional_candidate.is_none()));
    }

    #[test]
    fn literal_path_is_relative_to_containing_file_and_cfg_path_remains_a_candidate() {
        let root = worktree();
        fs::create_dir_all(root.path().join("src/alternate")).unwrap();
        fs::write(root.path().join("src/parent.rs"), "#[path = \"alternate/leaf.rs\"] mod leaf;\n#[cfg(unix)] #[path = \"alternate/conditional.rs\"] mod conditional;\n").unwrap();
        fs::write(root.path().join("src/alternate/leaf.rs"), "pub fn leaf() {}\n").unwrap();
        fs::write(root.path().join("src/alternate/conditional.rs"), "pub fn conditional() {}\n").unwrap();
        let answer = query(root.path(), Query::Modules("src/parent.rs".into())).unwrap();
        assert_eq!(answer.module_edges[0].target.as_deref(), Some("src/alternate/leaf.rs"));
        assert_eq!(answer.module_edges[0].reason, "literal_path_file");
        assert_eq!(answer.module_edges[1].resolution, "unknown");
        assert!(answer.module_edges[1].target.is_none());
        assert_eq!(answer.module_edges[1].conditional_candidate.as_deref(),
            Some("src/alternate/conditional.rs"));
        assert_eq!(answer.module_edges[1].reason, "cfg_literal_path_candidate");
    }

    #[test]
    fn path_overrides_that_are_unsafe_or_not_exactly_scanned_remain_unknown() {
        let root = worktree();
        fs::create_dir_all(root.path().join("src/alternate")).unwrap();
        fs::write(root.path().join(".gitignore"), "src/alternate/ignored.rs\n").unwrap();
        fs::write(root.path().join("src/lib.rs"), "#[cfg_attr(unix, path = \"alternate/other.rs\")] mod cfg_attr;\n#[path = \"../outside.rs\"] mod traversal;\n#[path = \"/absolute.rs\"] mod absolute;\n#[path = concat!(\"alternate/\", \"other.rs\")] mod macro_path;\n#[path = \"alternate/ignored.rs\"] mod ignored;\n#[path = \"alternate/broken.rs\"] mod broken;\n").unwrap();
        fs::write(root.path().join("src/alternate/other.rs"), "pub fn other() {}\n").unwrap();
        fs::write(root.path().join("src/alternate/ignored.rs"), "pub fn ignored() {}\n").unwrap();
        fs::write(root.path().join("src/alternate/broken.rs"), "fn {\n").unwrap();
        let answer = query(root.path(), Query::Modules("src/lib.rs".into())).unwrap();
        assert_eq!(answer.module_edges.len(), 6);
        assert!(answer.module_edges[..4].iter().all(|edge| edge.reason == "module_attribute_unresolved"));
        assert_eq!(answer.module_edges[4].reason, "unlisted_candidate_exists");
        assert_eq!(answer.module_edges[5].reason, "candidate_unparseable");
        assert!(answer.module_edges.iter().all(|edge| edge.resolution == "unknown"
            && edge.target.is_none() && edge.conditional_candidate.is_none()));
    }

    #[test]
    fn modules_skip_symlinks_ignored_files_and_unlisted_siblings() {
        let root = worktree();
        let outside = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join("src/visible")).unwrap();
        fs::write(root.path().join(".gitignore"), "src/ignored.rs\nsrc/visible/mod.rs\n").unwrap();
        fs::write(root.path().join("src/lib.rs"), "mod linked;\nmod ignored;\nmod visible;\nmod parentlink;\n").unwrap();
        fs::write(outside.path().join("secret.rs"), "pub fn secret() {}\n").unwrap();
        symlink(outside.path().join("secret.rs"), root.path().join("src/linked.rs")).unwrap();
        fs::write(root.path().join("src/ignored.rs"), "").unwrap();
        fs::write(root.path().join("src/visible.rs"), "").unwrap();
        fs::write(root.path().join("src/visible/mod.rs"), "").unwrap();
        fs::write(root.path().join("src/parentlink.rs"), "").unwrap();
        fs::create_dir(outside.path().join("module_dir")).unwrap();
        fs::write(outside.path().join("module_dir/mod.rs"), "").unwrap();
        symlink(outside.path().join("module_dir"), root.path().join("src/parentlink")).unwrap();
        let answer = query(root.path(), Query::Modules("src/lib.rs".into())).unwrap();
        assert_eq!(answer.module_edges[0].reason, "candidate_skipped");
        assert_eq!(answer.module_edges[1].reason, "unlisted_candidate_exists");
        assert_eq!(answer.module_edges[2].reason, "unlisted_candidate_exists");
        assert_eq!(answer.module_edges[3].reason, "unlisted_candidate_exists");
        assert!(answer.module_edges.iter().all(|edge| edge.target_sha256.is_none()));
        assert!(answer.coverage.skipped.examples.iter().any(|issue| issue.file == "src/linked.rs"));
    }

    #[test]
    fn modules_follow_target_edits_and_layout_renames() {
        let root = worktree();
        fs::create_dir_all(root.path().join("src/child")).unwrap();
        fs::write(root.path().join("src/main.rs"), "mod child;\n").unwrap();
        fs::write(root.path().join("src/child.rs"), "pub fn first() {}\n").unwrap();
        let first = query(root.path(), Query::Modules("src/main.rs".into())).unwrap();
        let first_sha = first.module_edges[0].target_sha256.clone().unwrap();
        fs::write(root.path().join("src/child.rs"), "pub fn changed() {}\n").unwrap();
        let changed = query(root.path(), Query::Modules("src/main.rs".into())).unwrap();
        assert_ne!(changed.module_edges[0].target_sha256.as_deref(), Some(first_sha.as_str()));
        fs::rename(root.path().join("src/child.rs"), root.path().join("src/child/mod.rs")).unwrap();
        let renamed = query(root.path(), Query::Modules("src/main.rs".into())).unwrap();
        assert_eq!(renamed.module_edges[0].target.as_deref(), Some("src/child/mod.rs"));
        fs::remove_file(root.path().join("src/child/mod.rs")).unwrap();
        let missing = query(root.path(), Query::Modules("src/main.rs".into())).unwrap();
        assert_eq!(missing.module_edges[0].reason, "no_listed_candidate");
    }

    #[test]
    fn module_page_counts_omissions_and_obeys_reply_cap() {
        let root = worktree();
        let content = (0..MAX_ROWS + 7).map(|n| format!("mod child{n};\n")).collect::<String>();
        fs::write(root.path().join("lib.rs"), content).unwrap();
        let answer = query(root.path(), Query::Modules("lib.rs".into())).unwrap();
        assert_eq!(answer.module_edges.len(), MAX_ROWS);
        assert_eq!(answer.omitted_module_edges, 7);
        assert!(serde_json::to_vec(&answer).unwrap().len() <= MAX_REPLY_BYTES);
    }

    #[test]
    fn module_reply_rejects_over_64_kib_instead_of_truncating_silently() {
        let root = worktree();
        let deep = ["a".repeat(180), "b".repeat(180), "c".repeat(180), "d".repeat(180)]
            .join("/");
        fs::create_dir_all(root.path().join(&deep)).unwrap();
        let source = format!("{deep}/lib.rs");
        let content = (0..MAX_ROWS).map(|n| format!("mod child{n};\n")).collect::<String>();
        fs::write(root.path().join(&source), content).unwrap();
        assert_eq!(query(root.path(), Query::Modules(source)).unwrap_err(),
            "query reply exceeds 64 KiB; narrow the query");
    }
}
