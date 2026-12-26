//! The host's Claude login for a session that has a private home of its own.
//!
//! Such a session gets the access token alone. A refresh token works once: a
//! copy that renewed itself would sign out the host and every other session.
//! The host renews, and a running Claude reads the replaced file by itself.
use crate::isolation;
use doxa_isolation::PrivateDirectory;
use serde_json::{json, Map, Value};
use std::{
    fs::OpenOptions,
    io::{self, Write},
    os::unix::{fs::OpenOptionsExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{mpsc::{self, RecvTimeoutError}, Arc, Mutex, Weak},
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const FILE: &str = ".credentials.json";
/// Enough to use the account and to show its plan. No refresh token, no ids.
const SHARED: [&str; 5] = ["accessToken", "expiresAt", "scopes", "subscriptionType", "rateLimitTier"];
const POLL: Duration = Duration::from_secs(2);
/// Claude Code renews shortly before the end. Asking earlier changes nothing.
const RENEW_BEFORE_MS: u64 = 4 * 60 * 1000;
const RETRY: Duration = Duration::from_secs(30);
const RENEW_LIMIT: Duration = Duration::from_secs(20);

/// Keeps the copy of one private profile current until the last holder drops it.
pub struct SignIn {
    stop: Option<mpsc::Sender<()>>,
    worker: Option<JoinHandle<()>>,
    target: PathBuf,
}

/// Shares the host's login with this process's session. `None` where it already
/// uses the host's profile, brings an API key, or belongs to the ROOT profile,
/// whose policy admits an API key only.
pub fn share(executable: &Path) -> io::Result<Option<Arc<SignIn>>> {
    // Several hosts of one daemon (Router workers, discovery) use one profile.
    static CURRENT: Mutex<Weak<SignIn>> = Mutex::new(Weak::new());
    let host = doxa_isolation::home()?.join("claude-cli");
    let target = isolation::config_dir();
    if host == target || std::env::var_os("ANTHROPIC_API_KEY").is_some_and(|key| !key.is_empty())
        || doxa_isolation::session_manifest()?
            .is_some_and(|session| session.profile == doxa_isolation::Profile::DockerHardened) {
        return Ok(None);
    }
    let mut current = CURRENT.lock().unwrap();
    if let Some(shared) = current.upgrade().filter(|shared| shared.target == target) {
        return Ok(Some(shared));
    }
    let shared = Arc::new(SignIn::start(host, target, executable.to_owned(), POLL)?);
    *current = Arc::downgrade(&shared);
    Ok(Some(shared))
}

impl SignIn {
    fn start(host: PathBuf, target: PathBuf, executable: PathBuf, poll: Duration) -> io::Result<Self> {
        let mut copy = Copy { host, target: target.clone(), executable, shared: None, renewed: None };
        copy.update()?;
        let (stop, stopped) = mpsc::channel();
        let worker = thread::Builder::new().name("claude-sign-in".into()).spawn(move || {
            // A failed round is repeated: the file is replaced, never edited.
            while matches!(stopped.recv_timeout(poll), Err(RecvTimeoutError::Timeout)) {
                let _ = copy.update();
            }
        })?;
        Ok(Self { stop: Some(stop), worker: Some(worker), target })
    }
}
impl Drop for SignIn {
    fn drop(&mut self) {
        drop(self.stop.take());
        if let Some(worker) = self.worker.take() { let _ = worker.join(); }
        let _ = PrivateDirectory::open(&self.target).and_then(|profile| profile.remove(FILE));
    }
}

struct Copy {
    host: PathBuf,
    target: PathBuf,
    executable: PathBuf,
    /// The login the copy was made from, and what was written.
    shared: Option<Value>,
    renewed: Option<Instant>,
}
impl Copy {
    fn update(&mut self) -> io::Result<()> {
        let mut login = read(&self.host)?;
        if login.as_ref().is_some_and(ends_soon) && self.renewed.is_none_or(|last| last.elapsed() >= RETRY) {
            self.renewed = Some(Instant::now());
            // Without a renewal the old token may still serve, or `doxa auth
            // login claude` replaces it. Either way the next round sees it.
            let _ = renew(&self.host, &self.executable);
            login = read(&self.host)?;
        }
        let wanted = login.as_ref().map(shareable);
        if wanted == self.shared && (wanted.is_none() || self.target.join(FILE).exists()) { return Ok(()); }
        let profile = PrivateDirectory::open(&self.target)?;
        match &wanted {
            Some(login) => profile.write(FILE, &serde_json::to_vec(&json!({"claudeAiOauth":login}))?)?,
            None => profile.remove(FILE)?,
        }
        self.shared = wanted;
        Ok(())
    }
}

fn read(host: &Path) -> io::Result<Option<Value>> {
    let raw = match isolation::private_bytes(&host.join(FILE), 64 * 1024) {
        Ok(raw) => raw,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut value: Value = serde_json::from_slice(&raw)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "unreadable Claude login"))?;
    let login = value["claudeAiOauth"].take();
    Ok(login["accessToken"].as_str().is_some_and(|token| !token.is_empty()).then_some(login))
}
fn shareable(login: &Value) -> Value {
    Value::Object(SHARED.iter().filter_map(|key| Some(((*key).to_owned(), login.get(*key)?.clone())))
        .collect::<Map<_, _>>())
}
fn ends_soon(login: &Value) -> bool {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |now| now.as_millis() as u64);
    login["refreshToken"].as_str().is_some_and(|token| !token.is_empty())
        && login["expiresAt"].as_u64().is_some_and(|end| end <= now + RENEW_BEFORE_MS)
}

/// Lets the host's Claude Code renew its own login. Its start handshake does
/// that without a model request; `claude auth status` does not.
fn renew(host: &Path, executable: &Path) -> io::Result<()> {
    let lock = OpenOptions::new().read(true).write(true).create(true).truncate(false).mode(0o600)
        .custom_flags(libc::O_NOFOLLOW).open(host.join(".doxa-sign-in.lock"))?;
    // Another daemon may be renewing. Its result serves this session as well.
    doxa_state::lock_exclusive_with_timeout(&lock, RENEW_LIMIT)?;
    let Some(before) = read(host)?.filter(ends_soon) else { return Ok(()); };
    let mut child = Command::new(executable)
        .args(["--print", "--verbose", "--input-format", "stream-json", "--output-format", "stream-json",
            "--strict-mcp-config", "--mcp-config", "{\"mcpServers\":{}}", "--setting-sources", "",
            "--no-session-persistence"])
        .current_dir(host)
        .env("CLAUDE_CONFIG_DIR", host)
        .env("LORE_SKIP", "1")
        .env_remove("CLAUDE_CODE_OAUTH_TOKEN")
        .env_remove("ANTHROPIC_AUTH_TOKEN")
        .process_group(0)
        .stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null())
        .spawn()?;
    let mut stdin = child.stdin.take();
    let asked = stdin.as_mut().map_or(Ok(()), |stdin| stdin.write_all(
        b"{\"type\":\"control_request\",\"request_id\":\"1\",\"request\":{\"subtype\":\"initialize\",\"hooks\":{}}}\n"));
    let deadline = Instant::now() + RENEW_LIMIT;
    let mut renewed = false;
    while asked.is_ok() && !renewed && Instant::now() < deadline && matches!(child.try_wait(), Ok(None)) {
        thread::sleep(Duration::from_millis(50));
        renewed = read(host).is_ok_and(|now| now.is_some_and(|now| now["accessToken"] != before["accessToken"]));
    }
    // The new login is on disk before anything is stopped. SAFETY: own group.
    unsafe { libc::kill(-(child.id() as i32), if renewed { libc::SIGTERM } else { libc::SIGKILL }); }
    drop(stdin);
    let _ = child.wait();
    if renewed { Ok(()) } else { Err(io::Error::new(io::ErrorKind::TimedOut, "Claude did not renew its login")) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::{symlink, MetadataExt, PermissionsExt}};

    fn now_ms() -> u64 { SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as u64 }
    fn sign_in(host: &Path, access: &str, minutes: i64) {
        let end = now_ms() as i64 + minutes * 60_000;
        let login = json!({"claudeAiOauth":{"accessToken":access,"refreshToken":"renewal","expiresAt":end,
            "refreshTokenExpiresAt":end + 1,"scopes":["user:inference"],"subscriptionType":"max","accountUuid":"id"}});
        let temporary = host.join("new");
        fs::write(&temporary, login.to_string()).unwrap();
        fs::set_permissions(&temporary, fs::Permissions::from_mode(0o600)).unwrap();
        fs::rename(temporary, host.join(FILE)).unwrap();
    }
    /// Stands for Claude Code: renews when asked to initialize, and counts it.
    fn claude(root: &Path, renews: bool) -> PathBuf {
        let path = root.join("claude");
        let end = now_ms() + 8 * 3_600_000;
        let act = if renews { format!(
            "printf '{{\"claudeAiOauth\":{{\"accessToken\":\"renewed\",\"refreshToken\":\"next\",\"expiresAt\":{end}}}}}' > new\nchmod 600 new\nmv new {FILE}\n") }
            else { String::new() };
        fs::write(&path, format!("#!/bin/sh\ncd \"$CLAUDE_CONFIG_DIR\"\nread line\necho \"$line\" >> asked\n{act}sleep 5\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        path
    }
    fn homes() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let root = tempfile::tempdir().unwrap();
        let (host, target) = (root.path().join("host"), root.path().join("session"));
        for home in [&host, &target] {
            fs::create_dir(home).unwrap();
            fs::set_permissions(home, fs::Permissions::from_mode(0o700)).unwrap();
        }
        (root, host, target)
    }
    fn access(target: &Path) -> Option<String> {
        let value: Value = serde_json::from_slice(&fs::read(target.join(FILE)).ok()?).unwrap();
        value["claudeAiOauth"]["accessToken"].as_str().map(str::to_owned)
    }
    fn until(mut done: impl FnMut() -> bool) {
        let end = Instant::now() + Duration::from_secs(10);
        while !done() { assert!(Instant::now() < end, "timed out"); thread::sleep(Duration::from_millis(10)); }
    }
    const FAST: Duration = Duration::from_millis(20);

    #[test]
    fn a_session_gets_the_access_token_without_the_renewal_and_loses_it_at_the_end() {
        let (root, host, target) = homes();
        sign_in(&host, "current", 60);
        let shared = SignIn::start(host.clone(), target.clone(), claude(root.path(), true), FAST).unwrap();
        let text = fs::read_to_string(target.join(FILE)).unwrap();
        assert_eq!(access(&target).as_deref(), Some("current"));
        assert!(!text.contains("renewal") && !text.contains("refresh") && !text.contains("accountUuid"), "{text}");
        assert_eq!(fs::metadata(target.join(FILE)).unwrap().mode() & 0o777, 0o600);
        assert!(!host.join("asked").exists());
        drop(shared);
        assert!(!target.join(FILE).exists());
        assert!(host.join(FILE).exists());
    }
    #[test]
    fn an_ending_login_is_renewed_on_the_host_and_handed_on() {
        let (root, host, target) = homes();
        sign_in(&host, "old", -600);
        let _shared = SignIn::start(host.clone(), target.clone(), claude(root.path(), true), FAST).unwrap();
        assert_eq!(access(&target).as_deref(), Some("renewed"));
        assert!(!fs::read_to_string(target.join(FILE)).unwrap().contains("next"));
        // One request, however many sessions wait for it.
        let _other = SignIn::start(host.clone(), target.clone(), claude(root.path(), true), FAST).unwrap();
        assert_eq!(fs::read_to_string(host.join("asked")).unwrap().lines().count(), 1);
    }
    #[test]
    fn a_login_or_logout_on_the_host_reaches_a_running_session() {
        let (root, host, target) = homes();
        let _shared = SignIn::start(host.clone(), target.clone(), claude(root.path(), false), FAST).unwrap();
        assert_eq!(access(&target), None);
        sign_in(&host, "after login", 60);
        until(|| access(&target).as_deref() == Some("after login"));
        fs::remove_file(host.join(FILE)).unwrap();
        until(|| !target.join(FILE).exists());
    }
    #[test]
    fn a_login_that_cannot_be_renewed_is_not_asked_for_again_at_once() {
        let (root, host, target) = homes();
        sign_in(&host, "old", 2);
        let executable = root.path().join("claude");
        fs::write(&executable, "#!/bin/sh\necho x >> \"$CLAUDE_CONFIG_DIR/asked\"\nexit 1\n").unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
        let _shared = SignIn::start(host.clone(), target.clone(), executable, FAST).unwrap();
        thread::sleep(FAST * 10);
        assert_eq!(access(&target).as_deref(), Some("old"));
        assert_eq!(fs::read_to_string(host.join("asked")).unwrap().lines().count(), 1);
    }
    #[test]
    fn a_profile_swapped_for_a_link_receives_nothing() {
        let (root, host, target) = homes();
        sign_in(&host, "current", 60);
        let elsewhere = root.path().join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        fs::remove_dir(&target).unwrap();
        symlink(&elsewhere, &target).unwrap();
        assert!(SignIn::start(host.clone(), target.clone(), claude(root.path(), false), FAST).is_err());
        assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0);
        // A link in place of the file is replaced, not followed.
        fs::remove_file(&target).unwrap();
        fs::create_dir(&target).unwrap();
        fs::write(elsewhere.join("kept"), "kept").unwrap();
        symlink(elsewhere.join("kept"), target.join(FILE)).unwrap();
        let _shared = SignIn::start(host, target.clone(), claude(root.path(), false), FAST).unwrap();
        assert_eq!(fs::read_to_string(elsewhere.join("kept")).unwrap(), "kept");
        assert_eq!(access(&target).as_deref(), Some("current"));
    }
}
