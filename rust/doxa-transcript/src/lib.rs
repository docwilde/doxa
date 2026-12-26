//! Python 1.19-compatible DOXA session JSONL and Codex thread metadata.
//! Callers supply their engine's secret scrubber for every write.

use serde_json::{Map, Value};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

mod codex_failure;
pub use codex_failure::CodexContinuationFailure;

pub const MAX_TRANSCRIPT_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_TRANSCRIPT_LINES: usize = 20_000;
pub const MAX_METADATA_BYTES: u64 = 64 * 1024;
pub const THREAD_SUFFIX: &str = ".codex.json";
pub const MAX_VENDOR_MESSAGES_BYTES: u64 = 16 * 1024 * 1024;
pub const MAX_VENDOR_MESSAGES: usize = 20_000;
/// Private reasoning attached to one paired assistant replay message.
pub const MAX_VENDOR_REASONING_BYTES: usize = 1024 * 1024;
pub const MAX_VENDOR_TRANSCRIPT_BYTES: u64 = 16 * 1024 * 1024;

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "unsafe transcript path or identifier",
    )
}

fn bad_data() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid JSON record")
}

/// Subtype of the row that marks a turn cut off by the end of DOXA.
pub const CUT_OFF_TURN: &str = "doxa_turn_cut_off";
/// Transcript length before the running turn. Replaces `transcript_bytes` while
/// a turn runs.
const BYTES_BEFORE_TURN: &str = "transcript_bytes_before_turn";

/// Matches doxa.identity's `[0-9A-Za-z][0-9A-Za-z-]{0,127}`.
pub fn valid_session_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .enumerate()
            .all(|(i, b)| b.is_ascii_alphanumeric() || (i > 0 && b == b'-'))
}

fn valid_peer_origin_value(value: &Value) -> bool {
    let Some(fields) = value.as_object() else { return false; };
    if fields.len() != 7 || fields.keys().any(|key| !matches!(key.as_str(),
        "sender_session_id" | "sender_title" | "message_id" | "sent_at" | "from_repo" | "remote_origin" | "source")) {
        return false;
    }
    let Some(sender) = value["sender_session_id"].as_str() else { return false; };
    let Some(title) = value["sender_title"].as_str() else { return false; };
    if !valid_session_id(sender) || title.is_empty() || title.len() > 128 || title.chars().any(char::is_control)
        || !matches!(value["source"].as_str(), Some("peer_message" | "child_task")) { return false; }
    let valid_optional = |key: &str, max: usize| value[key].is_null()
        || value[key].as_str().is_some_and(|text| !text.is_empty() && text.len() <= max && !text.chars().any(char::is_control));
    if !valid_optional("sent_at", 64) || !valid_optional("from_repo", 512) || !valid_optional("remote_origin", 128) { return false; }
    value["message_id"].is_null() || value["message_id"].as_str().is_some_and(|id| !id.is_empty()
        && id.len() <= 128 && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-'))
}

/// A message ID as DOXA wrote it until 2.0.0-beta.104: 32 hex digits, which LORE
/// redacts as a key. Sessions of that version still send it. It names the message
/// and is kept, unless it is a credential DOXA knows.
pub fn keep_message_id(original: &Value, scrubbed: &mut Value) -> io::Result<()> {
    if let Some(id) = original.as_str().filter(|id| id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit())) {
        if doxa_vendors::credentials::redact(id)? == id { *scrubbed = original.clone(); }
    }
    Ok(())
}

fn valid_slug(slug: &str) -> bool {
    !slug.is_empty()
        && slug.len() <= 255
        && slug != "."
        && slug != ".."
        && !slug.contains('/')
        && !slug.contains('\\')
        && !slug.chars().any(char::is_control)
}

fn owned_dir(path: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_dir() || meta.file_type().is_symlink() || meta.uid() != unsafe { libc::geteuid() } {
        return Err(invalid());
    }
    Ok(())
}

fn safe_root(path: &Path) -> io::Result<()> {
    if !path.is_absolute() {
        return Err(invalid());
    }
    let mut prefix = PathBuf::new();
    for component in path.components() {
        if matches!(component, Component::ParentDir | Component::CurDir) {
            return Err(invalid());
        }
        prefix.push(component);
        let meta = match fs::symlink_metadata(&prefix) {
            Ok(meta) => meta,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                fs::create_dir(&prefix)?;
                fs::symlink_metadata(&prefix)?
            }
            Err(error) => return Err(error),
        };
        if !meta.is_dir() || meta.file_type().is_symlink() {
            return Err(invalid());
        }
    }
    owned_dir(path)
}

fn checked_file(file: &File) -> io::Result<()> {
    let meta = file.metadata()?;
    if !meta.is_file() || meta.uid() != unsafe { libc::geteuid() } || meta.nlink() != 1 {
        return Err(invalid());
    }
    Ok(())
}

fn open_read(path: &Path) -> io::Result<File> {
    let mut opts = OpenOptions::new();
    let file = opts
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    checked_file(&file)?;
    Ok(file)
}

fn open_directory(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new().read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path)?;
    let meta = file.metadata()?;
    if !meta.is_dir() || meta.uid() != unsafe { libc::geteuid() } {
        return Err(invalid());
    }
    Ok(file)
}

fn complete_transcript_boundary(file: &mut File) -> io::Result<u64> {
    let bytes = file.metadata()?.len();
    if bytes == 0 { return Err(bad_data()); }
    file.seek(SeekFrom::End(-1))?;
    let mut end = [0];
    file.read_exact(&mut end)?;
    if end != [b'\n'] { return Err(bad_data()); }
    let mut cursor = bytes - 1;
    let mut chunks = Vec::new();
    let mut length = 0usize;
    while cursor > 0 {
        let count = cursor.min(8192) as usize;
        cursor -= count as u64;
        file.seek(SeekFrom::Start(cursor))?;
        let mut chunk = vec![0; count];
        file.read_exact(&mut chunk)?;
        let boundary = chunk.iter().rposition(|byte| *byte == b'\n');
        if let Some(index) = boundary { chunk.drain(..=index); }
        length += chunk.len();
        if length > MAX_TRANSCRIPT_BYTES { return Err(bad_data()); }
        chunks.push(chunk);
        if boundary.is_some() { break; }
    }
    let mut record = Vec::with_capacity(length);
    for chunk in chunks.into_iter().rev() { record.extend_from_slice(&chunk); }
    if !serde_json::from_slice::<Value>(&record).map_err(|_| bad_data())?.is_object()
        || file.metadata()?.len() != bytes {
        return Err(bad_data());
    }
    Ok(bytes)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CheckpointBarrier {
    TranscriptData,
    TranscriptEntry,
    ThreadData,
    ThreadEntry,
}

fn try_scrub_value(
    value: &mut Value,
    scrub: &mut impl FnMut(&str) -> io::Result<String>,
) -> io::Result<()> {
    doxa_vendors::credentials::redact_json(value)?;
    try_scrub_strings(value, scrub)
}

fn try_scrub_strings(
    value: &mut Value,
    scrub: &mut impl FnMut(&str) -> io::Result<String>,
) -> io::Result<()> {
    match value {
        Value::String(s) => *s = scrub(s)?,
        Value::Array(items) => {
            for item in items {
                try_scrub_strings(item, scrub)?;
            }
        }
        Value::Object(fields) => {
            for item in fields.values_mut() {
                try_scrub_strings(item, scrub)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn validate_vendor_messages(messages: &[Value]) -> io::Result<()> {
    if messages.len() > MAX_VENDOR_MESSAGES || !messages.len().is_multiple_of(2) {
        return Err(bad_data());
    }
    let mut bytes = 0usize;
    for (index, message) in messages.iter().enumerate() {
        let fields = message.as_object().ok_or_else(bad_data)?;
        let reasoning = fields.get("reasoning_content");
        if !(fields.len() == 2 || fields.len() == 3 && reasoning.is_some())
            || fields.get("role").and_then(Value::as_str)
                != Some(if index % 2 == 0 { "user" } else { "assistant" })
            || fields.get("content").and_then(Value::as_str).is_none()
            || reasoning.is_some_and(|value| index % 2 == 0
                || value.as_str().is_none_or(|text| text.len() > MAX_VENDOR_REASONING_BYTES))
        {
            return Err(bad_data());
        }
        bytes = bytes
            .checked_add(serde_json::to_vec(message)?.len())
            .ok_or_else(bad_data)?;
        if bytes as u64 > MAX_VENDOR_MESSAGES_BYTES {
            return Err(bad_data());
        }
    }
    Ok(())
}

pub struct TranscriptStore {
    dir: PathBuf,
    session_id: String,
}

impl TranscriptStore {
    /// `projects_dir` is LORE_PROJECTS_DIR; `slug` is Python's project_slug output.
    pub fn new(projects_dir: &Path, slug: &str, session_id: &str) -> io::Result<Self> {
        if !valid_slug(slug) || !valid_session_id(session_id) {
            return Err(invalid());
        }
        safe_root(projects_dir)?;
        let dir = projects_dir.join(slug);
        if !dir.exists() {
            fs::create_dir(&dir)?;
        }
        owned_dir(&dir)?;
        Ok(Self {
            dir,
            session_id: session_id.to_owned(),
        })
    }

    pub fn transcript_path(&self) -> PathBuf {
        self.dir.join(format!("{}.jsonl", self.session_id))
    }

    /// Return an owner-checked file boundary for a client's bounded restore.
    pub fn transcript_snapshot(&self) -> io::Result<Option<(PathBuf, u64)>> {
        owned_dir(&self.dir)?;
        let file = match open_read(&self.transcript_path()) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        Ok(Some((self.transcript_path(), file.metadata()?.len())))
    }

    /// Whether both files of a vendor conversation can take one more turn of
    /// `bytes`. They are written one after the other: a turn that fits only the
    /// first would leave them apart, and the conversation could not be opened.
    pub fn vendor_turn_fits(&self, messages: &[Value], bytes: u64) -> io::Result<bool> {
        let fits = |path: PathBuf, limit: u64| match fs::symlink_metadata(path) {
            Ok(meta) => Ok(meta.len().saturating_add(bytes) <= limit),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(bytes <= limit),
            Err(error) => Err(error),
        };
        Ok(messages.len() + 2 <= MAX_VENDOR_MESSAGES
            && fits(self.transcript_path(), MAX_VENDOR_TRANSCRIPT_BYTES)?
            && fits(self.vendor_messages_path(), MAX_VENDOR_MESSAGES_BYTES)?)
    }

    /// Append one accepted vendor turn as two Python-shaped JSONL records.
    /// Scrub both records before opening the file; a write failure remains
    /// detectable on next resume by comparison with `.messages.json`.
    pub fn try_append_vendor_turn(
        &self,
        engine: &str,
        cwd: &str,
        prompt: &str,
        answer: &str,
        timestamp: &str,
        mut scrub: impl FnMut(&str) -> io::Result<String>,
    ) -> io::Result<()> {
        self.append_vendor_turn_metadata(engine, cwd, prompt, answer, timestamp, None, None, &mut scrub)
    }

    /// Append a provider turn with a host-issued typed peer origin. The origin
    /// is scrubbed with the full row and must remain byte-for-byte intact, so
    /// restore can validate it against the attached session identity.
    pub fn try_append_vendor_turn_with_peer_origin(
        &self, engine: &str, cwd: &str, prompt: &str, answer: &str, timestamp: &str,
        peer_origin: &Value, mut scrub: impl FnMut(&str) -> io::Result<String>,
    ) -> io::Result<()> {
        self.append_vendor_turn_metadata(engine, cwd, prompt, answer, timestamp, None,
            Some(peer_origin), &mut scrub)
    }

    /// One canonical router conversation with an exact public worker selection
    /// on both records. Private reasoning is never a public transcript field.
    pub fn try_append_router_turn(&self, cwd: &str, prompt: &str, answer: &str,
        timestamp: &str, selection: &Value,
        mut scrub: impl FnMut(&str) -> io::Result<String>) -> io::Result<()> {
        self.append_vendor_turn_metadata("router", cwd, prompt, answer, timestamp,
            Some(selection), None, &mut scrub)
    }

    pub fn try_append_router_turn_with_peer_origin(&self, cwd: &str, prompt: &str, answer: &str,
        timestamp: &str, selection: &Value, peer_origin: &Value,
        mut scrub: impl FnMut(&str) -> io::Result<String>) -> io::Result<()> {
        self.append_vendor_turn_metadata("router", cwd, prompt, answer, timestamp,
            Some(selection), Some(peer_origin), &mut scrub)
    }

    #[allow(clippy::too_many_arguments)]
    fn append_vendor_turn_metadata(&self, engine: &str, cwd: &str, prompt: &str,
        answer: &str, timestamp: &str, selection: Option<&Value>, peer_origin: Option<&Value>,
        scrub: &mut impl FnMut(&str) -> io::Result<String>) -> io::Result<()> {
        owned_dir(&self.dir)?;
        let mut user = serde_json::json!({"type":"user", "message":{"role":"user","content":prompt},
            "cwd":cwd,"sessionId":self.session_id,"timestamp":timestamp});
        if let Some(origin) = peer_origin {
            if !valid_peer_origin_value(origin) { return Err(bad_data()); }
            user["doxa_peer_origin"] = origin.clone();
        }
        let assistant = serde_json::json!({"type":"assistant",
            "message":{"role":"assistant","content":[{"type":"text","text":answer}]},
            "sessionId":self.session_id,"timestamp":timestamp});
        let mut bytes = Vec::new();
        for mut record in [user, assistant] {
            record["engine"] = Value::String(engine.to_owned());
            if let Some(selection) = selection { record["routing"] = selection.clone(); }
            try_scrub_value(&mut record, scrub)?;
            if record["engine"] != engine || record["sessionId"] != self.session_id {
                return Err(bad_data());
            }
            if selection.is_some_and(|selection| record["routing"] != *selection) { return Err(bad_data()); }
            if record["type"] == "user"
                && peer_origin.is_some_and(|origin| record["doxa_peer_origin"] != *origin) {
                return Err(bad_data());
            }
            let line = serde_json::to_vec(&record)?;
            if line.len() > MAX_TRANSCRIPT_BYTES {
                return Err(bad_data());
            }
            bytes.extend_from_slice(&line);
            bytes.push(b'\n');
        }
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(self.transcript_path())?;
        checked_file(&file)?;
        if file.metadata()?.len().saturating_add(bytes.len() as u64) > MAX_VENDOR_TRANSCRIPT_BYTES {
            return Err(bad_data());
        }
        if file.metadata()?.permissions().mode() & 0o077 != 0 {
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
        }
        file.write_all(&bytes)?;
        file.sync_all()?;
        Ok(())
    }

    /// Reject a crash that left the replay file and JSONL at different turns.
    pub fn verify_vendor_transcript(&self, engine: &str, messages: &[Value]) -> io::Result<()> {
        owned_dir(&self.dir)?;
        validate_vendor_messages(messages)?;
        let mut file = match open_read(&self.transcript_path()) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound && messages.is_empty() => {
                return Ok(())
            }
            Err(error) => return Err(error),
        };
        if file.metadata()?.len() > MAX_VENDOR_TRANSCRIPT_BYTES {
            return Err(bad_data());
        }
        let mut raw = Vec::new();
        file.read_to_end(&mut raw)?;
        if raw.last() != Some(&b'\n') {
            return Err(bad_data());
        }
        let mut found = Vec::new();
        for line in raw.split(|b| *b == b'\n').filter(|line| !line.is_empty()) {
            let record: Value = serde_json::from_slice(line).map_err(|_| bad_data())?;
            if record["engine"] != engine || record["sessionId"] != self.session_id {
                return Err(bad_data());
            }
            match record["type"].as_str() {
                Some("user") if record["message"]["role"] == "user" => {
                    found.push(
                        serde_json::json!({"role":"user","content":record["message"]["content"]}),
                    );
                }
                Some("assistant") if record["message"]["role"] == "assistant" => {
                    let blocks = record["message"]["content"]
                        .as_array()
                        .ok_or_else(bad_data)?;
                    if blocks.len() != 1 || blocks[0]["type"] != "text" {
                        return Err(bad_data());
                    }
                    found.push(serde_json::json!({"role":"assistant","content":blocks[0]["text"]}));
                }
                _ => return Err(bad_data()),
            }
        }
        // Reasoning is private provider replay state, never public JSONL.
        let public: Vec<Value> = messages.iter().map(|message|
            serde_json::json!({"role":message["role"],"content":message["content"]})).collect();
        if found != public {
            return Err(bad_data());
        }
        Ok(())
    }
    pub fn thread_path(&self) -> PathBuf {
        self.dir
            .join(format!("{}{}", self.session_id, THREAD_SUFFIX))
    }

    pub fn vendor_messages_path(&self) -> PathBuf {
        self.dir.join(format!("{}.messages.json", self.session_id))
    }

    pub fn vendor_context_path(&self) -> PathBuf {
        self.dir.join(format!("{}.context.json", self.session_id))
    }

    /// A context summary is a DOXA optimization, anchored to complete durable
    /// original turns. It never substitutes for the transcript or replay file.
    pub fn read_vendor_context(&self, engine: &str, messages: &[Value]) -> io::Result<Option<(usize, String)>> {
        use sha2::{Digest, Sha256};
        owned_dir(&self.dir)?;
        let mut file = match open_read(&self.vendor_context_path()) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        if file.metadata()?.len() > 128 * 1024 { return Err(bad_data()); }
        let mut raw = Vec::new(); Read::by_ref(&mut file).take(128 * 1024 + 1).read_to_end(&mut raw)?;
        let value: Value = serde_json::from_slice(&raw)?;
        let count = value["compacted_messages"].as_u64().and_then(|n| usize::try_from(n).ok()).filter(|n| *n > 0 && n.is_multiple_of(2) && *n <= messages.len()).ok_or_else(bad_data)?;
        let summary = value["summary"].as_str().filter(|s| !s.trim().is_empty() && s.len() <= 64 * 1024).ok_or_else(bad_data)?;
        let hash = format!("{:x}", Sha256::digest(serde_json::to_vec(&messages[..count])?));
        if raw.len() > 128 * 1024 || value["version"] != 1 || value["semantics"] != "doxa_managed_summary"
            || value["engine"] != engine || value["session_id"] != self.session_id || value["prefix_sha256"] != hash { return Err(bad_data()); }
        Ok(Some((count,summary.to_owned())))
    }

    /// Persist only after a reviewed source still matches. `unchanged` must
    /// compare the exact transcript proof and original saved messages identity.
    /// A failed summary commit leaves the original replay files untouched.
    pub fn try_write_vendor_context(&self, engine: &str, messages: &[Value], summary: &str, reviewed_source: &Value,
        mut unchanged: impl FnMut() -> io::Result<bool>) -> io::Result<()> {
        use sha2::{Digest, Sha256};
        use std::ffi::CString;
        use std::os::fd::{AsRawFd, FromRawFd};
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT_CONTEXT_FILE: AtomicU64 = AtomicU64::new(0);
        owned_dir(&self.dir)?; validate_vendor_messages(messages)?;
        if messages.is_empty() || summary.trim().is_empty() || summary.len() > 64 * 1024 || !reviewed_source.is_object() { return Err(bad_data()); }
        let directory = open_directory(&self.dir)?;
        let identity = directory.metadata()?;
        let value = serde_json::json!({"version":1,"semantics":"doxa_managed_summary","engine":engine,
            "session_id":self.session_id,"compacted_messages":messages.len(),
            "prefix_sha256":format!("{:x}",Sha256::digest(serde_json::to_vec(messages)?)),
            "reviewed_source":reviewed_source,"summary":summary});
        // Work through the opened directory itself. macOS /dev/fd/<dirfd> is
        // not a usable parent for tempfile, and the original path can move.
        let temporary = CString::new(format!(".context-{}-{}", std::process::id(),
            NEXT_CONTEXT_FILE.fetch_add(1, Ordering::Relaxed))).unwrap();
        let target = CString::new(format!("{}.context.json", self.session_id)).unwrap();
        let fd = unsafe { libc::openat(directory.as_raw_fd(), temporary.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC, 0o600) };
        if fd < 0 { return Err(io::Error::last_os_error()); }
        let mut temp = unsafe { File::from_raw_fd(fd) };
        let result = (|| {
            temp.write_all(&serde_json::to_vec(&value)?)?;
            temp.sync_all()?;
            let current = open_directory(&self.dir)?.metadata()?;
            if (identity.dev(),identity.ino()) != (current.dev(),current.ino()) || !unchanged()? {
                return Err(io::Error::other("reviewed context source changed"));
            }
            let current = open_directory(&self.dir)?.metadata()?;
            if (identity.dev(),identity.ino()) != (current.dev(),current.ino()) {
                return Err(io::Error::other("context directory changed"));
            }
            if unsafe { libc::renameat(directory.as_raw_fd(), temporary.as_ptr(),
                directory.as_raw_fd(), target.as_ptr()) } != 0 { return Err(io::Error::last_os_error()); }
            directory.sync_all()
        })();
        if result.is_err() {
            unsafe { libc::unlinkat(directory.as_raw_fd(), temporary.as_ptr(), 0); }
        }
        result
    }

    /// Read Python's vendor envelope. Older envelopes omit session_id/model;
    /// when present those identity fields must match exactly. Bare arrays do
    /// not identify a vendor and are unsafe to resume.
    pub fn read_vendor_messages(
        &self,
        engine: &str,
        model: &str,
    ) -> io::Result<Option<Vec<Value>>> {
        owned_dir(&self.dir)?;
        let mut file = match open_read(&self.vendor_messages_path()) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        if file.metadata()?.len() > MAX_VENDOR_MESSAGES_BYTES {
            return Err(bad_data());
        }
        let mut raw = Vec::new();
        (&mut file).take(MAX_VENDOR_MESSAGES_BYTES + 1).read_to_end(&mut raw)?;
        if raw.len() as u64 > MAX_VENDOR_MESSAGES_BYTES { return Err(bad_data()); }
        let value: Value = serde_json::from_slice(&raw).map_err(|_| bad_data())?;
        let fields = value.as_object().ok_or_else(bad_data)?;
        if fields.get("engine").and_then(Value::as_str) != Some(engine)
            || fields
                .get("session_id")
                .is_some_and(|v| v.as_str() != Some(&self.session_id))
            || fields
                .get("model")
                .is_some_and(|v| v.as_str() != Some(model))
        {
            return Err(bad_data());
        }
        let messages = fields
            .get("messages")
            .and_then(Value::as_array)
            .ok_or_else(bad_data)?;
        validate_vendor_messages(messages)?;
        if messages.iter().any(|message| message.get("reasoning_content").is_some())
            && file.metadata()?.permissions().mode() & 0o7777 != 0o600 {
            return Err(invalid());
        }
        Ok(Some(messages.clone()))
    }

    /// Scrub the complete history before creating a private replacement file.
    pub fn try_write_vendor_messages(
        &self,
        engine: &str,
        model: &str,
        messages: &[Value],
        mut scrub: impl FnMut(&str) -> io::Result<String>,
    ) -> io::Result<Vec<Value>> {
        owned_dir(&self.dir)?;
        validate_vendor_messages(messages)?;
        let clean = messages.to_vec();
        let mut value = serde_json::json!({"engine":engine,"session_id":self.session_id,
            "model":model,"messages":clean});
        try_scrub_value(&mut value, &mut scrub)?;
        if value["engine"] != engine
            || value["session_id"] != self.session_id
            || value["model"] != model
        {
            return Err(bad_data());
        }
        let clean = value["messages"].as_array().ok_or_else(bad_data)?.clone();
        validate_vendor_messages(&clean)?;
        let bytes = serde_json::to_vec(&value)?;
        if bytes.len() as u64 > MAX_VENDOR_MESSAGES_BYTES {
            return Err(bad_data());
        }
        let mut temp = tempfile::Builder::new()
            .prefix(&format!(".{}.messages.", self.session_id))
            .suffix(".tmp")
            .tempfile_in(&self.dir)?;
        checked_file(temp.as_file())?;
        temp.write_all(&bytes)?;
        temp.as_file().sync_all()?;
        temp.persist(self.vendor_messages_path())
            .map_err(|error| error.error)?;
        fs::OpenOptions::new().read(true).custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(&self.dir)?.sync_all()?;
        Ok(clean)
    }

    /// Append one original record after scrubbing string values and object keys.
    pub fn append(
        &self,
        mut record: Value,
        engine: &str,
        scrub: impl Fn(&str) -> String,
    ) -> io::Result<()> {
        owned_dir(&self.dir)?;
        let fields = record.as_object_mut().ok_or_else(bad_data)?;
        fields.insert("engine".into(), Value::String(engine.to_owned()));
        try_scrub_value(&mut record, &mut |text| Ok(scrub(text)))?;
        let mut bytes = serde_json::to_vec(&record)?;
        if bytes.len() > MAX_TRANSCRIPT_BYTES {
            return Err(bad_data());
        }
        bytes.push(b'\n');
        let mut opts = OpenOptions::new();
        let mut file = opts
            .create(true)
            .append(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(self.transcript_path())?;
        checked_file(&file)?;
        // Python 1.x may have created this file under a permissive umask.
        // Tighten that existing inode before appending a new record.
        if file.metadata()?.permissions().mode() & 0o077 != 0 {
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
        }
        file.write_all(&bytes)
    }

    /// Fallible scrub boundary for a sidecar. No bytes are written if any
    /// string cannot be scrubbed, including nested provider output.
    pub fn try_append(
        &self,
        record: Value,
        engine: &str,
        scrub: impl FnMut(&str) -> io::Result<String>,
    ) -> io::Result<()> {
        self.try_append_metadata(record, engine, None, scrub)
    }

    /// Append one record whose peer origin was issued by the host admission
    /// path. Scrubbing must preserve the typed identity exactly so history
    /// restore cannot silently relabel or detach it.
    pub fn try_append_with_peer_origin(
        &self, record: Value, engine: &str, peer_origin: &Value,
        scrub: impl FnMut(&str) -> io::Result<String>,
    ) -> io::Result<()> {
        if record["type"] != "user" || record["sessionId"].as_str() != Some(self.session_id.as_str())
            || record.get("doxa_peer_origin") != Some(peer_origin) || !valid_peer_origin_value(peer_origin) {
            return Err(bad_data());
        }
        self.try_append_metadata(record, engine, Some(peer_origin), scrub)
    }

    fn try_append_metadata(
        &self,
        mut record: Value,
        engine: &str,
        peer_origin: Option<&Value>,
        mut scrub: impl FnMut(&str) -> io::Result<String>,
    ) -> io::Result<()> {
        owned_dir(&self.dir)?;
        if let Some(origin) = peer_origin {
            if record["type"] != "user" || !valid_peer_origin_value(origin) { return Err(bad_data()); }
        } else if let Some(fields) = record.as_object_mut() {
            // Provider records may carry arbitrary extension fields. This
            // namespace is reserved for explicit host admission only.
            fields.remove("doxa_peer_origin");
        }
        let fields = record.as_object_mut().ok_or_else(bad_data)?;
        fields.insert("engine".into(), Value::String(engine.to_owned()));
        try_scrub_value(&mut record, &mut scrub)?;
        if let Some(origin) = peer_origin {
            keep_message_id(&origin["message_id"], &mut record["doxa_peer_origin"]["message_id"])?;
        }
        if peer_origin.is_some_and(|origin| record.get("doxa_peer_origin") != Some(origin)) {
            return Err(bad_data());
        }
        let mut bytes = serde_json::to_vec(&record)?;
        if bytes.len() > MAX_TRANSCRIPT_BYTES {
            return Err(bad_data());
        }
        bytes.push(b'\n');
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(self.transcript_path())?;
        checked_file(&file)?;
        if file.metadata()?.permissions().mode() & 0o077 != 0 {
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
        }
        file.write_all(&bytes)
    }

    /// Read the same bounded tail as doxa.transcript._records. Malformed lines are skipped.
    pub fn read_records(&self) -> io::Result<Vec<Value>> {
        owned_dir(&self.dir)?;
        let mut file = match open_read(&self.transcript_path()) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        let size = file.metadata()?.len();
        let start = size.saturating_sub(MAX_TRANSCRIPT_BYTES as u64);
        file.seek(SeekFrom::Start(start))?;
        let mut raw = Vec::new();
        file.take(MAX_TRANSCRIPT_BYTES as u64)
            .read_to_end(&mut raw)?;
        if start > 0 {
            match raw.iter().position(|b| *b == b'\n') {
                Some(pos) => {
                    raw.drain(..=pos);
                }
                None => return Ok(Vec::new()),
            }
        }
        Ok(raw
            .split(|b| *b == b'\n')
            .rev()
            .take(MAX_TRANSCRIPT_LINES)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .filter_map(|line| serde_json::from_slice::<Value>(line).ok())
            .filter(Value::is_object)
            .collect())
    }

    /// Read a recorded Codex thread. Unknown keys survive through `write_thread`.
    pub fn read_thread(&self) -> io::Result<Option<Value>> {
        owned_dir(&self.dir)?;
        let mut file = match open_read(&self.thread_path()) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        if file.metadata()?.len() > MAX_METADATA_BYTES {
            return Err(bad_data());
        }
        let mut raw = Vec::new();
        file.read_to_end(&mut raw)?;
        let value: Value = serde_json::from_slice(&raw).map_err(|_| bad_data())?;
        if !value.is_object() {
            return Err(bad_data());
        }
        Ok(Some(value))
    }

    pub fn recorded_thread_id(&self) -> io::Result<Option<String>> {
        // Python's _recorded_thread treats truncated or future non-object data
        // as an unknown thread, never as a new thread to invent.
        match self.read_thread() {
            Ok(value) => Ok(value.and_then(|v| {
                v.get("thread_id")?
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
            })),
            Err(e) if e.kind() == io::ErrorKind::InvalidData => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Verify checkpoints written by native Codex before resuming. Legacy
    /// Python/native metadata without this field keeps its previous contract.
    /// A checkpoint covers the exact complete JSONL boundary, not a tail that
    /// the permissive display reader might silently skip after a crash.
    pub fn verify_thread_checkpoint(&self, metadata: &Value) -> io::Result<()> {
        let Some(bytes) = metadata.get("transcript_bytes") else { return Ok(()); };
        let bytes = bytes.as_u64().filter(|bytes| *bytes > 0).ok_or_else(bad_data)?;
        owned_dir(&self.dir)?;
        let mut file = open_read(&self.transcript_path())?;
        if complete_transcript_boundary(&mut file)? != bytes { return Err(bad_data()); }
        Ok(())
    }

    /// Make the transcript of a turn that was cut off usable again: drop a last
    /// row that was not written completely, and say that the turn was cut off,
    /// unless nothing of it was saved or it already says so.
    /// What was saved before the turn must still be there. The caller owns the
    /// session and then writes a clean checkpoint.
    pub fn close_cut_off_turn(&self, metadata: &Value, cwd: &str, timestamp: &str,
        scrub: impl FnMut(&str) -> io::Result<String>) -> io::Result<()> {
        owned_dir(&self.dir)?;
        let mut file = OpenOptions::new().read(true).write(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(self.transcript_path())?;
        checked_file(&file)?;
        let bytes = file.metadata()?.len();
        // Rows are bounded, so the last complete one ends within this range.
        let start = bytes.saturating_sub(MAX_TRANSCRIPT_BYTES as u64 + 2);
        file.seek(SeekFrom::Start(start))?;
        let mut tail = Vec::new();
        Read::by_ref(&mut file).take(bytes - start).read_to_end(&mut tail)?;
        tail.truncate(tail.iter().rposition(|byte| *byte == b'\n').ok_or_else(bad_data)? + 1);
        let end = start + tail.len() as u64;
        let mut empty = false;
        if let Some(before) = metadata.get(BYTES_BEFORE_TURN) {
            let before = before.as_u64().filter(|before| (1..=end).contains(before)).ok_or_else(bad_data)?;
            empty = before == end;
            file.seek(SeekFrom::Start(before - 1))?;
            let mut last = [0];
            file.read_exact(&mut last)?;
            if last != [b'\n'] { return Err(bad_data()); }
        }
        let rows = &tail[..tail.len() - 1];
        let last = &rows[rows.iter().rposition(|byte| *byte == b'\n').map_or(0, |at| at + 1)..];
        // Change nothing in a file whose last complete row is damaged.
        let last = serde_json::from_slice::<Value>(last).map_err(|_| bad_data())?;
        if end < bytes { file.set_len(end)?; }
        complete_transcript_boundary(&mut file)?;
        if empty || last["subtype"] == CUT_OFF_TURN { return Ok(()); }
        self.try_append(serde_json::json!({"type":"system","subtype":CUT_OFF_TURN,"sessionId":self.session_id,
            "cwd":cwd,"timestamp":timestamp}), "claude", scrub)
    }

    /// Merge metadata keys with the existing object, retaining future fields and writing atomically.
    pub fn write_thread(
        &self,
        updates: Map<String, Value>,
        scrub: impl Fn(&str) -> String,
    ) -> io::Result<()> {
        self.try_write_thread(updates, |text| Ok(scrub(text)))
    }

    /// Fallible variant for the LORE sidecar. Scrub before creating the temp file.
    pub fn try_write_thread(
        &self,
        updates: Map<String, Value>,
        mut scrub: impl FnMut(&str) -> io::Result<String>,
    ) -> io::Result<()> {
        self.try_write_thread_with_sync(updates, &mut scrub, &mut |file, _| file.sync_all())
    }

    fn try_write_thread_with_sync(
        &self,
        updates: Map<String, Value>,
        scrub: &mut impl FnMut(&str) -> io::Result<String>,
        sync: &mut impl FnMut(&File, CheckpointBarrier) -> io::Result<()>,
    ) -> io::Result<()> {
        owned_dir(&self.dir)?;
        let mut base = self
            .read_thread()?
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default();
        base.extend(updates);
        if base
            .get("thread_id")
            .and_then(Value::as_str)
            .is_none_or(str::is_empty)
        {
            return Err(bad_data());
        }
        let mut value = Value::Object(base);
        try_scrub_value(&mut value, scrub)?;
        let directory = open_directory(&self.dir)?;
        if value["turn_incomplete"] == false {
            let mut transcript = open_read(&self.transcript_path())?;
            let bytes = complete_transcript_boundary(&mut transcript)?;
            // The clean marker must never reach storage ahead of either the
            // JSONL content or its newly-created directory entry.
            sync(&transcript, CheckpointBarrier::TranscriptData)?;
            sync(&directory, CheckpointBarrier::TranscriptEntry)?;
            value["transcript_bytes"] = Value::from(bytes);
            value.as_object_mut().expect("thread metadata object").remove(BYTES_BEFORE_TURN);
        } else if value["turn_incomplete"] == true {
            let fields = value.as_object_mut().expect("thread metadata object");
            if let Some(bytes) = fields.remove("transcript_bytes") { fields.insert(BYTES_BEFORE_TURN.into(), bytes); }
        }
        let bytes = serde_json::to_vec(&value)?;
        if bytes.len() as u64 > MAX_METADATA_BYTES {
            return Err(bad_data());
        }
        let mut temp = tempfile::Builder::new()
            .prefix(&format!(".{}.codex.", self.session_id))
            .suffix(".tmp")
            .tempfile_in(&self.dir)?;
        checked_file(temp.as_file())?;
        temp.write_all(&bytes)?;
        sync(temp.as_file(), CheckpointBarrier::ThreadData)?;
        temp.persist(self.thread_path())
            .map_err(|error| error.error)?;
        // This barrier also makes the dirty guard durable before the caller
        // admits a provider turn. Rename alone is not a durable transaction.
        sync(&directory, CheckpointBarrier::ThreadEntry)
    }
}

#[cfg(test)]
mod checkpoint_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn peer_origin_survives_only_an_identity_preserving_transcript_scrub() {
        let root = tempfile::tempdir().unwrap();
        let store = TranscriptStore::new(root.path(), "project", "session-1").unwrap();
        let origin = json!({"sender_session_id":"sender-123","sender_title":"Worker",
            "message_id":"message-123","sent_at":"2026-10-11T12:00:00Z","from_repo":"/project",
            "remote_origin":null,"source":"peer_message"});
        let record = || json!({"type":"user","sessionId":"session-1","doxa_peer_origin":origin,
            "message":{"role":"user","content":"peer prompt"}});
        store.try_append_with_peer_origin(record(), "claude", &origin, |text| Ok(text.to_owned())).unwrap();
        let records = store.read_records().unwrap();
        assert_eq!(records[0]["doxa_peer_origin"], origin);
        assert!(store.try_append_with_peer_origin(record(), "claude", &origin,
            |text| Ok(if text == "sender-123" { "scrubbed-id".into() } else { text.into() })).is_err());
        assert_eq!(store.read_records().unwrap().len(), 1, "rejected metadata must append no partial row");
        // LORE redacts 32 hex digits. As the ID of a message they stay, anywhere else they do not.
        let (old_id, key) = ("0123456789abcdef0123456789abcdef", "fedcba9876543210fedcba9876543210");
        let lore = |text: &str| Ok(text.replace(old_id, "[REDACTED:hex]").replace(key, "[REDACTED:hex]"));
        let with = |id: &str, title: &str| { let mut origin = origin.clone(); origin["message_id"] = json!(id); origin["sender_title"] = json!(title); origin };
        let row = |origin: &Value| json!({"type":"user","sessionId":"session-1","doxa_peer_origin":origin,"message":{"role":"user","content":key}});
        let old = tempfile::tempdir().unwrap();
        let store_old = TranscriptStore::new(old.path(), "project", "session-1").unwrap();
        let sent = with(old_id, "Worker");
        store_old.try_append_with_peer_origin(row(&sent), "claude", &sent, lore).unwrap();
        let rows = store_old.read_records().unwrap();
        assert_eq!((&rows[0]["doxa_peer_origin"], &rows[0]["message"]["content"]), (&sent, &json!("[REDACTED:hex]")));
        let title = with(old_id, key);
        assert!(store_old.try_append_with_peer_origin(row(&title), "claude", &title, lore).is_err());
        let mut cross_session = record();
        cross_session["sessionId"] = json!("other-session");
        assert!(store.try_append_with_peer_origin(cross_session, "claude", &origin, |text| Ok(text.to_owned())).is_err());
        let mut non_user = record();
        non_user["type"] = json!("assistant");
        assert!(store.try_append_with_peer_origin(non_user, "claude", &origin, |text| Ok(text.to_owned())).is_err());
        assert_eq!(store.read_records().unwrap().len(), 1, "cross-session and non-user rows are not admitted");
        store.try_append(record(), "claude", |text| Ok(text.to_owned())).unwrap();
        let records = store.read_records().unwrap();
        assert_eq!(records.len(), 2);
        assert!(records[1].get("doxa_peer_origin").is_none(),
            "generic provider persistence strips the reserved host provenance field");
    }

    fn fixture() -> (tempfile::TempDir, TranscriptStore) {
        let root = tempfile::tempdir().unwrap();
        let store = TranscriptStore::new(root.path(), "project", "session-1").unwrap();
        store.append(json!({"type":"user","message":{"content":"owned prompt"}}),
                     "codex", str::to_owned).unwrap();
        store.append(json!({"type":"assistant","message":{"content":"owned ü answer"}}),
                     "codex", str::to_owned).unwrap();
        store.write_thread(fields(true), str::to_owned).unwrap();
        (root, store)
    }

    fn fields(incomplete: bool) -> Map<String, Value> {
        serde_json::from_value(json!({"thread_id":"thread-1","turn_incomplete":incomplete,
                                      "future":{"keep":true}})).unwrap()
    }

    #[test]
    fn a_cut_off_turn_is_closed_without_losing_complete_rows() {
        let (_root, store) = fixture();
        store.write_thread(fields(false), str::to_owned).unwrap();
        store.write_thread(fields(true), str::to_owned).unwrap();
        let running = store.read_thread().unwrap().unwrap();
        let before = fs::metadata(store.transcript_path()).unwrap().len();
        assert!(running.get("transcript_bytes").is_none());
        assert_eq!(running[BYTES_BEFORE_TURN], before);
        store.append(json!({"type":"user","message":{"content":"cut off"}}), "claude", str::to_owned).unwrap();
        OpenOptions::new().append(true).open(store.transcript_path()).unwrap().write_all(b"{\"type\":\"as").unwrap();
        store.close_cut_off_turn(&running, "/work", "2026-12-13T00:00:00Z", |text| Ok(text.to_owned())).unwrap();
        let rows = store.read_records().unwrap();
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[2]["message"]["content"], "cut off");
        assert_eq!((&rows[3]["type"], &rows[3]["subtype"]), (&json!("system"), &json!(CUT_OFF_TURN)));
        // Cut off again before the checkpoint was written.
        store.close_cut_off_turn(&running, "/work", "2026-12-13T00:00:00Z", |text| Ok(text.to_owned())).unwrap();
        assert_eq!(store.read_records().unwrap().len(), 4);
        store.write_thread(fields(false), str::to_owned).unwrap();
        let closed = store.read_thread().unwrap().unwrap();
        assert!(closed.get(BYTES_BEFORE_TURN).is_none());
        store.verify_thread_checkpoint(&closed).unwrap();
        // The turn ended before its prompt was saved: the last answer is whole.
        store.append(json!({"type":"assistant","message":{"content":"whole"}}), "claude", str::to_owned).unwrap();
        store.write_thread(fields(false), str::to_owned).unwrap();
        store.write_thread(fields(true), str::to_owned).unwrap();
        store.close_cut_off_turn(&store.read_thread().unwrap().unwrap(), "/work", "2026-12-13T00:00:00Z", |text| Ok(text.to_owned())).unwrap();
        assert_eq!(store.read_records().unwrap().len(), 5);

        // Rows from before the turn are missing: that is not a cut-off turn.
        OpenOptions::new().write(true).open(store.transcript_path()).unwrap().set_len(before - 10).unwrap();
        assert!(store.close_cut_off_turn(&running, "/work", "2026-12-13T00:00:00Z", |text| Ok(text.to_owned())).is_err());
        assert_eq!(fs::metadata(store.transcript_path()).unwrap().len(), before - 10, "nothing is changed on refusal");
    }

    #[test]
    fn clean_checkpoint_syncs_owned_transcript_and_directory_before_metadata_commit() {
        let (_root, store) = fixture();
        let mut stages = Vec::new();
        store.try_write_thread_with_sync(fields(false), &mut |text| Ok(text.to_owned()),
            &mut |file, stage| {
                stages.push(stage);
                if stage == CheckpointBarrier::ThreadEntry {
                    let checkpoint = store.read_thread()?.unwrap();
                    assert_eq!(checkpoint["turn_incomplete"], false);
                    assert_eq!(checkpoint["transcript_bytes"].as_u64(),
                               Some(fs::metadata(store.transcript_path())?.len()));
                    store.verify_thread_checkpoint(&checkpoint)?;
                } else {
                    assert_eq!(store.read_thread()?.unwrap()["turn_incomplete"], true,
                               "clean metadata appeared before {stage:?}");
                }
                if stage == CheckpointBarrier::TranscriptData {
                    assert!(file.metadata()?.is_file());
                    assert_eq!(file.metadata()?.ino(), fs::metadata(store.transcript_path())?.ino());
                }
                if matches!(stage, CheckpointBarrier::TranscriptEntry | CheckpointBarrier::ThreadEntry) {
                    assert!(file.metadata()?.is_dir());
                }
                file.sync_all()
            }).unwrap();
        assert_eq!(stages, [CheckpointBarrier::TranscriptData, CheckpointBarrier::TranscriptEntry,
                           CheckpointBarrier::ThreadData, CheckpointBarrier::ThreadEntry]);
        assert_eq!(store.read_thread().unwrap().unwrap()["future"]["keep"], true);
    }

    #[test]
    fn checkpoint_barrier_failures_keep_prior_dirty_metadata_and_allow_safe_retry() {
        for failed in [CheckpointBarrier::TranscriptData, CheckpointBarrier::TranscriptEntry,
                       CheckpointBarrier::ThreadData] {
            let (_root, store) = fixture();
            let previous = fs::read(store.thread_path()).unwrap();
            let mut stages = Vec::new();
            let result = store.try_write_thread_with_sync(fields(false), &mut |text| Ok(text.to_owned()),
                &mut |file, stage| {
                    stages.push(stage);
                    if stage == failed { return Err(io::Error::other("owned sync fault")); }
                    file.sync_all()
                });
            assert!(result.is_err(), "{failed:?}");
            assert_eq!(stages.last(), Some(&failed));
            assert_eq!(fs::read(store.thread_path()).unwrap(), previous);
            assert_eq!(store.read_thread().unwrap().unwrap()["turn_incomplete"], true);
            assert!(fs::read_dir(&store.dir).unwrap().all(|entry|
                !entry.unwrap().file_name().to_string_lossy().ends_with(".tmp")));
            store.write_thread(fields(false), str::to_owned).unwrap();
            store.verify_thread_checkpoint(&store.read_thread().unwrap().unwrap()).unwrap();
        }
    }

    #[test]
    fn final_directory_sync_failure_is_reported_after_durable_transcript_checkpoint() {
        let (_root, store) = fixture();
        let mut stages = Vec::new();
        let result = store.try_write_thread_with_sync(fields(false), &mut |text| Ok(text.to_owned()),
            &mut |file, stage| {
                stages.push(stage);
                if stage == CheckpointBarrier::ThreadEntry {
                    return Err(io::Error::other("owned rename durability fault"));
                }
                file.sync_all()
            });
        assert!(result.is_err());
        // A rename can be visible despite this error, but it cannot advertise
        // transcript data that was not already synced. No success is returned.
        assert_eq!(stages, [CheckpointBarrier::TranscriptData, CheckpointBarrier::TranscriptEntry,
                           CheckpointBarrier::ThreadData, CheckpointBarrier::ThreadEntry]);
        store.verify_thread_checkpoint(&store.read_thread().unwrap().unwrap()).unwrap();
    }

    #[test]
    fn dirty_guard_syncs_metadata_and_rename_before_returning_to_provider_admission() {
        let (_root, store) = fixture();
        store.write_thread(fields(false), str::to_owned).unwrap();
        let mut stages = Vec::new();
        store.try_write_thread_with_sync(fields(true), &mut |text| Ok(text.to_owned()),
            &mut |file, stage| {
                stages.push(stage);
                if stage == CheckpointBarrier::ThreadData {
                    assert_eq!(store.read_thread()?.unwrap()["turn_incomplete"], false);
                } else {
                    let metadata = store.read_thread()?.unwrap();
                    assert_eq!(metadata["turn_incomplete"], true);
                    assert!(metadata.get("transcript_bytes").is_none());
                }
                file.sync_all()
            }).unwrap();
        assert_eq!(stages, [CheckpointBarrier::ThreadData, CheckpointBarrier::ThreadEntry]);
    }
}
