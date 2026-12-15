// SPDX-License-Identifier: AGPL-3.0-only
//! Private, bounded native vendor credentials. Public status and errors never
//! include key values. Every operation reopens the store; clients cache no keys.
use crate::Vendor;
use serde_json::{Map, Value};
use std::{ffi::CString, fs::{self, File, OpenOptions}, io::{self, Read, Write},
    os::{fd::{AsRawFd, FromRawFd}, unix::{ffi::OsStrExt, fs::{MetadataExt, OpenOptionsExt}}},
    path::{Component, Path, PathBuf}, sync::atomic::{AtomicU64, Ordering}};

const FILE_NAME: &str = "credentials.json";
const LOCK_NAME: &str = ".credentials.lock";
const DECISION_FILE: &str = "decision-credentials.json";
const DECISION_LOCK: &str = ".decision-credentials.lock";
const MAX_BYTES: u64 = 32 * 1024;
const MAX_KEY: usize = 4096;
static NEXT_FILE: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CredentialStatus { Saved, Environment, Missing }

/// Search and decision credentials share the protected store and its workspace exclusions.
/// Their inherited environment values take precedence over saved values.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ApiProvider { Tavily, Firecrawl, Exa, Brave, Jev, Subq }
/// Compatibility name for the original search credential API.
pub type SearchProvider = ApiProvider;
impl ApiProvider {
    pub const ALL: [Self; 4] = [Self::Tavily, Self::Firecrawl, Self::Exa, Self::Brave];
    pub const ALL_KEYS: [Self; 6] = [Self::Tavily, Self::Firecrawl, Self::Exa, Self::Brave, Self::Jev, Self::Subq];
    fn is_decision(self) -> bool { matches!(self,Self::Jev|Self::Subq) }
    pub fn env_var(self) -> &'static str { match self {
        Self::Tavily=>"TAVILY_API_KEY", Self::Firecrawl=>"FIRECRAWL_API_KEY",
        Self::Exa=>"EXA_API_KEY", Self::Brave=>"BRAVE_API_KEY",
        Self::Jev=>"TYPESAFE_API_KEY", Self::Subq=>"SUBQ_API_KEY",
    } }
    pub fn store_key(self) -> &'static str { match self {
        Self::Tavily=>"tavily", Self::Firecrawl=>"firecrawl", Self::Exa=>"exa", Self::Brave=>"brave", Self::Jev=>"jev", Self::Subq=>"subq",
    } }
    pub fn label(self) -> &'static str { match self {
        Self::Tavily=>"Tavily", Self::Firecrawl=>"Firecrawl", Self::Exa=>"Exa", Self::Brave=>"Brave Search", Self::Jev=>"Jev", Self::Subq=>"SubQ Snap",
    } }
    pub fn from_env_var(name: &str) -> Option<Self> { Self::ALL_KEYS.into_iter().find(|provider|provider.env_var()==name) }
    pub fn from_setting_key(name: &str) -> Option<Self> { Self::ALL_KEYS.into_iter().find(|provider|match provider {
        Self::Tavily=>name=="tavily_api_key", Self::Firecrawl=>name=="firecrawl_api_key",
        Self::Exa=>name=="exa_api_key", Self::Brave=>name=="brave_api_key",
        Self::Jev=>name=="jev_api_key", Self::Subq=>name=="subq_api_key",
    }) }
}

fn error(kind: io::ErrorKind) -> io::Error { io::Error::new(kind, "Native vendor credential operation failed") }
fn private_error() -> io::Error { error(io::ErrorKind::PermissionDenied) }
fn clean<T>(result: io::Result<T>) -> io::Result<T> { result.map_err(|e| error(e.kind())) }

fn home() -> io::Result<PathBuf> {
    std::env::var_os("DOXA_HOME").filter(|p| !p.is_empty()).map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").filter(|p| !p.is_empty()).map(|p| PathBuf::from(p).join(".doxa")))
        .ok_or_else(|| error(io::ErrorKind::NotFound))
}

fn valid_key(value: &str) -> io::Result<&str> {
    // A pasted terminal newline is refused, even if trimming would remove it.
    if value.contains(['\n', '\r']) { return Err(error(io::ErrorKind::InvalidInput)); }
    let key = value.trim();
    if !(8..=MAX_KEY).contains(&key.len()) || !key.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(error(io::ErrorKind::InvalidInput));
    }
    Ok(key)
}

fn name(value: &str) -> CString { CString::new(value).expect("fixed credential filename") }
fn open_at(parent: &File, entry: &str, flags: i32, mode: u32) -> io::Result<File> {
    let entry = name(entry);
    // SAFETY: live directory fd, valid C string; successful fd is newly owned.
    let fd = unsafe { libc::openat(parent.as_raw_fd(), entry.as_ptr(), flags | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK, mode) };
    if fd < 0 { Err(io::Error::last_os_error()) } else { Ok(unsafe { File::from_raw_fd(fd) }) }
}

fn directory(path: &Path, create: bool) -> io::Result<Option<File>> {
    // Walk without following a symlink in any component, then use this fd for
    // all child operations, including rename. A path swap cannot redirect them.
    let absolute = if path.is_absolute() { path.to_owned() } else { std::env::current_dir()?.join(path) };
    if absolute.components().any(|part| matches!(part, Component::ParentDir)) { return Err(private_error()); }
    let mut dir = OpenOptions::new().read(true).custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC).open("/")?;
    let parts: Vec<_> = absolute.components().filter_map(|part| if let Component::Normal(n) = part { Some(n) } else { None }).collect();
    for (index, part) in parts.iter().enumerate() {
        let entry = CString::new(part.as_bytes()).map_err(|_| private_error())?;
        // SAFETY: fd stays live; entry is a valid nul-terminated component.
        let mut fd = unsafe { libc::openat(dir.as_raw_fd(), entry.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC) };
        if fd < 0 && io::Error::last_os_error().kind() == io::ErrorKind::NotFound {
            if !create { return Ok(None); }
            // Only DOXA_HOME itself is created; a missing parent is an error.
            if index + 1 != parts.len() { return Err(error(io::ErrorKind::NotFound)); }
            if unsafe { libc::mkdirat(dir.as_raw_fd(), entry.as_ptr(), 0o700) } != 0 && io::Error::last_os_error().kind() != io::ErrorKind::AlreadyExists {
                return Err(io::Error::last_os_error());
            }
            fd = unsafe { libc::openat(dir.as_raw_fd(), entry.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC) };
        }
        if fd < 0 { return Err(io::Error::last_os_error()); }
        dir = unsafe { File::from_raw_fd(fd) };
    }
    let meta = dir.metadata()?;
    if !meta.is_dir() || meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o022 != 0 { return Err(private_error()); }
    Ok(Some(dir))
}

fn check_file(file: &File) -> io::Result<fs::Metadata> {
    let meta = file.metadata()?;
    if !meta.is_file() || meta.uid() != unsafe { libc::geteuid() } || meta.nlink() != 1 || meta.mode() & 0o7777 != 0o600 {
        return Err(private_error());
    }
    Ok(meta)
}
fn identity(dir: &File, entry: &str) -> io::Result<Option<(u64, u64)>> {
    let entry = name(entry);
    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: stat output points at enough writable memory; no symlink follows.
    if unsafe { libc::fstatat(dir.as_raw_fd(), entry.as_ptr(), stat.as_mut_ptr(), libc::AT_SYMLINK_NOFOLLOW) } != 0 {
        let e = io::Error::last_os_error();
        return if e.kind() == io::ErrorKind::NotFound { Ok(None) } else { Err(e) };
    }
    let stat = unsafe { stat.assume_init() };
    if stat.st_mode & libc::S_IFMT != libc::S_IFREG || stat.st_uid != unsafe { libc::geteuid() }
        || stat.st_nlink != 1 || stat.st_mode & 0o7777 != 0o600 { return Err(private_error()); }
    Ok(Some((u64::try_from(stat.st_dev).map_err(|_| private_error())?,
             u64::try_from(stat.st_ino).map_err(|_| private_error())?)))
}
fn lock(dir: &File, lock_name: &str) -> io::Result<File> {
    let lock = open_at(dir, lock_name, libc::O_RDWR | libc::O_CREAT, 0o600)?;
    let meta = check_file(&lock)?;
    if identity(dir, lock_name)? != Some((meta.dev(), meta.ino())) { return Err(private_error()); }
    // SAFETY: live owned regular fd. Closing the guard releases the lock.
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
    loop {
        if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 { break; }
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::WouldBlock { return Err(e); }
        if std::time::Instant::now() >= deadline { return Err(error(io::ErrorKind::WouldBlock)); }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    if identity(dir, lock_name)? != Some((meta.dev(), meta.ino())) { return Err(private_error()); }
    Ok(lock)
}
struct Store { file_name: &'static str, dir: File, _lock: File, values: Map<String, Value>, identity: Option<(u64, u64)> }
impl Store {
    fn open(path: &Path, create: bool) -> io::Result<Option<Self>> { Self::open_file(path,create,FILE_NAME,LOCK_NAME) }
    fn decisions(path: &Path, create: bool) -> io::Result<Option<Self>> { Self::open_file(path,create,DECISION_FILE,DECISION_LOCK) }
    fn api(provider: ApiProvider, create: bool) -> io::Result<Option<Self>> {
        if provider.is_decision() {Self::decisions(&home()?,create)}else{Self::open(&home()?,create)}
    }
    fn open_file(path: &Path, create: bool, file_name: &'static str, lock_name: &'static str) -> io::Result<Option<Self>> {
        let Some(dir) = directory(path, create)? else { return Ok(None); };
        // A missing decision vault is a read-only absence; older daemon key
        // schemas stay in credentials.json and never see these new namespaces.
        if file_name == DECISION_FILE && !create && identity(&dir,file_name)?.is_none() {return Ok(None);}
        let guard = lock(&dir,lock_name)?;
        let before = identity(&dir, file_name)?;
        let mut values = Map::new();
        if let Some(expected) = before {
            let mut file = open_at(&dir, file_name, libc::O_RDONLY, 0)?;
            let meta = check_file(&file)?;
            if (meta.dev(), meta.ino()) != expected || meta.len() > MAX_BYTES { return Err(private_error()); }
            let mut bytes = Vec::new();
            (&mut file).take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
            if bytes.len() as u64 > MAX_BYTES { return Err(error(io::ErrorKind::InvalidData)); }
            let value: Value = serde_json::from_slice(&bytes).map_err(|_| error(io::ErrorKind::InvalidData))?;
            values = value.as_object().cloned().ok_or_else(|| error(io::ErrorKind::InvalidData))?;
            for (vendor, value) in &values {
                let allowed = if file_name == DECISION_FILE {matches!(vendor.as_str(),"jev"|"subq")}else{matches!(vendor.as_str(),"deepseek"|"glm"|"tavily"|"firecrawl"|"exa"|"brave")};
                if !allowed || value.as_str().is_none_or(|k| valid_key(k).is_err() || k.trim() != k) {
                    return Err(error(io::ErrorKind::InvalidData));
                }
            }
            if identity(&dir, file_name)? != before { return Err(private_error()); }
        }
        Ok(Some(Self { file_name, dir, _lock: guard, values, identity: before }))
    }
    fn write(&self) -> io::Result<()> {
        let bytes = serde_json::to_vec(&self.values).map_err(|_| error(io::ErrorKind::InvalidData))?;
        if bytes.len() as u64 > MAX_BYTES { return Err(error(io::ErrorKind::InvalidData)); }
        let temp = format!(".credentials-{}-{}", std::process::id(), NEXT_FILE.fetch_add(1, Ordering::Relaxed));
        let mut file = open_at(&self.dir, &temp, libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL, 0o600)?;
        let meta = file.metadata()?;
        let temp_identity = (meta.dev(), meta.ino());
        let result = (|| {
            let meta = check_file(&file)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
            if identity(&self.dir, &temp)? != Some((meta.dev(), meta.ino())) || identity(&self.dir, self.file_name)? != self.identity { return Err(private_error()); }
            // SAFETY: both paths are fixed child names of the same opened fd.
            if unsafe { libc::renameat(self.dir.as_raw_fd(), name(&temp).as_ptr(), self.dir.as_raw_fd(), name(self.file_name).as_ptr()) } != 0 { return Err(io::Error::last_os_error()); }
            self.dir.sync_all()
        })();
        // SAFETY: removes only our temporary child name; absent after rename.
        if identity(&self.dir, &temp).ok() == Some(Some(temp_identity)) {
            unsafe { libc::unlinkat(self.dir.as_raw_fd(), name(&temp).as_ptr(), 0); }
        }
        result
    }
}
fn saved(vendor: Vendor) -> io::Result<Option<String>> {
    Ok(Store::open(&home()?, false)?.and_then(|store| store.values.get(vendor.engine_id()).and_then(Value::as_str).map(str::to_owned)))
}
fn environment(vendor: Vendor) -> Option<String> {
    // Preserve inherited credential compatibility; bound all values before use.
    std::env::var(vendor.env_var()).ok().and_then(|k| valid_key(&k).ok().map(str::to_owned))
}
/// Source only; the saved and inherited values are never exposed to setup UI.
pub fn status(vendor: Vendor) -> io::Result<CredentialStatus> {
    clean(saved(vendor).map(|key| if key.is_some() { CredentialStatus::Saved } else if environment(vendor).is_some() { CredentialStatus::Environment } else { CredentialStatus::Missing }))
}
/// Save a single printable key. Outer spaces are trimmed; newlines are refused.
pub fn save(vendor: Vendor, value: &str) -> io::Result<()> {
    clean((|| {
        let key = valid_key(value)?;
        let mut store = Store::open(&home()?, true)?.ok_or_else(private_error)?;
        store.values.insert(vendor.engine_id().into(), Value::String(key.into()));
        store.write()
    })())
}
/// Remove the explicit override. Subsequent requests use the inherited key.
pub fn remove(vendor: Vendor) -> io::Result<()> {
    clean((|| {
        if let Some(mut store) = Store::open(&home()?, false)? {
            if store.values.remove(vendor.engine_id()).is_some() { store.write()?; }
        }
        Ok(())
    })())
}
/// Resolve fresh for each request. An unsafe store fails closed, including when
/// an inherited key is available. No key is retained by a client struct.
pub fn resolve(vendor: Vendor) -> io::Result<Option<String>> { clean(saved(vendor).map(|key| key.or_else(|| environment(vendor)))) }

fn search_environment(provider: ApiProvider) -> io::Result<Option<String>> {
    match std::env::var(provider.env_var()) {
        Ok(value) if value.is_empty()=>Ok(None),
        Ok(value)=>valid_key(&value).map(|key|Some(key.to_owned())),
        Err(std::env::VarError::NotPresent)=>Ok(None),
        Err(_)=>Err(error(io::ErrorKind::InvalidInput)),
    }
}
pub fn search_status(provider: ApiProvider) -> io::Result<CredentialStatus> {
    clean((|| {
        let store=Store::api(provider,false)?;
        Ok(if search_environment(provider)?.is_some() { CredentialStatus::Environment }
            else if store.as_ref().is_some_and(|store|store.values.contains_key(provider.store_key())) { CredentialStatus::Saved }
            else { CredentialStatus::Missing })
    })())
}
/// One read per protected vault for Settings; only source enums leave.
pub fn search_status_all() -> io::Result<Vec<(ApiProvider,CredentialStatus)>> {
    clean((|| {
        let store=Store::open(&home()?,false)?;
        let decisions=Store::decisions(&home()?,false)?;
        ApiProvider::ALL_KEYS.into_iter().map(|provider| {
            let store=if provider.is_decision(){&decisions}else{&store};
            let status=if search_environment(provider)?.is_some() {CredentialStatus::Environment}
                else if store.as_ref().is_some_and(|store|store.values.contains_key(provider.store_key())) {CredentialStatus::Saved}
                else {CredentialStatus::Missing};
            Ok((provider,status))
        }).collect()
    })())
}
/// A fresh resolution; an invalid environment or unsafe private store fails
/// closed. No saved value silently replaces an invalid environment value.
pub fn search_resolve(provider: ApiProvider) -> io::Result<Option<String>> {
    clean((|| {
        let store=Store::api(provider,false)?;
        Ok(search_environment(provider)?.or_else(||store.as_ref().and_then(|store|
            store.values.get(provider.store_key()).and_then(Value::as_str).map(str::to_owned))))
    })())
}
pub fn search_save(provider: ApiProvider, value: &str) -> io::Result<()> {
    clean((|| {
        if search_environment(provider)?.is_some() { return Err(private_error()); }
        let key=valid_key(value)?;
        let mut store=Store::api(provider,true)?.ok_or_else(private_error)?;
        store.values.insert(provider.store_key().into(),Value::String(key.into()));
        store.write()
    })())
}
pub fn search_remove(provider: ApiProvider) -> io::Result<()> {
    clean((|| {
        if search_environment(provider)?.is_some() { return Err(private_error()); }
        if let Some(mut store)=Store::api(provider,false)? {
            if store.values.remove(provider.store_key()).is_some() { store.write()?; }
        }
        Ok(())
    })())
}

/// Redact keys locally before text crosses a LORE/model/transcript boundary.
/// Both overrides and inherited values are covered, including inactive vendors.
pub(crate) fn known_keys() -> io::Result<Vec<String>> {
    clean((|| {
        let store = Store::open(&home()?, false)?;
        let decisions = Store::decisions(&home()?, false)?;
        let mut keys: Vec<String> = [Vendor::DeepSeek, Vendor::Glm].into_iter().flat_map(|vendor| {
            let saved = store.as_ref().and_then(|s| s.values.get(vendor.engine_id())).and_then(Value::as_str).map(str::to_owned);
            saved.into_iter().chain(environment(vendor))
        }).collect();
        for provider in ApiProvider::ALL_KEYS {
            let store=if provider.is_decision(){&decisions}else{&store};
            if let Some(value)=store.as_ref().and_then(|store|store.values.get(provider.store_key())).and_then(Value::as_str) { keys.push(value.to_owned()); }
            if let Some(value)=search_environment(provider)? { keys.push(value); }
        }
        expand_url_variants(&mut keys);
        keys.sort_by(|left,right|right.len().cmp(&left.len()).then_with(||left.cmp(right)));
        keys.dedup();
        Ok(keys)
    })())
}
fn expand_url_variants(keys:&mut Vec<String>) {
    let variants=keys.iter().flat_map(|key| {
        let encoded=key.bytes().map(|byte| {
            if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {(byte as char).to_string()}
            else {format!("%{byte:02X}")}
        }).collect::<String>();
        // Both hex cases are equivalent URL encodings. Only encoded triplets
        // change case; credential letters retain their exact identity.
        let mut lower=encoded.clone().into_bytes();let mut index=0;
        while index+2<lower.len() {
            if lower[index]==b'%' {lower[index+1]=lower[index+1].to_ascii_lowercase();lower[index+2]=lower[index+2].to_ascii_lowercase();index+=3;}
            else {index+=1;}
        }
        [encoded,String::from_utf8(lower).expect("ASCII percent encoding")]
    }).collect::<Vec<_>>();
    keys.extend(variants);
}
pub fn redact(text: &str) -> io::Result<String> {
    Ok(known_keys()?.iter().fold(text.to_owned(), |text, key| text.replace(key, "***")))
}

/// Scrub raw, URL-encoded, base64, and hex forms of saved/inherited credentials.
/// Used at untrusted tool output boundaries (Bash, Read, WebFetch, GitHub).
pub fn redact_encoded(text: &str) -> io::Result<String> {
    let mut keys = known_keys()?;
    let encoded: Vec<String> = keys
        .iter()
        .filter(|key| key.len() >= 8)
        .flat_map(|key| {
            let bytes = key.as_bytes();
            let b64_std = encode_base64(bytes, false, true);
            let b64_nopad = encode_base64(bytes, false, false);
            let b64_url = encode_base64(bytes, true, false);
            let hex_lower: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
            let hex_upper = hex_lower.to_ascii_uppercase();
            [b64_std, b64_nopad, b64_url, hex_lower, hex_upper]
        })
        .collect();
    keys.extend(encoded);
    keys.sort_by(|left, right| right.len().cmp(&left.len()).then_with(|| left.cmp(right)));
    keys.dedup();
    Ok(keys.iter().fold(text.to_owned(), |acc, key| acc.replace(key, "***")))
}

fn encode_base64(bytes: &[u8], url_safe: bool, pad: bool) -> String {
    const STD: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    const URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let alphabet = if url_safe { URL } else { STD };
    let mut out = String::with_capacity((bytes.len() + 2) / 3 * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(alphabet[((n >> 18) & 0x3f) as usize] as char);
        out.push(alphabet[((n >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(alphabet[((n >> 6) & 0x3f) as usize] as char);
        } else if pad {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(alphabet[(n & 0x3f) as usize] as char);
        } else if pad {
            out.push('=');
        }
    }
    out
}

/// Scrub all saved/inherited credentials from untrusted structured responses.
/// Reflections in object keys are rejected rather than changing key identity.
pub fn redact_json(value: &mut Value) -> io::Result<()> {
    redact_json_with(value,&[])
}
/// Add selected MCP transport credentials without exporting the global store's
/// keys. Raw and common URL-encoded reflections are scrubbed, not arbitrary
/// transformations of secrets by an untrusted external server.
pub fn redact_json_with(value: &mut Value, additional:&[String]) -> io::Result<()> {
    if additional.len()>32 || additional.iter().any(|key|key.is_empty() || key.len()>8192) {return Err(error(io::ErrorKind::InvalidInput));}
    fn visit(value: &mut Value, keys: &[String]) -> io::Result<()> {
        match value {
            Value::String(text)=>for key in keys { *text=text.replace(key,"***"); },
            Value::Array(values)=>for value in values { visit(value,keys)?; },
            Value::Object(values)=>for (key,value) in values {
                if keys.iter().any(|secret|key.contains(secret)) { return Err(error(io::ErrorKind::InvalidData)); }
                visit(value,keys)?;
            },
            _=>{},
        }
        Ok(())
    }
    let mut keys=known_keys()?;
    let mut references=additional.to_vec();expand_url_variants(&mut references);keys.extend(references);
    keys.sort_by(|left,right|right.len().cmp(&left.len()).then_with(||left.cmp(right)));keys.dedup();
    visit(value,&keys)
}

/// Read an explicitly selected owner-private configuration using the same
/// directory binding as the credential store. No symlink component, hardlink,
/// special file or path replacement is accepted. Errors contain no path/data.
pub fn read_private_config(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    clean((|| {
        if !path.is_absolute() || path.components().any(|part|matches!(part,Component::ParentDir)) {
            return Err(private_error());
        }
        let parent=path.parent().ok_or_else(private_error)?;
        let entry=path.file_name().and_then(|entry|entry.to_str()).filter(|entry|!entry.as_bytes().contains(&0)).ok_or_else(private_error)?;
        let dir=directory(parent,false)?.ok_or_else(private_error)?;
        let before=identity(&dir,entry)?.ok_or_else(private_error)?;
        let mut file=open_at(&dir,entry,libc::O_RDONLY,0)?;
        let meta=check_file(&file)?;
        if (meta.dev(),meta.ino())!=before || meta.len()>limit {return Err(private_error());}
        let mut bytes=Vec::new();
        (&mut file).take(limit.saturating_add(1)).read_to_end(&mut bytes)?;
        if bytes.len() as u64>limit || identity(&dir,entry)?!=Some(before) {return Err(private_error());}
        Ok(bytes)
    })())
}

/// Deny the reserved path using the opened parent before a read tool opens it.
/// This remains true when an atomic save/remove retires an already opened inode.
pub fn is_credential_path(parent: &File, entry: &std::ffi::OsStr) -> io::Result<bool> {
    if entry != std::ffi::OsStr::new(FILE_NAME) { return Ok(false); }
    clean((|| {
        let Some(dir) = directory(&home()?, false)? else { return Ok(false); };
        let expected = dir.metadata()?;
        let actual = parent.metadata()?;
        Ok((expected.dev(), expected.ino()) == (actual.dev(), actual.ino()))
    })())
}

/// Reject the private credential file if a workspace tool encounters it through
/// another relative path. File identity also covers a renamed opened directory.
pub fn is_credential_file(file: &File) -> io::Result<bool> {
    clean((|| {
        let Some(dir) = directory(&home()?, false)? else { return Ok(false); };
        let meta = file.metadata()?;
        Ok(identity(&dir, FILE_NAME)? == Some((meta.dev(), meta.ino())))
    })())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};
    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    pub(crate) struct EnvironmentGuard { _lock: std::sync::MutexGuard<'static, ()>, previous: Vec<(&'static str, Option<std::ffi::OsString>)> }
    impl Drop for EnvironmentGuard { fn drop(&mut self) {
        for (name, value) in self.previous.drain(..) {
            match value { Some(value) => std::env::set_var(name, value), None => std::env::remove_var(name) }
        }
    } }
    pub(crate) fn fixture() -> (EnvironmentGuard, tempfile::TempDir) {
        let lock = ENV_LOCK.lock().unwrap();
        // Opaque snapshots are restored only, never resolved/asserted/displayed.
        let previous = ["DOXA_HOME", "DEEPSEEK_API_KEY", "ZAI_API_KEY", "TYPESAFE_API_KEY", "SUBQ_API_KEY", "TAVILY_API_KEY", "FIRECRAWL_API_KEY", "EXA_API_KEY", "BRAVE_API_KEY"].into_iter().map(|name| (name, std::env::var_os(name))).collect();
        let guard = EnvironmentGuard { _lock: lock, previous };
        let dir = tempfile::tempdir().unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
        std::env::set_var("DOXA_HOME", dir.path());
        // Synthetic fixtures replace inherited credentials before resolution.
        std::env::set_var("DEEPSEEK_API_KEY", "inherited-deepseek-fixture");
        std::env::set_var("ZAI_API_KEY", "inherited-zai-fixture");
        std::env::set_var("TYPESAFE_API_KEY", "inherited-typesafe-fixture");
        for provider in ApiProvider::ALL_KEYS { std::env::remove_var(provider.env_var()); }
        (guard, dir)
    }
    #[test]
    fn search_namespace_has_environment_precedence_and_global_redaction() {
        let (_guard,dir)=fixture();
        save(Vendor::Glm,"saved-zai-fixture").unwrap();
        for provider in ApiProvider::ALL_KEYS {
            assert_eq!(search_status(provider).unwrap(),CredentialStatus::Missing);
            let saved=format!("saved-{}-fixture",provider.store_key());
            let inherited=format!("inherited-{}-fixture",provider.store_key());
            search_save(provider,&saved).unwrap();
            assert_eq!(search_resolve(provider).unwrap().as_deref(),Some(saved.as_str()));
            assert_eq!(search_status(provider).unwrap(),CredentialStatus::Saved);
            std::env::set_var(provider.env_var(),&inherited);
            assert_eq!(search_resolve(provider).unwrap().as_deref(),Some(inherited.as_str()));
            assert_eq!(search_status(provider).unwrap(),CredentialStatus::Environment);
            assert!(search_save(provider,"replacement-fixture").is_err());
            assert!(search_remove(provider).is_err());
            assert_eq!(redact(&format!("{saved} {inherited}")).unwrap(),"*** ***");
            let mut value=serde_json::json!({"text":[saved,inherited]});
            redact_json(&mut value).unwrap();
            assert_eq!(value,serde_json::json!({"text":["***","***"]}));
            let mut value=serde_json::json!({format!("secret-{saved}"):"x"});
            assert!(redact_json(&mut value).is_err());
            std::env::set_var(provider.env_var(),"bad\nfixture");
            assert!(search_resolve(provider).is_err());
            std::env::remove_var(provider.env_var());
            search_remove(provider).unwrap();
            assert_eq!(search_status(provider).unwrap(),CredentialStatus::Missing);
        }
        assert_eq!(resolve(Vendor::Glm).unwrap().as_deref(),Some("saved-zai-fixture"));
        assert_eq!(fs::metadata(dir.path().join(FILE_NAME)).unwrap().mode() & 0o777,0o600);
    }
    #[test]
    fn raw_and_percent_encoded_reflections_are_scrubbed_without_exposing_values() {
        let (_guard,_dir)=fixture();
        search_save(ApiProvider::Exa,"fixture+search/secret=opaque").unwrap();
        let upper="fixture%2Bsearch%2Fsecret%3Dopaque";
        let lower="fixture%2bsearch%2fsecret%3dopaque";
        assert_eq!(redact(&format!("raw=fixture+search/secret=opaque url={upper} lower={lower}")).unwrap(),"raw=*** url=*** lower=***");
        let mut value=serde_json::json!({"uri":format!("https://fixture.invalid/?key={upper}"),"text":lower});
        redact_json(&mut value).unwrap();assert_eq!(value["uri"],"https://fixture.invalid/?key=***");assert_eq!(value["text"],"***");
        let mut value=serde_json::json!({"uri":"https://fixture.invalid/?key=other%2Fopaque%2Bref"});
        redact_json_with(&mut value,&["other/opaque+ref".into()]).unwrap();assert_eq!(value["uri"],"https://fixture.invalid/?key=***");
    }
    #[test]
    fn search_environment_does_not_bypass_an_unsafe_store() {
        let (_guard,dir)=fixture();
        std::env::set_var("TAVILY_API_KEY","synthetic-tavily-fixture");
        fs::write(dir.path().join(FILE_NAME),"{}").unwrap();
        fs::set_permissions(dir.path().join(FILE_NAME),fs::Permissions::from_mode(0o644)).unwrap();
        assert!(search_resolve(ApiProvider::Tavily).is_err());
        assert!(search_status(ApiProvider::Tavily).is_err());
        assert!(redact("synthetic-tavily-fixture").is_err());
    }
    #[test]
    fn source_precedence_changes_immediately_and_remove_returns_to_environment() {
        let (_guard, dir) = fixture();
        assert_eq!(status(Vendor::DeepSeek).unwrap(), CredentialStatus::Environment);
        save(Vendor::DeepSeek, "  saved-deepseek-fixture  ").unwrap();
        save(Vendor::Glm, "saved-zai-fixture").unwrap();
        assert_eq!(status(Vendor::DeepSeek).unwrap(), CredentialStatus::Saved);
        assert_eq!(resolve(Vendor::DeepSeek).unwrap().as_deref(), Some("saved-deepseek-fixture"));
        save(Vendor::DeepSeek, "replacement-deepseek-fixture").unwrap();
        assert_eq!(resolve(Vendor::DeepSeek).unwrap().as_deref(), Some("replacement-deepseek-fixture"));
        remove(Vendor::DeepSeek).unwrap();
        assert_eq!(resolve(Vendor::DeepSeek).unwrap().as_deref(), Some("inherited-deepseek-fixture"));
        assert_eq!(resolve(Vendor::Glm).unwrap().as_deref(), Some("saved-zai-fixture"));
        std::env::remove_var("DEEPSEEK_API_KEY");
        assert_eq!(status(Vendor::DeepSeek).unwrap(), CredentialStatus::Missing);
        assert_eq!(fs::metadata(dir.path().join(FILE_NAME)).unwrap().mode() & 0o777, 0o600);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2); // store + lock; no temp files
    }
    #[test]
    fn invalid_input_and_corrupt_files_never_echo_values() {
        let (_guard, dir) = fixture();
        for invalid in ["too-short", "secret\nfixture", "secret\rfixture", "secret fixture", "secret\tfixture", "秘密fixture"] {
            let invalid = if invalid == "too-short" { "short" } else { invalid };
            let err = save(Vendor::DeepSeek, invalid).unwrap_err();
            assert!(!format!("{err:?} {err}").contains(invalid));
        }
        assert!(save(Vendor::DeepSeek, &"s".repeat(MAX_KEY + 1)).is_err());
        save(Vendor::DeepSeek, "synthetic-secret-fixture").unwrap();
        for body in [br#"{"deepseek":"synthetic-secret-fixture", BAD}"#.as_slice(), br#"{"unknown":"synthetic-secret-fixture"}"#.as_slice(), br#"{"deepseek":7}"#.as_slice()] {
            fs::write(dir.path().join(FILE_NAME), body).unwrap();
            let err = resolve(Vendor::DeepSeek).unwrap_err();
            assert!(!format!("{err:?} {err}").contains("synthetic-secret-fixture"));
            assert!(status(Vendor::DeepSeek).is_err());
        }
    }
    #[test]
    fn refuses_symlink_hardlink_mode_fifo_and_oversize_even_with_environment_key() {
        let (_guard, dir) = fixture();
        let path = dir.path().join(FILE_NAME);
        let outside = dir.path().join("outside");
        fs::write(&outside, "{}").unwrap();
        fs::set_permissions(&outside, fs::Permissions::from_mode(0o600)).unwrap();
        symlink(&outside, &path).unwrap();
        assert!(resolve(Vendor::DeepSeek).is_err());
        assert!(save(Vendor::DeepSeek, "synthetic-secret-fixture").is_err());
        assert!(remove(Vendor::DeepSeek).is_err());
        fs::remove_file(&path).unwrap();
        fs::hard_link(&outside, &path).unwrap();
        assert!(resolve(Vendor::DeepSeek).is_err());
        fs::remove_file(&path).unwrap();
        fs::write(&path, "{}").unwrap();
        for mode in [0o644, 0o660, 0o400, 0o700] {
            fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
            assert!(resolve(Vendor::DeepSeek).is_err());
        }
        fs::remove_file(&path).unwrap();
        let fifo = CString::new(path.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        assert!(resolve(Vendor::DeepSeek).is_err());
        fs::remove_file(&path).unwrap();
        fs::write(&path, vec![b' '; MAX_BYTES as usize + 1]).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(resolve(Vendor::DeepSeek).is_err());
    }
    #[test]
    fn refuses_unsafe_directory_and_lock_without_changing_them() {
        let (_guard, dir) = fixture();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o777)).unwrap();
        assert!(save(Vendor::DeepSeek, "synthetic-secret-fixture").is_err());
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let linked = dir.path().join("linked");
        symlink(dir.path(), &linked).unwrap();
        std::env::set_var("DOXA_HOME", &linked);
        assert!(save(Vendor::DeepSeek, "synthetic-secret-fixture").is_err());
        std::env::set_var("DOXA_HOME", dir.path());
        symlink("missing", dir.path().join(LOCK_NAME)).unwrap();
        assert!(save(Vendor::DeepSeek, "synthetic-secret-fixture").is_err());
        assert!(!dir.path().join(FILE_NAME).exists());
    }
    #[test]
    fn opened_directory_pins_writes_and_replacement_is_refused() {
        let (_guard, dir) = fixture();
        save(Vendor::DeepSeek, "synthetic-secret-fixture").unwrap();
        let mut store = Store::open(dir.path(), false).unwrap().unwrap();
        store.values.insert("deepseek".into(), Value::String("replacement-secret-fixture".into()));
        fs::rename(dir.path().join(FILE_NAME), dir.path().join("old")).unwrap();
        fs::write(dir.path().join(FILE_NAME), "{}").unwrap();
        fs::set_permissions(dir.path().join(FILE_NAME), fs::Permissions::from_mode(0o600)).unwrap();
        assert!(store.write().is_err());
        assert_eq!(fs::read(dir.path().join(FILE_NAME)).unwrap(), b"{}");
        assert!(!fs::read_dir(dir.path()).unwrap().any(|entry| entry.unwrap().file_name().to_string_lossy().starts_with(".credentials-")));
        drop(store);
        let parent = tempfile::tempdir().unwrap();
        let home = parent.path().join("home");
        fs::create_dir(&home).unwrap();
        fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).unwrap();
        let store = Store::open(&home, true).unwrap().unwrap();
        fs::rename(&home, parent.path().join("original")).unwrap();
        symlink(dir.path(), &home).unwrap();
        store.write().unwrap();
        assert!(parent.path().join("original").join(FILE_NAME).exists());
        assert_eq!(fs::read(dir.path().join(FILE_NAME)).unwrap(), b"{}");
    }
    #[test]
    fn exact_known_keys_are_redacted_before_crossing_boundaries_and_inode_is_identified() {
        let (_guard, dir) = fixture();
        save(Vendor::DeepSeek, "saved-deepseek-fixture").unwrap();
        save(Vendor::Glm, "saved-zai-fixture").unwrap();
        std::env::set_var("TYPESAFE_API_KEY", "inherited-typesafe-fixture");
        let text = "saved-deepseek-fixture inherited-deepseek-fixture saved-zai-fixture inherited-zai-fixture inherited-typesafe-fixture ordinary";
        assert_eq!(redact(text).unwrap(), "*** *** *** *** *** ordinary");
        assert!(is_credential_file(&File::open(dir.path().join(FILE_NAME)).unwrap()).unwrap());
        let other = dir.path().join("other");
        fs::write(&other, "ordinary").unwrap();
        assert!(!is_credential_file(&File::open(other).unwrap()).unwrap());
        assert_eq!(format!("{:?}", status(Vendor::DeepSeek).unwrap()), "Saved");
    }
    #[test]
    fn foreign_owned_directory_and_contended_lock_are_refused() {
        let (_guard, dir) = fixture();
        if unsafe { libc::geteuid() } != 0 {
            assert!(directory(Path::new("/usr"), false).is_err());
        }
        let _store = Store::open(dir.path(), false).unwrap().unwrap();
        let start = std::time::Instant::now();
        assert_eq!(status(Vendor::DeepSeek).unwrap_err().kind(), io::ErrorKind::WouldBlock);
        assert!(start.elapsed() < std::time::Duration::from_secs(2));
    }
    #[test]
    fn reserved_path_stays_private_when_save_or_remove_retires_open_inode() {
        let (_guard, dir) = fixture();
        save(Vendor::DeepSeek, "saved-first-fixture-key").unwrap();
        let parent = File::open(dir.path()).unwrap();
        let old = File::open(dir.path().join(FILE_NAME)).unwrap();
        save(Vendor::DeepSeek, "saved-next-fixture-key").unwrap();
        assert!(!is_credential_file(&old).unwrap());
        assert!(is_credential_path(&parent, std::ffi::OsStr::new(FILE_NAME)).unwrap());
        remove(Vendor::DeepSeek).unwrap();
        assert!(is_credential_path(&parent, std::ffi::OsStr::new(FILE_NAME)).unwrap());
    }
    #[test]
    fn private_home_created_but_status_and_remove_do_not_create_a_missing_home() {
        let (_guard, dir) = fixture();
        let home = dir.path().join("new-home");
        std::env::set_var("DOXA_HOME", &home);
        status(Vendor::DeepSeek).unwrap();
        remove(Vendor::DeepSeek).unwrap();
        assert!(!home.exists());
        save(Vendor::DeepSeek, "saved-deepseek-fixture").unwrap();
        assert_eq!(fs::metadata(home).unwrap().mode() & 0o777, 0o700);
    }
}

#[cfg(test)]
mod decision_vault_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    #[test]
    fn decision_vault_keeps_legacy_vendor_schema_and_redacts_both_namespaces() {
        const CHILD:&str="DOXA_DECISION_VAULT_FIXTURE";
        if std::env::var_os(CHILD).is_none() {
            let dir=tempfile::tempdir().unwrap();fs::set_permissions(dir.path(),std::fs::Permissions::from_mode(0o700)).unwrap();
            let mut command=std::process::Command::new(std::env::current_exe().unwrap());
            command.args(["--exact","credentials::decision_vault_tests::decision_vault_keeps_legacy_vendor_schema_and_redacts_both_namespaces"])
                .env(CHILD,"1").env("DOXA_HOME",dir.path());
            for name in ["DEEPSEEK_API_KEY","ZAI_API_KEY","TYPESAFE_API_KEY","SUBQ_API_KEY"] {command.env_remove(name);}
            assert!(command.status().unwrap().success());return;
        }
        let root=home().unwrap();save(Vendor::Glm,"fixture-glm-key").unwrap();
        let legacy=fs::read(root.join(FILE_NAME)).unwrap();
        search_save(ApiProvider::Subq,"fixture-snap-key").unwrap();search_save(ApiProvider::Jev,"fixture-jev-key").unwrap();
        assert_eq!(fs::read(root.join(FILE_NAME)).unwrap(),legacy);
        assert_eq!(fs::metadata(root.join(DECISION_FILE)).unwrap().permissions().mode()&0o777,0o600);
        assert_eq!(resolve(Vendor::Glm).unwrap().as_deref(),Some("fixture-glm-key"));
        assert_eq!(redact("fixture-glm-key fixture-snap-key fixture-jev-key").unwrap(),"*** *** ***");
        search_remove(ApiProvider::Subq).unwrap();assert_eq!(search_status(ApiProvider::Subq).unwrap(),CredentialStatus::Missing);
        fs::set_permissions(root.join(DECISION_FILE),std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(search_resolve(ApiProvider::Jev).is_err());assert!(redact("fixture-jev-key").is_err());
    }
}
