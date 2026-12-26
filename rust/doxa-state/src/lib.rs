// SPDX-License-Identifier: AGPL-3.0-only
//! Local state shared with DOXA 1.x. No daemon or UI lifecycle is owned here.

use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Read;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

/// Resolve the session memory switch with Python's env > config precedence.
/// Empty environment values fall back to the config row; only explicit false
/// values disable memory, or a config that may hold one but cannot be read.
/// Scrubbing and transcripts remain available.
pub fn lore_enabled_default() -> bool {
    let raw = std::env::var("DOXA_LORE").ok().filter(|value| !value.trim().is_empty())
        .or_else(|| {
            let home = std::env::var_os("DOXA_HOME").filter(|value| !value.is_empty()).map(PathBuf::from)
                .or_else(|| std::env::var_os("HOME").map(|value| PathBuf::from(value).join(".doxa")))?;
            let Ok(table) = load_config_checked(&home.join("config.toml")) else { return Some("0".into()); };
            table.get("lore").and_then(|value| match value {
                toml::Value::String(value) => Some(value.clone()),
                toml::Value::Boolean(value) => Some(value.to_string()),
                toml::Value::Integer(value) => Some(value.to_string()),
                _ => None,
            })
        }).unwrap_or_default();
    !matches!(raw.trim().to_ascii_lowercase().as_str(), "0" | "false" | "no" | "off")
}

pub const MAX_CONFIG_BYTES: u64 = 1024 * 1024;
pub const MAX_TABSET_BYTES: u64 = 8 * 1024 * 1024;
pub const MAX_MACHINE_ID_BYTES: u64 = 256;

/// Advisory mutation locks retain their inode and serialization semantics,
/// but synchronous UI callers must be able to report contention promptly.
/// The file remains locked until its owner drops it; there is no forced unlock
/// or stale-lock deletion. Callers may explicitly retry after a busy refusal.
pub fn lock_exclusive_bounded(file: &fs::File) -> io::Result<()> {
    lock_exclusive_with_timeout(file, std::time::Duration::from_millis(100))
}

/// Acquire an advisory lock within a caller's operation deadline.
pub fn lock_exclusive_with_timeout(file: &fs::File, timeout: std::time::Duration) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    use std::time::{Duration, Instant};
    let deadline = Instant::now() + timeout;
    loop {
        if Instant::now() >= deadline {
            return Err(io::Error::new(io::ErrorKind::WouldBlock,
                "state is busy in another process; retry the operation"));
        }
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::WouldBlock && error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
        std::thread::sleep(Duration::from_millis(5).min(deadline.saturating_duration_since(Instant::now())));
    }
}

/// One startup policy shared by native Claude host and launcher. The SDK
/// clamps initialization to at least 60 seconds and SessionEngine may retry
/// once after refreshing its credential copy. Keep both attempts plus setup
/// inside the host deadline, and allow the launcher another 15 seconds.
pub fn claude_startup_seconds(initialize_ms: Option<&str>) -> Result<(u64, u64), &'static str> {
    let milliseconds = match initialize_ms {
        Some(value) => value.trim().parse::<i64>().map_err(|_| "Invalid Claude SDK initialization timeout")?,
        None => 60_000,
    };
    if milliseconds > 300_000 {
        return Err("Claude SDK initialization timeout exceeds the native 300000 ms startup bound");
    }
    let sdk_seconds = (milliseconds.max(60_000) as u64).div_ceil(1000);
    let host = 2 * sdk_seconds + 15;
    Ok((host, host + 15))
}

fn read_bounded_regular(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    read_checked_regular(path, limit, None, false)
}

fn read_checked_regular(path: &Path, limit: u64, owner: Option<u32>, private: bool) -> io::Result<Vec<u8>> {
    // Recheck the opened inode so a file swapped for a FIFO between path
    // inspection and open cannot block startup or bypass the size limit.
    let file = fs::OpenOptions::new().read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.nlink() != 1 || meta.len() > limit
        || owner.is_some_and(|uid| meta.uid() != uid)
        || (private && meta.mode() & 0o077 != 0) {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "unsafe or oversized state file"));
    }
    let mut raw = Vec::new();
    file.take(limit + 1).read_to_end(&mut raw)?;
    if raw.len() as u64 > limit {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "oversized state file"));
    }
    Ok(raw)
}

/// The ASCII filename grammar in `doxa.identity.valid_session_id`.
pub fn valid_session_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 128
        && bytes[0].is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'-')
}

pub fn require_session_id(id: &str) -> Result<&str, &'static str> {
    if valid_session_id(id) { Ok(id) } else { Err("invalid session id: expected letters, digits and dashes only") }
}

/// Match `DOXA_RUNTIME_DIR`, then `XDG_RUNTIME_DIR/doxa`, then the home fallback.
pub fn runtime_dir(home: &Path, doxa_runtime_dir: Option<&str>, xdg_runtime_dir: Option<&str>) -> PathBuf {
    if let Some(value) = doxa_runtime_dir.filter(|s| !s.trim().is_empty()) {
        return PathBuf::from(value.trim());
    }
    if let Some(value) = xdg_runtime_dir.filter(|s| !s.trim().is_empty()) {
        return PathBuf::from(value.trim()).join("doxa");
    }
    home.join(".local/share/doxa")
}

/// Upper bound for one advisory presence file. The Python writer emits only a few KB.
pub const MAX_REGISTRY_BYTES: u64 = 64 * 1024;
pub const MAX_REGISTRY_ENTRIES: usize = 4096;

/// Bound all directory entries before sorting/filtering, including unrelated
/// names. Overflow is an explicit error: a partial roster could hide a second
/// match and turn an ambiguous peer prefix into the wrong recipient.
pub fn registry_paths(directory: &Path) -> io::Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    for (index, entry) in fs::read_dir(directory)?.take(MAX_REGISTRY_ENTRIES + 1).enumerate() {
        if index == MAX_REGISTRY_ENTRIES {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "registry directory exceeds 4096 entries"));
        }
        let path = entry?.path();
        if path.extension().and_then(|extension| extension.to_str()) == Some("json") { paths.push(path); }
    }
    paths.sort();
    Ok(paths)
}

/// Read the exact opened registry inode without following links or waiting on
/// FIFOs. The attach UI additionally requires private file mode; peer presence
/// keeps its existing owned-file contract inside its private directory.
pub fn read_registry_entry(path: &Path, private: bool) -> io::Result<Vec<u8>> {
    read_checked_regular(path, MAX_REGISTRY_BYTES, Some(unsafe { libc::geteuid() }), private)
}


/// Raw routing fields are kept separate from display text. Never render these
/// fields directly; paths and IDs are used only to locate the daemon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DaemonRoute {
    pub session_id: String,
    pub pid: i32,
    pub socket_path: String,
    pub daemon_socket: String,
    pub scope_key: String,
    pub started_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DaemonDisplay {
    pub title: String,
    pub cwd: String,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub engine: Option<String>,
    pub parent_session_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DaemonInfo {
    pub route: DaemonRoute,
    pub display: DaemonDisplay,
}

/// Read valid live daemon entries, in newest-first order, without modifying registry files.
/// The required scrubber runs over each exposed display string. Unknown fields
/// are dropped; raw routing strings are separate and must never be rendered.
pub fn list_daemons(registry_dir: &Path, scope: Option<&str>, scrub: impl Fn(&str) -> String) -> io::Result<Vec<DaemonInfo>> {
    let mut peers = Vec::new();
    let paths = match registry_paths(registry_dir) {
        Ok(paths) => paths,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(peers),
        Err(error) => return Err(error),
    };
    for path in paths {
        let Ok(raw) = read_registry_entry(&path, false) else { continue; };
        let Ok(value) = serde_json::from_slice::<Value>(&raw) else { continue; };
        let Some(map) = value.as_object() else { continue; };
        if !["session_id", "pid", "socket_path", "cwd", "repo_root", "title", "started_at", "heartbeat_at"]
            .iter().all(|key| map.contains_key(*key)) { continue; }
        let Some(session_id) = map.get("session_id").and_then(Value::as_str).filter(|s| valid_session_id(s)) else { continue; };
        let Some(daemon_socket) = map.get("daemon_socket").and_then(Value::as_str).filter(|s| !s.is_empty()) else { continue; };
        let Some(socket_path) = map.get("socket_path").and_then(Value::as_str) else { continue; };
        let Some(cwd) = map.get("cwd").and_then(Value::as_str) else { continue; };
        let Some(title) = map.get("title").and_then(Value::as_str) else { continue; };
        let Some(started_at) = map.get("started_at").and_then(Value::as_str) else { continue; };
        let Some(pid) = map.get("pid").and_then(Value::as_i64) else { continue; };
        if pid <= 0 || pid > i32::MAX as i64 { continue; }
        // kill(pid, 0) reports EPERM for an existing process owned by another user.
        if unsafe { libc::kill(pid as i32, 0) } != 0
            && io::Error::last_os_error().raw_os_error() != Some(libc::EPERM) { continue; }
        let Some(heartbeat) = map.get("heartbeat_at").and_then(Value::as_str) else { continue; };
        let format = time::macros::format_description!("[year]-[month]-[day]T[hour]:[minute]:[second].[subsecond]Z");
        let Ok(ts) = time::PrimitiveDateTime::parse(heartbeat, &format) else { continue; };
        let age = time::OffsetDateTime::now_utc().unix_timestamp() - ts.assume_utc().unix_timestamp();
        if age > 60 { continue; }
        let scope_key = map.get("repo_root").and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or(cwd);
        if scope.is_some() && scope != Some(scope_key) { continue; }
        let display_optional = |name: &str| map.get(name).and_then(Value::as_str).filter(|s| !s.is_empty()).map(&scrub);
        peers.push(DaemonInfo {
            route: DaemonRoute {
                session_id: session_id.into(), pid: pid as i32,
                socket_path: socket_path.into(), daemon_socket: daemon_socket.into(),
                scope_key: scope_key.into(), started_at: started_at.into(),
            },
            display: DaemonDisplay {
                title: scrub(title), cwd: scrub(cwd),
                provider: display_optional("provider"), model: display_optional("model"),
                engine: display_optional("engine"), parent_session_id: display_optional("parent_session_id"),
            },
        });
    }
    peers.sort_by(|a, b| b.route.started_at.cmp(&a.route.started_at));
    Ok(peers)
}

/// Python's config load failure policy: malformed or absent means empty.
pub fn load_config(path: &Path) -> toml::Table {
    load_config_checked(path).unwrap_or_default()
}

/// Only an absent file means defaults. Whoever starts a session or changes the
/// file must learn that existing settings could not be read, and why.
pub fn load_config_checked(path: &Path) -> io::Result<toml::Table> {
    match read_bounded_regular(path, MAX_CONFIG_BYTES).and_then(|raw| parse_config(&raw)) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(toml::Table::new()),
        Err(error) => Err(io::Error::new(error.kind(), format!("cannot use {}: {}", path.display(), config_problem(path, &error)))),
        table => table,
    }
}

fn config_problem(path: &Path, error: &io::Error) -> String {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => "it is a symbolic link; put the file itself there".into(),
        Ok(meta) if !meta.is_file() => "it is not a regular file".into(),
        Ok(meta) if meta.nlink() > 1 => "it has a second hard link; put a copy there".into(),
        Ok(meta) if meta.len() > MAX_CONFIG_BYTES => "it is larger than 1 MiB".into(),
        // A syntax error quotes the line. Name only its place.
        _ => error.to_string().lines().next().unwrap_or("unreadable").into(),
    }
}

/// Parse config bytes whose descriptor and ownership a caller already checked.
/// Keep the same bound as file-backed configuration reads.
pub fn parse_config(raw: &[u8]) -> io::Result<toml::Table> {
    if raw.len() as u64 > MAX_CONFIG_BYTES {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "oversized config"));
    }
    let source = std::str::from_utf8(raw).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    source.parse::<toml::Table>().map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

/// `doxa.config.raw` precedence for a key supplied by the caller's settings table.
pub fn raw_setting(env_value: Option<&str>, stored: &toml::Table, key: &str) -> String {
    if let Some(value) = env_value.filter(|s| !s.trim().is_empty()) { return value.to_string(); }
    match stored.get(key) {
        Some(toml::Value::Boolean(true)) => "1".into(),
        Some(toml::Value::Boolean(false)) | None => String::new(),
        Some(toml::Value::String(s)) => s.clone(),
        Some(value) => value.to_string(),
    }
}

/// Preserve all TOML values (including dates) while replacing the file securely.
pub fn save_config(path: &Path, stored: &toml::Table) -> io::Result<()> {
    let body = toml::to_string_pretty(stored).map_err(io::Error::other)?;
    atomic_write(path, body.as_bytes())
}

/// Update under Python DOXA's adjacent `.config.toml.lock`, preserving future
/// keys and using the same atomic replacement as `save_config`.
pub fn update_config(path: &Path, edit: impl FnOnce(&mut toml::Table) -> io::Result<()>) -> io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    let parent = path.parent().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no config directory"))?;
    if !parent.exists() {
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true).mode(0o700).create(parent)?;
    }
    let dir = fs::OpenOptions::new().read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW).open(parent)?;
    let meta = dir.metadata()?;
    if !meta.is_dir() || meta.uid() != unsafe { libc::geteuid() }
        || meta.permissions().mode() & 0o022 != 0 {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "config directory must be owned and not writable by others"));
    }
    let name = path.file_name().and_then(|name| name.to_str())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid config filename"))?;
    let lock_path = parent.join(format!(".{name}.lock"));
    let lock = fs::OpenOptions::new().read(true).write(true).create(true)
        .mode(0o600).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(&lock_path)?;
    let lock_meta = lock.metadata()?;
    if !lock_meta.is_file() || lock_meta.nlink() != 1
        || lock_meta.uid() != unsafe { libc::geteuid() } {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "unsafe config lock"));
    }
    lock.set_permissions(fs::Permissions::from_mode(0o600))?;
    lock_exclusive_bounded(&lock)?;
    let mut stored = load_config_checked(path)?;
    edit(&mut stored)?;
    save_config(path, &stored)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tab {
    pub session_id: String,
    pub pinned_name: Option<String>,
    pub cwd: Option<String>,
}

/// Original JSON is retained so a save leaves layout, collections and future keys intact.
#[derive(Debug, Clone)]
pub struct TabSet {
    pub scope_key: String,
    pub active_session_id: Option<String>,
    pub tabs: Vec<Tab>,
    pub raw: Map<String, Value>,
}

fn digest(text: &str, hex_chars: usize) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))[..hex_chars].to_string()
}

pub fn tabset_path(home: &Path, scope_key: &str, machine_id: &str) -> PathBuf {
    home.join("tabsets").join(format!("{}-{}.json", digest(scope_key, 24), digest(machine_id, 12)))
}

/// Pre-1.10 tabset name, used only as an adoption source.
pub fn legacy_tabset_path(home: &Path, scope_key: &str) -> PathBuf {
    home.join("tabsets")
        .join(format!("{}.json", digest(scope_key, 24)))
}

fn ensure_private_directory(path: &Path) -> io::Result<fs::File> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    match fs::symlink_metadata(path) {
        Ok(_) => {},
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let mut builder = fs::DirBuilder::new();
            builder.recursive(true).mode(0o700).create(path)?;
        }
        Err(error) => return Err(error),
    }
    let dir = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)?;
    let meta = dir.metadata()?;
    if !meta.is_dir()
        || meta.uid() != unsafe { libc::geteuid() }
        || meta.permissions().mode() & 0o022 != 0
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "state directory must be owned and not writable by others",
        ));
    }
    Ok(dir)
}

/// Mint DOXA's local tabset filename identity exactly once. A concurrent
/// creator wins without its ID being overwritten by this process.
pub fn ensure_machine_id(home: &Path) -> io::Result<String> {
    use std::os::unix::fs::PermissionsExt;
    let dir = ensure_private_directory(home)?;
    match machine_id(home) {
        Ok(id) => return Ok(id),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let mut bytes = [0_u8; 16];
    fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let id: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    let mut temp = tempfile::Builder::new()
        .prefix(".machine-id-")
        .tempfile_in(home)?;
    temp.as_file()
        .set_permissions(fs::Permissions::from_mode(0o600))?;
    temp.write_all(id.as_bytes())?;
    temp.as_file().sync_all()?;
    match temp.persist_noclobber(home.join("machine-id")) {
        Ok(_) => {
            dir.sync_all()?;
            Ok(id)
        }
        Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => machine_id(home),
        Err(error) => Err(error.error),
    }
}

/// Locate this machine's tabset, adopting a safe legacy scope-only file once.
/// A pre-existing machine-specific file always wins. Adoption never replaces
/// it, even if another process creates it concurrently.
pub fn resolve_tabset_path(home: &Path, scope_key: &str) -> io::Result<PathBuf> {
    if scope_key.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "empty scope key",
        ));
    }
    let machine = ensure_machine_id(home)?;
    let directory = home.join("tabsets");
    let dir = ensure_private_directory(&directory)?;
    let target = tabset_path(home, scope_key, &machine);
    if fs::symlink_metadata(&target).is_ok() {
        return Ok(target);
    }
    let legacy = legacy_tabset_path(home, scope_key);
    let meta = match fs::symlink_metadata(&legacy) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(target),
        Err(error) => return Err(error),
    };
    if !meta.is_file()
        || meta.uid() != unsafe { libc::geteuid() }
        || meta.nlink() != 1
        || meta.len() > MAX_TABSET_BYTES
        || load_tabset(&legacy, scope_key).is_none()
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unsafe or invalid legacy tabset",
        ));
    }
    match fs::hard_link(&legacy, &target) {
        Ok(()) => {
            fs::remove_file(&legacy)?;
            dir.sync_all()?;
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    Ok(target)
}

/// Read an existing machine id. Read-only paths never mint one.
pub fn machine_id(home: &Path) -> io::Result<String> {
    let id = String::from_utf8(read_bounded_regular(&home.join("machine-id"), MAX_MACHINE_ID_BYTES)?)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid machine id encoding"))?;
    let id = id.trim();
    if id.is_empty() { return Err(io::Error::new(io::ErrorKind::InvalidData, "empty machine id")); }
    Ok(id.into())
}

pub fn load_tabset(path: &Path, fallback_scope: &str) -> Option<TabSet> {
    if fallback_scope.is_empty() { return None; }
    let value: Value = serde_json::from_slice(&read_bounded_regular(path, MAX_TABSET_BYTES).ok()?).ok()?;
    let data = value.as_object()?.clone();
    let rows = data.get("tabs").and_then(Value::as_array).or_else(|| {
        let layout = data.get("layout")?.as_object()?;
        (layout.get("kind")?.as_str()? == "tabs").then(|| layout.get("tabs")?.as_array()).flatten()
    })?;
    let mut tabs = Vec::new();
    for row in rows {
        let Some(obj) = row.as_object() else { continue; };
        let Some(id) = obj.get("session_id").and_then(Value::as_str).map(str::trim) else { continue; };
        if !valid_session_id(id) { continue; }
        tabs.push(Tab {
            session_id: id.into(),
            pinned_name: obj.get("pinned_name").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned),
            cwd: obj.get("cwd").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned),
        });
    }
    // An intentionally empty tabset still owns layout, collections, and
    // future fields that must survive the next save. A nonempty array whose
    // rows were all rejected is malformed rather than an empty tabset.
    if tabs.is_empty() && !rows.is_empty() { return None; }
    Some(TabSet {
        scope_key: data.get("scope_key").and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or(fallback_scope).into(),
        active_session_id: data.get("active_session_id").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned),
        tabs,
        raw: data,
    })
}

pub fn save_tabset(path: &Path, record: &TabSet) -> io::Result<()> {
    if record.scope_key.is_empty() { return Err(io::Error::new(io::ErrorKind::InvalidInput, "empty scope key")); }
    if record.tabs.iter().any(|t| !valid_session_id(&t.session_id)) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid session id"));
    }
    // Until layout and collection pruning is ported, changing membership would
    // leave stale session references inside their Python-owned structures.
    let has_structure = record.raw.get("layout").and_then(Value::as_object)
        .is_some_and(|layout| layout.contains_key("trees") || layout.contains_key("groups"))
        || record.raw.contains_key("collections");
    if has_structure {
        let old_rows = record.raw.get("tabs").and_then(Value::as_array).or_else(|| {
            let layout = record.raw.get("layout")?.as_object()?;
            (layout.get("kind")?.as_str()? == "tabs").then(|| layout.get("tabs")?.as_array()).flatten()
        });
        let old: Vec<&str> = old_rows
            .into_iter().flatten()
            .filter_map(|row| row.get("session_id").and_then(Value::as_str))
            .filter(|id| valid_session_id(id))
            .collect();
        let new: Vec<&str> = record.tabs.iter().map(|tab| tab.session_id.as_str()).collect();
        if old != new {
            return Err(io::Error::new(io::ErrorKind::InvalidInput,
                "cannot change tab IDs while layout or collections require pruning"));
        }
    }
    let mut data = record.raw.clone();
    let rows: Vec<Value> = record.tabs.iter().map(|t| serde_json::json!({"session_id":t.session_id,"pinned_name":t.pinned_name,"cwd":t.cwd})).collect();
    data.insert("scope_key".into(), Value::String(record.scope_key.clone()));
    data.insert("active_session_id".into(), record.active_session_id.clone().map(Value::String).unwrap_or(Value::Null));
    data.insert("tabs".into(), Value::Array(rows.clone()));
    let layout = data.entry("layout").or_insert_with(|| Value::Object(Map::new()));
    if let Some(layout) = layout.as_object_mut() {
        layout.insert("kind".into(), Value::String("tabs".into()));
        layout.insert("tabs".into(), Value::Array(rows));
    }
    atomic_write(path, &serde_json::to_vec(&data).map_err(io::Error::other)?)
}

fn atomic_write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    let parent = path.parent().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no parent directory"))?;
    match fs::symlink_metadata(parent) {
        Ok(_) => {},
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let mut builder = fs::DirBuilder::new();
            builder.recursive(true).mode(0o700).create(parent)?;
        }
        Err(error) => return Err(error),
    }
    let dir = fs::OpenOptions::new().read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW).open(parent)?;
    let meta = dir.metadata()?;
    if !meta.is_dir() || meta.uid() != unsafe { libc::geteuid() }
        || meta.permissions().mode() & 0o022 != 0 {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "state directory must be owned and not writable by others"));
    }
    let mut tmp = tempfile::Builder::new().prefix(".doxa-state-").tempfile_in(parent)?;
    tmp.as_file().set_permissions(fs::Permissions::from_mode(0o600))?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path).map_err(|error| error.error)?;
    dir.sync_all()?;
    Ok(())
}

/// Fixed startup diagnostics shared by the provider host and opening screen.
pub fn claude_startup_diagnostic(code: Option<&str>) -> &'static str {
    match code {
        Some("startup_native_launcher") => "Claude native launcher rejected its CLI executable or runtime permissions; run doxa update and doxa doctor --engine claude",
        Some("startup_cli_missing") => "Claude CLI was not found during SDK initialization; check doxa doctor --engine claude",
        Some("startup_permission_denied") => "Claude startup could not access its configuration or executable; check owned file permissions",
        Some("startup_timeout") => "Claude SDK initialization timed out; check doxa auth status claude and try again",
        Some("startup_cli_protocol") => "Claude CLI returned an invalid initialization frame; update Claude CLI and DOXA",
        Some("startup_cli_connection") => "Claude SDK could not connect to Claude CLI; check doxa doctor --engine claude",
        Some("startup_cli_process") => "Claude CLI exited during SDK initialization; check doxa auth status claude and doxa doctor --engine claude",
        Some("startup_options_invalid") => "Claude startup options or SDK configuration were refused; verify model/effort settings and update DOXA",
        Some("startup_failed") => "Claude SDK initialization failed; check doxa auth status claude and doxa doctor --engine claude",
        _ => "Claude sidecar refused session start",
    }
}

pub const CLAUDE_STARTUP_CODES: &[&str] = &["startup_native_launcher","startup_cli_missing","startup_permission_denied","startup_timeout","startup_cli_protocol","startup_cli_connection","startup_cli_process","startup_options_invalid","startup_failed"];
