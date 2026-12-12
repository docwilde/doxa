//! Native DOXA protocol v1 socket foundation. The engine is supplied by `Host`.
//! No Python engine, registry, persistence, or LORE integration is implied here.

mod attachments;

use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::fs;
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

pub const MAX_FRAME_BYTES: usize = 64 * 1024;
const RING_CAPACITY: usize = 512;
const CLIENT_QUEUE_CAPACITY: usize = 1024;
const MAX_RING_BYTES:usize=RING_CAPACITY*MAX_FRAME_BYTES;
const MAX_CLIENT_QUEUE_BYTES:usize=CLIENT_QUEUE_CAPACITY*MAX_FRAME_BYTES;
const MAX_PEER_PENDING_BYTES:usize=256*1024;
/// Requests waiting for an answer. Every client gets all of them in one frame.
const MAX_PENDING_BYTES: usize = 48 * 1024;
const MAX_PENDING: usize = 8;
const PROMPT_QUEUE_CAPACITY: usize = 8;
const QUEUE_PREVIEW_CHARS: usize = 120;
const MAX_CONNECTIONS: usize = 64;

#[derive(Default)]
struct QueueBudget{bytes:usize,closed:bool}
#[derive(Clone)]
struct FrameSender{sender:SyncSender<Vec<u8>>,budget:Arc<Mutex<QueueBudget>>}
struct FrameReceiver{receiver:mpsc::Receiver<Vec<u8>>,budget:Arc<Mutex<QueueBudget>>}
fn frame_channel(capacity:usize)->(FrameSender,FrameReceiver){
    let(sender,receiver)=mpsc::sync_channel(capacity);let budget=Arc::new(Mutex::new(QueueBudget::default()));
    (FrameSender{sender,budget:budget.clone()},FrameReceiver{receiver,budget})
}
impl FrameSender{
    fn try_send(&self,bytes:Vec<u8>)->Result<(),mpsc::TrySendError<Vec<u8>>>{
        let mut budget=self.budget.lock().unwrap();
        if budget.closed{return Err(mpsc::TrySendError::Disconnected(bytes));}
        if budget.bytes.saturating_add(bytes.len())>MAX_CLIENT_QUEUE_BYTES{return Err(mpsc::TrySendError::Full(bytes));}
        budget.bytes+=bytes.len();
        self.sender.try_send(bytes).map_err(|error|{let bytes=match &error{mpsc::TrySendError::Full(bytes)|mpsc::TrySendError::Disconnected(bytes)=>bytes};budget.bytes-=bytes.len();error})
    }
}
impl FrameReceiver{
    fn recv(&self)->Result<Vec<u8>,mpsc::RecvError>{let bytes=self.receiver.recv()?;self.budget.lock().unwrap().bytes-=bytes.len();Ok(bytes)}
    #[cfg(test)]
    fn try_recv(&self)->Result<Vec<u8>,mpsc::TryRecvError>{let bytes=self.receiver.try_recv()?;self.budget.lock().unwrap().bytes-=bytes.len();Ok(bytes)}
}
impl Drop for FrameReceiver{fn drop(&mut self){let mut budget=self.budget.lock().unwrap();budget.closed=true;for bytes in self.receiver.try_iter(){budget.bytes-=bytes.len();}}}

/// The engine seam. `prompt` may emit zero or more protocol event objects.
/// Each event is wrapped in a sequence-numbered `event` frame by the daemon.
/// If the host returns without `turn_done` or `turn_refused`, the daemon emits
/// one `turn_done`; it also emits an error terminal if the host panics.
/// Methods are called from worker threads and must be safe for concurrent calls.
/// Successful `set_model`, `set_effort`, and `set_permission_mode` calls must
/// return an object containing the selected `model`, `effort`, or `mode`.
pub type PeerToolHandler = Arc<dyn Fn(&str, &Value) -> Result<Value, String> + Send + Sync>;

/// Host-admitted provenance for a prompt admitted from the canonical peer
/// message path. It contains bounded display identifiers only; peer body text
/// remains in the provider prompt and is never used to infer this metadata.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeerTurnOrigin {
    pub sender_session_id: String,
    pub sender_title: String,
    pub message_id: Option<String>,
    pub sent_at: Option<String>,
    pub from_repo: Option<String>,
    pub remote_origin: Option<String>,
    pub source: String,
}

impl PeerTurnOrigin {
    pub fn new(sender_session_id: String, sender_title: String, message_id: Option<String>,
        sent_at: Option<String>, from_repo: Option<String>, remote_origin: Option<String>, source: String)
        -> Result<Self, String> {
        let valid = |value: &str, max: usize| !value.is_empty() && value.len() <= max
            && !value.chars().any(char::is_control);
        if !valid_peer_session_id(&sender_session_id)
            || !valid(&sender_title, 128)
            || message_id.as_deref().is_some_and(|value| !valid(value, 128)
                || !value.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-'))
            || sent_at.as_deref().is_some_and(|value| !valid(value, 64))
            || from_repo.as_deref().is_some_and(|value| !valid(value, 512))
            || remote_origin.as_deref().is_some_and(|value| !valid(value, 128))
            || !matches!(source.as_str(), "peer_message" | "child_task") {
            return Err("invalid peer turn origin".into());
        }
        Ok(Self { sender_session_id, sender_title, message_id, sent_at, from_repo, remote_origin, source })
    }

    /// Public fields preserve compatibility with host adapters, so admission
    /// rechecks them instead of assuming callers used `new`.
    pub fn validate(&self) -> Result<(), String> {
        Self::new(self.sender_session_id.clone(), self.sender_title.clone(), self.message_id.clone(),
            self.sent_at.clone(), self.from_repo.clone(), self.remote_origin.clone(), self.source.clone()).map(|_| ())
    }

    pub fn display_label(&self) -> String {
        if self.sender_title.is_empty() { self.sender_session_id.clone() }
        else { format!("{} ({})", self.sender_title, self.sender_session_id) }
    }

    pub fn to_value(&self) -> Value {
        json!({"sender_session_id":self.sender_session_id,"sender_title":self.sender_title,
            "message_id":self.message_id,"sent_at":self.sent_at,"from_repo":self.from_repo,
            "remote_origin":self.remote_origin,"source":self.source})
    }
}

fn valid_peer_session_id(value: &str) -> bool {
    !value.is_empty() && value.len() <= 128 && value.as_bytes()[0].is_ascii_alphanumeric()
        && value.bytes().skip(1).all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

/// Provider activity that no prompt asked for.
pub enum ProviderEvent {
    /// Session state to publish outside any turn.
    Event(Value),
    /// A turn the provider started itself. The daemon owns it like a prompted
    /// turn: the session is busy until it ends and new prompts are queued.
    Turn(Receiver<Value>),
}
/// Returns false when the activity cannot be accepted; the host must then stop
/// a refused turn. Hosts call this from their event loop, so it never blocks.
pub type ProviderEventHandler = Arc<dyn Fn(ProviderEvent) -> bool + Send + Sync>;

pub use doxa_input::Attachment;
pub const NO_IMAGE_INPUT: &str = "This provider does not accept image attachments";

pub trait Host: Send + Sync + 'static {
    /// Install the remaining host allowance for the next API turn. Providers
    /// must reserve each request before sending it and validate its usage.
    fn set_request_budget(&self, _remaining_usd: f64) -> Result<(), String> {
        Err("This provider cannot enforce a dollar ceiling within a turn".into())
    }
    /// One-shot out-of-band native execution receipt. Raw provider/CLI event
    /// fields cannot grant this capability; only the native tool gate supplies it.
    fn take_native_tool_audit(&self)->Option<Value>{None}
    fn isolation_status(&self) -> Option<Value> { None }
    fn prompt(&self, text: &str, emit: &mut dyn FnMut(Value));
    /// Prompt admitted with typed host peer provenance. The default
    /// preserves existing hosts; transcript-owning hosts override it to persist
    /// the typed origin alongside the exact user record.
    fn prompt_with_peer_origin(&self, text: &str, _origin: Option<&PeerTurnOrigin>, emit: &mut dyn FnMut(Value)) {
        self.prompt(text, emit)
    }
    fn supports_images(&self) -> bool { false }
    /// Admission for image attachments at upload and prompt time, before any
    /// provider work. Hosts whose answer depends on the exact current model
    /// return a specific refusal; the prompt path must check again at turn start.
    fn image_admission(&self) -> Result<(), String> {
        if self.supports_images() { Ok(()) } else { Err(NO_IMAGE_INPUT.into()) }
    }
    fn prompt_with_images(&self, text: &str, images: &[Attachment], origin: Option<&PeerTurnOrigin>, emit: &mut dyn FnMut(Value)) {
        if images.is_empty() { self.prompt_with_peer_origin(text, origin, emit); }
        else { emit(json!({"type":"turn_refused","data":{"message":NO_IMAGE_INPUT}})); }
    }
    fn call(&self, method: &str, params: &Value) -> Result<Value, String>;
    fn initial_model(&self) -> Option<String> { None }
    /// Initial effort asserted for this session; None is unknown.
    fn initial_effort(&self) -> Option<String> { None }
    fn initial_permission_mode(&self) -> String { "default".to_owned() }
    /// Nonblocking provider work ownership, including work left after an early
    /// prompt error. A true result prevents automatic idle expiration.
    fn has_active_work(&self) -> bool { false }
    fn can_set_model(&self) -> bool { false }
    fn model_change_requires_idle(&self) -> bool { false }
    fn can_set_permission_mode(&self) -> bool { false }
    fn permission_change_requires_idle(&self) -> bool { false }
    /// A host may support a specific live transition without supporting live
    /// sandbox changes. The host must verify provider application before success.
    fn can_set_permission_mode_while_running(&self, _mode: &str) -> bool { false }
    /// Called once before prompt admission. Returns true only when the host
    /// can expose these bounded, same-scope tools to its actual provider.
    fn set_peer_tool_handler(&self, _: PeerToolHandler) -> bool { false }
    /// Separate host-owned session operators; independent of peer-send opt-in.
    fn set_session_tool_handler(&self, _: PeerToolHandler) -> bool { false }
    fn peer_tools_ready(&self) -> bool { false }
    /// Called once at daemon start. Returns true when this host can report
    /// activity outside a prompt.
    fn set_provider_event_handler(&self, _: ProviderEventHandler) -> bool { false }
    /// Forward one provider-started turn. Hosts that observe prompted turns
    /// override this to observe these as well.
    fn run_provider_turn(&self, events: Receiver<Value>, emit: &mut dyn FnMut(Value)) {
        for event in events { emit(event); }
    }
    /// Running and recently finished background work; None when unsupported.
    fn background_tasks(&self) -> Option<Value> { None }
    /// Provider-verified billing snapshot; None means unknown.
    fn billing_snapshot(&self) -> Option<Value> { None }
    /// What the provider conversation had cost in total when this host opened
    /// it, with the conversation's ID. None when the provider cannot tell.
    fn opening_cost(&self) -> Option<(String, f64)> { None }
    /// Effective session memory policy, distinct from required secret scrubbing.
    fn lore_enabled(&self) -> Option<bool> { None }
    /// Display metadata asserted by this connected provider; never credentials.
    fn account_snapshot(&self) -> Option<Value> { None }
    /// Cached canonical LORE counts/containment state; this must never block on a tool.
    fn lore_status(&self) -> Option<Value> { None }
    /// Only the scrub preflight and sticky runtime scrub failure are known.
    /// This does not claim that memory indexing or snapshotting succeeded.
    fn lore_scrub_status(&self) -> Option<&'static str> { None }
    /// Text included in queue events. A real host can scrub prompts before
    /// they are sent to other attached clients; internal execution keeps the
    /// original prompt. An error rejects new prompts before queueing.
    fn public_prompt(&self, text: &str) -> Result<String, String> { Ok(text.to_owned()) }
    /// Owner-checked JSONL boundary for durable client restore.
    fn transcript_snapshot(&self) -> io::Result<Option<(PathBuf, u64)>> { Ok(None) }
    /// Owner-private peer event journal for restored sent/received cards.
    /// Scope and session binding are repeated in each journal row and checked
    /// by the client before display.
    fn peer_history_snapshot(&self) -> io::Result<Option<(PathBuf, u64, String)>> { Ok(None) }
}

#[derive(Clone)]
pub struct Session {
    pub session_id: String,
    pub cwd: String,
    pub model: Option<String>,
    pub engine: String,
    pub doxa_version: String,
}

struct Prompt { display_text: Option<String>, images: Vec<Attachment>, text: String, public_text: String, queue_id: String, peer_origin: Option<PeerTurnOrigin> }

fn queue_preview(text: &str) -> String { text.chars().take(QUEUE_PREVIEW_CHARS).collect() }

#[derive(Debug, PartialEq, Eq)]
pub enum ExternalPrompt {
    Started,
    Queued,
    Full,
}
struct State {
    pending_inputs: Vec<Value>,
    pending_inputs_complete: bool,
    next_seq: u64,
    ring: VecDeque<(u64, Vec<u8>)>,
    /// Lowest cursor the ring can replay without loss.
    replay_from: u64,
    /// Sequence of the retained `background_tasks` snapshot.
    tasks_seq: Option<u64>,
    clients: HashMap<u64, FrameSender>,
    remote_clients: HashMap<u64, String>,
    busy: bool,
    prompts: VecDeque<Prompt>,
    next_queue_id: u64,
    next_turn_id: u64,
    model: Option<String>,
    permission_mode: String,
    effort: Option<String>,
    pending_effort: Option<String>,
}

struct Inner {
    state: Mutex<State>,
    controls: Mutex<()>,
    host: Arc<dyn Host>,
    session: Session,
    stopping: AtomicBool,
    next_client_id: AtomicU64,
    active_connections: AtomicUsize,
}

pub struct Daemon {
    inner: Arc<Inner>,
    listener: UnixListener,
    socket_path: PathBuf,
    socket_ino: u64,
}

pub struct DaemonHandle {
    inner: Arc<Inner>,
    socket_path: PathBuf,
    socket_ino: u64,
    accept_thread: Option<JoinHandle<()>>,
}

impl Daemon {
    /// Bind inside an owner-private runtime directory. Existing socket paths
    /// are never removed or replaced, even if a previous process left one.
    pub fn bind(runtime_dir: impl AsRef<Path>, session: Session, host: Arc<dyn Host>) -> io::Result<Self> {
        // Keep this identical to doxa.identity._SESSION_ID_RE:
        // [0-9A-Za-z][0-9A-Za-z-]{0,127}.
        let id = session.session_id.as_bytes();
        if id.is_empty() || id.len() > 128 ||
            !id[0].is_ascii_alphanumeric() ||
            !id[1..].iter().all(|b| b.is_ascii_alphanumeric() || *b == b'-') ||
            session.cwd.is_empty() || session.engine.is_empty() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid session metadata"));
        }
        let model = host.initial_model().or_else(|| session.model.clone());
        let permission_mode = host.initial_permission_mode();
        let effort = host.initial_effort();
        let hello = json!({"type":"hello","proto":1,"doxa":session.doxa_version,
            "session_id":session.session_id,"model":model,"engine":session.engine,
            "permission_mode":permission_mode,"bypass_armed":false,
            "cwd":session.cwd,"next_seq":0,"billing":host.billing_snapshot(),"account":host.account_snapshot()});
        if serde_json::to_vec(&hello).map_err(io::Error::other)?.len() + 1 > MAX_FRAME_BYTES {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "hello frame too large"));
        }
        let dir = runtime_dir.as_ref();
        if !dir.exists() { fs::create_dir_all(dir)?; }
        let meta = fs::symlink_metadata(dir)?;
        if !meta.is_dir() || meta.file_type().is_symlink() || meta.uid() != unsafe { libc::geteuid() } {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "runtime directory must be a real, owned directory"));
        }
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
        let name = format!("daemon-{}-{}.sock", &session.session_id[..session.session_id.len().min(8)], std::process::id());
        let socket_path = dir.join(name);
        if fs::symlink_metadata(&socket_path).is_ok() {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, "socket path already exists"));
        }
        let listener = UnixListener::bind(&socket_path)?;
        fs::set_permissions(&socket_path, fs::Permissions::from_mode(0o600))?;
        let socket_ino = fs::symlink_metadata(&socket_path)?.ino();
        listener.set_nonblocking(true)?;
        Ok(Self {
            inner: Arc::new(Inner { state: Mutex::new(State {
                pending_inputs: Vec::new(), pending_inputs_complete: true, next_seq: 0, ring: VecDeque::new(), replay_from: 0, tasks_seq: None, clients: HashMap::new(), remote_clients: HashMap::new(), busy: false,
                prompts: VecDeque::new(), next_queue_id: 1, next_turn_id: 1,
                model, permission_mode, effort, pending_effort: None,
            }), controls: Mutex::new(()), host, session, stopping: AtomicBool::new(false), next_client_id: AtomicU64::new(1),
                active_connections: AtomicUsize::new(0) }),
            listener, socket_path, socket_ino,
        })
    }

    pub fn start(self) -> DaemonHandle {
        let inner = self.inner.clone();
        let owner = Arc::downgrade(&inner);
        inner.host.set_provider_event_handler(Arc::new(move |event| {
            let Some(inner) = owner.upgrade().filter(|inner| !inner.stopping.load(Ordering::Acquire)) else { return false; };
            match event {
                ProviderEvent::Event(event) => inner.publish(None, event),
                ProviderEvent::Turn(events) => inner.start_provider_turn(events),
            }
            true
        }));
        let socket_path = self.socket_path.clone();
        let socket_ino = self.socket_ino;
        let accept_thread = thread::spawn(move || {
            while !inner.stopping.load(Ordering::Acquire) {
                match self.listener.accept() {
                    Ok((stream, _)) => {
                        // Darwin inherits O_NONBLOCK from the listener; client
                        // read/write timeouts require a blocking stream.
                        if stream.set_nonblocking(false).is_err() { continue; }
                        if inner.active_connections.fetch_update(Ordering::AcqRel, Ordering::Acquire,
                            |count| (count < MAX_CONNECTIONS).then_some(count + 1)).is_err() {
                            continue;
                        }
                        let client_inner = inner.clone();
                        thread::spawn(move || handle_client(client_inner, stream));
                    }
                    Err(err) if err.kind() == io::ErrorKind::WouldBlock => thread::sleep(Duration::from_millis(10)),
                    Err(_) => break,
                }
            }
            drop(self.listener);
            remove_owned_socket(&socket_path, socket_ino);
        });
        DaemonHandle { inner: self.inner, socket_path: self.socket_path, socket_ino: self.socket_ino, accept_thread: Some(accept_thread) }
    }
}

impl DaemonHandle {
    pub fn socket_path(&self) -> &Path { &self.socket_path }

    /// Whether a socket `stop` call has requested shutdown.
    pub fn is_stopping(&self) -> bool { self.inner.stopping.load(Ordering::Acquire) }

    /// Number of clients that have completed the protocol attach handshake.
    pub fn attached_clients(&self) -> usize { self.inner.state.lock().unwrap().clients.len() }

    /// Both the runtime queue and provider must be idle before the linger clock
    /// can run. Hosts report conservatively if their work state is unavailable.
    pub fn has_active_work(&self) -> bool {
        let Ok(_admission) = self.inner.controls.try_lock() else { return true; };
        let provider_active = self.inner.host.has_active_work();
        let state = self.inner.state.lock().unwrap();
        provider_active || state.busy || !state.prompts.is_empty()
    }

    /// Claim automatic shutdown atomically with attach/prompt admission. The
    /// caller must have checked its linger deadline; false rearms that clock.
    /// Background tasks would end with the provider, so they hold the session
    /// open although they leave it free to take prompts.
    pub fn expire_if_detached_idle(&self) -> bool {
        let Ok(_admission) = self.inner.controls.try_lock() else { return false; };
        let provider_active = self.inner.host.has_active_work()
            || self.inner.host.background_tasks().is_some_and(|tasks| tasks["running"].as_u64().unwrap_or(0) > 0);
        let state = self.inner.state.lock().unwrap();
        if provider_active || state.busy || !state.prompts.is_empty() || !state.clients.is_empty()
            || self.inner.stopping.load(Ordering::Acquire) { return false; }
        self.inner.stopping.store(true, Ordering::Release);
        true
    }

    /// Publish an out-of-band event (`turn: null`) to the ring and clients.
    pub fn publish(&self, event: Value) { self.inner.publish(None, event); }

    /// Admit a validated peer prompt through the same bounded FIFO as typed
    /// prompts. The caller retains the original frame on `Full` or error.
    /// Compatibility entry point for hosts that know only a peer ID. New
    /// daemon admission paths should pass the complete validated origin.
    pub fn enqueue_peer_prompt(&self, text: String, sender_session_id: &str) -> Result<ExternalPrompt, String> {
        let origin = PeerTurnOrigin::new(sender_session_id.to_owned(), sender_session_id.to_owned(),
            None, None, None, None, "peer_message".to_owned())?;
        self.enqueue_peer_prompt_with_origin(text, origin)
    }

    pub fn enqueue_peer_prompt_with_origin(&self, text: String, origin: PeerTurnOrigin) -> Result<ExternalPrompt, String> {
        origin.validate()?;
        if text.trim().is_empty() { return Err("empty peer prompt".into()); }
        let display = std::panic::catch_unwind(std::panic::AssertUnwindSafe(||
            self.inner.host.public_prompt(&text)
        )).map_err(|_| "peer prompt could not be scrubbed")?
            .map_err(|_| "peer prompt could not be scrubbed")?;
        let _control_guard = self.inner.controls.lock().unwrap();
        let mut state = self.inner.state.lock().unwrap();
        if self.inner.stopping.load(Ordering::Acquire) { return Err("daemon is stopping".into()); }
        if state.busy {
            if state.prompts.len() >= PROMPT_QUEUE_CAPACITY { return Ok(ExternalPrompt::Full); }
            let queue_id = format!("q{}", state.next_queue_id);
            state.next_queue_id += 1;
            let position = state.prompts.len() + 1;
            state.prompts.push_back(Prompt { display_text:None, images:Vec::new(), text, public_text: queue_preview(&display), queue_id: queue_id.clone(), peer_origin: Some(origin.clone()) });
            drop(state);
            self.inner.publish(None, json!({"type":"prompt_queued","data":{
                "id":queue_id,"text":display,"position":position,
                "peer_started":true,"peer_origin":origin.display_label(),"peer_origin_data":origin.to_value()}}));
            Ok(ExternalPrompt::Queued)
        } else {
            let turn = format!("peer-r{:011}", state.next_turn_id);
            state.busy = true;
            state.next_turn_id += 1;
            drop(state);
            self.inner.start_turn(text, turn, Some(origin));
            Ok(ExternalPrompt::Started)
        }
    }

    pub fn shutdown(&mut self) {
        self.inner.stopping.store(true, Ordering::Release);
        self.inner.state.lock().unwrap().clients.clear();
        if let Some(thread) = self.accept_thread.take() { let _ = thread.join(); }
        remove_owned_socket(&self.socket_path, self.socket_ino);
    }
}

impl Drop for DaemonHandle { fn drop(&mut self) { self.shutdown(); } }

fn remove_owned_socket(path: &Path, inode: u64) {
    // Never unlink a different file substituted at this pathname.
    if let Ok(meta) = fs::symlink_metadata(path) {
        if meta.file_type().is_socket() && meta.ino() == inode {
            let _ = fs::remove_file(path);
        }
    }
}

impl Inner {
    fn publish(&self, turn: Option<&str>, mut event: Value) {
        let mut state = self.state.lock().unwrap();
        if event["type"] == "model_changed" {
            if let Some(model) = event["data"]["model"].as_str().filter(|s| !s.is_empty() && !s.chars().any(char::is_control)) { state.model = Some(model.to_owned()); }
        }
        if event["type"] == "effort_verified" {
            if let Some(effort) = event["data"]["effort"].as_str().filter(|s| !s.is_empty() && !s.chars().any(char::is_control)) { state.effort = Some(effort.to_owned()); state.pending_effort = None; }
        }
        if event["type"] == "effort_verification_failed" { state.pending_effort = None; }
        match event["type"].as_str() {
            Some("needs_input") => {
                let data = &event["data"];
                if let Some(id) = data["id"].as_str() {
                    // A provider reused an answer ID for changed content.
                    // No client may approve either version.
                    let changed = state.pending_inputs.iter().any(|item| item["id"].as_str() == Some(id) && item != data);
                    state.pending_inputs.retain(|item| item["id"].as_str() != Some(id));
                    let peer=doxa_protocol::large_peer::pending_peer_send(data);
                    let bytes = state.pending_inputs.iter().filter(|item|doxa_protocol::large_peer::pending_peer_send(item)==peer).map(|item|item.to_string().len()).sum::<usize>();
                    let cap=if peer{MAX_PEER_PENDING_BYTES}else{MAX_PENDING_BYTES};
                    let size = data.to_string().len();
                    let reason = if changed { Some("it changed while it was waiting for an answer") }
                        else if size > cap { Some("it is too large to review") }
                        else if state.pending_inputs.len() >= MAX_PENDING || bytes.saturating_add(size) > cap {
                            Some("too many requests are waiting for an answer") }
                        else { None };
                    if let Some(reason) = reason {
                        // Nobody can review it, so it is denied and the other
                        // requests of this turn stay answerable.
                        self.deny_unreviewable(id);
                        let name = data["tool_name"].as_str().unwrap_or("").chars().take(200).collect::<String>();
                        event = json!({"type":"needs_input_refused","data":{"id":id,"tool_name":name,"reason":reason}});
                    } else {
                        state.pending_inputs.push(data.clone());
                    }
                } else { state.pending_inputs_complete = false; }
            }
            Some("needs_input_resolved") => {
                let id = event["data"]["id"].as_str();
                state.pending_inputs.retain(|item| item["id"].as_str() != id);
            }
            Some("turn_done" | "turn_refused") => {
                state.pending_inputs.clear(); state.pending_inputs_complete = true;
            }
            _ => {},
        }
        let seq = state.next_seq;
        let Some(next) = seq.checked_add(1) else { return; };
        state.next_seq = next;
        if event["type"] == "background_tasks" {
            // Each snapshot replaces the previous one. A long-running task
            // reports for hours and must not push the conversation out of the ring.
            if let Some(stale) = state.tasks_seq.replace(seq) { state.ring.retain(|(seq, _)| *seq != stale); }
        }
        let frame = json!({"type":"event", "seq":seq, "turn":turn, "event":event});
        let bytes = encode_event(&frame);
        state.ring.push_back((seq, bytes.clone()));
        while state.ring.len()>RING_CAPACITY||state.ring.iter().map(|(_,bytes)|bytes.len()).sum::<usize>()>MAX_RING_BYTES{
            if let Some((evicted, _)) = state.ring.pop_front() { state.replay_from = evicted + 1; }
        }
        state.clients.retain(|_, tx| tx.try_send(bytes.clone()).is_ok());
    }

    /// The provider may be waiting for this event to be delivered, so it gets
    /// the answer from another thread.
    fn deny_unreviewable(&self, id: &str) {
        let host = self.host.clone();
        // Each engine reads the fields it knows for "no".
        let answer = json!({"id":id,"answer":{"decision":"deny","declined":true,"cancelled":true,"unreviewable":true}});
        thread::spawn(move || { let _ = host.call("answer_needs_input", &answer); });
    }

    fn start_turn(self: &Arc<Self>, text: String, turn: String, peer_origin: Option<PeerTurnOrigin>) {
        self.start_turn_images(text, turn, peer_origin, Vec::new(), None);
    }
    fn start_turn_images(self: &Arc<Self>, text: String, turn: String, peer_origin: Option<PeerTurnOrigin>, images: Vec<Attachment>, display_text: Option<String>) {
        let inner = self.clone();
        thread::spawn(move || {
            // Refresh the display scrub at execution, just like queued prompt
            // previews. Keep file contents in provider input and persistence;
            // only bounded owner text and labels belong in live event frames.
            let display = display_text.as_deref().map(|text|
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(||inner.host.public_prompt(text)))
                    .ok().and_then(Result::ok));
            let display_failed=matches!(display,Some(None));
            let display=display.flatten().map(|text|doxa_input::event_display(&text));
            let origin = peer_origin.clone();
            inner.run_turn(turn, peer_origin, display, true, |emit| {
                if display_failed{emit(json!({"type":"turn_refused","data":{"reason":"scrub","message":"Attachment prompt could not be scrubbed"}}));}
                else{inner.host.prompt_with_images(&text, &images, origin.as_ref(), emit);}
            });
        });
    }

    /// Adopt a turn the provider started itself. Never blocks the caller: a
    /// control call may hold admission while it waits for that same provider.
    fn start_provider_turn(self: &Arc<Self>, events: Receiver<Value>) {
        let inner = self.clone();
        thread::spawn(move || {
            let (turn, owned) = {
                let _admission = inner.controls.lock().unwrap();
                let mut state = inner.state.lock().unwrap();
                let turn = format!("auto-r{:011}", state.next_turn_id);
                state.next_turn_id += 1;
                // A prompt admitted at the same moment already holds the session.
                // Its host waits for this turn, so leave the busy state to it.
                (turn, !std::mem::replace(&mut state.busy, true))
            };
            inner.run_turn(turn, None, None, owned, |emit| inner.host.run_provider_turn(events, emit));
        });
    }

    /// Run one turn to its terminal event. `owned` turns release the session
    /// and start the next queued prompt when they end.
    fn run_turn(self: &Arc<Self>, turn: String, peer_origin: Option<PeerTurnOrigin>, display: Option<String>, owned: bool,
        work: impl FnOnce(&mut dyn FnMut(Value))) {
            let inner = self;
            // The terminal event is an idle/readiness boundary for clients.
            // Keep it until the host returns and the admission state advances;
            // otherwise a client can see turn_done and immediately have its
            // next control call refused as "busy" or its prompt queued.
            let mut terminal: Option<Value> = None;
            let mut emit = |mut event: Value| {
                if terminal.is_some() { return; }
                // These names are published only by the daemon's canonical
                // peer inbox/sender path, never by engine or provider frames.
                if matches!(event["type"].as_str(), Some("peer_message" | "peer_sent" | "peer_wake_error")) { return; }
                let is_turn_boundary = matches!(event["type"].as_str(), Some("turn_started" | "turn_done" | "turn_refused"));
                if !event["data"].is_object() { event["data"] = json!({}); }
                let started=event["type"]=="turn_started";
                if let Some(data) = event.get_mut("data").and_then(Value::as_object_mut) {
                    if started {if let Some(display)=&display{data.insert("prompt".into(),json!(display));}}
                    // These fields are reserved for host admission. Clear any
                    // provider or middleware values on every frame, then add
                    // them only to the turn boundary events that display them.
                    data.remove("native_tool_audit");
                    data.remove("peer_started");
                    data.remove("peer_origin");
                    data.remove("peer_origin_data");
                    if is_turn_boundary {
                        if let Some(origin) = &peer_origin {
                            data.insert("peer_started".into(), json!(true));
                            data.insert("peer_origin".into(), json!(origin.display_label()));
                            data.insert("peer_origin_data".into(), origin.to_value());
                        } else {
                            data.insert("peer_started".into(), json!(false));
                        }
                    }
                }
                if matches!(event["type"].as_str(), Some("turn_done" | "turn_refused")) {
                    terminal = Some(event);
                } else {
                    inner.publish(Some(&turn), event);
                }
            };
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work(&mut emit)));
            let mut terminal = terminal.unwrap_or_else(|| if result.is_err() {
                json!({"type":"turn_done", "data":{"is_error":true,"error":"host panicked"}})
            } else { json!({"type":"turn_done", "data":{}}) });
            if terminal["type"]=="turn_done"&&terminal["data"]["is_error"]!=true {
                let audit=std::panic::catch_unwind(std::panic::AssertUnwindSafe(||inner.host.take_native_tool_audit())).ok().flatten();
                if let Some(audit)=audit.filter(|audit|serde_json::to_vec(audit).is_ok_and(|bytes|bytes.len()<=8192)) {
                    terminal["data"]["native_tool_audit"]=audit;
                }
            }else{let _=std::panic::catch_unwind(std::panic::AssertUnwindSafe(||inner.host.take_native_tool_audit()));}
            let next = {
                let _admission = inner.controls.lock().unwrap();
                let mut state = inner.state.lock().unwrap();
                let next = if !owned { None } else if inner.stopping.load(Ordering::Acquire) {
                    state.prompts.clear(); state.busy = false; None
                } else if let Some(prompt) = state.prompts.pop_front() {
                    let turn = format!("{}r{:011}", if prompt.peer_origin.is_some() { "peer-" } else { "" }, state.next_turn_id);
                    state.next_turn_id += 1;
                    Some((prompt, turn))
                } else { state.busy = false; None };
                drop(state);
                // Publish under the admission lock so a newly admitted turn
                // cannot overtake this terminal event in the client stream.
                inner.publish(Some(&turn), terminal);
                next
            };
            if let Some((prompt, turn)) = next {
                let display = std::panic::catch_unwind(std::panic::AssertUnwindSafe(||
                    inner.host.public_prompt(prompt.display_text.as_deref().unwrap_or(&prompt.text))
                )).ok().and_then(Result::ok)
                    .unwrap_or_else(|| "[redacted: prompt unavailable]".to_owned());
                let display=if prompt.display_text.is_some(){doxa_input::event_display(&display)}else{display};
                inner.publish(None, json!({"type":"prompt_dequeued","data":{"id":prompt.queue_id,"text":display,
                    "peer_started":prompt.peer_origin.is_some(),"peer_origin":prompt.peer_origin.as_ref().map(PeerTurnOrigin::display_label),
                    "peer_origin_data":prompt.peer_origin.as_ref().map(PeerTurnOrigin::to_value)}}));
                inner.start_turn_images(prompt.text, turn, prompt.peer_origin, prompt.images, prompt.display_text);
            }
    }
}

fn handle_client(inner: Arc<Inner>, stream: UnixStream) {
    struct ConnectionGuard(Arc<Inner>);
    impl Drop for ConnectionGuard {
        fn drop(&mut self) { self.0.active_connections.fetch_sub(1, Ordering::AcqRel); }
    }
    let _guard = ConnectionGuard(inner.clone());
    let id = inner.next_client_id.fetch_add(1, Ordering::Relaxed);
    let (tx, rx) = frame_channel(CLIENT_QUEUE_CAPACITY);
    let mut writer = match stream.try_clone() { Ok(s) => s, Err(_) => return };
    // Capture the replay cursor before reading the transcript boundary.
    // A provider can publish while the file is being inspected; using the
    // later hello next_seq as the history cursor would omit those events.
    let transcript_seq = inner.state.lock().unwrap().next_seq;
    let transcript = match inner.host.transcript_snapshot() {
        Ok(value) => value,
        Err(_) => return,
    };
    // A peer-card journal is presentation history. If it cannot be read,
    // keep the normal attach and transcript snapshot available.
    let peer_history = inner.host.peer_history_snapshot().unwrap_or(None);
    let can_set_model = inner.host.can_set_model();
    let can_set_permission_mode = inner.host.can_set_permission_mode();
    let peer_tools_ready = inner.host.peer_tools_ready();
    let lore_scrub = inner.host.lore_scrub_status();
    let billing = inner.host.billing_snapshot();
    let lore_status = inner.host.lore_status();
    let mut hello = {
        let state = inner.state.lock().unwrap();
        json!({"type":"hello", "proto":1, "doxa":inner.session.doxa_version,
            "session_id":inner.session.session_id, "model":state.model,
            "permission_mode":state.permission_mode, "bypass_armed":false,
            "engine":inner.session.engine, "effort":state.effort,"pending_effort":state.pending_effort, "cwd":inner.session.cwd, "next_seq":state.next_seq,
            "transcript_path":transcript.as_ref().map(|(path, _)| path.to_string_lossy().into_owned()),
            "transcript_bytes":transcript.as_ref().map(|(_, size)| *size),"transcript_seq":transcript_seq,
            "peer_history_path":peer_history.as_ref().map(|(path, _, _)| path.to_string_lossy().into_owned()),
            "peer_history_bytes":peer_history.as_ref().map(|(_, size, _)| *size),
            "peer_history_scope":peer_history.as_ref().map(|(_, _, scope)| scope),
            "running":state.busy,"queued":state.prompts.len(),"remote_driver":remote_identity(&state),
            "pending_inputs":state.pending_inputs,"pending_inputs_complete":state.pending_inputs_complete,
            "can_set_model":can_set_model,
            "can_set_permission_mode":can_set_permission_mode,"peer_tools_ready":peer_tools_ready,"isolation":inner.host.isolation_status(),
            "belief_count":lore_status.as_ref().and_then(|value|value["belief_count"].as_u64()),
            "disabled_tools":lore_status.as_ref().and_then(|value|value["disabled_tools"].as_array().cloned()),
            "lore_enabled":inner.host.lore_enabled(),"lore_scrub":lore_scrub,"billing":billing,"account":inner.host.account_snapshot()})
    };
    // Read after next_seq: a host stores a snapshot before it publishes it, so
    // any change this misses is replayed from that cursor.
    hello["background_tasks"] = inner.host.background_tasks().unwrap_or(Value::Null);
    fit_background_tasks(&mut hello);
    if writer.set_write_timeout(Some(Duration::from_secs(2))).is_err() ||
        writer.write_all(&encode_reply(&hello)).is_err() { return; }
    let writer_thread = thread::spawn(move || {
        while let Ok(bytes) = rx.recv() {
            if writer.write_all(&bytes).is_err() { break; }
        }
        let _ = writer.shutdown(std::net::Shutdown::Both);
    });
    let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
    let mut reader = BufReader::new(stream);
    let mut line = Vec::new();
    let mut uploads = attachments::Uploads::default();
    while !inner.stopping.load(Ordering::Acquire) {
        match read_bounded(&mut reader, &mut line) {
            Ok(0) => break,
            Ok(_) => {},
            Err(err) if err.kind() == io::ErrorKind::TimedOut || err.kind() == io::ErrorKind::WouldBlock => continue,
            Err(_) => break,
        }
        let parsed = if line.len()>MAX_FRAME_BYTES{
            doxa_protocol::decode_line(&line,doxa_protocol::Direction::ClientToServer).map_err(|_|())
        }else{serde_json::from_slice::<Value>(&line).map_err(|_|())};
        line.clear();
        let Ok(frame) = parsed else { continue };
        if !frame.is_object() { continue; }
        match frame["type"].as_str() {
            Some("attach") => {
                let cursor = if frame["cursor"].is_null() { None } else { frame["cursor"].as_u64() };
                if !frame["cursor"].is_null() && cursor.is_none() { break; }
                // This advisory identity comes from the same-user bridge.
                // It never authorizes a call or replaces remote_policy's gates.
                let remote_login = frame.get("remote_login").and_then(Value::as_str)
                    .map(str::trim).filter(|login| !login.is_empty() && login.len() <= 256
                        && !login.chars().any(char::is_control));
                if frame.get("remote_login").is_some_and(|login| !login.is_null()) && remote_login.is_none() { break; }
                if !attach_client_with_identity(&inner, id, cursor, &tx, remote_login) { break; }
            }
            Some("prompt") | Some("call") if !inner.state.lock().unwrap().clients.contains_key(&id) => {
                send(&tx, json!({"type":"reply","id":frame["id"],"ok":false,"error":"attach required"}));
            }
            Some("prompt") => {
                match uploads.resolve(&frame["attachments"]) {
                    Ok(attachments) => { if handle_prompt_attachments(&inner, &tx, &frame, attachments) { uploads.clear(); } }
                    Err(error) => { send(&tx,json!({"type":"reply","id":frame["id"],"ok":false,"error":error})); }
                }
            }
            Some("call") if frame["method"].as_str().is_some_and(|method|method.starts_with("attachment_")) => {
                let images=|| std::panic::catch_unwind(std::panic::AssertUnwindSafe(||inner.host.image_admission()))
                    .unwrap_or_else(|_|Err(NO_IMAGE_INPUT.into()));
                let result=uploads.call(frame["method"].as_str().unwrap(), &frame["params"], images);
                send(&tx,match result {Ok(value)=>json!({"type":"reply","id":frame["id"],"ok":true,"result":value}),Err(error)=>json!({"type":"reply","id":frame["id"],"ok":false,"error":error})});
            }
            Some("call") => handle_call(&inner, &tx, &frame),
            _ => {}
        }
    }
    detach_client(&inner, id);
    drop(tx);
    let _ = writer_thread.join();
}

fn remote_identity(state: &State) -> Option<String> {
    let mut identities: Vec<_> = state.remote_clients.iter().filter(|(id, _)| state.clients.contains_key(id))
        .map(|(_, login)| login.as_str()).collect();
    identities.sort(); identities.dedup();
    if identities.is_empty() { return None; }
    let label = identities.iter().take(3).copied().collect::<Vec<_>>().join(", ");
    Some(if identities.len() > 3 { format!("{label} (+{})", identities.len() - 3) } else { label })
}
fn detach_client(inner: &Inner, id: u64) {
    let mut state = inner.state.lock().unwrap();
    state.clients.remove(&id);
    let changed = state.remote_clients.remove(&id).is_some();
    let identity = remote_identity(&state);
    drop(state);
    if changed { inner.publish(None, json!({"type":"remote_driver_changed","data":{"identity":identity}})); }
}
#[cfg(test)]
fn attach_client(inner: &Inner, id: u64, cursor: Option<u64>, tx: &FrameSender) -> bool {
    attach_client_with_identity(inner, id, cursor, tx, None)
}
fn attach_client_with_identity(inner: &Inner, id: u64, cursor: Option<u64>, tx: &FrameSender, login: Option<&str>) -> bool {
    let _admission = inner.controls.lock().unwrap();
    let mut state = inner.state.lock().unwrap();
    if inner.stopping.load(Ordering::Acquire) { return false; }
    // Replay and registration are one atomic operation with publish.
    if let Some(requested) = cursor {
        let oldest = state.replay_from;
        if requested < oldest {
            // The gap advances the cursor before retained replay starts.
            let gap = json!({"type":"event","seq":oldest - 1,"turn":null,
                "event":{"type":"replay_gap","data":{"from_seq":requested,"to_seq":oldest - 1}}});
            if tx.try_send(encode_event(&gap)).is_err() { return false; }
        }
    }
    let replay: Vec<_> = state.ring.iter().filter(|(seq, _)| cursor.is_none_or(|c| *seq >= c))
        .map(|(_, bytes)| bytes.clone()).collect();
    if replay.len() > CLIENT_QUEUE_CAPACITY { return false; }
    if replay.into_iter().any(|bytes| tx.try_send(bytes).is_err()) { return false; }
    state.clients.insert(id, tx.clone());
    let before = remote_identity(&state);
    let previous = state.remote_clients.remove(&id);
    if let Some(login) = login { state.remote_clients.insert(id, login.to_owned()); }
    let identity = remote_identity(&state);
    let changed = before != identity || previous.as_deref() != login;
    drop(state);
    if changed { inner.publish(None, json!({"type":"remote_driver_changed","data":{"identity":identity}})); }
    true
}

#[cfg(test)]
fn handle_prompt(inner: &Arc<Inner>, tx: &FrameSender, frame: &Value) {
    handle_prompt_attachments(inner,tx,frame,Vec::new());
}
fn handle_prompt_attachments(inner: &Arc<Inner>, tx: &FrameSender, frame: &Value, attachments: Vec<Attachment>) -> bool {
    let Some(req_id) = frame["id"].as_u64() else { return false; };
    let Some(text) = frame["text"].as_str() else {
        send(tx, json!({"type":"reply","id":req_id,"ok":false,"error":"invalid prompt"})); return false;
    };
    if attachments.iter().any(Attachment::is_image) {
        let admission=std::panic::catch_unwind(std::panic::AssertUnwindSafe(||inner.host.image_admission()))
            .unwrap_or_else(|_|Err(NO_IMAGE_INPUT.into()));
        if let Err(error)=admission {send(tx,json!({"type":"reply","id":req_id,"ok":false,"error":error}));return false;}
    }
    if text.trim().is_empty() && attachments.is_empty() {
        send(tx, json!({"type":"reply","id":req_id,"ok":false,"error":"empty prompt"})); return false;
    }
    let display_text=(!attachments.is_empty()).then(||doxa_input::display_text(text,&attachments));
    let display = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(||
        inner.host.public_prompt(display_text.as_deref().unwrap_or(text))
    )) {
        Ok(Ok(display)) => display,
        _ => {
            send(tx, json!({"type":"reply","id":req_id,"ok":false,"error":"prompt could not be scrubbed"}));
            return false;
        }
    };
    let display=if display_text.is_some(){doxa_input::event_display(&display)}else{display};
    let text=doxa_input::prompt_text(text,&attachments);
    let images:Vec<_>=attachments.into_iter().filter(Attachment::is_image).collect();
    // Admit prompts in the same order as permission changes. Scrubbing runs
    // before this lock so a slow sidecar cannot block unrelated controls.
    let _control_guard = inner.controls.lock().unwrap();
    let mut state = inner.state.lock().unwrap();
    if inner.stopping.load(Ordering::Acquire) {
        send(tx, json!({"type":"reply","id":req_id,"ok":false,"error":"daemon is stopping"})); return false;
    }
    // The bridge checks its policy before forwarding, then the daemon checks
    // again under the same admission lock as permission changes. A local UI
    // cannot raise access between the bridge's status read and this prompt.
    if frame["remote"] == true && matches!(state.permission_mode.as_str(), "bypassPermissions" | "dontAsk" | "full-access")
        && frame["remote_allow_unrestricted"] != true {
        send(tx,json!({"type":"reply","id":req_id,"ok":false,"error":"remote prompt refused in unrestricted permission mode"}));return false;
    }
    if state.busy {
        if state.prompts.len() == PROMPT_QUEUE_CAPACITY {
            send(tx, json!({"type":"reply","id":req_id,"ok":false,"error":"prompt queue full"})); return false;
        }
        let queue_id = format!("q{}", state.next_queue_id);
        state.next_queue_id += 1;
        let position = state.prompts.len() + 1;
        if !send(tx, json!({"type":"reply","id":req_id,"ok":true,"queued":true,"position":position,"queue_id":queue_id})) { return false; }
        state.prompts.push_back(Prompt { display_text, images, text: text.to_owned(), public_text: queue_preview(&display), queue_id: queue_id.clone(), peer_origin: None });
        drop(state);
        // The reply acknowledges admission; the event also lets the origin
        // display the queued prompt alongside every other attached client.
        let event = json!({"type":"prompt_queued","data":{"id":queue_id,"text":display,"position":position}});
        inner.publish(None, event);
    } else {
        let turn = format!("r{:011}", state.next_turn_id);
        if !send(tx, json!({"type":"reply","id":req_id,"ok":true,"turn":turn})) { return false; }
        state.busy = true;
        state.next_turn_id += 1;
        drop(state);
        inner.start_turn_images(text.to_owned(), turn, None, images, display_text);
    }
    true
}

fn handle_call(inner: &Arc<Inner>, tx: &FrameSender, frame: &Value) {
    let Some(req_id) = frame["id"].as_u64() else { return; };
    let Some(method) = frame["method"].as_str() else { return; };
    let params = frame.get("params").filter(|v| v.is_object()).cloned().unwrap_or_else(|| json!({}));
    let _control_guard = matches!(method, "set_isolation" | "isolation_migration_plan" | "verify_resume" | "checkpoint_for_migration" | "isolation_migration_stop" | "set_model" | "set_effort" | "set_permission_mode" | "switch_branch" | "stop" | "stop_if_idle")
        .then(|| inner.controls.lock().unwrap());
    let (result, changed) = if method == "answer_needs_input" {
        let reviewed = params.get("reviewed_request");
        let authorized = {
            let state = inner.state.lock().unwrap();
            state.pending_inputs_complete && state.pending_inputs.iter().any(|item|
                item["id"].as_str().is_some() && item["id"].as_str() == params["id"].as_str()
                && reviewed.is_none_or(|reviewed| reviewed == item))
        };
        if authorized { (inner.host.call(method, &params), None) }
        else { (Err("Input request changed, expired, or cannot be completely reviewed".into()), None) }
    } else if method == "queue" {
        let state = inner.state.lock().unwrap();
        let queue: Vec<_> = state.prompts.iter().map(|item| json!({
            "id":item.queue_id,"text":item.public_text
        })).collect();
        (Ok(json!({"queue":queue})), None)
    } else if method == "cancel_queued" {
        let id = params.get("id").and_then(Value::as_str);
        let position = params.get("position").and_then(Value::as_u64);
        if id.is_none_or(str::is_empty) {
            (Err("cancel_queued requires an exact queued prompt id; resolve positions from a fresh queue listing".into()), None)
        } else if params.get("position").is_some_and(|v| !v.is_u64()) || position == Some(0) {
            (Err("position must be a positive 1-based number".into()), None)
        } else {
            let mut state = inner.state.lock().unwrap();
            let id = id.expect("validated exact id");
            let index = state.prompts.iter().position(|item| item.queue_id == id);
            let expected_index = position.and_then(|position| usize::try_from(position).ok())
                .and_then(|position| position.checked_sub(1));
            if position.is_some() && index != expected_index {
                (Err("queue changed; refresh the queue and retry with its exact prompt id".into()), None)
            } else { match index.and_then(|index| state.prompts.remove(index)) {
                Some(item) => (Ok(json!({})), Some(json!({"type":"prompt_cancelled","data":{
                    "id":item.queue_id,"text":item.public_text
                }}))),
                None => (Err("no such queued prompt (already started, cancelled, or discarded)".into()), None),
            } }
        }
    } else if method == "stop_if_idle" {
        // Prompt admission (including peers) holds the same control lock.
        // Check the authoritative queue before stopping, then keep the lock
        // through the host call and shutdown flag so no turn can slip in.
        let provider_active = inner.host.has_active_work();
        let state = inner.state.lock().unwrap();
        let idle = !provider_active && !state.busy && state.prompts.is_empty()
            && !inner.stopping.load(Ordering::Acquire);
        drop(state);
        if idle { (inner.host.call("stop", &params), None) }
        else { (Err("clear requires an idle session with no queued prompts".into()), None) }
    } else if method == "get_state" {
        let state = inner.state.lock().unwrap();
        (Ok(json!({"pending_inputs":state.pending_inputs,"pending_inputs_complete":state.pending_inputs_complete,
            "running":state.busy,"queued":state.prompts.len(),"model":state.model,
            "effort":state.effort,"pending_effort":state.pending_effort})), None)
    } else if method == "status" {
        let can_set_model = inner.host.can_set_model();
        let can_set_permission_mode = inner.host.can_set_permission_mode();
        let peer_tools_ready = inner.host.peer_tools_ready();
        let lore_scrub = inner.host.lore_scrub_status();
        let billing = inner.host.billing_snapshot();
        let lore_status = inner.host.lore_status();
        let background_tasks = inner.host.background_tasks();
        let state = inner.state.lock().unwrap();
        (Ok(json!({"status":{"session_id":inner.session.session_id,"cwd":inner.session.cwd,
            "model":state.model,"permission_mode":state.permission_mode,
            "engine":inner.session.engine,"effort":state.effort,"pending_effort":state.pending_effort,"running":state.busy,"queued":state.prompts.len(),"remote_driver":remote_identity(&state),
            "can_set_model":can_set_model,
            "can_set_permission_mode":can_set_permission_mode,"peer_tools_ready":peer_tools_ready,"isolation":inner.host.isolation_status(),
            "belief_count":lore_status.as_ref().and_then(|value|value["belief_count"].as_u64()),
            "disabled_tools":lore_status.as_ref().and_then(|value|value["disabled_tools"].as_array().cloned()),
            "lore_enabled":inner.host.lore_enabled(),"lore_scrub":lore_scrub,"billing":billing,"account":inner.host.account_snapshot(),"background_tasks":background_tasks}})), None)
    } else if matches!(method,"set_isolation"|"isolation_migration_plan"|"verify_resume" | "checkpoint_for_migration"|"isolation_migration_stop") {
        let provider_active=inner.host.has_active_work();
        let idle = {
            let state = inner.state.lock().unwrap();
            !provider_active && !state.busy && state.prompts.is_empty() && state.pending_inputs_complete && state.pending_inputs.is_empty() && !inner.stopping.load(Ordering::Acquire)
        };
        if !idle { (Err("isolation changes require an idle session with no queued prompts or pending approvals".into()),None) }
        else {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(||inner.host.call(method,&params)))
                .unwrap_or_else(|_|Err("isolation host failed".into()));
            let changed=result.as_ref().ok().filter(|_|method=="set_isolation").and_then(|reply|reply.get("isolation"))
                .map(|value|json!({"type":"isolation_changed","data":{"isolation":value}}));
            (result,changed)
        }
    } else if method == "switch_branch" {
        let idle = {
            let state = inner.state.lock().unwrap();
            !state.busy && state.prompts.is_empty() && !inner.stopping.load(Ordering::Acquire)
        };
        if !idle {
            (Err("branch switch requires an idle session with no queued prompts".into()), None)
        } else {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(||
                inner.host.call(method, &params)
            )).unwrap_or_else(|_| Err("branch switch host panicked".into()));
            let event = result.as_ref().ok().and_then(|value| value["base"].as_str())
                .map(|base| json!({"type":"branch_changed","data":{"base":base}}));
            (result, event)
        }
    } else if method == "set_effort" {
        // Admission and control share the state mutex. A prompt cannot be
        // admitted between the idle check and the host's effort update.
        let refuse = {
            let state = inner.state.lock().unwrap();
            state.busy || !state.prompts.is_empty() || inner.stopping.load(Ordering::Acquire)
        };
        if refuse {
            (Err("effort change requires an idle session with no queued prompts".into()), None)
        } else {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(||
                inner.host.call(method, &params)
            )).unwrap_or_else(|_| Err("effort host panicked".into())).and_then(|extra| {
                let requested = params.get("effort").and_then(Value::as_str);
                let selected = extra.get("effort").and_then(Value::as_str);
                if selected.is_some_and(|value| Some(value) == requested && !value.is_empty()
                    && !value.chars().any(char::is_control)) { Ok(extra) }
                else { Err("host returned invalid effort reply".into()) }
            });
            let changed = result.as_ref().ok().and_then(|extra| extra["effort"].as_str())
                .map(|effort| {
                    let pending = result.as_ref().ok().is_some_and(|extra| extra["verification_pending"] == true);
                    let mut state = inner.state.lock().unwrap();
                    if pending { state.pending_effort = Some(effort.to_owned()); }
                    else { state.effort = Some(effort.to_owned()); state.pending_effort = None; }
                    json!({"type":if pending { "effort_requested" } else { "effort_changed" },"data":{"effort":effort,"verification_pending":pending}})
                });
            (result, changed)
        }
    } else if matches!(method, "set_model" | "set_permission_mode") {
        // Control calls may wait on a sidecar. Hold the control lock across
        // that call, but never the global state lock: event publishing and
        // status reads must remain responsive while a sidecar answers.
        let refuse_model = method == "set_model" && inner.host.model_change_requires_idle() && {
            let state = inner.state.lock().unwrap();
            state.busy || !state.prompts.is_empty() || inner.stopping.load(Ordering::Acquire)
        };
        let refuse_permission = method == "set_permission_mode" && inner.host.permission_change_requires_idle()
            && !inner.host.can_set_permission_mode_while_running(params["mode"].as_str().unwrap_or("")) && {
            let state = inner.state.lock().unwrap();
            state.busy || !state.prompts.is_empty() || inner.stopping.load(Ordering::Acquire)
        };
        let refuse_dont_ask = {
            let state = inner.state.lock().unwrap();
            method == "set_permission_mode" && params["mode"] == "dontAsk"
                && state.permission_mode != "dontAsk" && (state.busy || !state.prompts.is_empty())
        };
        if refuse_model {
            (Err("Finish the current response and queued prompts, then change the model for the next turn".into()), None)
        } else if refuse_permission {
            (Err("Finish the current response and queued prompts, then change permissions for the next turn".into()), None)
        } else if refuse_dont_ask {
            (Err("dontAsk requires an idle session with no queued prompts".into()), None)
        } else {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(||
                inner.host.call(method, &params)
            )).unwrap_or_else(|_| Err("host panicked".into())).and_then(|extra| {
                let field = if method == "set_model" { "model" } else { "mode" };
                let valid = extra.get(field).and_then(Value::as_str).is_some_and(|value| {
                    !value.trim().is_empty()
                        && !value.chars().any(char::is_control)
                        && (field != "mode" ||
                            (matches!(value, "default" | "acceptEdits" | "plan" | "auto" | "dontAsk" | "on-request" | "full-access")
                                && params["mode"] == value))
                });
                if valid { Ok(extra) } else { Err(format!("host returned invalid {field} reply")) }
            });
            let changed = match (&result, method) {
                (Ok(extra), "set_model") => extra["model"].as_str().map(|model| {
                    let mut state = inner.state.lock().unwrap();
                    state.model = if model == "default" { None } else { Some(model.to_owned()) };
                    if extra.get("effort").is_some() { state.effort = extra["effort"].as_str().map(str::to_owned); }
                    json!({"type":"model_changed","data":{"model":model,"effort":state.effort}})
                }),
                (Ok(extra), "set_permission_mode") => extra["mode"].as_str().map(|mode| {
                    let mut state = inner.state.lock().unwrap();
                    state.permission_mode = mode.to_owned();
                    json!({"type":"permission_mode_changed","data":{"mode":mode}})
                }),
                _ => None,
            };
            (result, changed)
        }
    } else { (inner.host.call(method, &params), None) };
    let stop_ok = matches!(method, "stop" | "stop_if_idle" | "isolation_migration_stop")
        && matches!(&result, Ok(value) if value.is_object());
    match result {
        Ok(extra) if extra.is_object() => {
            let mut reply = json!({"type":"reply","id":req_id,"ok":true});
            for (key, value) in extra.as_object().unwrap() {
                if key != "type" && key != "id" && key != "ok"&&key!=doxa_protocol::large_peer::MARKER&&key!=doxa_protocol::large_peer::RPC_FIELD { reply[key] = value.clone(); }
            }
            if matches!(method,"peer_history"|"get_state")&&serde_json::to_vec(&reply).is_ok_and(|raw|raw.len()+1>MAX_FRAME_BYTES){
                reply[doxa_protocol::large_peer::RPC_FIELD]=json!(method);
            }
            send(tx, reply);
            if let Some(event) = changed { inner.publish(None, event); }
        }
        Ok(_) => { send(tx, json!({"type":"reply","id":req_id,"ok":false,"error":"host returned invalid reply"})); }
        Err(error) => { send(tx, json!({"type":"reply","id":req_id,"ok":false,"error":error})); }
    }
    if stop_ok { inner.stopping.store(true, Ordering::Release); }
}

fn send(tx: &FrameSender, frame: Value) -> bool { tx.try_send(encode_reply(&frame)).is_ok() }

/// Drop task rows until the hello fits one frame. Pending inputs may already
/// fill most of it, and an oversized hello would refuse the attach.
fn fit_background_tasks(hello: &mut Value) {
    while doxa_protocol::encode_line(hello, doxa_protocol::Direction::ServerToClient).is_err() {
        let tasks = &mut hello["background_tasks"];
        if tasks["tasks"].as_array_mut().and_then(Vec::pop).is_none() { return; }
        tasks["omitted"] = json!(tasks["omitted"].as_u64().unwrap_or(0) + 1);
    }
}

fn encode_reply(frame: &Value) -> Vec<u8> {
    if let Ok(bytes)=doxa_protocol::encode_line(frame,doxa_protocol::Direction::ServerToClient){bytes}else{
        let fallback = json!({"type":frame["type"],"id":frame["id"],"ok":false,
            "error":"reply exceeded the frame cap"});
        let mut bytes = serde_json::to_vec(&fallback).unwrap_or_default();
        bytes.push(b'\n');
        bytes
    }
}

fn encode_event(frame: &Value) -> Vec<u8> {
    if let Ok(encoded)=doxa_protocol::encode_line(frame,doxa_protocol::Direction::ServerToClient){return encoded;}
    let kind = frame["event"]["type"].as_str().unwrap_or("unknown");
    let kind: String = kind.chars().take(128).collect();
    let slim = json!({"type":"event","seq":frame["seq"],"turn":frame["turn"],
        "event":{"type":kind,"data":{"truncated":true,
        "note":"event exceeded the frame cap; see the transcript"}}});
    encode_reply(&slim)
}

fn read_bounded(reader: &mut BufReader<UnixStream>, line: &mut Vec<u8>) -> io::Result<usize> {
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() { return if line.is_empty() { Ok(0) } else { Err(io::ErrorKind::UnexpectedEof.into()) }; }
        let n = available.iter().position(|b| *b == b'\n').map_or(available.len(), |n| n + 1);
        if line.len() + n > doxa_protocol::large_peer::line_limit(line,&available[..n]) { return Err(io::Error::new(io::ErrorKind::InvalidData, "frame too large")); }
        let complete = available[n - 1] == b'\n';
        line.extend_from_slice(&available[..n]);
        reader.consume(n);
        if complete { return Ok(line.len()); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn large_peer_frames_keep_the_original_total_client_queue_and_ring_byte_ceilings(){
        let(tx,rx)=frame_channel(CLIENT_QUEUE_CAPACITY);let clone=tx.clone();
        for _ in 0..64{tx.try_send(vec![0;1024*1024]).unwrap();}
        assert_eq!(tx.budget.lock().unwrap().bytes,MAX_CLIENT_QUEUE_BYTES);
        assert!(matches!(clone.try_send(vec![0]),Err(mpsc::TrySendError::Full(_))));rx.try_recv().unwrap();assert_eq!(tx.budget.lock().unwrap().bytes,MAX_CLIENT_QUEUE_BYTES-1024*1024);clone.try_send(vec![0;1024*1024]).unwrap();drop(rx);assert_eq!(tx.budget.lock().unwrap().bytes,0);assert!(matches!(tx.try_send(vec![0]),Err(mpsc::TrySendError::Disconnected(_))));
        let dir=tempfile::tempdir().unwrap();let daemon=Daemon::bind(dir.path(),Session{session_id:"peer-ring".into(),cwd:"/fixture".into(),model:None,engine:"fixture".into(),doxa_version:"fixture".into()},Arc::new(StopHost(AtomicUsize::new(0)))).unwrap();
        for _ in 0..400{daemon.inner.publish(None,json!({"type":"peer_message","data":{"body":"\u{1}".repeat(16384)}}));}
        let state=daemon.inner.state.lock().unwrap();assert!(state.ring.len()<RING_CAPACITY);assert!(state.ring.iter().map(|(_,bytes)|bytes.len()).sum::<usize>()<=MAX_RING_BYTES);let last=serde_json::from_slice::<Value>(&state.ring.back().unwrap().1).unwrap();assert_eq!(last["event"]["data"]["body"],"\u{1}".repeat(16384));assert_ne!(last["event"]["data"]["truncated"],true);
    }

    struct StopHost(AtomicUsize);
    impl Host for StopHost {
        fn prompt(&self, _: &str, _: &mut dyn FnMut(Value)) {}
        fn call(&self, method: &str, _: &Value) -> Result<Value, String> {
            if method == "stop" { self.0.fetch_add(1, Ordering::Relaxed); }
            Ok(json!({}))
        }
    }

    #[test]
    fn clear_stop_is_rejected_for_busy_or_queued_session_and_closes_admission() {
        let dir = tempfile::tempdir().unwrap();
        let host = Arc::new(StopHost(AtomicUsize::new(0)));
        let daemon = Daemon::bind(dir.path(), Session {
            session_id: "clear-stop-test".into(), cwd: "/tmp".into(), model: None,
            engine: "test".into(), doxa_version: "test".into(),
        }, host.clone()).unwrap();
        let (tx, rx) = frame_channel(CLIENT_QUEUE_CAPACITY);
        let call = json!({"id":1,"method":"stop_if_idle","params":{}});
        daemon.inner.state.lock().unwrap().busy = true;
        handle_call(&daemon.inner, &tx, &call);
        assert_eq!(serde_json::from_slice::<Value>(&rx.try_recv().unwrap()).unwrap()["ok"], false);
        assert_eq!(host.0.load(Ordering::Relaxed), 0);
        {
            let mut state = daemon.inner.state.lock().unwrap();
            state.busy = false;
            state.prompts.push_back(Prompt { display_text:None, images: Vec::new(), text: "queued".into(), public_text: "queued".into(),
                queue_id: "q1".into(), peer_origin: None });
        }
        handle_call(&daemon.inner, &tx, &call);
        assert_eq!(serde_json::from_slice::<Value>(&rx.try_recv().unwrap()).unwrap()["ok"], false);
        assert_eq!(host.0.load(Ordering::Relaxed), 0);
        daemon.inner.state.lock().unwrap().prompts.clear();
        handle_call(&daemon.inner, &tx, &call);
        assert_eq!(serde_json::from_slice::<Value>(&rx.try_recv().unwrap()).unwrap()["ok"], true);
        assert_eq!(host.0.load(Ordering::Relaxed), 1);
        let prompt = json!({"id":2,"text":"late prompt"});
        handle_prompt(&daemon.inner, &tx, &prompt);
        assert_eq!(serde_json::from_slice::<Value>(&rx.try_recv().unwrap()).unwrap()["ok"], false);
    }

    struct NoopHost;
    impl Host for NoopHost {
        fn prompt(&self, _: &str, _: &mut dyn FnMut(Value)) {}
        fn call(&self, _: &str, _: &Value) -> Result<Value, String> { Ok(json!({})) }
    }

    struct FailingPeerHistoryHost;
    impl Host for FailingPeerHistoryHost {
        fn prompt(&self, _: &str, _: &mut dyn FnMut(Value)) {}
        fn peer_history_snapshot(&self) -> io::Result<Option<(PathBuf, u64, String)>> {
            Err(io::Error::other("synthetic sidecar failure"))
        }
        fn call(&self, _: &str, _: &Value) -> Result<Value, String> { Ok(json!({})) }
    }

    #[test]
    fn peer_history_snapshot_failure_does_not_block_hello_or_attach() {
        let dir = tempfile::tempdir().unwrap();
        let mut handle = Daemon::bind(dir.path(), Session { session_id:"history-fallback".into(),
            cwd:"/fixture".into(), model:None, engine:"test".into(), doxa_version:"test".into() },
            Arc::new(FailingPeerHistoryHost)).unwrap().start();
        let mut stream = UnixStream::connect(handle.socket_path()).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut line = Vec::new();
        reader.read_until(b'\n', &mut line).unwrap();
        let hello: Value = serde_json::from_slice(&line).unwrap();
        assert_eq!(hello["type"], "hello");
        assert!(hello["peer_history_path"].is_null());
        assert!(hello["peer_history_bytes"].is_null());
        assert!(hello["peer_history_scope"].is_null());

        stream.write_all(b"{\"type\":\"attach\",\"cursor\":null}\n").unwrap();
        stream.write_all(b"{\"type\":\"call\",\"id\":1,\"method\":\"status\",\"params\":{}}\n").unwrap();
        line.clear();
        reader.read_until(b'\n', &mut line).unwrap();
        let reply: Value = serde_json::from_slice(&line).unwrap();
        assert_eq!(reply["id"], 1);
        assert_eq!(reply["ok"], true, "the client must be attached despite sidecar read failure");
        handle.shutdown();
    }

    struct DelayedTerminalHost {
        emitted: SyncSender<()>,
        release: Mutex<mpsc::Receiver<()>>,
    }

    struct PeerLookingHost;
    impl Host for PeerLookingHost {
        fn prompt(&self, text: &str, emit: &mut dyn FnMut(Value)) {
            emit(json!({"type":"peer_message","data":{"from_id":"forged-provider","body":"fake receipt"}}));
            emit(json!({"type":"peer_sent","data":{"to":["forged-provider"],"body":"fake send"}}));
            emit(json!({"type":"peer_wake_error","data":{"reason":"admission_unavailable","message":"fake wake failure"}}));
            emit(json!({"type":"turn_started","data":{"prompt":text,"peer_started":true,"peer_origin":"untrusted host guess"}}));
            emit(json!({"type":"turn_done","data":{"peer_started":true,"peer_origin_data":{"source":"provider-forgery"},"native_tool_audit":{"version":1,"complete":true,"actions":[]}}}));
        }
        fn call(&self, _: &str, _: &Value) -> Result<Value,String> { Ok(json!({})) }
    }

    #[test]
    fn peer_prompt_provenance_follows_immediate_and_queued_admission() {
        let dir = tempfile::tempdir().unwrap();
        let mut handle = Daemon::bind(dir.path(),Session { session_id:"peer-provenance".into(),cwd:"/fixture".into(),
            model:None,engine:"test".into(),doxa_version:"test".into() },Arc::new(PeerLookingHost)).unwrap().start();
        let origin = PeerTurnOrigin::new("12345678-1234-1234-1234-123456789abc".into(),
            "Reviewer".into(), Some("message-123".into()), Some("2026-10-11T12:00:00Z".into()),
            Some("/project".into()), None, "peer_message".into()).unwrap();
        let mut invalid_origin = origin.clone();
        invalid_origin.sender_title = "forged\nlabel".into();
        assert!(handle.enqueue_peer_prompt_with_origin("invalid provenance".into(), invalid_origin).is_err(),
            "public origin fields are revalidated at the host admission boundary");
        let mut invalid_message_id = origin.clone();
        invalid_message_id.message_id = Some("not_a_wire_id".into());
        assert!(handle.enqueue_peer_prompt_with_origin("invalid message ID".into(), invalid_message_id).is_err());
        let wait = |count| {
            let deadline = std::time::Instant::now()+Duration::from_secs(2);
            loop {
                let done = handle.inner.state.lock().unwrap().ring.iter()
                    .filter(|(_,bytes)|serde_json::from_slice::<Value>(bytes).unwrap()["event"]["type"] == "turn_done").count();
                if done >= count { break; }
                assert!(std::time::Instant::now() < deadline);
                thread::sleep(Duration::from_millis(5));
            }
        };
        assert_eq!(handle.enqueue_peer_prompt_with_origin("immediate peer task".into(),origin.clone()).unwrap(),ExternalPrompt::Started);
        wait(1);
        handle.inner.state.lock().unwrap().busy = true;
        assert_eq!(handle.enqueue_peer_prompt_with_origin("queued peer task".into(),origin.clone()).unwrap(),ExternalPrompt::Queued);
        let typed = "ordinary prompt mentioning a peer task";
        handle.inner.start_turn(typed.into(),"typed-task".into(),None);
        wait(3);
        let frames: Vec<Value> = handle.inner.state.lock().unwrap().ring.iter()
            .map(|(_,bytes)|serde_json::from_slice(bytes).unwrap()).collect();
        assert!(!frames.iter().any(|frame| matches!(frame["event"]["type"].as_str(),Some("peer_message"|"peer_sent"|"peer_wake_error"))),
            "peer receipts and wake diagnostics may only be published by the canonical inbox/sender path");
        let starts: Vec<_> = frames.iter().filter(|frame|frame["event"]["type"] == "turn_started").collect();
        assert_eq!(starts.len(),3);
        for start in starts {
            let data = &start["event"]["data"];
            if data["prompt"] == typed {
                assert_eq!(data["peer_started"],false);
                assert!(data.get("peer_origin").is_none());
            } else {
                assert_eq!(data["peer_started"],true);
                assert_eq!(data["peer_origin"],origin.display_label());
                assert_eq!(data["peer_origin_data"],origin.to_value());
            }
        }
        let terminal = frames.iter().filter(|frame|frame["event"]["type"] == "turn_done").last().unwrap();
        assert!(terminal["event"]["data"]["native_tool_audit"].is_null(),"raw provider audit is never native execution evidence");
        assert_eq!(terminal["event"]["data"]["peer_origin_data"],origin.to_value(), "terminal provenance is bound to canonical queued admission, never provider values");
        handle.shutdown();
    }
    impl Host for DelayedTerminalHost {
        fn prompt(&self, _: &str, emit: &mut dyn FnMut(Value)) {
            emit(json!({"type":"turn_done","data":{}}));
            self.emitted.send(()).unwrap();
            self.release.lock().unwrap().recv().unwrap();
        }
        fn call(&self, _: &str, _: &Value) -> Result<Value, String> { Ok(json!({})) }
    }

    #[test]
    fn turn_done_is_published_only_after_the_session_becomes_idle() {
        let dir = tempfile::tempdir().unwrap();
        let (emitted_tx, emitted_rx) = mpsc::sync_channel(1);
        let (release_tx, release_rx) = mpsc::sync_channel(1);
        let host = Arc::new(DelayedTerminalHost { emitted: emitted_tx, release: Mutex::new(release_rx) });
        let daemon = Daemon::bind(dir.path(), Session {
            session_id: "terminal-boundary".into(), cwd: "/fixture".into(), model: None,
            engine: "test".into(), doxa_version: "test".into(),
        }, host).unwrap();
        daemon.inner.state.lock().unwrap().busy = true;
        daemon.inner.start_turn("hello".into(), "r1".into(), None);
        emitted_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(daemon.inner.state.lock().unwrap().ring.iter().all(|(_, bytes)|
            !String::from_utf8_lossy(bytes).contains("turn_done")));
        release_tx.send(()).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            let state = daemon.inner.state.lock().unwrap();
            let visible = state.ring.iter().any(|(_, bytes)| String::from_utf8_lossy(bytes).contains("turn_done"));
            if visible {
                assert!(!state.busy, "a visible terminal event must release idle admission");
                break;
            }
            drop(state);
            assert!(std::time::Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// Reports one provider-started turn and records the prompts it receives.
    struct SelfStartingHost { handler: Mutex<Option<ProviderEventHandler>>, prompts: Mutex<Vec<String>> }
    impl Host for SelfStartingHost {
        fn prompt(&self, text: &str, emit: &mut dyn FnMut(Value)) {
            self.prompts.lock().unwrap().push(text.into());
            emit(json!({"type":"turn_done","data":{}}));
        }
        fn call(&self, _: &str, _: &Value) -> Result<Value, String> { Ok(json!({})) }
        fn set_provider_event_handler(&self, handler: ProviderEventHandler) -> bool {
            *self.handler.lock().unwrap() = Some(handler); true
        }
        fn background_tasks(&self) -> Option<Value> { Some(json!({"running":1})) }
    }

    #[test]
    fn provider_started_turn_holds_the_session_and_releases_queued_prompts() {
        let dir = tempfile::tempdir().unwrap();
        let host = Arc::new(SelfStartingHost { handler: Mutex::new(None), prompts: Mutex::new(Vec::new()) });
        let mut daemon = Daemon::bind(dir.path(), Session {
            session_id: "self-started".into(), cwd: "/fixture".into(), model: None,
            engine: "test".into(), doxa_version: "test".into(),
        }, host.clone()).unwrap().start();
        let wait = |what: &str, ready: &dyn Fn() -> bool| {
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while !ready() {
                assert!(std::time::Instant::now() < deadline, "timed out waiting for {what}");
                thread::sleep(Duration::from_millis(2));
            }
        };
        let handler = host.handler.lock().unwrap().clone().expect("installed at daemon start");
        let (events, turn) = mpsc::sync_channel(8);
        assert!(handler(ProviderEvent::Turn(turn)));
        wait("a busy session", &|| daemon.has_active_work());
        events.send(json!({"type":"text_delta","data":{"text":"follow-up"}})).unwrap();
        assert_eq!(daemon.enqueue_peer_prompt("next".into(), "peer-1").unwrap(), ExternalPrompt::Queued);
        assert!(host.prompts.lock().unwrap().is_empty(), "a prompt must wait for the provider's own turn");
        events.send(json!({"type":"turn_done","data":{}})).unwrap();
        drop(events);
        wait("the queued prompt", &|| host.prompts.lock().unwrap().as_slice() == ["next"]);
        wait("an idle session", &|| !daemon.has_active_work());
        assert!(handler(ProviderEvent::Event(json!({"type":"background_tasks","data":{"running":1}}))));
        let events: Vec<Value> = daemon.inner.state.lock().unwrap().ring.iter()
            .map(|(_, bytes)| serde_json::from_slice(bytes).unwrap()).collect();
        let turn_of = |kind: &str| events.iter().find(|frame| frame["event"]["type"] == kind).unwrap()["turn"].clone();
        assert!(turn_of("text_delta").as_str().unwrap().starts_with("auto-r"));
        assert!(turn_of("background_tasks").is_null(), "session state belongs to no turn");
        daemon.shutdown();
        assert!(!handler(ProviderEvent::Event(json!({"type":"background_tasks","data":{}}))), "a stopped daemon refuses activity");
    }

    #[test]
    fn hello_restores_background_tasks_without_outgrowing_its_frame() {
        struct TaskHost(Value);
        impl Host for TaskHost {
            fn prompt(&self, _: &str, _: &mut dyn FnMut(Value)) {}
            fn call(&self, _: &str, _: &Value) -> Result<Value, String> { Ok(json!({})) }
            fn background_tasks(&self) -> Option<Value> { Some(self.0.clone()) }
        }
        let dir = tempfile::tempdir().unwrap();
        let rows: Vec<Value> = (0..30).map(|id| json!({"id":format!("a{id}"),"title":"t".repeat(900)})).collect();
        let daemon = Daemon::bind(dir.path(), Session {
            session_id: "task-hello".into(), cwd: "/fixture".into(), model: None,
            engine: "test".into(), doxa_version: "test".into(),
        }, Arc::new(TaskHost(json!({"running":30,"omitted":0,"tasks":rows})))).unwrap().start();
        let hello = || -> Value {
            let mut line = String::new();
            std::io::BufRead::read_line(&mut BufReader::new(UnixStream::connect(daemon.socket_path()).unwrap()), &mut line).unwrap();
            serde_json::from_str(&line).unwrap()
        };
        let full = hello();
        assert_eq!(full["background_tasks"]["tasks"].as_array().unwrap().len(), 30);
        // Pending approvals may fill most of the frame. The attach comes first.
        daemon.inner.state.lock().unwrap().pending_inputs = vec![json!({"id":"p","title":"x".repeat(47 * 1024)})];
        let tight = hello();
        assert_eq!((tight["type"].as_str(), tight["pending_inputs"].as_array().unwrap().len()), (Some("hello"), 1));
        let kept = tight["background_tasks"]["tasks"].as_array().unwrap().len();
        assert!((1..30).contains(&kept), "{kept}");
        assert_eq!((tight["background_tasks"]["running"].as_u64(), tight["background_tasks"]["omitted"].as_u64()),
            (Some(30), Some(30 - kept as u64)));
    }

    #[test]
    fn task_snapshots_never_push_the_conversation_out_of_replay() {
        let dir = tempfile::tempdir().unwrap();
        let daemon = Daemon::bind(dir.path(), Session {
            session_id: "task-ring".into(), cwd: "/fixture".into(), model: None,
            engine: "test".into(), doxa_version: "test".into(),
        }, Arc::new(NoopHost)).unwrap();
        let snapshot = |running: usize| json!({"type":"background_tasks","data":{"running":running}});
        let replay = |cursor: u64| -> Vec<Value> {
            let (tx, rx) = frame_channel(CLIENT_QUEUE_CAPACITY);
            assert!(attach_client(&daemon.inner, cursor + 1, Some(cursor), &tx));
            std::iter::from_fn(|| rx.try_recv().ok()).map(|bytes| serde_json::from_slice(&bytes).unwrap()).collect()
        };
        // The superseded snapshot is the oldest entry. Losing it is not a gap.
        daemon.inner.publish(None, snapshot(0));
        daemon.inner.publish(None, json!({"type":"text_delta","data":{"text":"keep"}}));
        for running in 1..=RING_CAPACITY * 2 { daemon.inner.publish(None, snapshot(running)); }
        let frames = replay(0);
        assert_eq!(frames.iter().map(|frame| frame["event"]["type"].as_str().unwrap()).collect::<Vec<_>>(),
            ["text_delta", "background_tasks"]);
        assert_eq!(frames[1]["event"]["data"]["running"], RING_CAPACITY * 2);
        // A real eviction still reports a gap.
        for _ in 0..RING_CAPACITY { daemon.inner.publish(None, json!({"type":"text_delta","data":{"text":"more"}})); }
        assert_eq!(replay(0)[0]["event"]["type"], "replay_gap");
    }

    #[test]
    fn failed_effort_verification_clears_pending_but_preserves_verified_effort() {
        let dir = tempfile::tempdir().unwrap();
        let daemon = Daemon::bind(dir.path(), Session {
            session_id: "effort-test".into(), cwd: "/fixture".into(), model: None,
            engine: "claude".into(), doxa_version: "test".into(),
        }, Arc::new(NoopHost)).unwrap();
        {
            let mut state = daemon.inner.state.lock().unwrap();
            state.effort = Some("low".into()); state.pending_effort = Some("high".into());
        }
        daemon.inner.publish(None, json!({"type":"effort_verification_failed","data":{"effort":"low","requested_effort":"high"}}));
        let state = daemon.inner.state.lock().unwrap();
        assert_eq!(state.effort.as_deref(), Some("low"));
        assert!(state.pending_effort.is_none());
    }

    #[test]
    fn remote_prompt_gate_is_atomic_with_permission_mode() {
        let dir=tempfile::tempdir().unwrap();
        let daemon=Daemon::bind(dir.path(),Session{session_id:"remote-gate".into(),cwd:"/fixture".into(),
            model:None,engine:"test".into(),doxa_version:"test".into()},Arc::new(NoopHost)).unwrap();
        let (tx,rx)=frame_channel(CLIENT_QUEUE_CAPACITY);
        daemon.inner.state.lock().unwrap().permission_mode="full-access".into();
        handle_prompt(&daemon.inner,&tx,&json!({"id":1,"text":"run","remote":true,"remote_allow_unrestricted":false}));
        assert_eq!(serde_json::from_slice::<Value>(&rx.try_recv().unwrap()).unwrap()["ok"],false);
        assert!(!daemon.inner.state.lock().unwrap().busy);
    }

    #[test]
    fn failed_replay_does_not_register_client() {
        let dir = tempfile::tempdir().unwrap();
        let daemon = Daemon::bind(dir.path(), Session {
            session_id: "replay-test".into(), cwd: "/tmp".into(), model: None,
            engine: "test".into(), doxa_version: "test".into(),
        }, Arc::new(NoopHost)).unwrap();
        daemon.inner.publish(None, json!({"type":"text_delta","data":{"text":"retained"}}));
        let (tx, rx) = frame_channel(CLIENT_QUEUE_CAPACITY);
        drop(rx);
        assert!(!attach_client(&daemon.inner, 1, None, &tx));
        assert!(daemon.inner.state.lock().unwrap().clients.is_empty());
    }

    #[test]
    fn external_peer_prompts_share_the_eight_slot_bound() {
        let dir = tempfile::tempdir().unwrap();
        let mut handle = Daemon::bind(dir.path(), Session {
            session_id: "peer-queue-test".into(), cwd: "/tmp".into(), model: None,
            engine: "test".into(), doxa_version: "test".into(),
        }, Arc::new(NoopHost)).unwrap().start();
        handle.inner.state.lock().unwrap().busy = true;
        for _ in 0..PROMPT_QUEUE_CAPACITY {
            assert_eq!(handle.enqueue_peer_prompt("peer task".into(), "sender").unwrap(), ExternalPrompt::Queued);
        }
        assert_eq!(handle.enqueue_peer_prompt("overflow".into(), "sender").unwrap(), ExternalPrompt::Full);
        assert_eq!(handle.inner.state.lock().unwrap().prompts.len(), PROMPT_QUEUE_CAPACITY);
        handle.shutdown();
    }
    #[test]
    fn remote_browser_identity_is_visible_and_removed_on_disconnect() {
        let dir = tempfile::tempdir().unwrap();
        let daemon = Daemon::bind(dir.path(), Session { session_id:"remote-test".into(),cwd:"/repo".into(),
            model:None,engine:"test".into(),doxa_version:"test".into() }, Arc::new(StopHost(AtomicUsize::new(0)))).unwrap();
        let (tx, rx) = frame_channel(CLIENT_QUEUE_CAPACITY);
        assert!(attach_client_with_identity(&daemon.inner, 1, None, &tx, Some("owner@example.com")));
        assert_eq!(remote_identity(&daemon.inner.state.lock().unwrap()), Some("owner@example.com".into()));
        let frame: Value = serde_json::from_slice(&rx.try_recv().unwrap()).unwrap();
        assert_eq!(frame["event"]["type"], "remote_driver_changed");
        assert_eq!(frame["event"]["data"]["identity"], "owner@example.com");
        assert!(attach_client_with_identity(&daemon.inner, 2, Some(1), &tx, Some("second@example.com")));
        assert_eq!(remote_identity(&daemon.inner.state.lock().unwrap()), Some("owner@example.com, second@example.com".into()));
        detach_client(&daemon.inner, 1);
        assert_eq!(remote_identity(&daemon.inner.state.lock().unwrap()), Some("second@example.com".into()));
        detach_client(&daemon.inner, 2);
        assert_eq!(remote_identity(&daemon.inner.state.lock().unwrap()), None);
        assert!(daemon.inner.state.lock().unwrap().remote_clients.is_empty());
    }

}
