//! Trusted host controller for per-session rootless Docker workers.
//! Only explicit owner configuration selects a policy. No worker receives a
//! Docker socket, host home, main checkout, shared Git store or DOXA state.
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    ffi::OsString, fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Component, Path, PathBuf},
    process::Command,
};
pub mod broker;
#[cfg(target_os = "linux")]
mod broker_origin;
#[cfg(target_os = "linux")]
mod broker_sender;
pub mod egress;
pub mod hardened;
pub mod quota_verify;
pub mod quota_helper;
pub mod quota_install;
pub mod workspace;
pub mod test_runner;
pub mod migration;
pub mod cgroup;
pub mod worker_security;
pub mod hardened_authority;
#[cfg(target_os = "linux")]
pub mod root_gateway;
#[cfg(target_os = "linux")]
mod root_hooks;
#[cfg(target_os = "linux")]
mod root_callback;
mod command_runner;
mod disk;
mod source_git;
pub mod root_client;
pub mod socket_budget;
pub use source_git::staged_diff;
pub use disk::{check_disk_budget, DiskSnapshot};
pub fn check_turn_budget(manifest:&Manifest)->io::Result<()> {
    if manifest.profile==Profile::DockerHardened {root_client::guard(manifest)}
    else if manifest.profile.docker(){check_disk_budget(manifest).map(|_|())}else{Ok(())}
}

/// Match the canonical LORE reviewer: bounded complete history and JSONL records.
pub const MAX_PROVIDER_REVIEW_BYTES: usize = 256 * 1024 * 1024;
pub const MAX_PROVIDER_REVIEW_LINE_BYTES: usize = 8 * 1024 * 1024;

pub const ACTIVE_MANIFEST: &str = "DOXA_ISOLATION_MANIFEST";
pub const SESSION_MANIFEST: &str = "DOXA_SESSION_MANIFEST";

/// Bytes obtained through this session's independently authenticated ROOT
/// transport. `proof` identifies the actual Engine-owned source, rather than
/// the caller's temporary copy. The original must be rechecked after review.
#[derive(Clone, Debug)]
pub struct ProviderSnapshot {
    pub bytes: Vec<u8>, pub proof: Value,
    pub(crate) session_id: String, pub(crate) family: String,
    pub(crate) relative: PathBuf, pub(crate) thread: Option<String>,
}

pub struct ProviderReviewFile { pub path: PathBuf, _directory: tempfile::TempDir }

/// Host-only review copies must not enter the provider's session discovery root.
/// Imported native contexts keep a host-only session manifest even without an
/// active Docker backend. Fresh ordinary native sessions retain their user root.
pub fn codex_review_scope() -> io::Result<Option<Manifest>> {
    if let Some(scope) = active()? { return Ok(Some(scope)); }
    Ok(session_manifest()?.filter(|scope| scope.context_cwd.is_some()))
}

pub fn codex_review_home(manifest: &Manifest) -> PathBuf { manifest.private_home.with_file_name("codex-review") }

pub fn prepare_codex_review_home(manifest: &Manifest) -> io::Result<PathBuf> {
    private_directory(&manifest.private_home, false)?;
    private_directory(manifest.private_home.parent().ok_or_else(|| error("review home has no private session parent"))?, false)?;
    let home = codex_review_home(manifest);
    for path in [&home, &home.join("sessions"), &home.join("originals")] {
        match fs::DirBuilder::new().mode(0o700).create(path) {
            Ok(()) => {}, Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}, Err(e) => return Err(e),
        }
        // Check each parent before creating its descendants; never follow a link.
        private_directory(path, false)?;
    }
    Ok(home)
}

/// Materialize bytes in the caller-owned review home. Its filesystem proof is
/// separate from `snapshot.proof`, which continues to identify the original
/// Engine-owned file and is revalidated over ROOT IPC after human review.
pub fn provider_review_file(snapshot: &ProviderSnapshot) -> io::Result<ProviderReviewFile> {
    let manifest=active()?.ok_or_else(||error("provider review requires an active session"))?;
    if manifest.session_id!=snapshot.session_id || manifest.profile.key()!="docker-hardened"
        || snapshot.family!="codex" || snapshot.bytes.is_empty() || snapshot.bytes.len()>MAX_PROVIDER_REVIEW_BYTES {
        return Err(error("provider review snapshot scope or byte limit changed"));
    }
    if snapshot.proof["size"].as_u64()!=Some(snapshot.bytes.len() as u64)
        || snapshot.proof["sha256"]!=format!("{:x}",Sha256::digest(&snapshot.bytes)) {
        return Err(error("review requires complete bytes matching the original ROOT source proof"));
    }
    let parent=prepare_codex_review_home(&manifest)?.join("originals");
    let directory=tempfile::Builder::new().permissions(fs::Permissions::from_mode(0o700)).prefix(".root-review-").tempdir_in(parent)?;
    let path=directory.path().join("rollout.jsonl");
    let mut file=OpenOptions::new().write(true).create_new(true).mode(0o600)
        .custom_flags(libc::O_NOFOLLOW|libc::O_CLOEXEC).open(&path)?;
    file.write_all(&snapshot.bytes)?;file.sync_all()?;
    Ok(ProviderReviewFile{path,_directory:directory})
}

pub fn snapshot_provider_file(path: &Path, offset: u64, limit: usize, thread: Option<&str>) -> io::Result<Option<ProviderSnapshot>> {
    let Some(manifest)=active()? else{return Ok(None);};
    if manifest.profile!=Profile::DockerHardened {return Ok(None);}
    let relative=provider_relative(&manifest,path)?;
    root_client::snapshot(&manifest,"codex",&relative,thread,offset,limit as u64).map(Some)
}

pub fn verify_provider_snapshot(snapshot: &ProviderSnapshot) -> io::Result<bool> {
    root_client::verify_snapshot(snapshot)
}
fn provider_relative(manifest:&Manifest,path:&Path)->io::Result<PathBuf>{
    let relative=path.strip_prefix("/home/doxa").or_else(|_|path.strip_prefix(&manifest.private_home))
        .map_err(|_|error("hardened provider path escapes the official worker home"))?;
    let parts:Vec<_>=relative.components().collect();
    if parts.len()<3||parts.len()>24||parts.iter().any(|p|!matches!(p,Component::Normal(_)))
        ||!matches!(parts[0],Component::Normal(n) if n=="codex")
        ||!matches!(parts[1],Component::Normal(n) if n=="sessions"||n=="archived_sessions") {
        return Err(error("hardened provider source is outside the fixed rollout scope"));
    }
    Ok(relative.to_owned())
}
const RESUME_ROLLOUT: &str = "DOXA_CODEX_RESUME_ROLLOUT";
const MAX_MANIFEST: u64 = 64 * 1024;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Profile { #[default] Native, DockerOpen, DockerOffline, DockerHardened }
impl Profile {
    pub fn parse(value: &str) -> io::Result<Self> {
        match value { "native" => Ok(Self::Native), "docker-open" => Ok(Self::DockerOpen),
            "docker-offline" => Ok(Self::DockerOffline),
            "docker-hardened" if cfg!(target_os="linux") => Ok(Self::DockerHardened),
            "docker-hardened" => Err(error("docker-hardened requires Linux ROOT provisioning")),
            _ => Err(error("isolation must be native, docker-open, docker-offline or docker-hardened")) }
    }
    pub fn key(self) -> &'static str { match self { Self::Native => "native", Self::DockerOpen => "docker-open", Self::DockerOffline => "docker-offline",Self::DockerHardened=>"docker-hardened" } }
    pub fn label(self) -> &'static str { match self { Self::Native => "native", Self::DockerOpen => "docker · open egress", Self::DockerOffline => "docker · no network",Self::DockerHardened=>"docker · ROOT authority" } }
    pub fn docker(self) -> bool { self != Self::Native }
    fn network(self) -> &'static str { if matches!(self,Self::DockerOffline|Self::DockerHardened) { "none" } else { "bridge" } }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Policy {
    pub image: String, pub docker_host: String, pub memory_bytes: u64, pub cpus: f64, pub pids: u32,
    // Omitted by beta.10 manifests. Keeping absent fields out of JSON also
    // preserves their saved policy hash; new sessions always record both.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_soft_limit_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_free_floor_bytes: Option<u64>,
}
impl Policy {
    pub fn configured(home: &Path) -> io::Result<Self> {
        let cfg: toml::Value = match fs::read_to_string(home.join("config.toml")) {
            Ok(bytes) => toml::from_str(&bytes).map_err(|_| error("invalid DOXA owner configuration"))?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => toml::Value::Table(Default::default()),
            Err(e) => return Err(e),
        };
        Self::from_config(&cfg)
    }
    /// Resolve and validate an already parsed owner configuration. Callers that
    /// enforce their own bounded/private read must not reread the file here.
    pub fn from_config(cfg: &toml::Value) -> io::Result<Self> {
        let string = |key: &str, env: &str| std::env::var(env).ok().or_else(|| cfg.get(key).and_then(toml::Value::as_str).map(str::to_owned));
        let integer = |key: &str, env: &str, default: u64| -> io::Result<u64> {
            match string(key, env) { Some(value) => value.parse().map_err(|_| error(format!("invalid {key}"))),
                None => match cfg.get(key) { Some(value) => value.as_integer().and_then(|n| u64::try_from(n).ok()).ok_or_else(|| error(format!("invalid {key}"))), None => Ok(default) } }
        };
        let cpus = match string("docker_cpus", "DOXA_DOCKER_CPUS") {
            Some(value) => value.parse().map_err(|_| error("invalid docker_cpus"))?,
            None => cfg.get("docker_cpus").and_then(|n| n.as_float().or_else(|| n.as_integer().map(|n| n as f64))).unwrap_or(2.0),
        };
        let policy = Self {
            image: string("docker_image", "DOXA_DOCKER_IMAGE").ok_or_else(|| error("Docker isolation requires docker_image pinned as NAME@sha256:DIGEST; build the reviewed worker image first"))?,
            docker_host: string("docker_host", "DOXA_DOCKER_HOST").or_else(|| std::env::var("DOCKER_HOST").ok())
                .unwrap_or_else(|| format!("unix:///run/user/{}/docker.sock", unsafe { libc::geteuid() })),
            memory_bytes: integer("docker_memory_bytes", "DOXA_DOCKER_MEMORY_BYTES", 4 * 1024 * 1024 * 1024)?,
            cpus, pids: u32::try_from(integer("docker_pids", "DOXA_DOCKER_PIDS", 256)?).map_err(|_| error("invalid docker_pids"))?,
            disk_soft_limit_bytes: Some(integer("docker_disk_soft_limit_bytes", "DOXA_DOCKER_DISK_SOFT_LIMIT_BYTES", 20 * 1024 * 1024 * 1024)?),
            disk_free_floor_bytes: Some(integer("docker_disk_free_floor_bytes", "DOXA_DOCKER_DISK_FREE_FLOOR_BYTES", 2 * 1024 * 1024 * 1024)?),
        };
        policy.validate()?; Ok(policy)
    }
    pub fn validate(&self) -> io::Result<()> {
        let (name, digest) = if let Some(digest)=self.image.strip_prefix("sha256:"){("sha256",digest)}
            else{self.image.split_once("@sha256:").ok_or_else(|| error("Docker image must be pinned by sha256 digest"))?};
        if name.is_empty() || name.starts_with('-') || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b"./:_-".contains(&b))
            || digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) { return Err(error("invalid pinned Docker image")); }
        let socket = self.docker_host.strip_prefix("unix://").filter(|s| Path::new(s).is_absolute())
            .ok_or_else(|| error("Docker isolation accepts only a local Unix socket Engine"))?;
        if Path::new(socket) == Path::new("/var/run/docker.sock") || Path::new(socket) == Path::new("/run/docker.sock") { return Err(error("rootful Docker socket is forbidden")); }
        if self.memory_bytes < 128 * 1024 * 1024 || self.memory_bytes > 1024 * 1024 * 1024 * 1024
            || !self.cpus.is_finite() || !(0.25..=256.0).contains(&self.cpus) || !(16..=65536).contains(&self.pids) {
            return Err(error("Docker memory/CPU/PID limits are outside supported finite bounds"));
        }
        if self.disk_soft_limit_bytes.is_some_and(|n| !(128 * 1024 * 1024..=1024 * 1024 * 1024 * 1024).contains(&n))
            || self.disk_free_floor_bytes.is_some_and(|n| !(512 * 1024 * 1024..=1024 * 1024 * 1024 * 1024).contains(&n)) {
            return Err(error("Docker disk soft ceiling/floor are outside supported bounds"));
        }
        Ok(())
    }
    fn hash(&self, profile: Profile) -> String {
        format!("{:x}", Sha256::digest(serde_json::to_vec(&(self, profile)).expect("policy serialization")))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Manifest {
    pub version: u32, pub session_id: String, pub profile: Profile, pub policy: Option<Policy>,
    pub policy_hash: String, pub source: PathBuf, pub checkout: PathBuf,
    #[serde(default)] pub context_cwd: Option<PathBuf>,
    #[serde(default)] pub provider_rollout: Option<PathBuf>,
    pub creation_policy_hash: String,
    pub checkout_device: u64, pub checkout_inode: u64, pub base_sha: String, pub branch: String,
    pub private_home: PathBuf, pub cache: PathBuf, pub broker: PathBuf,
    pub container_id: Option<String>, pub nonce: String, pub state: String,
}
impl Manifest {
    pub fn status(&self) -> Value {
        let mut result = json!({"profile":self.profile.key(),"label":self.profile.label(),"state":self.state,
            "engine":if self.profile.docker() {"local rootless Docker"} else {"native"},
            "network":if self.profile.docker(){self.profile.network()}else{"host"},
            "image":self.policy.as_ref().map(|p|p.image.as_str()),
            "memory_bytes":self.policy.as_ref().map(|p|p.memory_bytes),
            "cpus":self.policy.as_ref().map(|p|p.cpus),"pids":self.policy.as_ref().map(|p|p.pids),
            "disk_limit":"monitored turn gate; no hard filesystem quota","checkout":self.checkout,
            "disk_soft_limit_bytes":self.policy.as_ref().and_then(|p|p.disk_soft_limit_bytes),
            "disk_free_floor_bytes":self.policy.as_ref().map(|p|p.disk_free_floor_bytes.unwrap_or(2*1024*1024*1024)),
            "mounts":if self.profile.docker(){vec!["independent checkout","private home","private cache","session hook broker"]}else{vec![]},
            "credential_exposure":if self.profile.docker(){"selected provider credentials visible to worker tools"}else{"native provider environment"},
            "can_set_isolation":true});
        if self.profile==Profile::DockerHardened {
            result["engine"]=json!("ROOT-controlled separate-UID rootless Docker");
            result["network"]=json!("fixed family ROOT egress gateway");
            result["disk_limit"]=json!("aggregate kernel project hard quota");
            result["can_set_isolation"]=json!(false);
            match root_client::installed(&self.session_id) {
                Ok(installed)=>{result["disk_hard_limit_bytes"]=json!(installed.policy.limits.disk_bytes);},
                Err(e)=>{result["authority_error"]=json!(e.to_string());},
            }
        } else if self.profile.docker() {
            match disk::sample(self) {
                Ok(sample) => {
                    result["disk_usage_bytes"] = json!(sample.usage_bytes);
                    result["disk_free_bytes"] = json!(sample.free_bytes);
                    if let Err(err) = disk::enforce(sample, self.policy.as_ref().unwrap()) { result["disk_budget_error"] = json!(err.to_string()); }
                },
                Err(err) => result["disk_monitor_error"] = json!(err.to_string()),
            }
        }
        result
    }
}
pub fn error(message: impl Into<String>) -> io::Error { io::Error::new(io::ErrorKind::PermissionDenied, message.into()) }
pub fn home() -> io::Result<PathBuf> {
    std::env::var_os("DOXA_HOME").filter(|v| !v.is_empty()).map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|v| PathBuf::from(v).join(".doxa")))
        .filter(|p| p.is_absolute()).ok_or_else(|| error("DOXA home must be absolute"))
}
pub fn configured_profile(home: &Path) -> io::Result<Profile> {
    if let Ok(value) = std::env::var("DOXA_SESSION_ISOLATION") { return Profile::parse(&value); }
    match fs::read_to_string(home.join("config.toml")) {
        Ok(value) => {
            let cfg: toml::Value = toml::from_str(&value).map_err(|_| error("invalid owner configuration"))?;
            match cfg.get("session_isolation") { Some(value) => Profile::parse(value.as_str().ok_or_else(|| error("session_isolation must be a string"))?), None => Ok(Profile::Native) }
        },
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Profile::Native), Err(e) => Err(e),
    }
}
fn valid_id(value: &str) -> bool {
    !value.is_empty() && value.len() <= 128 && value.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}
pub fn manifest_path(home: &Path, id: &str) -> io::Result<PathBuf> {
    if !valid_id(id) { return Err(error("invalid isolation session identity")); }
    Ok(home.join("isolation").join(id).join("manifest.json"))
}
fn private_directory(path: &Path, create: bool) -> io::Result<()> {
    if !path.is_absolute() || path.components().any(|c| matches!(c, Component::ParentDir)) { return Err(error("unsafe isolation path")); }
    if create { fs::DirBuilder::new().recursive(true).mode(0o700).create(path)?; }
    let mut current = PathBuf::from("/");
    for component in path.components().skip(1) {
        current.push(component);
        let meta = fs::symlink_metadata(&current)?;
        if !meta.is_dir() || meta.file_type().is_symlink() { return Err(error("isolation paths must have no symlink components")); }
    }
    let meta = fs::symlink_metadata(path)?;
    if meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o077 != 0 { return Err(error("isolation directory must be private and owned")); }
    Ok(())
}
pub fn read_manifest(path: &Path) -> io::Result<Manifest> {
    private_directory(path.parent().ok_or_else(|| error("manifest has no parent"))?, false)?;
    let file = OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.nlink() != 1 || meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o077 != 0 || meta.len() > MAX_MANIFEST { return Err(error("unsafe isolation manifest")); }
    let mut bytes = Vec::new(); file.take(MAX_MANIFEST + 1).read_to_end(&mut bytes)?;
    let manifest: Manifest = serde_json::from_slice(&bytes)?;
    if manifest.version != 1 || !valid_id(&manifest.session_id)
        || path.parent().and_then(Path::file_name).is_none_or(|name| name != manifest.session_id.as_str()) { return Err(error("isolation manifest identity mismatch")); }
    if manifest.profile.docker() || manifest.context_cwd.is_some() {
        let root = path.parent().unwrap();
        if manifest.checkout != root.join("checkout") || manifest.private_home != root.join("home")
            || manifest.cache != root.join("cache") || manifest.broker != root.join("broker") { return Err(error("manifest mount escapes its private session root")); }
        for directory in [&manifest.checkout, &manifest.private_home, &manifest.cache, &manifest.broker] { private_directory(directory, false)?; }
        let meta = fs::metadata(&manifest.checkout)?;
        if (meta.dev(), meta.ino()) != (manifest.checkout_device, manifest.checkout_inode) { return Err(error("isolated checkout identity changed")); }
        if manifest.profile.docker() {
            let policy = manifest.policy.as_ref().ok_or_else(|| error("Docker manifest has no policy"))?; policy.validate()?;
            if manifest.profile==Profile::DockerHardened {
                let installed=root_client::installed(&manifest.session_id)?;
                if manifest.policy_hash!=installed.policy_sha256||manifest.creation_policy_hash!=installed.policy_sha256
                    ||*policy!=root_display_policy(&installed.policy) {
                    return Err(error("hardened manifest differs from the ROOT-installed immutable policy"));
                }
            } else {
                if policy.hash(manifest.profile) != manifest.policy_hash { return Err(error("isolation policy hash changed")); }
                if ![policy.hash(Profile::DockerOpen),policy.hash(Profile::DockerOffline)].contains(&manifest.creation_policy_hash) {
                    return Err(error("invalid immutable creation policy hash"));
                }
            }
        }
        if manifest.context_cwd.as_ref().is_some_and(|path|!path.is_absolute()||path.components().any(|c|matches!(c,Component::ParentDir))){return Err(error("invalid logical session cwd"));}
        if let Some(path)=&manifest.provider_rollout {
            if manifest.profile==Profile::DockerHardened {provider_relative(&manifest,path)?;}
            else if !path.starts_with(manifest.private_home.join("codex/sessions")){return Err(error("provider rollout escapes private session home"));}
        }
    }
    Ok(manifest)
}
fn write_manifest(path: &Path, manifest: &Manifest) -> io::Result<()> {
    private_directory(path.parent().ok_or_else(|| error("manifest has no parent"))?, false)?;
    let mut file = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
    file.as_file().set_permissions(fs::Permissions::from_mode(0o600))?;
    file.write_all(&serde_json::to_vec_pretty(manifest)?)?; file.as_file().sync_all()?;
    file.persist(path).map_err(|e| e.error)?; File::open(path.parent().unwrap())?.sync_all()
}
fn nonce() -> io::Result<String> {
    let mut bytes = [0; 24]; File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}
fn root_display_policy(policy:&hardened_authority::Policy)->Policy {
    Policy{image:policy.image.clone(),docker_host:format!("unix://{}",policy.engine.socket.display()),
        memory_bytes:policy.limits.memory_bytes,cpus:policy.limits.cpu_quota as f64/policy.limits.cpu_period as f64,
        pids:policy.limits.pids,disk_soft_limit_bytes:None,disk_free_floor_bytes:None}
}
fn root_ready(manifest:&mut Manifest,reply:&Value)->io::Result<()> {
    let cid=reply["cid"].as_str().filter(|s|s.len()==64&&s.bytes().all(|b|b.is_ascii_hexdigit()))
        .ok_or_else(||error("ROOT session did not return an exact live container identity"))?;
    if reply["status"]!="ready"||reply["session_id"]!=manifest.session_id||reply["policy_sha256"]!=manifest.policy_hash {
        return Err(error("ROOT session scope or live admission changed"));
    }
    manifest.container_id=Some(cid.into());manifest.state="ready".into();Ok(())
}
fn run(command: Command) -> io::Result<Vec<u8>> { command_runner::run(command) }
fn docker(policy: &Policy) -> Command {
    let mut command = Command::new("docker");
    command.arg("--host").arg(&policy.docker_host).env_remove("DOCKER_CONTEXT").env_remove("DOCKER_TLS_VERIFY").env_remove("DOCKER_CERT_PATH");
    command
}
fn docker_run(policy: &Policy, args: &[&str]) -> io::Result<Vec<u8>> {
    let mut command = docker(policy); command.args(args); run(command)
}
fn preflight(policy: &Policy) -> io::Result<()> {
    if !cfg!(target_os = "linux") || unsafe { libc::geteuid() } == 0 { return Err(error("Docker isolation currently requires a non-root Linux host user")); }
    let path = Path::new(policy.docker_host.strip_prefix("unix://").unwrap());
    if fs::canonicalize(path)? != path { return Err(error("Docker socket must be canonical")); }
    let meta = fs::symlink_metadata(path)?;
    if !meta.file_type().is_socket() || meta.uid() != unsafe { libc::geteuid() } { return Err(error("Docker socket must belong to the current unprivileged host user")); }
    let info: Value = serde_json::from_slice(&docker_run(policy, &["info", "--format", "{{json .}}"])?)?;
    if !info["SecurityOptions"].as_array().is_some_and(|rows| rows.iter().any(|v| v.as_str().is_some_and(|s| s.contains("name=rootless"))))
        || info["CgroupVersion"] != "2" || info["CgroupDriver"] == "none"
        || info["MemoryLimit"] != true || info["CpuCfsQuota"] != true || info["PidsLimit"] != true {
        return Err(error("Docker rootless mode and effective cgroup v2 memory/CPU/PID controls are required"));
    }
    let image: Value = serde_json::from_slice(&docker_run(policy, &["image", "inspect", &policy.image])?)?;
    let matches=if policy.image.starts_with("sha256:"){image[0]["Id"]==policy.image}
        else{image[0]["RepoDigests"].as_array().is_some_and(|rows|rows.iter().any(|v|v==&policy.image))};
    if !matches { return Err(error("pinned Docker image digest is unavailable locally; explicitly install the reviewed image")); }
    Ok(())
}
fn git(cwd: &Path, args: &[&str]) -> io::Result<String> {
    let mut command = Command::new("git");
    command.arg("-c").arg("core.hooksPath=/dev/null").args(args).current_dir(cwd)
        .env("GIT_CONFIG_NOSYSTEM", "1").env("GIT_CONFIG_GLOBAL", "/dev/null").env("GIT_NO_REPLACE_OBJECTS", "1").env_remove("GIT_CONFIG_PARAMETERS").env_remove("GIT_CONFIG_COUNT").env_remove("GIT_TEMPLATE_DIR")
        .env_remove("GIT_DIR").env_remove("GIT_WORK_TREE").env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES").env_remove("GIT_OBJECT_DIRECTORY")
        .env_remove("GIT_COMMON_DIR").env_remove("GIT_INDEX_FILE").env_remove("GIT_SHALLOW_FILE");
    String::from_utf8(run(command)?).map(|s| s.trim().to_owned()).map_err(|_| error("Git output is not UTF-8"))
}
fn clone_checkout(source: &Path, checkout: &Path, id: &str, base: Option<&str>) -> io::Result<(String, String)> {
    let source = fs::canonicalize(source)?;
    let allow_linked = active()?.is_none_or(|manifest| !manifest.profile.docker() || manifest.checkout != source);
    // Host Git never reads mutable source config, hooks, linked objects or
    // replacement refs. Only a descriptor-anchored sanitized snapshot is used.
    let snapshot = source_git::snapshot(&source, allow_linked)?;
    let sha = git(snapshot.path(), &["rev-parse", "--verify", &format!("{}^{{commit}}", base.unwrap_or("HEAD"))])?;
    if sha.len() != 40 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) { return Err(error("invalid checkout base SHA")); }
    let mut command = Command::new("git");
    command.args(["-c", "core.hooksPath=/dev/null", "clone", "--no-local", "--no-hardlinks", "--no-checkout", "--template=", "--"])
        .arg(snapshot.path()).arg(checkout).env("GIT_CONFIG_NOSYSTEM", "1").env("GIT_CONFIG_GLOBAL", "/dev/null").env("GIT_NO_REPLACE_OBJECTS", "1")
        .env_remove("GIT_CONFIG_PARAMETERS").env_remove("GIT_CONFIG_COUNT").env_remove("GIT_TEMPLATE_DIR")
        .env_remove("GIT_DIR").env_remove("GIT_WORK_TREE").env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES").env_remove("GIT_OBJECT_DIRECTORY")
        .env_remove("GIT_COMMON_DIR").env_remove("GIT_INDEX_FILE").env_remove("GIT_SHALLOW_FILE");
    run(command)?;
    fs::set_permissions(checkout, fs::Permissions::from_mode(0o700))?;
    git(checkout, &["remote", "remove", "origin"])?;
    let branch = format!("doxa/{id}");
    git(checkout, &["checkout", "-b", &branch, &sha])?;
    if !checkout.join(".git").is_dir() || checkout.join(".git/objects/info/alternates").exists() { return Err(error("checkout has shared Git metadata")); }
    Ok((sha, branch))
}

pub fn create_args(manifest: &Manifest) -> io::Result<Vec<OsString>> {
    if manifest.profile==Profile::DockerHardened {return Err(error("hardened containers are created exclusively by the ROOT broker"));}
    let policy = manifest.policy.as_ref().ok_or_else(|| error("Docker policy missing"))?;
    let mut args: Vec<OsString> = ["create", "--name"].into_iter().map(Into::into).collect();
    args.push(format!("doxa-{}-{}", manifest.session_id, &manifest.nonce[..12]).into());
    for value in ["--init", "--read-only", "--cap-drop=ALL", "--security-opt=no-new-privileges:true",
        "--user=0:0", "--ipc=private", "--cgroupns=private", "--network", manifest.profile.network(),
        "--tmpfs=/tmp:rw,nosuid,nodev,size=134217728,mode=1777"] { args.push(value.into()); }
    for (flag, value) in [("--memory", policy.memory_bytes.to_string()), ("--memory-swap", policy.memory_bytes.to_string()),
        ("--cpus", policy.cpus.to_string()), ("--pids-limit", policy.pids.to_string()),
        ("--label", format!("doxa.session={}", manifest.session_id)), ("--label", format!("doxa.nonce={}", manifest.nonce)),
        ("--label", format!("doxa.policy={}", manifest.policy_hash))] { args.extend([flag.into(), value.into()]); }
    for (source, target) in [(&manifest.checkout, "/workspace"), (&manifest.private_home, "/home/doxa"),
        (&manifest.cache, "/work-cache"), (&manifest.broker, "/run/doxa/session")] {
        private_directory(source, false)?;
        let source = source.to_str().filter(|s| !s.contains(',') && !s.contains('\n')).ok_or_else(|| error("mount path cannot contain comma or newline"))?;
        let access=if target=="/run/doxa/session"{",readonly"}else{""};
        args.extend(["--mount".into(), format!("type=bind,src={source},dst={target}{access}").into()]);
    }
    args.extend(["--env".into(), "HOME=/home/doxa".into(), "--env".into(), "TMPDIR=/work-cache/tmp".into(),
        "--workdir".into(), "/workspace".into(), "--entrypoint".into(), "/usr/local/bin/doxa-isolation-worker".into(),
        policy.image.clone().into(), "hold".into()]);
    Ok(args)
}

pub struct Runtime {
    path: PathBuf, manifest: Manifest, migration_stop: bool,
    providers: std::sync::Mutex<std::collections::BTreeMap<String, Option<egress::EgressGateway>>>,
}
impl Runtime {
    pub fn prepare(home: &Path, id: &str, source: &Path, requested: Option<Profile>, resume: bool, base: Option<&str>) -> io::Result<Self> {
        let path = manifest_path(home, id)?;
        if path.exists() {
            if !resume { return Err(error("session isolation manifest already exists; resume the saved session explicitly")); }
            let mut manifest = read_manifest(&path)?;
            socket_budget::check_docker_socket_paths(home, id.len(), manifest.profile)?;
            if requested.is_some_and(|p| p != manifest.profile) { return Err(error("resume isolation differs from saved policy; attach and change it while idle or explicitly migrate the session")); }
            if source != manifest.checkout && source != manifest.source { return Err(error("resume project does not match isolation manifest")); }
            if manifest.profile==Profile::DockerHardened {
                let reply=root_client::control(&manifest.session_id,"resume")?;root_ready(&mut manifest,&reply)?;
            } else if manifest.profile.docker() { preflight(manifest.policy.as_ref().unwrap())?; check_disk_budget(&manifest)?; reconcile(&mut manifest, true)?; }
            else {manifest.state="ready".into();}
            write_manifest(&path,&manifest)?;
            return Ok(Self { path, manifest, migration_stop:false, providers: Default::default() });
        }
        let profile = requested.unwrap_or(configured_profile(home)?);
        socket_budget::check_docker_socket_paths(home, id.len(), profile)?;
        if resume && profile.docker() { return Err(error("saved native session has no Docker manifest; automatic backend migration is forbidden")); }
        // ROOT provisioning is checked before making a client mirror. No
        // direct Engine socket or caller-owned policy can satisfy this gate.
        let root_install=if profile==Profile::DockerHardened {Some(root_client::installed(id)?)}else{None};
        private_directory(&home.join("isolation"), true)?;
        let root = path.parent().unwrap(); private_directory(root, true)?;
        let source = fs::canonicalize(source)?;
        if active()?.is_some_and(|parent|parent.profile==Profile::DockerHardened&&source.starts_with(&parent.checkout)) {
            return Err(error("cloning a hardened worker requires an actual ROOT workspace export; the caller mirror is not the worker checkout"));
        }
        let project_source = active()?.filter(|parent| parent.checkout == source).map(|parent|parent.source).unwrap_or_else(||source.clone());
        let mut manifest = Manifest { version: 1, session_id: id.into(), profile, policy: None,
            policy_hash: String::new(), creation_policy_hash:String::new(), source: project_source, checkout: source.clone(),
            context_cwd:None, provider_rollout:None,
            checkout_device: 0, checkout_inode: 0, base_sha: String::new(), branch: String::new(),
            private_home: root.join("home"), cache: root.join("cache"), broker: root.join("broker"),
            container_id: None, nonce: nonce()?, state: "preparing".into() };
        if let Some(installed)=root_install {
            manifest.policy=Some(root_display_policy(&installed.policy));
            manifest.policy_hash=installed.policy_sha256.clone();manifest.creation_policy_hash=installed.policy_sha256;
            manifest.checkout=root.join("checkout");
            for directory in [&manifest.private_home,&manifest.cache,&manifest.broker,&manifest.cache.join("tmp")] {private_directory(directory,true)?;}
            let(sha,branch)=clone_checkout(&source,&manifest.checkout,id,base)?;manifest.base_sha=sha;manifest.branch=branch;
            let meta=fs::metadata(&manifest.checkout)?;manifest.checkout_device=meta.dev();manifest.checkout_inode=meta.ino();
            write_manifest(&path,&manifest)?;
            match root_client::prepare(id,&manifest.checkout,&manifest.private_home).and_then(|reply|root_ready(&mut manifest,&reply)) {
                Ok(())=>{},Err(e)=>{manifest.state="failed".into();let _=write_manifest(&path,&manifest);return Err(e);},
            }
        } else if profile.docker() {
            let policy = Policy::configured(home)?; preflight(&policy)?;
            manifest.policy_hash = policy.hash(profile); manifest.creation_policy_hash=manifest.policy_hash.clone(); manifest.policy = Some(policy);
            let fs_stats = fs::metadata(home)?;
            if !fs_stats.is_dir() { return Err(error("isolation home missing")); }
            disk::check_host_floor(home, manifest.policy.as_ref().unwrap())?;
            manifest.checkout = root.join("checkout");
            for directory in [&manifest.private_home, &manifest.cache, &manifest.broker, &manifest.cache.join("tmp")] { private_directory(directory, true)?; }
            let (sha, branch) = clone_checkout(&source, &manifest.checkout, id, base)?; manifest.base_sha = sha; manifest.branch = branch;
            let meta = fs::metadata(&manifest.checkout)?; manifest.checkout_device = meta.dev(); manifest.checkout_inode = meta.ino();
            check_disk_budget(&manifest)?;
            write_manifest(&path, &manifest)?;
            let policy = manifest.policy.as_ref().unwrap().clone();
            let mut command = docker(&policy); command.args(create_args(&manifest)?);
            let container = String::from_utf8(run(command)?).map_err(|_| error("invalid container identity"))?.trim().to_owned();
            if container.len() != 64 || !container.bytes().all(|b| b.is_ascii_hexdigit()) { return Err(error("invalid created container ID")); }
            manifest.container_id = Some(container); manifest.state = "created".into(); write_manifest(&path, &manifest)?;
            if let Err(e) = reconcile(&mut manifest, true) {
                // Never remove other containers or silently fall back.
                let _ = docker_run(&policy, &["stop", manifest.container_id.as_deref().unwrap()]);
                manifest.state = "failed".into(); let _ = write_manifest(&path, &manifest); return Err(e);
            }
        } else { manifest.state = "ready".into(); }
        write_manifest(&path, &manifest)?;
        Ok(Self { path, manifest, migration_stop:false, providers: Default::default() })
    }
    pub fn checkout(&self) -> &Path { &self.manifest.checkout }
    pub fn profile(&self) -> Profile { self.manifest.profile }
    pub fn status(&self) -> Value {
        let mut status = self.manifest.status();
        if self.profile() == Profile::DockerOffline {
            status["provider_egress"] = json!(self.providers.lock().unwrap().iter()
                .filter(|(_, gateway)| gateway.is_some()).map(|(family, _)| family).collect::<Vec<_>>());
            status["task_internet"] = json!(false);
        }
        status
    }
    pub fn manifest(&self) -> &Manifest { &self.manifest }
    pub fn mark_migration_stop(&mut self) { self.migration_stop=true; }
    pub fn preserves_native_checkout(&self) -> bool { self.migration_stop }
    pub fn record_native_checkout(&mut self, checkout: &Path) -> io::Result<()> {
        if self.profile().docker() { return Err(error("cannot replace a Docker checkout")); }
        self.manifest.checkout = checkout.to_owned(); write_manifest(&self.path, &self.manifest)
    }
    pub fn prepare_provider(&self, engine: &str) -> io::Result<()> {
        if self.profile().docker() && self.profile() != Profile::DockerHardened && matches!(engine, "claude" | "codex") {
            let mut providers = self.providers.lock().unwrap();
            if !providers.contains_key(engine) {
                let gateway = if self.profile() == Profile::DockerOffline {
                    Some(egress::EgressGateway::start_provider(&self.path, engine)?)
                } else { None };
                providers.insert(engine.to_owned(), gateway);
            }
        }
        if !self.profile().docker() || engine != "codex" { return Ok(()); }
        let destination = self.manifest.private_home.join("codex");
        private_directory(&destination, true)?;
        let source = std::env::var_os("CODEX_HOME").map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|v| PathBuf::from(v).join(".codex")))
            .ok_or_else(|| error("Codex auth home missing"))?.join("auth.json");
        let target = destination.join("auth.json");
        if target.exists() { return Ok(()); }
        let file = match OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(source) {
            Ok(file) => file, Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()), Err(e) => return Err(e),
        };
        let meta = file.metadata()?;
        if !meta.is_file() || meta.uid() != unsafe {libc::geteuid()} || meta.nlink() != 1 || meta.len() > 1024*1024 { return Err(error("unsafe Codex authentication snapshot")); }
        let mut bytes = Vec::new(); file.take(1024*1024+1).read_to_end(&mut bytes)?;
        let value:Value = serde_json::from_slice(&bytes)?;
        if !value.is_object() { return Err(error("invalid Codex authentication snapshot")); }
        let mut output = OpenOptions::new().write(true).create_new(true).mode(0o600).custom_flags(libc::O_NOFOLLOW).open(target)?;
        output.write_all(&bytes)?; output.sync_all()
    }
    /// Router resolves CLI families from reviewed configuration. Validate the
    /// whole set before any credential snapshot; model-provided program names
    /// never become preparation or host execution authority.
    pub fn prepare_providers(&self, engines: &[String]) -> io::Result<()> {
        if engines.len() > 16 || engines.iter().any(|engine| !matches!(engine.as_str(), "claude" | "codex")) {
            return Err(error("provider preparation requires configured Claude/Codex CLI families"));
        }
        for engine in ["claude", "codex"] {
            if engines.iter().any(|value| value == engine) { self.prepare_provider(engine)?; }
        }
        Ok(())
    }
    pub fn activate(&self) {
        std::env::remove_var(RESUME_ROLLOUT);
        // Called once by the trusted daemon before any provider threads exist.
        std::env::set_var(SESSION_MANIFEST,&self.path);
        if self.manifest.context_cwd.is_some() && self.manifest.private_home.is_dir() {
            std::env::set_var("DOXA_ISOLATION_HOME",&self.manifest.private_home);
            if self.manifest.private_home.join("codex").is_dir() {
                std::env::set_var("CODEX_HOME",self.manifest.private_home.join("codex"));
            }
        }
        if self.profile().docker() {
            std::env::set_var(ACTIVE_MANIFEST, &self.path);
            std::env::set_var("DOXA_ISOLATION_HOME", &self.manifest.private_home);
        } else {
            std::env::remove_var(ACTIVE_MANIFEST);
            if self.manifest.context_cwd.is_none() { std::env::remove_var("DOXA_ISOLATION_HOME"); }
        }
    }
    pub fn set_profile(&mut self, profile: Profile, confirmed: bool) -> io::Result<Value> {
        if !confirmed { return Err(error("isolation changes require explicit confirmation")); }
        if profile == self.profile() { return Ok(self.status()); }
        if profile==Profile::DockerHardened||self.profile()==Profile::DockerHardened {
            return Err(error("changing ROOT isolation requires a stopped-session ROOT export/import transaction"));
        }
        if !profile.docker() || !self.profile().docker() { return Err(error("native/Docker migration requires an explicit stopped-session checkout and transcript import; running provider cannot be relabeled")); }
        let policy = self.manifest.policy.as_ref().unwrap();
        check_disk_budget(&self.manifest)?;
        inspect(&self.manifest)?;
        let id = self.manifest.container_id.as_deref().unwrap();
        if profile == Profile::DockerOffline { docker_run(policy, &["network", "disconnect", "-f", "bridge", id])?; }
        else {
            let actual=inspect(&self.manifest)?;
            if actual["NetworkSettings"]["Networks"].get("none").is_some(){
                docker_run(policy,&["network","disconnect","none",id])?;
            }
            docker_run(policy, &["network", "connect", "bridge", id])?;
        }
        let previous = self.manifest.clone();
        self.manifest.profile = profile; self.manifest.policy_hash = policy.hash(profile);
        // Labels bind immutable creation policy; current network policy is
        // separately verified and journaled. No image/mount/resource change.
        if let Err(e) = inspect_network(&self.manifest).and_then(|_| write_manifest(&self.path, &self.manifest)) {
            let rollback = if previous.profile == Profile::DockerOpen { ["network", "connect", "bridge", id] }
                else { ["network", "disconnect", "bridge", id] };
            let _ = docker_run(policy, &rollback); self.manifest = previous; return Err(e);
        }
        let mut providers = self.providers.lock().unwrap();
        for (family, gateway) in providers.iter_mut() {
            *gateway = None; // Close all tunnels before changing their authority.
            if profile == Profile::DockerOffline {
                match egress::EgressGateway::start_provider(&self.path, family) {
                    Ok(started) => *gateway = Some(started),
                    Err(error) => {
                        self.manifest.state = "failed".into();
                        let _ = write_manifest(&self.path, &self.manifest);
                        return Err(error);
                    }
                }
            }
        }
        drop(providers);
        Ok(self.status())
    }
    pub fn stop(&mut self) -> io::Result<()> {
        self.providers.lock().unwrap().clear();
        if self.profile()==Profile::DockerHardened {
            self.manifest.state="stopping".into();write_manifest(&self.path,&self.manifest)?;
            let reply=root_client::control(&self.manifest.session_id,"stop")?;
            if reply["status"]!="stopped" {return Err(error("ROOT session cleanup was not confirmed"));}
            self.manifest.container_id=None;
        } else if let Some(policy) = self.manifest.policy.as_ref().filter(|_|self.profile().docker()) {
            inspect(&self.manifest)?;
            self.manifest.state = "stopping".into(); write_manifest(&self.path, &self.manifest)?;
            docker_run(policy, &["stop", "--time", "5", self.manifest.container_id.as_deref().unwrap()])?;
        }
        self.manifest.state = "stopped".into(); write_manifest(&self.path, &self.manifest)
    }
}
pub(crate) fn free_bytes(path: &Path) -> io::Result<u64> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(path.as_os_str().as_bytes()).map_err(|_| error("invalid storage path"))?;
    let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    if unsafe { libc::statvfs(path.as_ptr(), stat.as_mut_ptr()) } != 0 { return Err(io::Error::last_os_error()); }
    let stat = unsafe { stat.assume_init() }; Ok((stat.f_bavail as u64).saturating_mul(stat.f_frsize as u64))
}
fn inspect(manifest: &Manifest) -> io::Result<Value> {
    if manifest.profile==Profile::DockerHardened {return Err(error("hardened inspection requires the live ROOT broker authority"));}
    let policy = manifest.policy.as_ref().unwrap(); let id = manifest.container_id.as_deref().ok_or_else(|| error("container identity unavailable"))?;
    let rows: Value = serde_json::from_slice(&docker_run(policy, &["inspect", id])?)?; let actual = &rows[0];
    validate_inspect(manifest, actual)?; Ok(actual.clone())
}
pub fn validate_inspect(manifest: &Manifest, actual: &Value) -> io::Result<()> {
    let policy = manifest.policy.as_ref().ok_or_else(|| error("missing Docker policy"))?;
    let host = &actual["HostConfig"]; let config = &actual["Config"];
    // Network switches never change creation identity or Docker's labels.
    let label = config["Labels"]["doxa.policy"].as_str();
    if actual["Id"].as_str() != manifest.container_id.as_deref()
        || config["Image"] != policy.image || config["Labels"]["doxa.session"] != manifest.session_id
        || config["Labels"]["doxa.nonce"] != manifest.nonce
        || Some(manifest.creation_policy_hash.as_str())!=label
        || host["Privileged"] != false || host["ReadonlyRootfs"] != true
        || host["Memory"] != policy.memory_bytes || host["MemorySwap"] != policy.memory_bytes
        || host["NanoCpus"].as_u64() != Some((policy.cpus * 1_000_000_000.0) as u64)
        || host["PidsLimit"] != policy.pids || config["User"] != "0:0"
        || host["PidMode"].as_str().is_none_or(|mode| !mode.is_empty()) || host["IpcMode"] != "private"
        || host["CgroupnsMode"] == "host"
        || host["CapDrop"] != json!(["ALL"]) || host["CapAdd"].as_array().is_some_and(|rows| !rows.is_empty())
        || host["SecurityOpt"]!=json!(["no-new-privileges:true"])
        || host["Devices"].as_array().is_some_and(|rows| !rows.is_empty()) {
        return Err(error("container image/identity/hardening/resources differ from manifest; quarantined"));
    }
    let mounts = actual["Mounts"].as_array().ok_or_else(|| error("container has no mount list"))?;
    let expected = [(&manifest.checkout, "/workspace",true), (&manifest.private_home, "/home/doxa",true), (&manifest.cache, "/work-cache",true), (&manifest.broker, "/run/doxa/session",false)];
    if mounts.len() != expected.len() || expected.iter().any(|(source, target,writable)| !mounts.iter().any(|row|
        row["Type"] == "bind" && row["Source"].as_str() == source.to_str() && row["Destination"] == *target && row["RW"] == *writable)) {
        return Err(error("container mounts differ from the four private session mounts"));
    }
    for (source, _,_) in expected { private_directory(source, false)?; }
    let meta = fs::metadata(&manifest.checkout)?;
    if (meta.dev(), meta.ino()) != (manifest.checkout_device, manifest.checkout_inode) { return Err(error("checkout bind identity changed")); }
    Ok(())
}

#[cfg(test)]
mod checkout_tests {
    use super::*;
    #[test]
    fn independent_clone_copies_objects_without_origin_alternates_or_host_hooks() {
        let root=tempfile::tempdir().unwrap();let source=root.path().join("source");fs::create_dir(&source).unwrap();
        git(&source,&["init"]).unwrap();fs::write(source.join("README"),"base").unwrap();
        git(&source,&["add","README"]).unwrap();
        git(&source,&["-c","user.name=Fixture","-c","user.email=fixture@example.invalid","commit","-m","feat: fixture"]).unwrap();
        fs::write(source.join(".git/hooks/post-checkout"),"untrusted hook").unwrap();
        let target=root.path().join("checkout");
        let (base,branch)=clone_checkout(&source,&target,"session",None).unwrap();
        assert_eq!(branch,"doxa/session");assert_eq!(git(&target,&["rev-parse","HEAD"]).unwrap(),base);
        assert!(target.join(".git").is_dir());assert!(!target.join(".git/objects/info/alternates").exists());
        assert_eq!(git(&target,&["remote"]).unwrap(),"");assert!(!target.join(".git/hooks/post-checkout").exists());
        fs::write(target.join("README"),"session-only").unwrap();
        git(&target,&["add","README"]).unwrap();
        git(&target,&["-c","user.name=Fixture","-c","user.email=fixture@example.invalid","commit","-m","feat: isolated change"]).unwrap();
        assert_eq!(git(&source,&["rev-parse","HEAD"]).unwrap(),base);
        assert_eq!(fs::read_to_string(source.join("README")).unwrap(),"base");
    }
}
#[cfg(test)]
mod remote_engine_policy_tests {
    use super::*;
    #[test]
    fn remote_and_desktop_engine_endpoints_remain_refused_before_connection() {
        let mut policy = Policy {
            image: format!("sha256:{}", "a".repeat(64)),
            docker_host: String::new(), memory_bytes: 512 * 1024 * 1024,
            cpus: 1.0, pids: 128, disk_soft_limit_bytes: None,
            disk_free_floor_bytes: None,
        };
        for endpoint in ["ssh://fixture.invalid", "tcp://fixture.invalid:2376",
            "npipe:////./pipe/docker_engine", "unix:///var/run/docker.sock"] {
            policy.docker_host = endpoint.into();
            assert!(policy.validate().is_err(), "{endpoint} must not reach Docker");
        }
    }
}
#[cfg(test)]
mod disk_policy_compatibility_tests {
    use super::*;
    #[test]
    fn beta10_policy_without_disk_fields_keeps_its_saved_hash() {
        let old = format!(r#"{{"image":"sha256:{}","docker_host":"unix:///run/user/1000/test.sock","memory_bytes":536870912,"cpus":1.0,"pids":128}}"#, "a".repeat(64));
        let policy: Policy = serde_json::from_str(&old).unwrap();
        assert_eq!(policy.disk_soft_limit_bytes, None);
        assert_eq!(serde_json::to_string(&policy).unwrap(), old);
        let expected = format!("{:x}", Sha256::digest(format!(r#"[{old},"docker-open"]"#)));
        assert_eq!(policy.hash(Profile::DockerOpen), expected);
        policy.validate().unwrap();
    }
}
fn inspect_network(manifest: &Manifest) -> io::Result<()> {
    let actual = inspect(manifest)?;
    let networks = actual["NetworkSettings"]["Networks"].as_object().ok_or_else(|| error("Docker network state unavailable"))?;
    let valid = match manifest.profile { Profile::DockerOffline => networks.is_empty() || networks.len() == 1 && networks.contains_key("none"),
        Profile::DockerOpen => networks.len() == 1 && networks.contains_key("bridge"), Profile::Native|Profile::DockerHardened => false };
    if !valid { return Err(error("container network differs from requested isolation policy")); }
    Ok(())
}
fn probe_worker(manifest: &Manifest) -> io::Result<()> {
    let policy = manifest.policy.as_ref().ok_or_else(|| error("Docker policy missing"))?;
    docker_run(policy, &["exec", manifest.container_id.as_deref().ok_or_else(|| error("container identity unavailable"))?,
        "/usr/local/bin/doxa-isolation-worker", "probe", &policy.memory_bytes.to_string(),
        &policy.cpus.to_string(), &policy.pids.to_string()])?;
    Ok(())
}
fn reconcile(manifest: &mut Manifest, start: bool) -> io::Result<()> {
    let policy = manifest.policy.as_ref().unwrap();
    let listed = docker_run(policy, &["ps", "-aq", "--filter", &format!("label=doxa.session={}", manifest.session_id)])?;
    let ids = String::from_utf8(listed).map_err(|_| error("invalid container list"))?;
    if ids.lines().count() != 1 || !manifest.container_id.as_ref().is_some_and(|id| ids.trim() == id || id.starts_with(ids.trim()) && !ids.trim().is_empty()) {
        return Err(error("missing or duplicate container for saved session; quarantined, native fallback refused"));
    }
    let actual = inspect(manifest)?;
    inspect_network(manifest)?;
    if actual["State"]["Running"] != true && start { docker_run(policy, &["start", manifest.container_id.as_deref().unwrap()])?; }
    // Real rootless UID mapping and all writable bind sources are probed.
    probe_worker(manifest)?;
    manifest.state = "ready".into(); Ok(())
}

/// This is present only in the trusted daemon process, never worker env.
pub fn active() -> io::Result<Option<Manifest>> {
    std::env::var_os(ACTIVE_MANIFEST).map(|path| read_manifest(Path::new(&path))).transpose()
}
/// Internet policy for built-in provider tools as well as shell egress.
/// Ordinary non-Docker sessions keep their existing owner policy.
pub fn task_internet_allowed()->io::Result<bool>{
    Ok(session_manifest()?.is_none_or(|manifest|matches!(manifest.profile,Profile::Native|Profile::DockerOpen)))
}
/// A trusted host-only identity, separate from the provider's physical cwd.
pub fn session_manifest() -> io::Result<Option<Manifest>> {
    std::env::var_os(SESSION_MANIFEST).map(|path|read_manifest(Path::new(&path))).transpose()
}
pub fn context_cwd(workspace:&Path) -> io::Result<PathBuf> {
    match session_manifest()? {
        Some(manifest) if manifest.checkout==workspace => Ok(manifest.context_cwd.unwrap_or(manifest.checkout)),
        Some(_) => Err(error("session workspace differs from its verified isolation identity")),
        None => Ok(workspace.to_owned()),
    }
}
pub fn resume_rollout() -> io::Result<Option<PathBuf>> {
    let Some(manifest)=session_manifest()? else{return Ok(None);};
    let Some(path)=std::env::var_os(RESUME_ROLLOUT).map(PathBuf::from).or_else(||manifest.provider_rollout.clone()) else{return Ok(None);};
    validate_resume_rollout(&manifest,&path)?;Ok(Some(path))
}
/// Prefer the latest saved rollout when a provider returned a new owned path
/// after an earlier import. The selection stays in the trusted host process.
pub fn select_resume_rollout(path:&Path)->io::Result<bool>{
    let Some(manifest)=session_manifest()? else{return Ok(false);};
    if manifest.profile==Profile::DockerHardened {
        validate_resume_rollout(&manifest,path)?;std::env::set_var(RESUME_ROLLOUT,path);return Ok(true);
    }
    if manifest.provider_rollout.is_none()||!path.starts_with(manifest.private_home.join("codex/sessions")){return Ok(false);}
    validate_resume_rollout(&manifest,path)?;
    std::env::set_var(RESUME_ROLLOUT,path);Ok(true)
}
fn validate_resume_rollout(manifest:&Manifest,path:&Path)->io::Result<()>{
    if manifest.profile==Profile::DockerHardened {
        let relative=provider_relative(manifest,path)?;
        let snapshot=root_client::snapshot(manifest,"codex",&relative,None,0,65536)?;
        if !root_client::verify_snapshot(&snapshot)? {return Err(error("ROOT resume source changed"));}
        return Ok(());
    }
    if !path.starts_with(manifest.private_home.join("codex/sessions")) {return Err(error("imported rollout escaped private provider home"));}
    if fs::canonicalize(path)?!=path{return Err(error("imported rollout contains symlink components"));}
    let file=OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW|libc::O_NONBLOCK).open(&path)?;
    let meta=file.metadata()?;
    if !meta.is_file()||meta.uid()!=unsafe{libc::geteuid()}||meta.nlink()!=1||meta.mode()&0o077!=0 {
        return Err(error("imported rollout is not a private owned regular file"));
    }
    Ok(())
}
pub fn worker_path(path: &Path) -> io::Result<PathBuf> {
    let Some(manifest) = active()? else { return Ok(path.to_owned()); };
    for (host, worker) in [(&manifest.checkout, "/workspace"), (&manifest.private_home, "/home/doxa"), (&manifest.cache, "/work-cache"), (&manifest.broker, "/run/doxa/session")] {
        if let Ok(relative) = path.strip_prefix(host) { return Ok(Path::new(worker).join(relative)); }
    }
    Err(error("provider requested a path outside the private worker mounts"))
}
pub fn map_frame(mut value: Value) -> io::Result<Value> {
    fn visit(value: &mut Value, manifest: &Manifest) {
        match value {
            Value::String(text) => for (host, worker) in [(&manifest.checkout, "/workspace"), (&manifest.private_home, "/home/doxa")] {
                if let Some(path) = host.to_str() { if text == path || text.starts_with(&format!("{path}/")) { *text = text.replacen(path, worker, 1); break; } }
            },
            Value::Array(rows) => for value in rows { visit(value, manifest); },
            Value::Object(rows) => for value in rows.values_mut() { visit(value, manifest); }, _ => {},
        }
    }
    if let Some(manifest) = active()? { visit(&mut value, &manifest); } Ok(value)
}
/// Convert a fully constructed provider command to a container exec. Only a
/// tiny explicit provider environment is forwarded; host inherited env stays
/// in the Docker client and cannot become worker credentials.
pub fn isolate_command(command: Command, provider: &str) -> io::Result<Command> {
    let Some(manifest) = active()? else { return Ok(command); };
    if !matches!(provider, "claude" | "codex") { return Err(error("unsupported Docker provider")); }
    if manifest.profile==Profile::DockerHardened {return root_client::provider_command(command,&manifest,provider);}
    check_disk_budget(&manifest)?;
    inspect(&manifest)?; inspect_network(&manifest)?;
    probe_worker(&manifest)?;
    let policy = manifest.policy.as_ref().unwrap();
    let mut isolated = docker(policy); isolated.args(["exec", "-i", "--workdir", "/workspace"]);
    for (key, value) in command.get_envs() {
        let Some(value) = value else { continue; };
        if matches!(key.to_str(), Some("CLAUDE_CONFIG_DIR" | "LORE_SKIP" | "CLAUDE_CODE_DISABLE_AUTO_MEMORY" | "DOXA_PEER_INBOUND_TURNS" | "CODEX_HOME")) {
            let value = if matches!(key.to_str(), Some("CLAUDE_CONFIG_DIR" | "CODEX_HOME")) { worker_path(Path::new(value))?.into_os_string() } else { value.to_owned() };
            isolated.arg("--env").arg(format!("{}={}", key.to_string_lossy(), value.to_string_lossy()));
        }
    }
    if provider == "codex" { isolated.args(["--env", "CODEX_HOME=/home/doxa/codex"]); }
    // Pass only this CLI's explicitly selected API credential. Using the bare
    // environment name keeps the secret out of Docker client argv/diagnostics.
    let credential=if provider=="claude"{"ANTHROPIC_API_KEY"}else{"OPENAI_API_KEY"};
    if std::env::var_os(credential).is_some_and(|value|!value.is_empty()){isolated.arg("--env").arg(credential);}
    isolated.arg(manifest.container_id.as_deref().unwrap()).arg("/usr/local/bin/doxa-isolation-worker")
        .arg(if manifest.profile == Profile::DockerOffline { "exec-offline" } else { "exec" })
        .arg(format!("/usr/local/bin/{provider}"));
    for arg in command.get_args() {
        let value = arg.to_string_lossy();
        let mut mapped = value.into_owned();
        for (host, target) in [(&manifest.checkout, "/workspace"), (&manifest.private_home, "/home/doxa"), (&manifest.broker, "/run/doxa/session")] {
            if let Some(host) = host.to_str() { mapped = mapped.replace(host, target); }
        }
        isolated.arg(mapped);
    }
    Ok(isolated)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShellExecOutput {
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub cancelled: bool,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub truncated: bool,
}

const MAX_SHELL_COMMAND_BYTES: usize = 32 * 1024;
const MAX_SHELL_STREAM_BYTES: usize = 512 * 1024;
const SHELL_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(10);
const SHELL_DRAIN_GRACE: std::time::Duration = std::time::Duration::from_millis(250);
const SHELL_CLEANUP_GRACE: std::time::Duration = std::time::Duration::from_millis(300);

const CONTAINER_SHELL_SUPERVISOR: &str = r#"import os, signal, subprocess, sys, threading
proc = subprocess.Popen(
    ["/bin/bash", "--noprofile", "--norc", "-c", sys.argv[1]],
    cwd="/workspace",
    env={"HOME": "/home/doxa", "TMPDIR": "/work-cache/tmp", "PATH": "/usr/local/bin:/usr/bin:/bin", "TERM": "dumb"},
    stdin=subprocess.DEVNULL,
    start_new_session=True,
)
done = threading.Event()
lock = threading.Lock()
def watch_stdin():
    try:
        while sys.stdin.buffer.read(1):
            pass
    except Exception:
        pass
    with lock:
        if done.is_set():
            return
        try:
            os.killpg(proc.pid, signal.SIGTERM)
        except ProcessLookupError:
            return
        except Exception:
            pass
    if done.wait(0.2):
        return
    with lock:
        if done.is_set():
            return
        try:
            os.killpg(proc.pid, signal.SIGKILL)
        except Exception:
            pass
threading.Thread(target=watch_stdin, daemon=True).start()
os.waitid(os.P_PID, proc.pid, os.WEXITED | os.WNOWAIT)
with lock:
    done.set()
    rc = proc.wait()
sys.exit(128 - rc if rc < 0 else rc)"#;

fn validate_shell_request(manifest: &Manifest, command: &str) -> io::Result<()> {
    if !matches!(manifest.profile, Profile::DockerOpen | Profile::DockerOffline) {
        return Err(error("container shell execution requires docker-open or docker-offline"));
    }
    if command.is_empty() {
        return Err(error("shell command must not be empty"));
    }
    if command.len() > MAX_SHELL_COMMAND_BYTES {
        return Err(error("shell command exceeds 32 KiB limit"));
    }
    if command.as_bytes().contains(&0) {
        return Err(error("shell command must not contain NUL bytes"));
    }
    Ok(())
}

fn build_shell_exec_command(policy: &Policy, container_id: &str, command: &str) -> Command {
    let mut cmd = docker(policy);
    cmd.args([
        "exec",
        "-i",
        "--workdir",
        "/workspace",
        "--env",
        "HOME=/home/doxa",
        "--env",
        "TMPDIR=/work-cache/tmp",
        "--env",
        "PATH=/usr/local/bin:/usr/bin:/bin",
        "--env",
        "TERM=dumb",
        container_id,
        "/usr/bin/python3",
        "-c",
        CONTAINER_SHELL_SUPERVISOR,
        command,
    ]);
    cmd
}

struct ShellStreamState {
    bytes: Vec<u8>,
    truncated: bool,
    eof: bool,
}

impl ShellStreamState {
    fn shared() -> std::sync::Arc<(std::sync::Mutex<Self>, std::sync::Condvar)> {
        std::sync::Arc::new((
            std::sync::Mutex::new(Self {
                bytes: Vec::new(),
                truncated: false,
                eof: false,
            }),
            std::sync::Condvar::new(),
        ))
    }
}

fn spawn_bounded_stream_reader(
    mut pipe: impl Read + Send + 'static,
    shared: std::sync::Arc<(std::sync::Mutex<ShellStreamState>, std::sync::Condvar)>,
) {
    std::thread::spawn(move || {
        let mut buffer = [0u8; 8192];
        loop {
            match pipe.read(&mut buffer) {
                Ok(0) => break,
                Ok(count) => {
                    let (lock, _) = &*shared;
                    let mut state = lock.lock().unwrap();
                    let remaining = MAX_SHELL_STREAM_BYTES.saturating_sub(state.bytes.len());
                    let keep = count.min(remaining);
                    if keep > 0 {
                        state.bytes.extend_from_slice(&buffer[..keep]);
                    }
                    if count > remaining {
                        state.truncated = true;
                    }
                }
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        let (lock, cvar) = &*shared;
        lock.lock().unwrap().eof = true;
        cvar.notify_all();
    });
}

fn collect_stream(
    shared: &std::sync::Arc<(std::sync::Mutex<ShellStreamState>, std::sync::Condvar)>,
    deadline: std::time::Instant,
) -> (Vec<u8>, bool) {
    let (lock, cvar) = &**shared;
    let mut state = lock.lock().unwrap();
    while !state.eof {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        let (guard, result) = cvar.wait_timeout(state, remaining).unwrap();
        state = guard;
        if result.timed_out() {
            break;
        }
    }
    (std::mem::take(&mut state.bytes), state.truncated)
}

fn collect_shell_outputs(
    stdout_shared: &std::sync::Arc<(std::sync::Mutex<ShellStreamState>, std::sync::Condvar)>,
    stderr_shared: &std::sync::Arc<(std::sync::Mutex<ShellStreamState>, std::sync::Condvar)>,
    grace: std::time::Duration,
) -> (Vec<u8>, Vec<u8>, bool) {
    let deadline = std::time::Instant::now() + grace;
    let (stdout, out_truncated) = collect_stream(stdout_shared, deadline);
    let (stderr, err_truncated) = collect_stream(stderr_shared, deadline);
    (stdout, stderr, out_truncated || err_truncated)
}

fn terminate_shell_child(
    child: &mut std::process::Child,
    stdin: &mut Option<std::process::ChildStdin>,
) {
    drop(stdin.take());
    let pgid = i32::try_from(child.id()).ok();
    let deadline = std::time::Instant::now() + SHELL_CLEANUP_GRACE;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return,
            Ok(None) => {
                let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                if remaining.is_zero() {
                    break;
                }
                std::thread::sleep(SHELL_POLL_INTERVAL.min(remaining));
            }
            Err(_) => break,
        }
    }
    if let Some(pgid) = pgid {
        unsafe { libc::kill(-pgid, libc::SIGKILL); }
    }
    let _ = child.kill();
    let _ = child.wait();
}

fn shell_exit_code(status: std::process::ExitStatus) -> i32 {
    use std::os::unix::process::ExitStatusExt;
    status
        .code()
        .or_else(|| status.signal().map(|sig| 128 + sig))
        .unwrap_or(1)
}

fn abort_bounded_shell(
    child: &mut std::process::Child,
    stdin: &mut Option<std::process::ChildStdin>,
    stdout_shared: &std::sync::Arc<(std::sync::Mutex<ShellStreamState>, std::sync::Condvar)>,
    stderr_shared: &std::sync::Arc<(std::sync::Mutex<ShellStreamState>, std::sync::Condvar)>,
    timed_out: bool,
    cancelled: bool,
) -> ShellExecOutput {
    terminate_shell_child(child, stdin);
    let (stdout, stderr, truncated) = collect_shell_outputs(
        stdout_shared,
        stderr_shared,
        std::time::Duration::from_millis(50),
    );
    ShellExecOutput {
        exit_code: None,
        timed_out,
        cancelled,
        stdout,
        stderr,
        truncated,
    }
}

fn execute_bounded_shell(
    mut command: Command,
    timeout: std::time::Duration,
    cancel: &std::sync::atomic::AtomicBool,
) -> io::Result<ShellExecOutput> {
    use std::os::unix::process::CommandExt;
    use std::process::Stdio;
    use std::sync::atomic::Ordering;
    use std::time::Instant;

    if cancel.load(Ordering::Acquire) {
        return Ok(ShellExecOutput {
            exit_code: None,
            timed_out: false,
            cancelled: true,
            stdout: Vec::new(),
            stderr: Vec::new(),
            truncated: false,
        });
    }
    if timeout.is_zero() {
        return Ok(ShellExecOutput {
            exit_code: None,
            timed_out: true,
            cancelled: false,
            stdout: Vec::new(),
            stderr: Vec::new(),
            truncated: false,
        });
    }
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    let mut child = command.spawn()?;
    let mut stdin = child.stdin.take();
    let stdout_shared = ShellStreamState::shared();
    let stderr_shared = ShellStreamState::shared();
    spawn_bounded_stream_reader(child.stdout.take().expect("piped stdout"), stdout_shared.clone());
    spawn_bounded_stream_reader(child.stderr.take().expect("piped stderr"), stderr_shared.clone());
    let deadline = Instant::now().checked_add(timeout);
    loop {
        if cancel.load(Ordering::Acquire) {
            return Ok(abort_bounded_shell(
                &mut child,
                &mut stdin,
                &stdout_shared,
                &stderr_shared,
                false,
                true,
            ));
        }
        if let Some(status) = child.try_wait()? {
            drop(stdin.take());
            let (stdout, stderr, truncated) =
                collect_shell_outputs(&stdout_shared, &stderr_shared, SHELL_DRAIN_GRACE);
            return Ok(ShellExecOutput {
                exit_code: Some(shell_exit_code(status)),
                timed_out: false,
                cancelled: false,
                stdout,
                stderr,
                truncated,
            });
        }
        let remaining = deadline.map(|end| end.saturating_duration_since(Instant::now()));
        if remaining.is_some_and(|rem| rem.is_zero()) {
            return Ok(abort_bounded_shell(
                &mut child,
                &mut stdin,
                &stdout_shared,
                &stderr_shared,
                true,
                false,
            ));
        }
        std::thread::sleep(SHELL_POLL_INTERVAL.min(remaining.unwrap_or(SHELL_POLL_INTERVAL)));
    }
}

/// Run one bash command inside an active Docker session container (`docker-open`
/// or `docker-offline`), verifying disk budget and container inspection first.
pub fn run_shell_command(
    manifest: &Manifest,
    command: &str,
    timeout: std::time::Duration,
    cancel: &std::sync::atomic::AtomicBool,
) -> io::Result<ShellExecOutput> {
    validate_shell_request(manifest, command)?;
    check_disk_budget(manifest)?;
    inspect(manifest)?;
    inspect_network(manifest)?;
    let policy = manifest
        .policy
        .as_ref()
        .ok_or_else(|| error("Docker policy missing"))?;
    let container_id = manifest
        .container_id
        .as_deref()
        .ok_or_else(|| error("container identity unavailable"))?;
    let cmd = build_shell_exec_command(policy, container_id, command);
    execute_bounded_shell(cmd, timeout, cancel)
}

#[cfg(test)]
mod shell_runner_tests {
    use super::*;
    use std::ffi::OsStr;
    use std::sync::atomic::AtomicBool;
    use std::time::Duration;

    fn sample_manifest(profile: Profile) -> Manifest {
        let policy = Policy {
            image: format!("sha256:{}", "a".repeat(64)),
            docker_host: "unix:///nonexistent/doxa-test.sock".into(),
            memory_bytes: 512 * 1024 * 1024,
            cpus: 1.0,
            pids: 128,
            disk_soft_limit_bytes: Some(20 * 1024 * 1024 * 1024),
            disk_free_floor_bytes: Some(2 * 1024 * 1024 * 1024),
        };
        Manifest {
            version: 1,
            session_id: "shell-test".into(),
            profile,
            policy: (profile != Profile::Native).then_some(policy),
            policy_hash: "h".into(),
            creation_policy_hash: "h".into(),
            source: PathBuf::from("/nonexistent/source"),
            checkout: PathBuf::from("/nonexistent/checkout"),
            context_cwd: None,
            provider_rollout: None,
            checkout_device: 1,
            checkout_inode: 2,
            base_sha: "a".repeat(40),
            branch: "doxa/shell-test".into(),
            private_home: PathBuf::from("/nonexistent/home"),
            cache: PathBuf::from("/nonexistent/cache"),
            broker: PathBuf::from("/nonexistent/broker"),
            container_id: (profile != Profile::Native).then(|| "b".repeat(64)),
            nonce: "c".repeat(48),
            state: "ready".into(),
        }
    }

    #[test]
    fn run_shell_command_rejects_disallowed_profiles_and_invalid_commands_before_docker() {
        let cancel = AtomicBool::new(false);
        for profile in [Profile::Native, Profile::DockerHardened] {
            let err = run_shell_command(
                &sample_manifest(profile),
                "echo ok",
                Duration::from_secs(1),
                &cancel,
            )
            .unwrap_err();
            assert!(err.to_string().contains("docker-open or docker-offline"), "{err}");
        }
        for profile in [Profile::DockerOpen, Profile::DockerOffline] {
            let manifest = sample_manifest(profile);
            assert!(run_shell_command(&manifest, "", Duration::from_secs(1), &cancel)
                .unwrap_err()
                .to_string()
                .contains("empty"));
            assert!(run_shell_command(
                &manifest,
                &"x".repeat(MAX_SHELL_COMMAND_BYTES + 1),
                Duration::from_secs(1),
                &cancel
            )
            .unwrap_err()
            .to_string()
            .contains("32 KiB"));
            assert!(run_shell_command(&manifest, "echo\0hi", Duration::from_secs(1), &cancel)
                .unwrap_err()
                .to_string()
                .contains("NUL"));
        }

        let root = tempfile::tempdir().unwrap();
        let root_path = fs::canonicalize(root.path()).unwrap();
        fs::set_permissions(&root_path, fs::Permissions::from_mode(0o700)).unwrap();
        for name in ["checkout", "home", "cache", "broker"] {
            let dir = root_path.join(name);
            fs::create_dir(&dir).unwrap();
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        }
        fs::write(root_path.join("cache/big"), vec![b'x'; 8192]).unwrap();
        let mut budget_manifest = sample_manifest(Profile::DockerOffline);
        budget_manifest.checkout = root_path.join("checkout");
        budget_manifest.private_home = root_path.join("home");
        budget_manifest.cache = root_path.join("cache");
        budget_manifest.broker = root_path.join("broker");
        budget_manifest.policy.as_mut().unwrap().disk_soft_limit_bytes = Some(4096);
        let budget_err = run_shell_command(
            &budget_manifest,
            "echo ok",
            Duration::from_secs(1),
            &cancel,
        )
        .unwrap_err();
        assert!(budget_err.to_string().contains("soft ceiling"), "{budget_err}");
    }

    #[test]
    fn build_shell_exec_command_uses_python_supervisor_and_fixed_container_env() {
        let manifest = sample_manifest(Profile::DockerOffline);
        let policy = manifest.policy.as_ref().unwrap();
        let cmd = build_shell_exec_command(
            policy,
            manifest.container_id.as_deref().unwrap(),
            "printf '%s' \"$OPENAI_API_KEY\" && echo '; rm -rf /'",
        );
        assert_eq!(cmd.get_program(), OsStr::new("docker"));
        let args: Vec<_> = cmd.get_args().map(|a| a.to_str().unwrap()).collect();
        assert_eq!(
            args,
            [
                "--host",
                "unix:///nonexistent/doxa-test.sock",
                "exec",
                "-i",
                "--workdir",
                "/workspace",
                "--env",
                "HOME=/home/doxa",
                "--env",
                "TMPDIR=/work-cache/tmp",
                "--env",
                "PATH=/usr/local/bin:/usr/bin:/bin",
                "--env",
                "TERM=dumb",
                &"b".repeat(64),
                "/usr/bin/python3",
                "-c",
                CONTAINER_SHELL_SUPERVISOR,
                "printf '%s' \"$OPENAI_API_KEY\" && echo '; rm -rf /'",
            ]
        );
        let status = Command::new("/usr/bin/python3")
            .args([
                "-c",
                "import sys; compile(sys.argv[1], '<supervisor>', 'exec')",
                CONTAINER_SHELL_SUPERVISOR,
            ])
            .status()
            .unwrap();
        assert!(status.success());
    }

    #[test]
    fn bounded_shell_runner_caps_streams_and_handles_timeout_cancel_and_leaked_fds() {
        let cancel = AtomicBool::new(false);

        let mut cmd = Command::new("/bin/bash");
        cmd.args(["--noprofile", "--norc", "-c", "printf 'out'; printf 'err' >&2; exit 7"]);
        let res = execute_bounded_shell(cmd, Duration::from_secs(2), &cancel).unwrap();
        assert_eq!(res.exit_code, Some(7));
        assert!(!res.timed_out);
        assert!(!res.cancelled);
        assert!(!res.truncated);
        assert_eq!(res.stdout, b"out");
        assert_eq!(res.stderr, b"err");

        let mut exact_cmd = Command::new("/usr/bin/python3");
        exact_cmd.args([
            "-c",
            "import sys; sys.stdout.buffer.write(b'a' * (512 * 1024))",
        ]);
        let exact = execute_bounded_shell(exact_cmd, Duration::from_secs(2), &cancel).unwrap();
        assert_eq!(exact.stdout.len(), MAX_SHELL_STREAM_BYTES);
        assert!(!exact.truncated);

        let mut over_cmd = Command::new("/usr/bin/python3");
        over_cmd.args([
            "-c",
            "import sys; sys.stdout.buffer.write(b'a' * (512 * 1024 + 1)); sys.stderr.buffer.write(b'b' * (512 * 1024 + 9))",
        ]);
        let over = execute_bounded_shell(over_cmd, Duration::from_secs(2), &cancel).unwrap();
        assert_eq!(over.exit_code, Some(0));
        assert_eq!(over.stdout.len(), MAX_SHELL_STREAM_BYTES);
        assert_eq!(over.stderr.len(), MAX_SHELL_STREAM_BYTES);
        assert!(over.truncated);

        let mut timeout_cmd = Command::new("/bin/bash");
        timeout_cmd.args(["--noprofile", "--norc", "-c", "sleep 30 & wait"]);
        let started = std::time::Instant::now();
        let timed = execute_bounded_shell(timeout_cmd, Duration::from_millis(80), &cancel).unwrap();
        assert!(timed.timed_out);
        assert!(!timed.cancelled);
        assert_eq!(timed.exit_code, None);
        assert!(started.elapsed() < Duration::from_secs(2));

        let cancel_flag = std::sync::Arc::new(AtomicBool::new(false));
        let trigger = cancel_flag.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(60));
            trigger.store(true, std::sync::atomic::Ordering::Release);
        });
        let mut cancel_cmd = Command::new("/bin/bash");
        cancel_cmd.args(["--noprofile", "--norc", "-c", "sleep 30 & wait"]);
        let started = std::time::Instant::now();
        let cancelled = execute_bounded_shell(cancel_cmd, Duration::from_secs(5), &cancel_flag).unwrap();
        assert!(cancelled.cancelled);
        assert!(!cancelled.timed_out);
        assert_eq!(cancelled.exit_code, None);
        assert!(started.elapsed() < Duration::from_secs(2));

        let dir = tempfile::tempdir().unwrap();
        let leak_pid = dir.path().join("leak.pid");
        let mut leak_cmd = Command::new("/bin/bash");
        leak_cmd.args([
            "--noprofile",
            "--norc",
            "-c",
            &format!("printf 'done'; sleep 30 & printf '%s' \"$!\" > {}; exit 0", leak_pid.display()),
        ]);
        let started = std::time::Instant::now();
        let leaked = execute_bounded_shell(leak_cmd, Duration::from_secs(5), &cancel).unwrap();
        assert_eq!(leaked.exit_code, Some(0));
        assert_eq!(leaked.stdout, b"done");
        assert!(started.elapsed() < Duration::from_secs(2));
        if let Ok(raw) = std::fs::read_to_string(&leak_pid) {
            if let Ok(pid) = raw.trim().parse::<i32>() {
                unsafe { libc::kill(pid, libc::SIGKILL); }
            }
        }

        let sup_pid = dir.path().join("sup.pid");
        let sup_tmp = dir.path().join("sup.pid.tmp");
        let local_supervisor =
            CONTAINER_SHELL_SUPERVISOR.replace("\"/workspace\"", &format!("{:?}", dir.path()));
        let sup_cancel = std::sync::Arc::new(AtomicBool::new(false));
        let sup_trigger = sup_cancel.clone();
        let sup_wait = sup_pid.clone();
        let waiter = std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            while !sup_wait.exists() && std::time::Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            sup_trigger.store(true, std::sync::atomic::Ordering::Release);
        });
        let mut sup_cmd = Command::new("/usr/bin/python3");
        sup_cmd.args([
            "-c",
            &local_supervisor,
            &format!(
                "trap '' TERM; printf '%s' \"$$\" > {} && mv {} {}; sleep 30",
                sup_tmp.display(),
                sup_tmp.display(),
                sup_pid.display()
            ),
        ]);
        let started = std::time::Instant::now();
        let sup_res = execute_bounded_shell(sup_cmd, Duration::from_secs(5), &sup_cancel).unwrap();
        waiter.join().unwrap();
        assert!(sup_res.cancelled);
        assert_eq!(sup_res.exit_code, None);
        assert!(started.elapsed() < Duration::from_secs(2));
        let pid: i32 = std::fs::read_to_string(&sup_pid).unwrap().trim().parse().unwrap();
        assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
    }
}
