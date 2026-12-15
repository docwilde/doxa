//! Native host `ShellRunner` with clean environment and process-group termination.

use crate::{RawShellOutput, ShellRequest, ShellRunner};
use futures_util::future::BoxFuture;
use serde_json::{json, Value};
use std::io::Read;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::oneshot;

pub const DEFAULT_TIMEOUT_MS: u64 = 120_000;
pub const MAX_TIMEOUT_MS: u64 = 600_000;

const MAX_STREAM_BYTES: usize = 512 * 1024;
const TERM_GRACE_MS: u64 = 200;
const PIPE_DRAIN_GRACE_MS: u64 = 50;
const POLL_INTERVAL_MS: u64 = 10;

const ENV_ALLOWLIST: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TMPDIR",
    "TZ",
];

pub struct NativeShellRunner {
    cwd: PathBuf,
}

impl NativeShellRunner {
    pub fn new(cwd: impl Into<PathBuf>) -> Self {
        Self { cwd: cwd.into() }
    }

    pub fn cwd(&self) -> &PathBuf {
        &self.cwd
    }
}

#[derive(Default)]
struct PipeState {
    buf: Vec<u8>,
    truncated: bool,
}

fn spawn_pipe_reader(
    mut reader: impl Read + Send + 'static,
) -> (Arc<Mutex<PipeState>>, oneshot::Receiver<()>) {
    let state = Arc::new(Mutex::new(PipeState::default()));
    let state_ref = Arc::clone(&state);
    let (done_tx, done_rx) = oneshot::channel();
    std::thread::spawn(move || {
        let mut chunk = [0u8; 8192];
        loop {
            match reader.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    if let Ok(mut guard) = state_ref.lock() {
                        let remaining = MAX_STREAM_BYTES.saturating_sub(guard.buf.len());
                        let take = n.min(remaining);
                        guard.buf.extend_from_slice(&chunk[..take]);
                        if n > remaining {
                            guard.truncated = true;
                        }
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        let _ = done_tx.send(());
    });
    (state, done_rx)
}

/// Ensures the spawned session/process group is terminated and reaped if the
/// future is dropped before completion.
struct ProcessGuard {
    child: Option<Child>,
    pid: libc::pid_t,
}

impl ProcessGuard {
    fn new(child: Child) -> Result<Self, String> {
        let pid = libc::pid_t::try_from(child.id())
            .map_err(|_| "spawned child pid out of range".to_owned())?;
        Ok(Self {
            child: Some(child),
            pid,
        })
    }

    fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
        match self.child.as_mut() {
            Some(child) => child.try_wait(),
            None => Ok(None),
        }
    }

    fn disarm(&mut self) {
        self.child = None;
    }

    fn signal_group(&self, sig: libc::c_int) {
        if self.pid > 0 {
            // SAFETY: pid belongs to our live, unreaped child session leader.
            unsafe {
                libc::kill(-self.pid, sig);
            }
        }
    }

    fn terminate_blocking(&mut self) {
        let Some(mut child) = self.child.take() else {
            return;
        };
        if self.pid > 0 {
            unsafe {
                libc::kill(-self.pid, libc::SIGTERM);
            }
        }
        let deadline = Instant::now() + Duration::from_millis(TERM_GRACE_MS);
        loop {
            match child.try_wait() {
                Ok(Some(_)) => return,
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(POLL_INTERVAL_MS));
                }
                _ => break,
            }
        }
        if self.pid > 0 {
            unsafe {
                libc::kill(-self.pid, libc::SIGKILL);
            }
        }
        let _ = child.wait();
    }
}

impl Drop for ProcessGuard {
    fn drop(&mut self) {
        self.terminate_blocking();
    }
}

async fn terminate_process_group(guard: &mut ProcessGuard) {
    guard.signal_group(libc::SIGTERM);
    let deadline = tokio::time::Instant::now() + Duration::from_millis(TERM_GRACE_MS);
    loop {
        match guard.try_wait() {
            Ok(Some(_)) => {
                guard.disarm();
                return;
            }
            Ok(None) => {
                let now = tokio::time::Instant::now();
                if now >= deadline {
                    break;
                }
                let step = (deadline - now).min(Duration::from_millis(POLL_INTERVAL_MS));
                tokio::time::sleep(step).await;
            }
            Err(_) => break,
        }
    }
    guard.signal_group(libc::SIGKILL);
    if let Some(mut child) = guard.child.take() {
        let _ = tokio::task::spawn_blocking(move || {
            let _ = child.wait();
        })
        .await;
    }
}

fn build_bash_command(cwd: &std::path::Path, command: &str) -> Command {
    let mut cmd = Command::new("/bin/bash");
    cmd.args(["--noprofile", "--norc", "-c", command])
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env_clear();
    for key in ENV_ALLOWLIST {
        if let Some(val) = std::env::var_os(key) {
            cmd.env(key, val);
        }
    }
    cmd.env("TERM", "dumb");
    // SAFETY: `setsid` is async-signal-safe per POSIX and isolates the child in its own session/pgid.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    cmd
}

impl ShellRunner for NativeShellRunner {
    fn run<'a>(&'a self, request: &'a ShellRequest) -> BoxFuture<'a, Result<RawShellOutput, String>> {
        Box::pin(async move {
            if request.cancel.load(Ordering::Relaxed) {
                return Ok(RawShellOutput {
                    exit_code: None,
                    timed_out: false,
                    cancelled: true,
                    stdout: Vec::new(),
                    stderr: Vec::new(),
                    truncated: false,
                });
            }

            let timeout_ms = request
                .timeout_ms
                .unwrap_or(DEFAULT_TIMEOUT_MS)
                .clamp(1, MAX_TIMEOUT_MS);

            let mut child = build_bash_command(&self.cwd, &request.command)
                .spawn()
                .map_err(|e| format!("failed to spawn /bin/bash: {e}"))?;

            let stdout_pipe = child
                .stdout
                .take()
                .ok_or_else(|| "missing stdout pipe".to_owned())?;
            let stderr_pipe = child
                .stderr
                .take()
                .ok_or_else(|| "missing stderr pipe".to_owned())?;

            let (stdout_state, stdout_done) = spawn_pipe_reader(stdout_pipe);
            let (stderr_state, stderr_done) = spawn_pipe_reader(stderr_pipe);
            let mut guard = ProcessGuard::new(child)?;

            let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout_ms);
            let (exit_code, timed_out, cancelled) = loop {
                match guard.try_wait() {
                    Ok(Some(status)) => {
                        guard.disarm();
                        break (status.code(), false, false);
                    }
                    Ok(None) => {}
                    Err(e) => {
                        terminate_process_group(&mut guard).await;
                        return Err(format!("failed waiting for shell process: {e}"));
                    }
                }
                if request.cancel.load(Ordering::Relaxed) {
                    terminate_process_group(&mut guard).await;
                    break (None, false, true);
                }
                let now = tokio::time::Instant::now();
                if now >= deadline {
                    terminate_process_group(&mut guard).await;
                    break (None, true, false);
                }
                let step = (deadline - now).min(Duration::from_millis(POLL_INTERVAL_MS));
                tokio::time::sleep(step).await;
            };

            let _ = tokio::time::timeout(Duration::from_millis(PIPE_DRAIN_GRACE_MS), async {
                let _ = stdout_done.await;
                let _ = stderr_done.await;
            })
            .await;

            let (stdout, stdout_truncated) = stdout_state
                .lock()
                .map(|mut g| (std::mem::take(&mut g.buf), g.truncated))
                .unwrap_or_default();
            let (stderr, stderr_truncated) = stderr_state
                .lock()
                .map(|mut g| (std::mem::take(&mut g.buf), g.truncated))
                .unwrap_or_default();

            Ok(RawShellOutput {
                exit_code,
                timed_out,
                cancelled,
                stdout,
                stderr,
                truncated: stdout_truncated || stderr_truncated,
            })
        })
    }
}

pub fn bash_definition() -> Value {
    json!({"type":"function","function":{
        "name":"Bash",
        "description":"Execute a shell command in the session workspace using bash.",
        "parameters":{"type":"object","properties":{"command":{"type":"string"},"timeout_ms":{"type":"integer","minimum":100,"maximum":600000}},"required":["command"],"additionalProperties":false}
    }})
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    #[tokio::test]
    async fn strips_sensitive_env_vars_and_sets_term_dumb() {
        const CHILD: &str = "DOXA_SHELL_ENV_ISOLATION_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let dir = tempfile::tempdir().unwrap();
            let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
            cmd.args(["--exact", "shell::tests::strips_sensitive_env_vars_and_sets_term_dumb"])
                .env(CHILD, dir.path())
                .env("DEEPSEEK_API_KEY", "secret-deepseek-key")
                .env("ZAI_API_KEY", "secret-zai-key")
                .env("GH_TOKEN", "secret-gh-token")
                .env("AWS_SECRET_ACCESS_KEY", "secret-aws-key");
            assert!(cmd.status().unwrap().success());
            return;
        }
        let dir = PathBuf::from(std::env::var_os(CHILD).unwrap());
        let runner = NativeShellRunner::new(dir);
        let req = ShellRequest {
            command: "env; echo TERM=$TERM".into(),
            timeout_ms: Some(5_000),
            cancel: Arc::new(AtomicBool::new(false)),
        };
        let out = runner.run(&req).await.unwrap();
        assert_eq!(out.exit_code, Some(0));
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(!text.contains("DEEPSEEK_API_KEY"));
        assert!(!text.contains("secret-deepseek-key"));
        assert!(!text.contains("ZAI_API_KEY"));
        assert!(!text.contains("GH_TOKEN"));
        assert!(!text.contains("AWS_SECRET_ACCESS_KEY"));
        assert!(text.contains("TERM=dumb"));
    }

    fn is_process_running(pid: libc::pid_t) -> bool {
        if unsafe { libc::kill(pid, 0) } != 0 {
            return false;
        }
        #[cfg(target_os = "linux")]
        if let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) {
            if let Some(rparen) = stat.rfind(')') {
                if let Some(state) = stat[rparen + 1..].trim_start().chars().next() {
                    return state != 'Z' && state != 'X';
                }
            }
        }
        true
    }

    #[tokio::test]
    async fn timeout_kills_entire_process_group_including_children() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("child.pid");
        let runner = NativeShellRunner::new(dir.path());
        let command = format!(
            "sleep 30 & echo $! > {}; wait",
            pid_file.display()
        );
        let req = ShellRequest {
            command,
            timeout_ms: Some(150),
            cancel: Arc::new(AtomicBool::new(false)),
        };
        let start = Instant::now();
        let out = runner.run(&req).await.unwrap();
        assert!(out.timed_out);
        assert!(!out.cancelled);
        assert!(start.elapsed() < Duration::from_secs(2));
        if let Ok(pid_str) = std::fs::read_to_string(&pid_file) {
            if let Ok(child_pid) = pid_str.trim().parse::<libc::pid_t>() {
                tokio::time::sleep(Duration::from_millis(50)).await;
                assert!(
                    !is_process_running(child_pid),
                    "background child process {child_pid} survived timeout killpg"
                );
            }
        }
    }

    #[tokio::test]
    async fn cancel_flag_and_drop_guard_terminate_process_group() {
        let dir = tempfile::tempdir().unwrap();
        let runner = NativeShellRunner::new(dir.path());
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_trigger = Arc::clone(&cancel);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(80)).await;
            cancel_trigger.store(true, Ordering::Relaxed);
        });
        let req = ShellRequest {
            command: "sleep 30".into(),
            timeout_ms: Some(10_000),
            cancel,
        };
        let out = runner.run(&req).await.unwrap();
        assert!(out.cancelled);
        assert!(!out.timed_out);

        let pid_file = dir.path().join("drop_child.pid");
        let drop_req = ShellRequest {
            command: format!("echo $$ > {}; trap '' TERM; sleep 30", pid_file.display()),
            timeout_ms: Some(10_000),
            cancel: Arc::new(AtomicBool::new(false)),
        };
        let fut = runner.run(&drop_req);
        let timed = tokio::time::timeout(Duration::from_millis(120), fut).await;
        assert!(timed.is_err());
        if let Ok(pid_str) = std::fs::read_to_string(&pid_file) {
            if let Ok(pid) = pid_str.trim().parse::<libc::pid_t>() {
                tokio::time::sleep(Duration::from_millis(50)).await;
                assert!(
                    !is_process_running(pid),
                    "process {pid} survived future drop guard"
                );
            }
        }
    }

    #[tokio::test]
    async fn backgrounded_grandchild_holding_stdout_pipe_does_not_hang_on_normal_exit() {
        let dir = tempfile::tempdir().unwrap();
        let runner = NativeShellRunner::new(dir.path());
        let pid_file = dir.path().join("bg.pid");
        let req = ShellRequest {
            command: format!("(sleep 5) & echo $! > {}; echo done", pid_file.display()),
            timeout_ms: Some(10_000),
            cancel: Arc::new(AtomicBool::new(false)),
        };
        let start = Instant::now();
        let out = runner.run(&req).await.unwrap();
        let elapsed = start.elapsed();
        assert_eq!(out.exit_code, Some(0));
        assert!(!out.timed_out);
        assert!(elapsed < Duration::from_secs(1), "hung for {elapsed:?}");
        assert_eq!(String::from_utf8_lossy(&out.stdout), "done\n");
        if let Ok(pid_str) = std::fs::read_to_string(&pid_file) {
            if let Ok(pid) = pid_str.trim().parse::<libc::pid_t>() {
                unsafe {
                    libc::kill(pid, libc::SIGKILL);
                }
            }
        }
    }

    #[tokio::test]
    async fn caps_large_streams_at_512_kib_and_drains_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let runner = NativeShellRunner::new(dir.path());
        let req = ShellRequest {
            command: "head -c 700000 /dev/zero | tr '\\0' 'a'".into(),
            timeout_ms: Some(10_000),
            cancel: Arc::new(AtomicBool::new(false)),
        };
        let out = runner.run(&req).await.unwrap();
        assert_eq!(out.exit_code, Some(0));
        assert_eq!(out.stdout.len(), MAX_STREAM_BYTES);
        assert!(out.truncated);
    }
}
