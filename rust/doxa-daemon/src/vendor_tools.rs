//! Isolation-aware tool gate for native vendor engines (DeepSeek & GLM).
//! Filesystem access stays confined below an opened workspace directory, shell
//! execution uses sanitized host or container isolation, and every boundary is scrubbed.
use doxa_agent_tools::fs::WorkspaceFs;
use doxa_agent_tools::output::MAX_DETAIL_BYTES;
use doxa_agent_tools::{
    as_opt_usize, github, net, output, shell, Decision, IsolationSnapshot, ScrubFn, ShellRequest,
    ShellRunner, ToolClass, ToolOutcome, VendorToolset,
};
use doxa_isolation::Profile;
use doxa_vendors::{ToolCall, ToolGate};
use futures_util::future::BoxFuture;
use serde_json::{json, Map, Value};
use sha2::Digest;
use std::collections::HashSet;
use std::ffi::CString;
use std::fs::{File, OpenOptions};
use std::io::Read;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

const MAX_READ_BYTES: u64 = 64 * 1024;
const MAX_BASH_COMMAND_BYTES: usize = 32 * 1024;
const MAX_REVIEW_SUMMARY_BYTES: usize = 32 * 1024;

pub struct WorkspaceReadGate<'a> {
    root: PathBuf,
    scrub: &'a dyn Fn(&str) -> Result<String, ()>,
}

#[derive(Debug)]
enum ReadFailure { Refused, Integrity }

impl<'a> WorkspaceReadGate<'a> {
    pub fn new(root: impl Into<PathBuf>, scrub: &'a dyn Fn(&str) -> Result<String, ()>) -> Self {
        Self { root: root.into(), scrub }
    }

    fn read(&self, call: &ToolCall) -> Result<Value, ReadFailure> {
        if call.name != "workspace_read" || call.arguments.len() != 1 {
            return Err(ReadFailure::Refused);
        }
        let path = call.arguments.get("path").and_then(Value::as_str).ok_or(ReadFailure::Refused)?;
        let parts: Vec<_> = Path::new(path).components().collect();
        if parts.is_empty() || parts.len() > 16 || path.len() > 1024 || parts.iter().any(|part| {
            !matches!(part, Component::Normal(name) if !name.to_string_lossy().starts_with('.'))
        }) {
            return Err(ReadFailure::Refused);
        }
        let mut file = OpenOptions::new().read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&self.root).map_err(|_| ReadFailure::Refused)?;
        for (index, part) in parts.iter().enumerate() {
            let Component::Normal(name) = part else { return Err(ReadFailure::Refused); };
            if index + 1 == parts.len() && doxa_vendors::credentials::is_credential_path(&file, name).map_err(|_| ReadFailure::Integrity)? {
                return Err(ReadFailure::Refused);
            }
            use std::os::unix::ffi::OsStrExt;
            let name = CString::new(name.as_bytes()).map_err(|_| ReadFailure::Refused)?;
            let last = index + 1 == parts.len();
            let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC
                | if last { libc::O_NONBLOCK } else { libc::O_DIRECTORY };
            // SAFETY: openat receives a live directory fd and a NUL-terminated name.
            let fd = unsafe { libc::openat(file.as_raw_fd(), name.as_ptr(), flags) };
            if fd < 0 {
                // A new project often has files the worker has not created yet.
                // Let the model handle absence without aborting a paid tool
                // turn and losing its otherwise verified response usage.
                // Path, credential, symlink and scrub failures remain closed.
                if std::io::Error::last_os_error().kind() == std::io::ErrorKind::NotFound {
                    return Ok(json!({"is_error":true,"error":"file_not_found"}));
                }
                return Err(ReadFailure::Refused);
            }
            // SAFETY: a successful openat returns a newly owned fd.
            file = unsafe { File::from_raw_fd(fd) };
        }
        let metadata = file.metadata().map_err(|_| ReadFailure::Refused)?;
        if !metadata.is_file() || metadata.len() > MAX_READ_BYTES { return Err(ReadFailure::Refused); }
        if doxa_vendors::credentials::is_credential_file(&file).map_err(|_| ReadFailure::Integrity)? { return Err(ReadFailure::Refused); }
        let mut bytes = Vec::new();
        file.take(MAX_READ_BYTES + 1).read_to_end(&mut bytes).map_err(|_| ReadFailure::Refused)?;
        if bytes.len() as u64 > MAX_READ_BYTES { return Err(ReadFailure::Refused); }
        let content = String::from_utf8(bytes).map_err(|_| ReadFailure::Refused)?;
        Ok(json!({"path":path,"content":(self.scrub)(&content).map_err(|_| ReadFailure::Integrity)?}))
    }
    fn execute_read(&self, call: &ToolCall) -> Result<Value, ()> {
        match self.read(call) {
            Ok(result) => Ok(result),
            Err(ReadFailure::Refused) => Ok(json!({"is_error":true,"error":"workspace_read_refused"})),
            Err(ReadFailure::Integrity) => Err(()),
        }
    }

}

impl ToolGate for WorkspaceReadGate<'_> {
    fn definitions(&self) -> Vec<Value> {
        vec![json!({"type":"function","function":{
            "name":"workspace_read",
            "description":"Read one UTF-8 regular file below the session workspace. Hidden paths and symlinks are unavailable; maximum 64 KiB. The file content is sent to the model provider.",
            "parameters":{"type":"object","properties":{"path":{"type":"string","description":"Relative path below the workspace"}},"required":["path"],"additionalProperties":false}
        }})]
    }

    fn execute<'a>(&'a mut self, call: &'a ToolCall) -> BoxFuture<'a, Result<Value, ()>> {
        let result = self.execute_read(call);
        Box::pin(async move { result })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Map;
    use std::fs;
    #[test]
    fn fleet_peer_send_can_review_the_complete_escaped_body_without_expanding_other_desks(){
        for body in ["x".repeat(16384),"🧪".repeat(4096),"\"".repeat(16384),"\u{1}".repeat(16384)]{
            let desk=PeerDesk::default();let arguments=json!({"to":"peer","body":body});let(request,mut reply)=desk.begin(doxa_engines::peer_tools::SEND,&arguments).unwrap();assert_eq!(serde_json::from_str::<Value>(request["input_summary"].as_str().unwrap()).unwrap(),arguments);desk.answer(request["id"].as_str().unwrap(),&json!({"decision":"deny"})).unwrap();assert!(!reply.try_recv().unwrap());
        }
        let desk=PeerDesk::default();assert!(desk.begin("external",&json!({"text":"x".repeat(32*1024)})).is_err());
    }

    fn call(path: &str) -> ToolCall {
        let mut arguments = Map::new();
        arguments.insert("path".into(), json!(path));
        ToolCall { id: "1".into(), name: "workspace_read".into(), arguments }
    }

    #[test]
    fn credential_file_never_reaches_workspace_scrubber_or_result() {
        let root = tempfile::tempdir().unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let previous = std::env::var_os("DOXA_HOME");
        struct Restore(Option<std::ffi::OsString>);
        impl Drop for Restore { fn drop(&mut self) {
            if let Some(value) = self.0.take() { std::env::set_var("DOXA_HOME", value); }
            else { std::env::remove_var("DOXA_HOME"); }
        } }
        let _restore = Restore(previous);
        std::env::set_var("DOXA_HOME", root.path());
        doxa_vendors::credentials::save(doxa_vendors::Vendor::DeepSeek, "synthetic-private-key").unwrap();
        let calls = std::cell::Cell::new(0);
        let scrub = |text: &str| { calls.set(calls.get() + 1); Ok(text.to_owned()) };
        let gate = WorkspaceReadGate::new(root.path(), &scrub);
        assert!(gate.read(&call("credentials.json")).is_err());
        assert_eq!(calls.get(), 0);
    }
    #[test]
    fn reads_bounded_file_and_rejects_escape_and_hidden_paths() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("src")).unwrap();
        fs::write(root.path().join("src/main.rs"), "secret text").unwrap();
        fs::write(root.path().join(".env"), "key").unwrap();
        std::os::unix::fs::symlink("/etc/passwd", root.path().join("link")).unwrap();
        let scrub = |text: &str| Ok(text.replace("secret", "***"));
        let gate = WorkspaceReadGate::new(root.path(), &scrub);
        assert_eq!(gate.read(&call("src/main.rs")).unwrap()["content"], "*** text");
        for path in ["../etc/passwd", "/etc/passwd", ".env", "src/../.env", "link", "src"] {
            assert!(gate.read(&call(path)).is_err(), "{path}");
        }
        for path in ["missing", "new-directory/missing"] {
            assert_eq!(gate.read(&call(path)).unwrap(), json!({"is_error":true,"error":"file_not_found"}));
        }
        let failed_scrub = |_: &str| Err(());
        assert!(WorkspaceReadGate::new(root.path(), &failed_scrub).read(&call("src/main.rs")).is_err());
        fs::write(root.path().join("large.txt"), vec![b'a'; MAX_READ_BYTES as usize + 1]).unwrap();
        assert!(gate.read(&call("large.txt")).is_err());
    }
}

/// One-shot and session-scoped permission desk for provider-initiated tools.
/// The native runtime publishes the complete request and applies the reviewed answer.
#[derive(Default)]
pub struct PeerDesk {
    pending: std::sync::Mutex<Option<PeerPending>>,
    next: std::sync::atomic::AtomicU64,
    session_grants: std::sync::Mutex<HashSet<(&'static str, String)>>,
}

struct PeerPending {
    id: String,
    profile_key: &'static str,
    grant_key: Option<String>,
    sender: tokio::sync::oneshot::Sender<bool>,
}

impl PeerDesk {
    #[cfg(test)]
    fn default_title(tool: &str) -> &'static str {
        if tool.starts_with("lore_") {
            "Approve this LORE tool once?"
        } else if tool.starts_with("mcp_ext_") {
            "Approve this external MCP tool once?"
        } else {
            "Approve this peer tool once?"
        }
    }

    #[cfg(test)]
    fn begin(&self, tool: &str, arguments: &Value) -> Result<(Value, tokio::sync::oneshot::Receiver<bool>), ()> {
        let grant_key = if tool.starts_with("mcp_ext_") || tool == "spawn_session" {
            None
        } else {
            Some(tool)
        };
        self.begin_with_policy(
            tool,
            &arguments.to_string(),
            Self::default_title(tool),
            grant_key,
            Profile::Native,
        )
    }

    pub(crate) fn has_session_grant(&self, profile: Profile, grant_key: &str) -> bool {
        self.session_grants
            .lock()
            .is_ok_and(|grants| grants.contains(&(profile.key(), grant_key.to_owned())))
    }

    pub(crate) fn begin_with_policy(
        &self,
        tool: &str,
        summary: &str,
        title: &str,
        grant_key: Option<&str>,
        profile: Profile,
    ) -> Result<(Value, tokio::sync::oneshot::Receiver<bool>), ()> {
        let limit = if tool == doxa_engines::peer_tools::SEND {
            doxa_protocol::peer::MAX_SEND_REQUEST_BYTES
        } else {
            MAX_REVIEW_SUMMARY_BYTES
        };
        if summary.len() > limit {
            return Err(());
        }
        let mut pending = self.pending.lock().map_err(|_| ())?;
        if pending.as_ref().is_some_and(|ask| !ask.sender.is_closed()) {
            return Err(());
        }
        let generation = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| ())?
            .as_nanos();
        let id = format!(
            "vendor-peer-{}-{generation}-{}",
            std::process::id(),
            self.next.fetch_add(1, Ordering::Relaxed)
        );
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let mut request = json!({
            "id": id,
            "kind": "permission",
            "title": title,
            "tool_name": tool,
            "input_summary": summary,
            "require_full_review": true,
            "allow_session_grant": grant_key.is_some(),
        });
        if let Some(key) = grant_key {
            request["grant_key"] = json!(key);
        }
        *pending = Some(PeerPending {
            id,
            profile_key: profile.key(),
            grant_key: grant_key.map(str::to_owned),
            sender,
        });
        Ok((request, receiver))
    }

    pub fn answer(&self, id: &str, answer: &Value) -> Result<Value, String> {
        let allowed = match answer["decision"].as_str() {
            Some("allow") => true,
            Some("deny") => false,
            _ => return Err("Peer permission needs allow or deny".into()),
        };
        let grant_session = match answer.get("scope") {
            None | Some(Value::Null) => false,
            Some(Value::String(scope)) if scope == "once" => false,
            Some(Value::String(scope)) if scope == "session" && allowed => true,
            Some(Value::String(scope)) if scope == "session" => {
                return Err("Cannot grant session permission when denying".into());
            }
            Some(_) => return Err("Unsupported permission scope".into()),
        };
        let mut pending = self.pending.lock().map_err(|_| "Peer permission desk unavailable")?;
        if !pending
            .as_ref()
            .is_some_and(|ask| ask.id == id && !ask.sender.is_closed())
        {
            return Err("Peer permission is no longer pending".into());
        }
        if grant_session && pending.as_ref().unwrap().grant_key.is_none() {
            return Err("This tool requires one-call approval and cannot be granted for the session".into());
        }
        let ask = pending.take().unwrap();
        if grant_session {
            if let Some(key) = ask.grant_key {
                let mut grants = self
                    .session_grants
                    .lock()
                    .map_err(|_| "Session permission grants unavailable")?;
                grants.insert((ask.profile_key, key));
            }
        }
        ask.sender
            .send(allowed)
            .map_err(|_| "Peer permission is no longer pending")?;
        Ok(json!({"applied": true}))
    }

    pub fn clear(&self) {
        if let Ok(mut pending) = self.pending.lock() {
            pending.take();
        }
    }
}

struct ResolvePeer {
    desk: std::sync::Arc<PeerDesk>,
    id: Value,
    events: std::sync::Arc<std::sync::Mutex<Vec<Value>>>,
}

impl Drop for ResolvePeer {
    fn drop(&mut self) {
        self.desk.clear();
        if let Ok(mut events) = self.events.lock() {
            if events.len() < 128 {
                events.push(json!({"type":"needs_input_resolved","data":{"id":self.id}}));
            }
        }
    }
}

/// Configuration for constructing a turn-local [`NativeVendorGate`].
pub(crate) struct VendorGateConfig<'a> {
    pub snapshot: IsolationSnapshot,
    pub toolset: VendorToolset,
    pub shell_runner: Option<Arc<dyn ShellRunner>>,
    pub auto_mode: Arc<AtomicBool>,
    pub cancel: Arc<AtomicBool>,
    pub peer: Option<doxa_runtime::PeerToolHandler>,
    pub desk: Arc<PeerDesk>,
    pub scrub: ScrubFn<'a>,
    pub emit: &'a dyn Fn(Value),
    pub events: Arc<Mutex<Vec<Value>>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PolicyContext {
    pub profile: Profile,
    pub auto_mode: bool,
    pub tool_name: String,
    pub summary: String,
    pub bash_command: Option<String>,
    pub webfetch_host: Option<String>,
}

/// Classify a tool call by security boundary before policy evaluation.
pub(crate) fn classify_tool(
    name: &str,
    args: &Map<String, Value>,
    is_mcp: bool,
    is_agent: bool,
) -> Option<ToolClass> {
    if is_mcp {
        return Some(ToolClass::ExternalMcp);
    }
    match name {
        "workspace_read" | "Read" | "Glob" | "Grep" => Some(ToolClass::WorkspaceReadOnly),
        "Write" | "Edit" => Some(ToolClass::FileWrite),
        "Bash" => Some(ToolClass::Shell),
        "WebFetch" => Some(ToolClass::WebFetch),
        "GitHub" => {
            let op = github::GitHubOp::parse(args.get("op").and_then(Value::as_str)?)?;
            Some(if op.is_write() {
                ToolClass::GitHubWrite
            } else {
                ToolClass::GitHubRead
            })
        }
        doxa_engines::peer_tools::LIST
        | doxa_engines::peer_tools::SEND
        | doxa_engines::peer_tools::HISTORY => Some(ToolClass::Peer),
        "spawn_session" if is_agent => Some(ToolClass::Spawn),
        _ if is_agent => Some(ToolClass::Lore),
        _ => None,
    }
}

/// Evaluate whether a classified tool call runs immediately or requires review.
pub(crate) fn decide_tool_policy(class: ToolClass, ctx: PolicyContext) -> Decision {
    match class {
        ToolClass::WorkspaceReadOnly => Decision::Run,
        ToolClass::FileWrite => {
            if ctx.auto_mode {
                Decision::Run
            } else {
                Decision::Ask {
                    title: "Approve this file edit once?".into(),
                    grant_key: Some(ctx.tool_name),
                    summary: ctx.summary,
                }
            }
        }
        ToolClass::Shell => {
            if ctx.auto_mode {
                Decision::Run
            } else {
                let grant_key = match ctx.profile {
                    Profile::Native => {
                        let cmd = ctx.bash_command.as_deref().unwrap_or("");
                        let digest = format!("{:x}", sha2::Sha256::digest(cmd.as_bytes()));
                        Some(format!("Bash:exact:{digest}"))
                    }
                    Profile::DockerOpen | Profile::DockerOffline => Some("Bash".into()),
                    Profile::DockerHardened => None,
                };
                Decision::Ask {
                    title: "Approve this shell command once?".into(),
                    grant_key,
                    summary: ctx.summary,
                }
            }
        }
        ToolClass::WebFetch => {
            if ctx.auto_mode {
                Decision::Run
            } else {
                Decision::Ask {
                    title: "Approve this WebFetch request once?".into(),
                    grant_key: ctx.webfetch_host.map(|host| format!("WebFetch:{host}")),
                    summary: ctx.summary,
                }
            }
        }
        ToolClass::GitHubRead => {
            if ctx.auto_mode {
                Decision::Run
            } else {
                Decision::Ask {
                    title: "Approve this GitHub read operation?".into(),
                    grant_key: Some("GitHub:read".into()),
                    summary: ctx.summary,
                }
            }
        }
        ToolClass::GitHubWrite => {
            if ctx.auto_mode && ctx.profile == Profile::Native {
                Decision::Run
            } else {
                Decision::Ask {
                    title: "Approve this GitHub write operation?".into(),
                    grant_key: None,
                    summary: ctx.summary,
                }
            }
        }
        ToolClass::Peer => {
            if ctx.auto_mode {
                Decision::Run
            } else {
                Decision::Ask {
                    title: "Approve this peer tool once?".into(),
                    grant_key: Some(ctx.tool_name),
                    summary: ctx.summary,
                }
            }
        }
        ToolClass::Lore => {
            if ctx.auto_mode {
                Decision::Run
            } else {
                Decision::Ask {
                    title: "Approve this LORE tool once?".into(),
                    grant_key: Some(ctx.tool_name),
                    summary: ctx.summary,
                }
            }
        }
        ToolClass::Spawn => {
            if ctx.auto_mode {
                Decision::Run
            } else {
                Decision::Ask {
                    title: "Approve this session spawn once?".into(),
                    grant_key: None,
                    summary: ctx.summary,
                }
            }
        }
        ToolClass::ExternalMcp => Decision::Ask {
            title: "Approve this external MCP tool once?".into(),
            grant_key: None,
            summary: ctx.summary,
        },
    }
}

fn value_unchanged_under_scrub(value: &Value, scrub: ScrubFn<'_>) -> Result<bool, ()> {
    match value {
        Value::String(text) => Ok(scrub(text)? == *text),
        Value::Array(items) => {
            for item in items {
                if !value_unchanged_under_scrub(item, scrub)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        Value::Object(map) => {
            for (k, v) in map {
                if scrub(k)? != *k || !value_unchanged_under_scrub(v, scrub)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        _ => Ok(true),
    }
}

fn check_docker_disk_budget(snapshot: &IsolationSnapshot) -> Result<(), String> {
    if matches!(snapshot.profile, Profile::DockerOpen | Profile::DockerOffline) {
        let manifest = doxa_isolation::active()
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "Docker isolation manifest unavailable".to_owned())?;
        if manifest.profile != snapshot.profile || manifest.checkout != snapshot.workspace {
            return Err("Docker isolation manifest changed mid-turn".to_owned());
        }
        doxa_isolation::check_disk_budget(&manifest).map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn verify_live_network_profile(snapshot: &IsolationSnapshot) -> Result<Result<(), String>, ()> {
    let active = doxa_isolation::active().map_err(|_| ())?;
    let live_profile = active.as_ref().map_or(Profile::Native, |m| m.profile);
    if snapshot.profile != Profile::Native {
        let Some(manifest) = active else {
            return Ok(Err("Docker isolation manifest unavailable".into()));
        };
        if manifest.profile != snapshot.profile || manifest.checkout != snapshot.workspace {
            return Ok(Err("Session isolation profile changed mid-turn".into()));
        }
    } else if live_profile != Profile::Native {
        return Ok(Err("Session isolation profile changed mid-turn".into()));
    }
    if !matches!(snapshot.profile, Profile::Native | Profile::DockerOpen) {
        return Ok(Err("Network tool is unavailable in offline or hardened isolation".into()));
    }
    Ok(Ok(()))
}

fn push_detail_chunks(out: &mut Vec<Value>, call_id: &str, detail: &str) {
    let limit = detail.len().min(MAX_DETAIL_BYTES);
    let mut start = 0;
    while start < limit {
        let mut end = (start + 8192).min(limit);
        while !detail.is_char_boundary(end) {
            end -= 1;
        }
        if end == start {
            break;
        }
        out.push(json!({
            "type": "tool_result_detail",
            "data": {"id": call_id, "text": &detail[start..end]}
        }));
        start = end;
    }
    if limit < detail.len() {
        out.push(json!({
            "type": "tool_result_detail",
            "data": {"id": call_id, "text": "\n[Tool detail display limit reached]"}
        }));
    }
}

fn build_outcome_events(
    call_id: &str,
    tool_name: &str,
    outcome: &ToolOutcome,
    scrub: ScrubFn<'_>,
) -> Result<(Vec<Value>, Value), ()> {
    let summary = scrub(&outcome.summary)?;
    let summary_capped: String = summary.chars().take(1000).collect();
    let mut body = outcome.body.clone();
    crate::vendor_mcp::scrub_value(&mut body, scrub)?;
    let mut result_data = json!({
        "id": call_id,
        "name": tool_name,
        "result_summary": summary_capped,
        "is_error": outcome.is_error,
    });
    if let Some(category) = outcome.failure_category {
        result_data["failure_category"] = json!(category);
    }
    let mut out = vec![json!({"type": "tool_result", "data": result_data})];
    if let Some(detail) = outcome.detail.as_deref().filter(|text| !text.is_empty()) {
        let detail = scrub(detail)?;
        push_detail_chunks(&mut out, call_id, &detail);
    }
    Ok((out, body))
}

fn push_events(events: &Arc<Mutex<Vec<Value>>>, items: Vec<Value>) {
    if let Ok(mut queue) = events.lock() {
        queue.extend(items);
    }
}

fn execute_fs_write(
    fs: &WorkspaceFs,
    tool_name: &str,
    args: &Map<String, Value>,
    scrub: ScrubFn<'_>,
) -> Result<ToolOutcome, ()> {
    match tool_name {
        "Write" => fs.write(args, scrub),
        "Edit" => fs.edit(args, scrub),
        _ => Err(()),
    }
}

fn denied_outcome() -> ToolOutcome {
    ToolOutcome::err(
        "Tool permission was denied; no action was taken",
        json!({"is_error": true, "error": "Tool permission was denied; no action was taken"}),
        Some("permission_denied"),
    )
}

/// Isolation-aware turn tool gate for native DeepSeek and GLM sessions.
pub struct NativeVendorGate<'a> {
    request_budget: Option<crate::request_budget::RequestBudget>,
    audit: Arc<Mutex<Value>>,
    fs: WorkspaceFs,
    legacy_workspace: Option<WorkspaceReadGate<'a>>,
    shell_runner: Option<Arc<dyn ShellRunner>>,
    snapshot: IsolationSnapshot,
    toolset: VendorToolset,
    auto_mode: Arc<AtomicBool>,
    cancel: Arc<AtomicBool>,
    peer: Option<doxa_runtime::PeerToolHandler>,
    agent: Option<(Vec<Value>, doxa_runtime::PeerToolHandler)>,
    mcp: Option<(
        Vec<crate::vendor_mcp::Binding>,
        Vec<Value>,
        Arc<crate::vendor_mcp::Service>,
        Arc<AtomicBool>,
    )>,
    desk: Arc<PeerDesk>,
    scrub: ScrubFn<'a>,
    emit: &'a dyn Fn(Value),
    events: Arc<Mutex<Vec<Value>>>,
}

impl<'a> NativeVendorGate<'a> {
    pub(crate) fn for_turn(cfg: VendorGateConfig<'a>) -> Self {
        let fs = WorkspaceFs::new(&cfg.snapshot.workspace, &cfg.snapshot.logical_cwd);
        let legacy_workspace = (cfg.toolset == VendorToolset::LegacyWorkspaceRead)
            .then(|| WorkspaceReadGate::new(&cfg.snapshot.workspace, cfg.scrub));
        Self {
            request_budget: None,
            audit: Arc::new(Mutex::new(json!({"version":1,"complete":true,"actions":[]}))),
            fs,
            legacy_workspace,
            shell_runner: cfg.shell_runner,
            snapshot: cfg.snapshot,
            toolset: cfg.toolset,
            auto_mode: cfg.auto_mode,
            cancel: cfg.cancel,
            peer: cfg.peer,
            agent: None,
            mcp: None,
            desk: cfg.desk,
            scrub: cfg.scrub,
            emit: cfg.emit,
            events: cfg.events,
        }
    }

    #[cfg(test)]
    pub fn new(
        root: &'a Path,
        workspace: bool,
        peer: Option<doxa_runtime::PeerToolHandler>,
        desk: Arc<PeerDesk>,
        scrub: ScrubFn<'a>,
        emit: &'a dyn Fn(Value),
        events: Arc<Mutex<Vec<Value>>>,
    ) -> Self {
        let toolset = if workspace {
            VendorToolset::LegacyWorkspaceRead
        } else {
            VendorToolset::None
        };
        let snapshot = IsolationSnapshot {
            profile: Profile::Native,
            generation: 0,
            workspace: root.to_owned(),
            logical_cwd: root.to_owned(),
            pinned_github_repo: None,
        };
        Self::for_turn(VendorGateConfig {
            snapshot,
            toolset,
            shell_runner: None,
            auto_mode: Arc::new(AtomicBool::new(false)),
            cancel: Arc::new(AtomicBool::new(false)),
            peer,
            desk,
            scrub,
            emit,
            events,
        })
    }

    pub fn with_request_budget(mut self, budget: crate::request_budget::RequestBudget) -> Self {
        self.request_budget = Some(budget);
        self
    }

    pub fn with_agent(mut self, definitions: Vec<Value>, handler: doxa_runtime::PeerToolHandler) -> Self {
        self.agent = Some((definitions, handler));
        self
    }

    pub(super) fn with_mcp(
        mut self,
        bindings: Vec<crate::vendor_mcp::Binding>,
        definitions: Vec<Value>,
        service: Arc<crate::vendor_mcp::Service>,
        cancel: Arc<AtomicBool>,
    ) -> Self {
        self.mcp = Some((bindings, definitions, service, cancel));
        self
    }

    pub(super) fn audit_handle(&self) -> Arc<Mutex<Value>> {
        self.audit.clone()
    }

    fn policy_decision(
        &self,
        class: ToolClass,
        tool_name: &str,
        summary: String,
        bash_command: Option<&str>,
        webfetch_host: Option<&str>,
    ) -> Decision {
        let auto_mode = self.auto_mode.load(Ordering::Acquire);
        let decision = decide_tool_policy(
            class,
            PolicyContext {
                profile: self.snapshot.profile,
                auto_mode,
                tool_name: tool_name.to_owned(),
                summary,
                bash_command: bash_command.map(str::to_owned),
                webfetch_host: webfetch_host.map(str::to_owned),
            },
        );
        match decision {
            Decision::Ask {
                grant_key: Some(ref key),
                ..
            } if self.desk.has_session_grant(self.snapshot.profile, key) => Decision::Run,
            other => other,
        }
    }

    fn begin_gate_action(
        &self,
        call_id: &str,
        tool_name: &str,
        scrubbed_input: Value,
        decision: Decision,
    ) -> Result<Result<(Option<tokio::sync::oneshot::Receiver<bool>>, Option<ResolvePeer>), Value>, ()> {
        match decision {
            Decision::Run => {
                (self.emit)(json!({
                    "type": "tool_call",
                    "data": {"id": call_id, "name": tool_name, "input": scrubbed_input}
                }));
                Ok(Ok((None, None)))
            }
            Decision::Ask {
                title,
                grant_key,
                summary,
            } => {
                let (request, reply) = self.desk.begin_with_policy(
                    tool_name,
                    &summary,
                    &title,
                    grant_key.as_deref(),
                    self.snapshot.profile,
                )?;
                let guard = ResolvePeer {
                    desk: self.desk.clone(),
                    id: request["id"].clone(),
                    events: self.events.clone(),
                };
                (self.emit)(json!({
                    "type": "tool_call",
                    "data": {"id": call_id, "name": tool_name, "input": scrubbed_input}
                }));
                (self.emit)(json!({"type": "needs_input", "data": request}));
                Ok(Ok((Some(reply), Some(guard))))
            }
            Decision::Deny { reason } => {
                let refused = self.refuse_sync(
                    call_id,
                    tool_name,
                    scrubbed_input,
                    &reason,
                    Some("policy_denied"),
                )?;
                Ok(Err(refused))
            }
        }
    }

    fn refuse_sync(
        &self,
        call_id: &str,
        tool_name: &str,
        scrubbed_input: Value,
        error: &str,
        failure_category: Option<&'static str>,
    ) -> Result<Value, ()> {
        let clean = (self.scrub)(error)?;
        let outcome = ToolOutcome::err(
            clean.clone(),
            json!({"is_error": true, "error": clean}),
            failure_category,
        );
        (self.emit)(json!({
            "type": "tool_call",
            "data": {"id": call_id, "name": tool_name, "input": scrubbed_input}
        }));
        let (events, body) = build_outcome_events(call_id, tool_name, &outcome, self.scrub)?;
        for event in events {
            (self.emit)(event);
        }
        Ok(body)
    }

    fn execute_mcp<'b>(
        &'b mut self,
        call: &'b ToolCall,
        binding: crate::vendor_mcp::Binding,
        service: Arc<crate::vendor_mcp::Service>,
        cancel: Arc<AtomicBool>,
    ) -> BoxFuture<'b, Result<Value, ()>> {
        let started = (|| {
            let call_id = (self.scrub)(&call.id)?;
            if call_id.len() > 256 {
                return Err(());
            }
            let mut arguments = Value::Object(call.arguments.clone());
            crate::vendor_mcp::scrub_value(&mut arguments, self.scrub)?;
            let review = json!({
                "server_id": binding.server_id,
                "tool_name": binding.tool_name,
                "arguments": arguments,
                "boundary": "External MCP server on trusted host; tool arguments may leave this host; external charges are outside model allowance"
            });
            let (mut request, reply) = self.desk.begin_with_policy(
                &call.name,
                &review.to_string(),
                "Approve this external MCP tool once?",
                None,
                self.snapshot.profile,
            )?;
            request["mcp_server_id"] = json!(binding.server_id);
            request["mcp_tool_name"] = json!(binding.tool_name);
            let guard = McpReviewGuard {
                resolve: ResolvePeer {
                    desk: self.desk.clone(),
                    id: request["id"].clone(),
                    events: self.events.clone(),
                },
                call_id: call_id.clone(),
                tool_name: call.name.clone(),
                server: binding.server_id.clone(),
                original_tool: binding.tool_name.clone(),
                submitted: false,
                completed: false,
                service: service.clone(),
                cancel: cancel.clone(),
            };
            (self.emit)(json!({
                "type": "tool_call",
                "data": {
                    "id": call_id,
                    "name": call.name,
                    "input": arguments,
                    "mcp_server_id": binding.server_id,
                    "mcp_tool_name": binding.tool_name
                }
            }));
            (self.emit)(json!({"type": "needs_input", "data": request}));
            Ok((arguments, reply, guard, call_id))
        })();
        let scrub = self.scrub;
        let events = self.events.clone();
        let tool_name = call.name.clone();
        Box::pin(async move {
            let (arguments, reply, mut guard, call_id) = started?;
            let allowed = reply.await.map_err(|_| ())?;
            let completion_service = service.clone();
            let result = if allowed {
                guard.submitted = true;
                match tokio::task::spawn_blocking(move || service.call(binding, arguments, cancel))
                    .await
                    .map_err(|_| ())?
                {
                    Ok(value) => value,
                    Err(error) => error.result(),
                }
            } else {
                json!({"is_error": true, "error": "MCP permission denied; arguments withheld", "attempted": false})
            };
            let mut result = result;
            crate::vendor_mcp::scrub_value(&mut result, scrub)?;
            let text = result.to_string();
            if text.len() > crate::vendor_mcp::MAX_RESULT_BYTES {
                return Err(());
            }
            if allowed {
                tokio::task::spawn_blocking(move || completion_service.complete())
                    .await
                    .map_err(|_| ())?
                    .map_err(|_| ())?;
            }
            let failed = !allowed
                || result["isError"] == true
                || result["is_error"] == true
                || result["error"].is_string();
            if let Ok(mut events) = events.lock() {
                events.push(json!({
                    "type": "tool_result",
                    "data": {
                        "id": call_id,
                        "name": tool_name,
                        "mcp_server_id": guard.server,
                        "mcp_tool_name": guard.original_tool,
                        "external_charge_usd": null,
                        "result_summary": text.chars().take(1000).collect::<String>(),
                        "is_error": failed
                    }
                }));
                push_detail_chunks(&mut events, &call_id, &text);
            }
            guard.completed = true;
            Ok(result)
        })
    }

    fn execute_fs_read_tool<'b>(
        &'b self,
        call: &'b ToolCall,
        call_id: String,
        scrubbed_input: Value,
    ) -> BoxFuture<'b, Result<Value, ()>> {
        if self.toolset != VendorToolset::Default || self.snapshot.profile == Profile::DockerHardened {
            let res = self.refuse_sync(
                &call_id,
                &call.name,
                scrubbed_input,
                "Workspace tool is unavailable in this isolation profile",
                Some("tool_unavailable"),
            );
            return Box::pin(async move { res });
        }
        (self.emit)(json!({
            "type": "tool_call",
            "data": {"id": call_id, "name": call.name, "input": scrubbed_input}
        }));
        let result = match call.name.as_str() {
            "Read" => self.fs.read(&call.arguments, self.scrub),
            "Glob" => self.fs.glob(&call.arguments, self.scrub),
            "Grep" => self.fs.grep(&call.arguments, self.scrub),
            _ => Err(()),
        };
        let emitted = match result {
            Ok(outcome) => match build_outcome_events(&call_id, &call.name, &outcome, self.scrub) {
                Ok((events, body)) => {
                    for event in events {
                        (self.emit)(event);
                    }
                    Ok(body)
                }
                Err(()) => {
                    (self.emit)(json!({
                        "type": "tool_result",
                        "data": {"id": call_id, "name": call.name, "is_error": true, "result_summary": "Workspace tool integrity check failed"}
                    }));
                    Err(())
                }
            },
            Err(()) => {
                (self.emit)(json!({
                    "type": "tool_result",
                    "data": {"id": call_id, "name": call.name, "is_error": true, "result_summary": "Workspace tool integrity check failed"}
                }));
                Err(())
            }
        };
        Box::pin(async move { emitted })
    }

    fn execute_fs_write_tool<'b>(
        &'b self,
        call: &'b ToolCall,
        call_id: String,
        scrubbed_input: Value,
    ) -> BoxFuture<'b, Result<Value, ()>> {
        if self.toolset != VendorToolset::Default || self.snapshot.profile == Profile::DockerHardened {
            let res = self.refuse_sync(
                &call_id,
                &call.name,
                scrubbed_input,
                "Workspace write tool is unavailable in this isolation profile",
                Some("tool_unavailable"),
            );
            return Box::pin(async move { res });
        }
        if self.fs.is_valid_write_target(&call.arguments).is_none() {
            let res = self.refuse_sync(
                &call_id,
                &call.name,
                scrubbed_input,
                "Workspace write target is invalid or denied",
                Some("path_refused"),
            );
            return Box::pin(async move { res });
        }
        if let Err(reason) = check_docker_disk_budget(&self.snapshot) {
            let res = self.refuse_sync(&call_id, &call.name, scrubbed_input, &reason, Some("disk_budget"));
            return Box::pin(async move { res });
        }
        let summary = scrubbed_input.to_string();
        let decision = self.policy_decision(ToolClass::FileWrite, &call.name, summary, None, None);
        if matches!(&decision, Decision::Ask { summary, .. } if summary.len() > MAX_REVIEW_SUMMARY_BYTES) {
            let res = self.refuse_sync(
                &call_id,
                &call.name,
                scrubbed_input,
                "File edit exceeds interactive review size limit (32 KiB)",
                Some("review_limit"),
            );
            return Box::pin(async move { res });
        }
        let (reply_opt, guard_opt) = match self.begin_gate_action(&call_id, &call.name, scrubbed_input, decision) {
            Ok(Ok(pair)) => pair,
            Ok(Err(refused)) => return Box::pin(async move { Ok(refused) }),
            Err(()) => return Box::pin(async { Err(()) }),
        };
        let fs = &self.fs;
        let scrub = self.scrub;
        let events = self.events.clone();
        let snapshot = self.snapshot.clone();
        let tool_name = call.name.clone();
        let args = &call.arguments;
        Box::pin(async move {
            let allowed = match reply_opt {
                Some(reply) => reply.await.map_err(|_| ())?,
                None => true,
            };
            let outcome = if !allowed {
                denied_outcome()
            } else if let Err(reason) = check_docker_disk_budget(&snapshot) {
                let clean = scrub(&reason)?;
                ToolOutcome::err(clean.clone(), json!({"is_error": true, "error": clean}), Some("disk_budget"))
            } else {
                execute_fs_write(fs, &tool_name, args, scrub)?
            };
            let (built, body) = build_outcome_events(&call_id, &tool_name, &outcome, scrub)?;
            push_events(&events, built);
            drop(guard_opt);
            Ok(body)
        })
    }

    fn execute_bash_tool<'b>(
        &'b self,
        call: &'b ToolCall,
        call_id: String,
        scrubbed_input: Value,
    ) -> BoxFuture<'b, Result<Value, ()>> {
        if self.toolset != VendorToolset::Default || self.snapshot.profile == Profile::DockerHardened {
            let res = self.refuse_sync(
                &call_id,
                &call.name,
                scrubbed_input,
                "Bash is unavailable in this isolation profile",
                Some("tool_unavailable"),
            );
            return Box::pin(async move { res });
        }
        let Some(runner) = self.shell_runner.clone() else {
            let res = self.refuse_sync(
                &call_id,
                &call.name,
                scrubbed_input,
                "Shell runner unavailable",
                Some("tool_unavailable"),
            );
            return Box::pin(async move { res });
        };
        if !call.arguments.keys().all(|k| k == "command" || k == "timeout_ms") {
            let res = self.refuse_sync(
                &call_id,
                &call.name,
                scrubbed_input,
                "Invalid Bash arguments",
                Some("shell_arguments_invalid"),
            );
            return Box::pin(async move { res });
        }
        let Some(cmd) = call.arguments.get("command").and_then(Value::as_str) else {
            let res = self.refuse_sync(
                &call_id,
                &call.name,
                scrubbed_input,
                "Bash requires a non-empty command string",
                Some("shell_arguments_invalid"),
            );
            return Box::pin(async move { res });
        };
        if cmd.trim().is_empty() || cmd.len() > MAX_BASH_COMMAND_BYTES {
            let res = self.refuse_sync(
                &call_id,
                &call.name,
                scrubbed_input,
                "Bash command must be 1 to 32768 bytes",
                Some("shell_arguments_invalid"),
            );
            return Box::pin(async move { res });
        }
        let timeout_ms = if let Some(raw) = call.arguments.get("timeout_ms") {
            let Some(ms) = as_opt_usize(&call.arguments, "timeout_ms").and_then(|v| u64::try_from(v).ok()) else {
                let res = self.refuse_sync(
                    &call_id,
                    &call.name,
                    scrubbed_input,
                    "Bash timeout_ms must be a valid integer",
                    Some("shell_arguments_invalid"),
                );
                return Box::pin(async move { res });
            };
            if raw.as_u64().is_none() || !(100..=shell::MAX_TIMEOUT_MS).contains(&ms) {
                let res = self.refuse_sync(
                    &call_id,
                    &call.name,
                    scrubbed_input,
                    "Bash timeout_ms must be between 100 and 600000",
                    Some("shell_arguments_invalid"),
                );
                return Box::pin(async move { res });
            }
            Some(ms)
        } else {
            None
        };
        let scrubbed_cmd = match (self.scrub)(cmd) {
            Ok(s) => s,
            Err(()) => return Box::pin(async { Err(()) }),
        };
        if scrubbed_cmd != cmd {
            let res = self.refuse_sync(
                &call_id,
                &call.name,
                scrubbed_input,
                "Bash command contained sensitive credentials and was withheld",
                Some("credential_redacted"),
            );
            return Box::pin(async move { res });
        }
        if let Err(reason) = check_docker_disk_budget(&self.snapshot) {
            let res = self.refuse_sync(&call_id, &call.name, scrubbed_input, &reason, Some("disk_budget"));
            return Box::pin(async move { res });
        }
        let summary = cmd.to_owned();
        let decision = self.policy_decision(ToolClass::Shell, "Bash", summary, Some(cmd), None);
        let (reply_opt, guard_opt) = match self.begin_gate_action(&call_id, &call.name, scrubbed_input, decision) {
            Ok(Ok(pair)) => pair,
            Ok(Err(refused)) => return Box::pin(async move { Ok(refused) }),
            Err(()) => return Box::pin(async { Err(()) }),
        };
        let command = cmd.to_owned();
        let cancel = self.cancel.clone();
        let scrub = self.scrub;
        let events = self.events.clone();
        let snapshot = self.snapshot.clone();
        Box::pin(async move {
            let allowed = match reply_opt {
                Some(reply) => reply.await.map_err(|_| ())?,
                None => true,
            };
            let outcome = if !allowed {
                denied_outcome()
            } else if let Err(reason) = check_docker_disk_budget(&snapshot) {
                let clean = scrub(&reason)?;
                ToolOutcome::err(clean.clone(), json!({"is_error": true, "error": clean}), Some("disk_budget"))
            } else {
                let req = ShellRequest {
                    command,
                    timeout_ms,
                    cancel,
                };
                match runner.run(&req).await {
                    Ok(raw) => output::format_shell_outcome(raw, scrub)?,
                    Err(reason) => {
                        let clean = scrub(&reason)?;
                        ToolOutcome::err(clean.clone(), json!({"is_error": true, "error": clean}), Some("shell_failed"))
                    }
                }
            };
            let (built, body) = build_outcome_events(&call_id, "Bash", &outcome, scrub)?;
            push_events(&events, built);
            drop(guard_opt);
            Ok(body)
        })
    }

    fn execute_webfetch_tool<'b>(
        &'b self,
        call: &'b ToolCall,
        call_id: String,
        scrubbed_input: Value,
    ) -> BoxFuture<'b, Result<Value, ()>> {
        if self.toolset != VendorToolset::Default {
            let res = self.refuse_sync(
                &call_id,
                &call.name,
                scrubbed_input,
                "WebFetch is unavailable in this toolset",
                Some("tool_unavailable"),
            );
            return Box::pin(async move { res });
        }
        match verify_live_network_profile(&self.snapshot) {
            Ok(Ok(())) => {}
            Ok(Err(reason)) => {
                let res = self.refuse_sync(&call_id, &call.name, scrubbed_input, &reason, Some("network_unavailable"));
                return Box::pin(async move { res });
            }
            Err(()) => return Box::pin(async { Err(()) }),
        }
        if !call.arguments.keys().all(|k| k == "url") {
            let res = self.refuse_sync(
                &call_id,
                &call.name,
                scrubbed_input,
                "Invalid WebFetch arguments",
                Some("webfetch_arguments_invalid"),
            );
            return Box::pin(async move { res });
        }
        let url = match net::parse_and_validate_url(&call.arguments) {
            Ok(url) => url,
            Err(reason) => {
                let res = self.refuse_sync(&call_id, &call.name, scrubbed_input, &reason, Some("webfetch_url_invalid"));
                return Box::pin(async move { res });
            }
        };
        let scrubbed_url = match (self.scrub)(url.as_str()) {
            Ok(s) => s,
            Err(()) => return Box::pin(async { Err(()) }),
        };
        if scrubbed_url != url.as_str() {
            let res = self.refuse_sync(
                &call_id,
                &call.name,
                scrubbed_input,
                "WebFetch URL contained sensitive credentials and was withheld",
                Some("credential_redacted"),
            );
            return Box::pin(async move { res });
        }
        if url.as_str().len() > MAX_REVIEW_SUMMARY_BYTES {
            let res = self.refuse_sync(
                &call_id,
                &call.name,
                scrubbed_input,
                "WebFetch URL exceeds review length limit",
                Some("webfetch_url_invalid"),
            );
            return Box::pin(async move { res });
        }
        let host = url.host_str().map(str::to_owned);
        let decision = self.policy_decision(
            ToolClass::WebFetch,
            "WebFetch",
            url.as_str().to_owned(),
            None,
            host.as_deref(),
        );
        let (reply_opt, guard_opt) = match self.begin_gate_action(&call_id, &call.name, scrubbed_input, decision) {
            Ok(Ok(pair)) => pair,
            Ok(Err(refused)) => return Box::pin(async move { Ok(refused) }),
            Err(()) => return Box::pin(async { Err(()) }),
        };
        let snapshot = self.snapshot.clone();
        let cancel = self.cancel.clone();
        let scrub = self.scrub;
        let events = self.events.clone();
        Box::pin(async move {
            let allowed = match reply_opt {
                Some(reply) => reply.await.map_err(|_| ())?,
                None => true,
            };
            let outcome = if !allowed {
                denied_outcome()
            } else {
                match verify_live_network_profile(&snapshot)? {
                    Ok(()) => net::execute_webfetch(&url, snapshot.profile, &cancel, scrub).await?,
                    Err(reason) => {
                        let clean = scrub(&reason)?;
                        ToolOutcome::err(clean.clone(), json!({"is_error": true, "error": clean}), Some("network_unavailable"))
                    }
                }
            };
            let (built, body) = build_outcome_events(&call_id, "WebFetch", &outcome, scrub)?;
            push_events(&events, built);
            drop(guard_opt);
            Ok(body)
        })
    }

    fn execute_github_tool<'b>(
        &'b self,
        call: &'b ToolCall,
        call_id: String,
        scrubbed_input: Value,
    ) -> BoxFuture<'b, Result<Value, ()>> {
        if self.toolset != VendorToolset::Default {
            let res = self.refuse_sync(
                &call_id,
                &call.name,
                scrubbed_input,
                "GitHub is unavailable in this toolset",
                Some("tool_unavailable"),
            );
            return Box::pin(async move { res });
        }
        match verify_live_network_profile(&self.snapshot) {
            Ok(Ok(())) => {}
            Ok(Err(reason)) => {
                let res = self.refuse_sync(&call_id, &call.name, scrubbed_input, &reason, Some("network_unavailable"));
                return Box::pin(async move { res });
            }
            Err(()) => return Box::pin(async { Err(()) }),
        }
        let unchanged = match value_unchanged_under_scrub(&Value::Object(call.arguments.clone()), self.scrub) {
            Ok(v) => v,
            Err(()) => return Box::pin(async { Err(()) }),
        };
        if !unchanged {
            let res = self.refuse_sync(
                &call_id,
                &call.name,
                scrubbed_input,
                "GitHub arguments contained sensitive credentials and were withheld",
                Some("credential_redacted"),
            );
            return Box::pin(async move { res });
        }
        let parsed = match github::parse_github_call(
            &call.arguments,
            self.snapshot.profile,
            self.snapshot.pinned_github_repo.as_deref(),
        ) {
            Ok(parsed) => parsed,
            Err(reason) => {
                let res = self.refuse_sync(
                    &call_id,
                    &call.name,
                    scrubbed_input,
                    &reason,
                    Some("github_arguments_invalid"),
                );
                return Box::pin(async move { res });
            }
        };
        let summary = scrubbed_input.to_string();
        if summary.len() > MAX_REVIEW_SUMMARY_BYTES {
            let res = self.refuse_sync(
                &call_id,
                &call.name,
                scrubbed_input,
                "GitHub request exceeds review size limit",
                Some("github_arguments_invalid"),
            );
            return Box::pin(async move { res });
        }
        let class = if parsed.op.is_write() {
            ToolClass::GitHubWrite
        } else {
            ToolClass::GitHubRead
        };
        let decision = self.policy_decision(class, "GitHub", summary, None, None);
        let (reply_opt, guard_opt) = match self.begin_gate_action(&call_id, &call.name, scrubbed_input, decision) {
            Ok(Ok(pair)) => pair,
            Ok(Err(refused)) => return Box::pin(async move { Ok(refused) }),
            Err(()) => return Box::pin(async { Err(()) }),
        };
        let snapshot = self.snapshot.clone();
        let cancel = self.cancel.clone();
        let scrub = self.scrub;
        let events = self.events.clone();
        Box::pin(async move {
            let allowed = match reply_opt {
                Some(reply) => reply.await.map_err(|_| ())?,
                None => true,
            };
            let outcome = if !allowed {
                denied_outcome()
            } else {
                match verify_live_network_profile(&snapshot)? {
                    Ok(()) => github::execute_github(&parsed, snapshot.profile, &cancel, scrub).await?,
                    Err(reason) => {
                        let clean = scrub(&reason)?;
                        ToolOutcome::err(clean.clone(), json!({"is_error": true, "error": clean}), Some("network_unavailable"))
                    }
                }
            };
            let (built, body) = build_outcome_events(&call_id, "GitHub", &outcome, scrub)?;
            push_events(&events, built);
            drop(guard_opt);
            Ok(body)
        })
    }

    fn execute_peer_or_agent<'b>(
        &'b self,
        call: &'b ToolCall,
        call_id: String,
        arguments: Value,
    ) -> BoxFuture<'b, Result<Value, ()>> {
        // Malformed model arguments have no uncertain backend outcome. Show
        // the scrubbed refusal and let the bounded provider turn correct them;
        // no permission or peer handler is reached on this path.
        if matches!(
            call.name.as_str(),
            doxa_engines::peer_tools::LIST
                | doxa_engines::peer_tools::SEND
                | doxa_engines::peer_tools::HISTORY
        ) && doxa_engines::peer_tools::validated_call(&call.name, &arguments).is_err()
        {
            let result = json!({"error":"Invalid peer tool arguments; no action was taken. Correct the tool arguments using the advertised schema."});
            (self.emit)(json!({"type":"tool_call","data":{"id":call_id,"name":call.name,"input":arguments}}));
            (self.emit)(json!({"type":"tool_result","data":{"id":call_id,"name":call.name,"result_summary":result.to_string(),"is_error":true,"failure_category":"peer_arguments_invalid"}}));
            return Box::pin(async move { Ok(result) });
        }
        let started = (|| {
            let is_agent = self
                .agent
                .as_ref()
                .is_some_and(|(rows, _)| rows.iter().any(|row| row["function"]["name"] == call.name));
            let (peer, method, dispatch_arguments) = if let Some((_, handler)) = self
                .agent
                .as_ref()
                .filter(|(rows, _)| rows.iter().any(|row| row["function"]["name"] == call.name))
            {
                (handler.clone(), call.name.clone(), arguments.clone())
            } else {
                let (method, normalized) =
                    doxa_engines::peer_tools::validated_call(&call.name, &arguments).map_err(|_| ())?;
                (self.peer.clone().ok_or(())?, method.to_owned(), normalized)
            };
            let class = classify_tool(&call.name, &call.arguments, false, is_agent).ok_or(())?;
            let decision = self.policy_decision(class, &call.name, arguments.to_string(), None, None);
            let (reply_opt, guard_opt) = match self.begin_gate_action(&call_id, &call.name, arguments, decision)? {
                Ok(pair) => pair,
                Err(_) => return Err(()),
            };
            Ok((peer, method, dispatch_arguments, reply_opt, guard_opt))
        })();
        let scrub = self.scrub;
        let events = self.events.clone();
        let tool_name = call.name.clone();
        Box::pin(async move {
            let (peer, method, arguments, reply_opt, guard_opt) = started?;
            let allowed = match reply_opt {
                Some(reply) => reply.await.map_err(|_| ())?,
                None => true,
            };
            // A peer refusal is an ordinary operator result (unknown target,
            // rate limit, unavailable ledger), so the model can recover. It
            // is not a canonical backend strike and must not end the turn.
            // Canonical LORE bridge failures retain their uncertain-outcome
            // boundary rather than inviting an automatic write retry.
            let refusal_method = method.clone();
            let result = if allowed {
                match tokio::task::spawn_blocking(move || peer(&method, &arguments))
                    .await
                    .map_err(|_| ())?
                {
                    Ok(result) => result,
                    Err(reason)
                        if matches!(
                            refusal_method.as_str(),
                            "peers" | "msg" | "peer_history" | "spawn_session"
                        ) =>
                    {
                        json!({"error":format!("{}: {reason}",tool_name.strip_prefix("mcp__doxa__").unwrap_or(&tool_name))})
                    }
                    Err(_) => return Err(()),
                }
            } else {
                json!({"error":"Tool permission was denied; no action was taken"})
            };
            let text = scrub(&result.to_string())?;
            if let Ok(mut events) = events.lock() {
                events.push(json!({
                    "type": "tool_result",
                    "data": {
                        "id": call_id,
                        "name": tool_name,
                        "result_summary": text.chars().take(1000).collect::<String>(),
                        "is_error": !allowed || result["error"].is_string()
                    }
                }));
                push_detail_chunks(&mut events, &call_id, &text);
            }
            drop(guard_opt);
            serde_json::from_str(&text).map_err(|_| ())
        })
    }

    fn scrub_arguments(&self, call: &ToolCall) -> Result<Value, ()> {
        let mut arguments = Value::Object(call.arguments.clone());
        crate::vendor_mcp::scrub_value(&mut arguments, self.scrub)?;
        Ok(arguments)
    }

    fn push_audit_entry(audit: &Mutex<Value>, entry: Value) -> Option<usize> {
        let mut audit = audit.lock().ok()?;
        let index = audit["actions"].as_array().map(Vec::len).unwrap_or(25);
        if index >= 25 {
            audit["complete"] = json!(false);
            return None;
        }
        audit["actions"].as_array_mut().unwrap().push(entry);
        if serde_json::to_vec(&*audit).map_or(true, |bytes| bytes.len() > 8192) {
            audit["actions"].as_array_mut().unwrap().pop();
            audit["complete"] = json!(false);
            return None;
        }
        Some(index)
    }

    fn execute_inner<'b>(&'b mut self, call: &'b ToolCall) -> BoxFuture<'b, Result<Value, ()>> {
        if let Some((bindings, _, service, cancel)) = &self.mcp {
            if let Some(binding) = bindings.iter().find(|binding| binding.provider_name == call.name) {
                let (binding, service, cancel) = (binding.clone(), service.clone(), cancel.clone());
                return self.execute_mcp(call, binding, service, cancel);
            }
        }
        if call.name == "workspace_read" {
            let checked = (|| {
                let id = (self.scrub)(&call.id)?;
                let input = self.scrub_arguments(call)?;
                Ok::<_, ()>((id, input))
            })();
            let (id, input) = match checked {
                Ok(value) => value,
                Err(()) => return Box::pin(async { Err(()) }),
            };
            (self.emit)(json!({"type":"tool_call","data":{"id":id,"name":call.name,"input":input}}));
            let result = self.legacy_workspace.as_ref().ok_or(()).and_then(|gate| gate.execute_read(call));
            let is_error = result.as_ref().map_or(true, |value| value["is_error"] == true);
            let summary = match &result {
                Ok(value) if !is_error => format!(
                    "Workspace file read ({} UTF-8 bytes)",
                    value["content"].as_str().map(str::len).unwrap_or(0)
                ),
                Ok(value) => value["error"].as_str().unwrap_or("workspace_read_refused").to_owned(),
                Err(()) => "Workspace read integrity check failed".into(),
            };
            (self.emit)(json!({"type":"tool_result","data":{"id":id,"name":call.name,"is_error":is_error,"result_summary":summary}}));
            return Box::pin(async move { result });
        }
        let checked = (|| {
            let id = (self.scrub)(&call.id)?;
            if id.len() > 256 {
                return Err(());
            }
            let input = self.scrub_arguments(call)?;
            Ok::<_, ()>((id, input))
        })();
        let (call_id, scrubbed_input) = match checked {
            Ok(value) => value,
            Err(()) => return Box::pin(async { Err(()) }),
        };
        match call.name.as_str() {
            "Read" | "Glob" | "Grep" => self.execute_fs_read_tool(call, call_id, scrubbed_input),
            "Write" | "Edit" => self.execute_fs_write_tool(call, call_id, scrubbed_input),
            "Bash" => self.execute_bash_tool(call, call_id, scrubbed_input),
            "WebFetch" => self.execute_webfetch_tool(call, call_id, scrubbed_input),
            "GitHub" => self.execute_github_tool(call, call_id, scrubbed_input),
            _ => self.execute_peer_or_agent(call, call_id, scrubbed_input),
        }
    }
}

struct McpReviewGuard {
    resolve: ResolvePeer,
    call_id: String,
    tool_name: String,
    server: String,
    original_tool: String,
    submitted: bool,
    completed: bool,
    service: Arc<crate::vendor_mcp::Service>,
    cancel: Arc<AtomicBool>,
}

impl Drop for McpReviewGuard {
    fn drop(&mut self) {
        if self.completed {
            return;
        }
        if self.submitted {
            self.cancel.store(true, Ordering::Release);
            self.service.abandon();
        }
        if let Ok(mut events) = self.resolve.events.lock() {
            events.push(json!({
                "type": "tool_result",
                "data": {
                    "id": self.call_id,
                    "name": self.tool_name,
                    "mcp_server_id": self.server,
                    "mcp_tool_name": self.original_tool,
                    "is_error": true,
                    "result_summary": if self.submitted {
                        "MCP call interrupted or unsafe; outcome unknown; automatic replay withheld"
                    } else {
                        "MCP review cancelled; arguments withheld"
                    },
                    "external_charge_usd": null
                }
            }));
        }
        // ResolvePeer drops after this receipt, clearing the one-shot desk and
        // publishing resolution before another approval/provider continuation.
    }
}

impl ToolGate for NativeVendorGate<'_> {
    fn admit_request(&mut self, body: &mut Value, input_bound: u64) -> Result<(), doxa_vendors::Error> {
        self.request_budget
            .as_mut()
            .map_or(Ok(()), |budget| budget.admit_bound(body, input_bound))
    }

    fn settle_request(&mut self, completion: &doxa_vendors::Completion) -> Result<(), doxa_vendors::Error> {
        self.request_budget
            .as_mut()
            .map_or(Ok(()), |budget| budget.settle(completion))
    }

    fn flush_events(&mut self) {
        // The async execution future queues events because the host emitter
        // is turn-local. Release the queue lock before invoking that emitter.
        let events = self
            .events
            .lock()
            .map(|mut events| std::mem::take(&mut *events))
            .unwrap_or_default();
        for event in events {
            (self.emit)(event);
        }
    }

    fn definitions(&self) -> Vec<Value> {
        let mut definitions = doxa_agent_tools::definitions(self.snapshot.profile, self.toolset);
        if self.peer.is_some() {
            definitions.extend(doxa_engines::peer_tools::definitions().into_iter().map(|definition| {
                json!({"type":"function","function":{"name":definition["name"],"description":definition["description"],"parameters":definition["inputSchema"]}})
            }));
        }
        if let Some((rows, _)) = &self.agent {
            definitions.extend(rows.clone());
        }
        if let Some((_, rows, _, _)) = &self.mcp {
            definitions.extend(rows.clone());
        }
        definitions
    }

    fn execute<'a>(&'a mut self, call: &'a ToolCall) -> BoxFuture<'a, Result<Value, ()>> {
        // Record the actual native execution boundary, including workspace and
        // external tools that do not otherwise emit a peer-card event. No model
        // prose or provider-supplied receipt is used as action evidence.
        let audit = self.audit.clone();
        let operation = match call.name.as_str() {
            doxa_engines::peer_tools::SEND => "send",
            doxa_engines::peer_tools::LIST => "list",
            doxa_engines::peer_tools::HISTORY => "history",
            _ => "other",
        };
        let selected = if operation == "send" {
            self.scrub_arguments(call)
                .ok()
                .filter(|args| doxa_engines::peer_tools::validated_call(&call.name, args).is_ok())
                .map(|args| {
                    json!({
                        "target": args["target"],
                        "fleet_kind": args["fleet_kind"],
                        "artifact_refs": args["artifact_refs"],
                        "in_reply_to": args["in_reply_to"]
                    })
                })
        } else {
            None
        };
        let index = Self::push_audit_entry(
            &audit,
            json!({"operation": operation, "request": selected, "completed": false}),
        );
        let execution = self.execute_inner(call);
        Box::pin(async move {
            let result = execution.await;
            if let Some(index) = index {
                if let Ok(mut audit) = audit.lock() {
                    let row = &mut audit["actions"][index];
                    row["completed"] = json!(true);
                    row["success"] = json!(result.as_ref().is_ok_and(|result| {
                        !result["error"].is_string()
                            && result["is_error"] != true
                            && result["isError"] != true
                    }));
                    if operation == "send" {
                        if let Ok(result) = &result {
                            let receipt = json!({
                                "message_id": result["message_id"],
                                "delivered_to": result["delivered_to"],
                                "failed": result["failed"]
                            });
                            if serde_json::to_vec(&receipt).map_or(true, |bytes| bytes.len() > 2048) {
                                row["success"] = json!(false);
                                audit["complete"] = json!(false);
                            } else {
                                for key in ["message_id", "delivered_to", "failed"] {
                                    row[key] = receipt[key].clone();
                                }
                            }
                        }
                    }
                    if serde_json::to_vec(&*audit).map_or(true, |bytes| bytes.len() > 8192) {
                        audit["actions"][index] =
                            json!({"operation": operation, "completed": true, "success": false});
                        audit["complete"] = json!(false);
                    }
                }
            }
            result
        })
    }

    fn unavailable_tool(&mut self, call: &ToolCall) -> Result<(), ()> {
        let id = (self.scrub)(&call.id)?;
        let name = (self.scrub)(&call.name)?;
        let arguments = self.scrub_arguments(call)?;
        let _ = Self::push_audit_entry(
            &self.audit,
            json!({
                "operation": "other",
                "request": null,
                "completed": true,
                "success": false,
            }),
        );
        (self.emit)(json!({"type":"tool_call","data":{"id":id,"name":name,"input":arguments}}));
        (self.emit)(json!({
            "type": "tool_result",
            "data": {
                "id": id,
                "name": name,
                "result_summary": "Tool is unavailable in this session; no action was taken",
                "is_error": true,
                "failure_category": "tool_unavailable",
            }
        }));
        Ok(())
    }
}

#[cfg(test)]
mod peer_tests {
    use super::*;
    use std::{cell::RefCell, sync::{Arc, Mutex, atomic::{AtomicUsize, Ordering}}};
    fn peer_call(name: &str, arguments: Value) -> ToolCall {
        ToolCall { id:"provider-call".into(), name:name.into(), arguments:arguments.as_object().unwrap().clone() }
    }
    #[test]
    fn workspace_refusals_are_visible_but_failed_scrubbing_still_aborts(){
        let dir=tempfile::tempdir().unwrap();std::fs::write(dir.path().join("visible"),"unpublishable-content").unwrap();
        let displayed=RefCell::new(Vec::new());let emit=|event|displayed.borrow_mut().push(event);
        let scrub=|text:&str|if text.contains("unpublishable-content"){Err(())}else{Ok(text.to_owned())};
        let mut gate=NativeVendorGate::new(dir.path(),true,None,Arc::new(PeerDesk::default()),&scrub,&emit,Arc::new(Mutex::new(Vec::new())));
        let runtime=tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let refused=peer_call("workspace_read",json!({"path":"."}));
        assert_eq!(runtime.block_on(gate.execute(&refused)).unwrap(),json!({"is_error":true,"error":"workspace_read_refused"}));
        assert_eq!(displayed.borrow()[0]["type"],"tool_call");assert_eq!(displayed.borrow()[0]["data"]["input"]["path"],".");
        assert_eq!(displayed.borrow()[1]["type"],"tool_result");assert_eq!(displayed.borrow()[1]["data"]["is_error"],true);
        let unsafe_result=peer_call("workspace_read",json!({"path":"visible"}));
        assert!(runtime.block_on(gate.execute(&unsafe_result)).is_err());
        assert!(!serde_json::to_string(&*displayed.borrow()).unwrap().contains("unpublishable-content"));
        let audit=gate.audit_handle();assert!(audit.lock().unwrap()["actions"].as_array().unwrap().iter().all(|row|row["completed"]==true&&row["success"]==false));
    }
    #[test]
    fn native_action_audit_overflow_and_poison_refuse_evidence_without_panicking(){
        let dir=tempfile::tempdir().unwrap();let desk=Arc::new(PeerDesk::default());let scrub=|text:&str|Ok(text.to_owned());let emit=|_:Value|{};
        let mut gate=NativeVendorGate::new(dir.path(),true,None,desk,&scrub,&emit,Arc::new(Mutex::new(Vec::new())));
        let audit=gate.audit_handle();let runtime=tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let read=peer_call("workspace_read",json!({"path":"absent"}));
        for _ in 0..26 {let _=runtime.block_on(gate.execute(&read));}
        assert_eq!(audit.lock().unwrap()["complete"],false);assert!(serde_json::to_vec(&*audit.lock().unwrap()).unwrap().len()<=8192);
        let poisoned=audit.clone();let _=std::thread::spawn(move||{let _lock=poisoned.lock().unwrap();panic!("fixture audit poison");}).join();
        let _=runtime.block_on(gate.execute(&read));assert!(audit.lock().is_err());
    }
    #[test]
    fn native_action_audit_binds_actual_send_results_and_includes_nonpeer_tools(){
        let dir=tempfile::tempdir().unwrap();std::fs::write(dir.path().join("README.md"),"fixture").unwrap();
        let handler:doxa_runtime::PeerToolHandler=Arc::new(|method,_|{assert_eq!(method,"msg");Ok(json!({"message_id":"actual-message","delivered_to":["boss"],"failed":[]}))});
        let desk=Arc::new(PeerDesk::default());let displayed=RefCell::new(Vec::new());
        let emit=|event|displayed.borrow_mut().push(event);let scrub=|text:&str|Ok(text.to_owned());
        let mut gate=NativeVendorGate::new(dir.path(),true,Some(handler),desk.clone(),&scrub,&emit,Arc::new(Mutex::new(Vec::new())));
        let audit=gate.audit_handle();let runtime=tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let read=peer_call("workspace_read",json!({"path":"README.md"}));runtime.block_on(gate.execute(&read)).unwrap();
        let send=peer_call(doxa_engines::peer_tools::SEND,json!({"target":"boss","text":"fixture","fleet_kind":"handoff","artifact_refs":["checkpoint"]}));
        let execution=gate.execute(&send);let ask=displayed.borrow().iter().find(|row|row["type"]=="needs_input").unwrap()["data"].clone();
        desk.answer(ask["id"].as_str().unwrap(),&json!({"decision":"allow"})).unwrap();runtime.block_on(execution).unwrap();
        let receipt=audit.lock().unwrap();assert_eq!(receipt["actions"][0]["operation"],"other");
        assert_eq!(receipt["actions"][1]["message_id"],"actual-message");assert_eq!(receipt["actions"][1]["success"],true);
        assert_eq!(receipt["actions"][1]["request"]["fleet_kind"],"handoff");assert!(!receipt.to_string().contains("fixture"));
    }
    #[test]
    fn malformed_peer_handoff_is_a_scrubbed_model_refusal_without_backend_or_approval(){
        let dir=tempfile::tempdir().unwrap();let calls=Arc::new(AtomicUsize::new(0));let called=calls.clone();
        let handler:doxa_runtime::PeerToolHandler=Arc::new(move|_,_|{called.fetch_add(1,Ordering::SeqCst);Ok(json!({}))});
        let desk=Arc::new(PeerDesk::default());let displayed=RefCell::new(Vec::new());
        let emit=|event|displayed.borrow_mut().push(event);let scrub=|text:&str|Ok(text.replace("fixture-secret","[redacted] \"quoted\"\n"));
        let mut gate=NativeVendorGate::new(dir.path(),false,Some(handler),desk,&scrub,&emit,Arc::new(Mutex::new(Vec::new())));
        let call=peer_call(doxa_engines::peer_tools::SEND,json!({"target":"current-exact-session","text":"fixture-secret","fleet_kind":"handoff","artifact_refs":[],"in_reply_to":"host-checkpoint-is-not-a-message-id"}));
        let runtime=tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let result=runtime.block_on(gate.execute(&call)).unwrap();assert!(result["error"].as_str().unwrap().contains("Invalid peer tool arguments"));
        assert_eq!(calls.load(Ordering::SeqCst),0);
        let events=displayed.borrow();assert!(!events.iter().any(|event|event["type"]=="needs_input"));
        assert!(events.iter().any(|event|event["data"]["failure_category"]=="peer_arguments_invalid"));
        assert!(!serde_json::to_string(&*events).unwrap().contains("fixture-secret"));
    }
    #[test]
    fn canonical_lore_calls_are_available_without_peer_opt_in_and_never_without_approval() {
        let dir=tempfile::tempdir().unwrap(); let calls=Arc::new(AtomicUsize::new(0)); let called=calls.clone();
        let handler: doxa_runtime::PeerToolHandler=Arc::new(move |name,args| {
            assert_eq!(name,"lore_remember"); assert_eq!(args["text"],"proposal");
            called.fetch_add(1,Ordering::SeqCst); Ok(json!({"staged":true}))
        });
        let desk=Arc::new(PeerDesk::default()); let displayed=RefCell::new(Vec::new());
        let emit=|event|displayed.borrow_mut().push(event); let scrub=|text:&str|Ok(text.to_owned());
        let mut gate=NativeVendorGate::new(dir.path(),false,None,desk.clone(),&scrub,&emit,Arc::new(Mutex::new(Vec::new())))
            .with_agent(vec![json!({"type":"function","function":{"name":"lore_remember","parameters":{"type":"object"}}})],handler);
        assert_eq!(gate.definitions().len(),1); assert_eq!(gate.definitions()[0]["function"]["name"],"lore_remember");
        let call=peer_call("lore_remember",json!({"text":"proposal"}));
        let execution=gate.execute(&call); assert_eq!(calls.load(Ordering::SeqCst),0);
        let ask=displayed.borrow().iter().find(|event|event["type"]=="needs_input").unwrap()["data"].clone();
        assert!(ask["title"].as_str().unwrap().contains("LORE"));
        desk.answer(ask["id"].as_str().unwrap(),&json!({"decision":"allow"})).unwrap();
        let runtime=tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        assert_eq!(runtime.block_on(execution).unwrap()["staged"],true); assert_eq!(calls.load(Ordering::SeqCst),1);
        assert!(runtime.block_on(gate.execute(&peer_call("stop",json!({})))).is_err());
        let execution=gate.execute(&call); desk.clear(); assert!(runtime.block_on(execution).is_err());
        assert_eq!(calls.load(Ordering::SeqCst),1);
    }
    #[test]
    fn unavailable_tool_emits_scrubbed_error_and_audit_without_approval_or_execution() {
        let dir = tempfile::tempdir().unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let called = calls.clone();
        let handler: doxa_runtime::PeerToolHandler = Arc::new(move |_, _| {
            called.fetch_add(1, Ordering::SeqCst);
            Ok(json!({}))
        });
        let desk = Arc::new(PeerDesk::default());
        let displayed = RefCell::new(Vec::new());
        let emit = |event| displayed.borrow_mut().push(event);
        let scrub = |text: &str| Ok(text.replace("fixture-secret", "[redacted]"));
        let mut gate = NativeVendorGate::new(
            dir.path(), false, Some(handler), desk, &scrub, &emit, Arc::new(Mutex::new(Vec::new())),
        );
        let audit = gate.audit_handle();
        let call = peer_call("read_file", json!({"path":"fixture-secret/README.md"}));
        gate.unavailable_tool(&call).unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        let events = displayed.borrow();
        assert!(!events.iter().any(|event| event["type"] == "needs_input"));
        assert_eq!(events[0]["type"], "tool_call");
        assert_eq!(events[0]["data"]["name"], "read_file");
        assert_eq!(events[1]["type"], "tool_result");
        assert_eq!(events[1]["data"]["is_error"], true);
        assert_eq!(events[1]["data"]["failure_category"], "tool_unavailable");
        assert!(!serde_json::to_string(&*events).unwrap().contains("fixture-secret"));
        let rows = &audit.lock().unwrap()["actions"];
        assert_eq!(rows[0]["operation"], "other");
        assert_eq!(rows[0]["completed"], true);
        assert_eq!(rows[0]["success"], false);
    }
    #[test]
    fn peer_action_waits_for_one_shot_permission_and_scrubs_return_value() {
        let dir = tempfile::tempdir().unwrap();
        let calls = Arc::new(AtomicUsize::new(0)); let called = calls.clone();
        let handler: doxa_runtime::PeerToolHandler = Arc::new(move |method, arguments| {
            assert_eq!(method, "msg"); assert_eq!(arguments["text"], "[redacted] message");
            called.fetch_add(1, Ordering::SeqCst); Ok(json!({"result":"secret reply"}))
        });
        let desk = Arc::new(PeerDesk::default()); let displayed = RefCell::new(Vec::new());
        let emit = |event| displayed.borrow_mut().push(event);
        let scrub = |text: &str| Ok(text.replace("saved-inactive-fixture-key", "***").replace("secret", "[redacted]"));
        let events = Arc::new(Mutex::new(Vec::new()));
        let mut gate = NativeVendorGate::new(dir.path(), false, Some(handler), desk.clone(), &scrub, &emit, events.clone());
        assert_eq!(gate.definitions().len(), 3);
        let mut call = peer_call(doxa_engines::peer_tools::SEND, json!({"target":"same-project","text":"secret message"}));
        call.id = "saved-inactive-fixture-key".into();
        let execution = gate.execute(&call);
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        let ask = displayed.borrow().iter().find(|event| event["type"] == "needs_input").unwrap()["data"].clone();
        assert_eq!(ask["tool_name"], doxa_engines::peer_tools::SEND);
        assert!(!ask.to_string().contains("secret"));
        let id = ask["id"].as_str().unwrap();
        assert!(desk.answer(id, &json!({"decision":"allowForSession"})).is_err());
        desk.answer(id, &json!({"decision":"allow"})).unwrap();
        assert!(desk.answer(id, &json!({"decision":"allow"})).is_err());
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        assert_eq!(runtime.block_on(execution).unwrap()["result"], "[redacted] reply");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(events.lock().unwrap().iter().any(|event| event["type"] == "needs_input_resolved"));
        assert!(!displayed.borrow().iter().any(|event| event.to_string().contains("saved-inactive-fixture-key")));
        assert!(!events.lock().unwrap().iter().any(|event| event.to_string().contains("saved-inactive-fixture-key")));
    }
    #[test]
    fn retryable_peer_refusals_are_scrubbed_results_and_do_not_disable_the_tool() {
        let dir=tempfile::tempdir().unwrap(); let calls=Arc::new(AtomicUsize::new(0)); let called=calls.clone();
        let handler:doxa_runtime::PeerToolHandler=Arc::new(move |method,_| {
            assert_eq!(method,"msg");
            match called.fetch_add(1,Ordering::SeqCst) {
                0=>Err("no live same-scope peer matches secret target".into()),
                1=>Err("peer target is ambiguous".into()),
                _=>Ok(json!({"delivered_to":["fixture"]})),
            }
        });
        let desk=Arc::new(PeerDesk::default()); let displayed=RefCell::new(Vec::new());
        let emit=|event|displayed.borrow_mut().push(event); let scrub=|text:&str|Ok(text.replace("secret","[redacted]"));
        let events=Arc::new(Mutex::new(Vec::new()));
        let mut gate=NativeVendorGate::new(dir.path(),false,Some(handler),desk.clone(),&scrub,&emit,events.clone());
        let call=peer_call(doxa_engines::peer_tools::SEND,json!({"target":"fixture","text":"bounded message"}));
        let runtime=tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        for index in 0..3 {
            displayed.borrow_mut().clear();
            let execution=gate.execute(&call);
            let ask=displayed.borrow().iter().find(|row|row["type"]=="needs_input").unwrap()["data"].clone();
            desk.answer(ask["id"].as_str().unwrap(),&json!({"decision":"allow"})).unwrap();
            let result=runtime.block_on(execution).unwrap();
            if index<2 { assert!(result["error"].as_str().unwrap().starts_with("peer_send: ")); }
            else { assert_eq!(result["delivered_to"],json!(["fixture"])); }
            assert!(!result.to_string().contains("secret"));
            assert!(gate.definitions().iter().any(|row|row["function"]["name"]==doxa_engines::peer_tools::SEND));
        }
        assert_eq!(calls.load(Ordering::SeqCst),3);
        let rows=events.lock().unwrap();
        assert_eq!(rows.iter().filter(|row|row["type"]=="tool_result"&&row["data"]["is_error"]==true).count(),2);
        assert!(!rows.iter().any(|row|row["type"]=="tool_disabled"));
    }
    #[test]
    fn denied_cancelled_and_extra_argument_peer_calls_take_no_action() {
        let dir = tempfile::tempdir().unwrap(); let calls = Arc::new(AtomicUsize::new(0)); let called = calls.clone();
        let handler: doxa_runtime::PeerToolHandler = Arc::new(move |_, _| { called.fetch_add(1, Ordering::SeqCst); Ok(json!({})) });
        let desk = Arc::new(PeerDesk::default()); let displayed = RefCell::new(Vec::new());
        let emit = |event| displayed.borrow_mut().push(event); let scrub = |text: &str| Ok(text.to_owned());
        let mut gate = NativeVendorGate::new(dir.path(), false, Some(handler), desk.clone(), &scrub, &emit, Arc::new(Mutex::new(Vec::new())));
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let bad = peer_call(doxa_engines::peer_tools::LIST, json!({"method":"stop"}));
        let refused=runtime.block_on(gate.execute(&bad)).unwrap();
        assert!(refused["error"].as_str().unwrap().contains("Invalid peer tool arguments"));
        assert_eq!(calls.load(Ordering::SeqCst),0);
        assert!(!displayed.borrow().iter().any(|event|event["type"]=="needs_input"));
        assert!(displayed.borrow().iter().any(|event|event["data"]["failure_category"]=="peer_arguments_invalid"));
        let call = peer_call(doxa_engines::peer_tools::LIST, json!({}));
        let execution = gate.execute(&call); let id = displayed.borrow().iter().find(|event| event["type"] == "needs_input").unwrap()["data"]["id"].as_str().unwrap().to_owned();
        desk.answer(&id, &json!({"decision":"deny"})).unwrap();
        assert!(runtime.block_on(execution).unwrap()["error"].is_string());
        let execution = gate.execute(&call); desk.clear();
        assert!(runtime.block_on(execution).is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn decision_matrix_covers_default_auto_isolation_and_grant_keys() {
        let ctx = |profile: Profile, auto_mode: bool, tool: &str, cmd: Option<&str>, host: Option<&str>| {
            PolicyContext {
                profile,
                auto_mode,
                tool_name: tool.into(),
                summary: "summary".into(),
                bash_command: cmd.map(str::to_owned),
                webfetch_host: host.map(str::to_owned),
            }
        };

        // Read-only tools always run without approval.
        for auto in [false, true] {
            for profile in [Profile::Native, Profile::DockerOpen, Profile::DockerOffline] {
                assert_eq!(decide_tool_policy(ToolClass::WorkspaceReadOnly, ctx(profile, auto, "Read", None, None)), Decision::Run);
            }
        }

        // Write/Edit ask in default with tool name grant_key, run in auto.
        for tool in ["Write", "Edit"] {
            assert_eq!(
                decide_tool_policy(ToolClass::FileWrite, ctx(Profile::Native, false, tool, None, None)),
                Decision::Ask {
                    title: "Approve this file edit once?".into(),
                    grant_key: Some(tool.into()),
                    summary: "summary".into(),
                }
            );
            assert_eq!(decide_tool_policy(ToolClass::FileWrite, ctx(Profile::Native, true, tool, None, None)), Decision::Run);
        }

        // Bash uses exact sha256 grant_key in Native and "Bash" in Docker; runs in auto.
        let native_bash = decide_tool_policy(ToolClass::Shell, ctx(Profile::Native, false, "Bash", Some("ls -la"), None));
        let expected_hash = format!("Bash:exact:{:x}", sha2::Sha256::digest(b"ls -la"));
        assert_eq!(
            native_bash,
            Decision::Ask {
                title: "Approve this shell command once?".into(),
                grant_key: Some(expected_hash),
                summary: "summary".into(),
            }
        );
        assert_eq!(
            decide_tool_policy(ToolClass::Shell, ctx(Profile::DockerOpen, false, "Bash", Some("ls -la"), None)),
            Decision::Ask {
                title: "Approve this shell command once?".into(),
                grant_key: Some("Bash".into()),
                summary: "summary".into(),
            }
        );
        assert_eq!(decide_tool_policy(ToolClass::Shell, ctx(Profile::Native, true, "Bash", Some("ls -la"), None)), Decision::Run);

        // WebFetch uses host grant_key in default, runs in auto.
        assert_eq!(
            decide_tool_policy(ToolClass::WebFetch, ctx(Profile::Native, false, "WebFetch", None, Some("example.com"))),
            Decision::Ask {
                title: "Approve this WebFetch request once?".into(),
                grant_key: Some("WebFetch:example.com".into()),
                summary: "summary".into(),
            }
        );
        assert_eq!(decide_tool_policy(ToolClass::WebFetch, ctx(Profile::DockerOpen, true, "WebFetch", None, Some("example.com"))), Decision::Run);

        // GitHub read asks with GitHub:read in default, runs in auto.
        assert_eq!(
            decide_tool_policy(ToolClass::GitHubRead, ctx(Profile::DockerOpen, false, "GitHub", None, None)),
            Decision::Ask {
                title: "Approve this GitHub read operation?".into(),
                grant_key: Some("GitHub:read".into()),
                summary: "summary".into(),
            }
        );
        assert_eq!(decide_tool_policy(ToolClass::GitHubRead, ctx(Profile::DockerOpen, true, "GitHub", None, None)), Decision::Run);

        // GitHub write asks with grant_key=None in default AND DockerOpen auto; runs ONLY in Native auto.
        for (profile, auto) in [(Profile::Native, false), (Profile::DockerOpen, false), (Profile::DockerOpen, true)] {
            assert_eq!(
                decide_tool_policy(ToolClass::GitHubWrite, ctx(profile, auto, "GitHub", None, None)),
                Decision::Ask {
                    title: "Approve this GitHub write operation?".into(),
                    grant_key: None,
                    summary: "summary".into(),
                }
            );
        }
        assert_eq!(decide_tool_policy(ToolClass::GitHubWrite, ctx(Profile::Native, true, "GitHub", None, None)), Decision::Run);

        // peer_* and lore_* ask with tool name grant_key in default, run in auto.
        assert_eq!(
            decide_tool_policy(ToolClass::Peer, ctx(Profile::Native, false, doxa_engines::peer_tools::LIST, None, None)),
            Decision::Ask {
                title: "Approve this peer tool once?".into(),
                grant_key: Some(doxa_engines::peer_tools::LIST.into()),
                summary: "summary".into(),
            }
        );
        assert_eq!(decide_tool_policy(ToolClass::Peer, ctx(Profile::Native, true, doxa_engines::peer_tools::LIST, None, None)), Decision::Run);
        assert_eq!(
            decide_tool_policy(ToolClass::Lore, ctx(Profile::Native, false, "lore_remember", None, None)),
            Decision::Ask {
                title: "Approve this LORE tool once?".into(),
                grant_key: Some("lore_remember".into()),
                summary: "summary".into(),
            }
        );
        assert_eq!(decide_tool_policy(ToolClass::Lore, ctx(Profile::Native, true, "lore_remember", None, None)), Decision::Run);

        // mcp_ext_* ALWAYS asks with grant_key=None even in auto mode.
        for auto in [false, true] {
            assert_eq!(
                decide_tool_policy(ToolClass::ExternalMcp, ctx(Profile::Native, auto, "mcp_ext_srv__tool", None, None)),
                Decision::Ask {
                    title: "Approve this external MCP tool once?".into(),
                    grant_key: None,
                    summary: "summary".into(),
                }
            );
        }
    }

    #[test]
    fn mid_turn_auto_mode_toggle_and_session_grants_work_across_tool_calls() {
        struct MockShell {
            calls: Arc<AtomicUsize>,
        }
        impl ShellRunner for MockShell {
            fn run<'a>(&'a self, request: &'a ShellRequest) -> BoxFuture<'a, Result<doxa_agent_tools::RawShellOutput, String>> {
                self.calls.fetch_add(1, Ordering::SeqCst);
                let cmd = request.command.clone();
                Box::pin(async move {
                    Ok(doxa_agent_tools::RawShellOutput {
                        exit_code: Some(0),
                        timed_out: false,
                        cancelled: false,
                        stdout: format!("ran:{cmd}:secret-value").into_bytes(),
                        stderr: Vec::new(),
                        truncated: false,
                    })
                })
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let shell_calls = Arc::new(AtomicUsize::new(0));
        let peer_calls = Arc::new(AtomicUsize::new(0));
        let peer_counter = peer_calls.clone();
        let peer_handler: doxa_runtime::PeerToolHandler = Arc::new(move |method, _| {
            assert_eq!(method, "peers");
            peer_counter.fetch_add(1, Ordering::SeqCst);
            Ok(json!({"peers": []}))
        });
        let auto_mode = Arc::new(AtomicBool::new(false));
        let desk = Arc::new(PeerDesk::default());
        let displayed = RefCell::new(Vec::new());
        let emit = |event| displayed.borrow_mut().push(event);
        let scrub = |text: &str| Ok(text.replace("secret-value", "[REDACTED]"));
        let events = Arc::new(Mutex::new(Vec::new()));
        let snapshot = IsolationSnapshot {
            profile: Profile::Native,
            generation: 1,
            workspace: dir.path().to_owned(),
            logical_cwd: dir.path().to_owned(),
            pinned_github_repo: None,
        };
        let mut gate = NativeVendorGate::for_turn(VendorGateConfig {
            snapshot,
            toolset: VendorToolset::Default,
            shell_runner: Some(Arc::new(MockShell { calls: shell_calls.clone() })),
            auto_mode: auto_mode.clone(),
            cancel: Arc::new(AtomicBool::new(false)),
            peer: Some(peer_handler),
            desk: desk.clone(),
            scrub: &scrub,
            emit: &emit,
            events: events.clone(),
        });

        let defs: Vec<String> = gate
            .definitions()
            .into_iter()
            .filter_map(|d| d.pointer("/function/name").and_then(Value::as_str).map(str::to_owned))
            .collect();
        for expected in ["Read", "Write", "Edit", "Glob", "Grep", "Bash", "WebFetch", "GitHub", doxa_engines::peer_tools::LIST] {
            assert!(defs.iter().any(|n| n == expected), "missing tool {expected}");
        }

        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();

        // Bash with secret in command is refused BEFORE asking or calling runner.
        let secret_bash = peer_call("Bash", json!({"command": "echo secret-value"}));
        let refused = runtime.block_on(gate.execute(&secret_bash)).unwrap();
        assert_eq!(refused["is_error"], true);
        assert_eq!(shell_calls.load(Ordering::SeqCst), 0);
        assert!(!displayed.borrow().iter().any(|e| e["type"] == "needs_input"));

        // Valid Bash in default mode asks with exact Bash:exact:<sha256> grant_key.
        displayed.borrow_mut().clear();
        let bash = peer_call("Bash", json!({"command": "echo hello"}));
        let exec = gate.execute(&bash);
        let ask = displayed.borrow().iter().find(|e| e["type"] == "needs_input").unwrap()["data"].clone();
        assert_eq!(ask["require_full_review"], true);
        assert_eq!(ask["allow_session_grant"], true);
        assert_eq!(ask["input_summary"], "echo hello");
        assert!(ask["grant_key"].as_str().unwrap().starts_with("Bash:exact:"));
        // Approve for session: subsequent identical Bash runs without asking.
        desk.answer(ask["id"].as_str().unwrap(), &json!({"decision": "allow", "scope": "session"})).unwrap();
        let out = runtime.block_on(exec).unwrap();
        gate.flush_events();
        assert_eq!(out["exit_code"], 0);
        assert_eq!(out["stdout"], "ran:echo hello:[REDACTED]");
        assert_eq!(shell_calls.load(Ordering::SeqCst), 1);

        displayed.borrow_mut().clear();
        let out2 = runtime.block_on(gate.execute(&bash)).unwrap();
        gate.flush_events();
        assert_eq!(out2["exit_code"], 0);
        assert!(!displayed.borrow().iter().any(|e| e["type"] == "needs_input"));
        assert_eq!(shell_calls.load(Ordering::SeqCst), 2);

        // Different Bash command in Native still asks in default mode (exact command key).
        displayed.borrow_mut().clear();
        let other_bash = peer_call("Bash", json!({"command": "pwd"}));
        let exec = gate.execute(&other_bash);
        let ask2 = displayed.borrow().iter().find(|e| e["type"] == "needs_input").unwrap()["data"].clone();
        assert_ne!(ask2["grant_key"], ask["grant_key"]);
        desk.answer(ask2["id"].as_str().unwrap(), &json!({"decision": "deny"})).unwrap();
        let denied = runtime.block_on(exec).unwrap();
        gate.flush_events();
        assert_eq!(denied["is_error"], true);
        assert_eq!(shell_calls.load(Ordering::SeqCst), 2);

        // Toggle auto_mode mid-turn: peer_* and another Bash run immediately without asking!
        auto_mode.store(true, Ordering::Release);
        displayed.borrow_mut().clear();
        let list_call = peer_call(doxa_engines::peer_tools::LIST, json!({}));
        let list_res = runtime.block_on(gate.execute(&list_call)).unwrap();
        gate.flush_events();
        assert_eq!(list_res["peers"], json!([]));
        assert_eq!(peer_calls.load(Ordering::SeqCst), 1);
        assert!(!displayed.borrow().iter().any(|e| e["type"] == "needs_input"));

        let out3 = runtime.block_on(gate.execute(&other_bash)).unwrap();
        gate.flush_events();
        assert_eq!(out3["stdout"], "ran:pwd:[REDACTED]");
        assert_eq!(shell_calls.load(Ordering::SeqCst), 3);

        // Ungrantable request (grant_key: None) rejects scope: "session" and omits grant_key.
        let (ungrantable_req, _rx) = desk
            .begin_with_policy("mcp_ext_s__t", "{}", "Approve?", None, Profile::Native)
            .unwrap();
        assert_eq!(ungrantable_req["allow_session_grant"], false);
        assert!(ungrantable_req.get("grant_key").is_none());
        assert!(desk
            .answer(
                ungrantable_req["id"].as_str().unwrap(),
                &json!({"decision": "allow", "scope": "session"}),
            )
            .is_err());
        desk.clear();
    }
}
