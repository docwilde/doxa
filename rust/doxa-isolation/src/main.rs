//! Minimal image-owned worker. No Docker control or DOXA state APIs.
use std::{
    io::{self, Read, Write},
    os::{fd::AsRawFd, unix::{net::UnixStream, process::{CommandExt, ExitStatusExt}}},
    path::Path,
    process::{Child, Command, ExitStatus, Stdio},
    sync::{Arc, atomic::{AtomicBool, Ordering}},
    time::{Duration, Instant},
};

const MAX_SHELL_COMMAND_BYTES: usize = 32 * 1024;
const SHELL_POLL_INTERVAL: Duration = Duration::from_millis(10);
const SHELL_TERM_GRACE: Duration = Duration::from_millis(200);

fn validate_shell_args(args: &[String]) -> io::Result<&str> {
    if args.len() != 2 || args[0] != "shell" {
        return Err(io::Error::other("usage: doxa-isolation-worker shell COMMAND"));
    }
    let command = args[1].as_str();
    if command.is_empty() || command.len() > MAX_SHELL_COMMAND_BYTES || command.contains('\0') {
        return Err(io::Error::other("invalid worker shell command"));
    }
    Ok(command)
}

fn build_shell_command(command: &str, workdir: &Path) -> Command {
    let mut cmd = Command::new("/bin/bash");
    cmd.args(["--noprofile", "--norc", "-c", command])
        .env_clear()
        .env("HOME", "/home/doxa")
        .env("TMPDIR", "/work-cache/tmp")
        .env("PATH", "/usr/local/bin:/usr/bin:/bin")
        .env("TERM", "dumb")
        .current_dir(workdir)
        .stdin(Stdio::null())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    cmd
}

fn shell_exit_code(status: ExitStatus) -> i32 {
    status
        .code()
        .unwrap_or_else(|| status.signal().map_or(1, |sig| 128 + sig))
}

fn spawn_stdin_eof_watcher<R: Read + Send + 'static>(mut reader: R) -> Arc<AtomicBool> {
    let eof = Arc::new(AtomicBool::new(false));
    let flag = eof.clone();
    std::thread::spawn(move || {
        let mut buf = [0u8; 256];
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(_) => continue,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        flag.store(true, Ordering::Release);
    });
    eof
}

fn wait_shell_child(mut child: Child, stdin_eof: &AtomicBool) -> io::Result<i32> {
    let pgid = i32::try_from(child.id())
        .map_err(|_| io::Error::other("invalid shell process group"))?;
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(shell_exit_code(status));
        }
        if stdin_eof.load(Ordering::Acquire) {
            unsafe { libc::kill(-pgid, libc::SIGTERM); }
            let kill_at = Instant::now() + SHELL_TERM_GRACE;
            loop {
                if let Some(status) = child.try_wait()? {
                    return Ok(shell_exit_code(status));
                }
                let remaining = kill_at.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    break;
                }
                std::thread::sleep(SHELL_POLL_INTERVAL.min(remaining));
            }
            unsafe { libc::kill(-pgid, libc::SIGKILL); }
            return Ok(shell_exit_code(child.wait()?));
        }
        std::thread::sleep(SHELL_POLL_INTERVAL);
    }
}

fn run_shell(command: &str) -> io::Result<i32> {
    let child = build_shell_command(command, Path::new("/workspace")).spawn()?;
    let stdin_eof = spawn_stdin_eof_watcher(io::stdin());
    wait_shell_child(child, &stdin_eof)
}

fn run() -> io::Result<i32> {
    run_with_args(std::env::args().skip(1).collect())
}

fn run_with_args(mut args: Vec<String>) -> io::Result<i32> {
    let hardened_workspace=args.first().is_some_and(|arg|arg=="workspace-hardened");
    if args.first().is_some_and(|arg| arg == "filter-probe") && args.len() == 1 {
        println!("{}", doxa_isolation::worker_security::verify()?);
        return Ok(0);
    }
    if args.first().is_some_and(|arg| matches!(arg.as_str(), "hold-hardened" | "exec-hardened" | "workspace-hardened" | "probe-hardened" | "egress-proxy-hardened")) {
        doxa_isolation::worker_security::install()?;
        args[0] = args[0].trim_end_matches("-hardened").to_owned();
    }
    match args.first().map(String::as_str) {
        Some("--version") if args.len()==1=>{println!("doxa-isolation-worker {}",env!("CARGO_PKG_VERSION"));Ok(0)},
        Some("--self-test") if args.len()==1=>{
            let value=doxa_isolation::Profile::parse("docker-offline")?;
            if value.key()!="docker-offline"{return Err(io::Error::other("profile self-test failed"));}
            println!("doxa-isolation-worker self-test ok");Ok(0)
        },
        Some("hold") if args.len() == 1 => loop { std::thread::park(); },
        Some("workspace") if args.len() >= 2 => {
            // The root broker has already validated the Git argv and cwd.
            // Never accept a program, shell, or executable path from a caller.
            let mut command=Command::new("/usr/bin/git");
            if hardened_workspace {
                let directory=std::env::var("GIT_DIR").map_err(|_|io::Error::other("ROOT Git view missing"))?;
                let generation=directory.strip_prefix("/run/doxa/session/git-safe/").filter(|s|
                    s.len()==32&&s.bytes().all(|b|b.is_ascii_digit()||(b'a'..=b'f').contains(&b)))
                    .ok_or_else(||io::Error::other("ROOT Git view escaped fixed readonly metadata scope"))?;
                command.env_clear().env("PATH","/usr/bin:/bin").env("HOME","/home/doxa")
                    .env("GIT_DIR",format!("/run/doxa/session/git-safe/{generation}")).env("GIT_WORK_TREE","/workspace");
                for(key,value) in [("GIT_CONFIG_NOSYSTEM","1"),("GIT_CONFIG_SYSTEM","/dev/null"),("GIT_CONFIG_GLOBAL","/dev/null"),
                    ("GIT_ATTR_NOSYSTEM","1"),("GIT_NO_REPLACE_OBJECTS","1"),("GIT_OPTIONAL_LOCKS","0"),("GIT_CONFIG_COUNT","0"),
                    ("GIT_CONFIG_PARAMETERS",""),("GIT_TERMINAL_PROMPT","0"),("GIT_ASKPASS","/bin/false"),("GIT_ALLOW_PROTOCOL","")] {
                    command.env(key,value);
                }
            }
            let status = command.args(&args[1..]).status()?;
            if status.success() { Ok(0) } else { Err(io::Error::other("worker Git command failed")) }
        },
        Some("egress-proxy") if args.len() == 2 => {
            if matches!(args[1].as_str(), "claude" | "codex") {
                doxa_isolation::egress::serve_family_loopback_adapter(&args[1])?;
                return Ok(0);
            }
            let port = args[1].parse().map_err(|_| io::Error::other("invalid fixture proxy port"))?;
            doxa_isolation::egress::serve_loopback_adapter(port)?;
            Ok(0)
        },
        Some("probe") if args.len() == 4 => {
            let memory = args[1].parse().map_err(|_| io::Error::other("invalid expected memory ceiling"))?;
            let cpus = args[2].parse().map_err(|_| io::Error::other("invalid expected CPU ceiling"))?;
            let pids = args[3].parse().map_err(|_| io::Error::other("invalid expected PID ceiling"))?;
            doxa_isolation::cgroup::verify_limits(memory, cpus, pids)?;
            for directory in ["/workspace", "/home/doxa", "/work-cache"] {
                let path = std::path::Path::new(directory).join(format!(".doxa-write-probe-{}", std::process::id()));
                let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(&path)?;
                file.write_all(b"rootless write mapping")?; file.sync_all()?; std::fs::remove_file(path)?;
            }
            if !std::fs::metadata("/run/doxa/session")?.is_dir(){return Err(io::Error::other("session broker mount missing"));}
            if std::fs::OpenOptions::new().write(true).create_new(true).open("/run/doxa/session/.worker-write-probe").is_ok(){
                let _=std::fs::remove_file("/run/doxa/session/.worker-write-probe");
                return Err(io::Error::other("session broker directory must be read-only to worker"));
            }
            for path in ["/var/run/docker.sock", "/run/docker.sock", "/home/docwilde", "/root/.ssh", "/root/.doxa"] {
                if std::path::Path::new(path).exists() { return Err(io::Error::other("worker exposes a forbidden host path")); }
            }
            Ok(0)
        },
        Some("exec" | "exec-offline") if args.len() >= 2 => {
            // A helper lives for exactly one provider transport. Losing the
            // host stdio channel kills the provider process group, so resume
            // never adopts an orphan CLI writer after a supervisor crash.
            if !matches!(args[1].as_str(), "/usr/local/bin/claude" | "/usr/local/bin/codex") { return Err(io::Error::other("unsupported worker provider")); }
            let (mut owner, peer) = if args[1] == "/usr/local/bin/codex" {
                let (parent, child) = UnixStream::pair()?; (Some(parent), Some(child))
            } else { (None, None) };
            let fd = peer.as_ref().map(AsRawFd::as_raw_fd);
            let mut command = Command::new(&args[1]);
            if args[0] == "exec-offline" {
                let family = if args[1] == "/usr/local/bin/claude" { "claude" } else { "codex" };
                let proxy = doxa_isolation::egress::provider_adapter(family)?;
                for key in ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "http_proxy", "https_proxy", "all_proxy"] {
                    command.env(key, &proxy);
                }
                command.env("NO_PROXY", "").env("no_proxy", "");
                // Keep DNS at the host gateway; no optional account connectors,
                // telemetry, updates, browser bridges or artifact fetches.
                command.env("CLAUDE_CODE_PROXY_RESOLVES_HOSTS", "1")
                    .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
                    .env("ENABLE_CLAUDEAI_MCP_SERVERS", "false")
                    .env("CLAUDE_CODE_DISABLE_ARTIFACT", "1")
                    .env("DISABLE_AUTOUPDATER", "1");
            }
            command.args(&args[2..]).process_group(0).stdin(Stdio::piped()).stdout(Stdio::inherit()).stderr(Stdio::inherit());
            if let Some(fd) = fd {
                command.env("DOXA_CODEX_OWNER_FD", fd.to_string());
                unsafe { command.pre_exec(move || { if libc::fcntl(fd,libc::F_SETFD,0) < 0 { return Err(io::Error::last_os_error()); } Ok(()) }); }
            }
            let mut child = command.spawn()?; drop(peer);
            if let Some(owner) = owner.as_mut() {
                owner.set_read_timeout(Some(Duration::from_secs(30)))?;
                let mut ready = [0;23]; owner.read_exact(&mut ready)?;
                if &ready != b"DOXA_PROVIDER_OWNER_V1\n" { return Err(io::Error::other("invalid protected provider owner")); }
                owner.write_all(b"G")?;
            }
            let pid = child.id() as i32; let mut input = child.stdin.take().unwrap();
            let ended = Arc::new(AtomicBool::new(false)); let eof = ended.clone();
            std::thread::spawn(move || {
                let _ = io::copy(&mut io::stdin().lock(), &mut input);
                drop(input); eof.store(true, Ordering::Release);
            });
            loop {
                if let Some(status) = child.try_wait()? { if status.success() { return Ok(0); } else { return Err(io::Error::other("worker provider exited unsuccessfully")); } }
                if ended.load(Ordering::Acquire) {
                    drop(owner);
                    unsafe { libc::kill(-pid, libc::SIGKILL); }
                    let _ = child.wait(); return Ok(0);
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        },
        Some("shell") => run_shell(validate_shell_args(&args)?),
        Some("hook") if args.len() == 3 => {
            if args[1] != "/run/doxa/session/hook.sock" || args[2].len() != 48 || !args[2].bytes().all(|b| b.is_ascii_hexdigit()) { return Err(io::Error::other("invalid session hook capability")); }
            let mut input = Vec::new(); io::stdin().take(65537).read_to_end(&mut input)?;
            if input.len() > 65536 { return Err(io::Error::other("hook input limit exceeded")); }
            let event: serde_json::Value = serde_json::from_slice(&input)?;
            let mut stream = UnixStream::connect(&args[1])?;
            stream.set_read_timeout(Some(Duration::from_secs(215)))?; stream.set_write_timeout(Some(Duration::from_secs(5)))?;
            let bytes = serde_json::to_vec(&serde_json::json!({"version":1,"capability":args[2],"event":event}))?;
            stream.write_all(&(bytes.len() as u32).to_be_bytes())?; stream.write_all(&bytes)?;
            let mut size = [0; 4]; stream.read_exact(&mut size)?;
            let size = u32::from_be_bytes(size) as usize;
            if size > 65536 { return Err(io::Error::other("hook response limit exceeded")); }
            let mut bytes = vec![0;size]; stream.read_exact(&mut bytes)?;
            let result: serde_json::Value = serde_json::from_slice(&bytes)?; println!("{result}"); Ok(0)
        },
        _ => Err(io::Error::other("usage: doxa-isolation-worker hold|probe MEMORY_BYTES CPUS PIDS|exec PROVIDER [ARGS]|shell COMMAND|hook SOCKET CAPABILITY|egress-proxy PORT")),
    }
}
fn main() {
    match run() {
        Ok(0) => {},
        Ok(code) => std::process::exit(code),
        Err(error) => {
            eprintln!("doxa isolation worker: {error}");
            // Hook errors produce an explicit block even if the provider ignores
            // nonzero command status.
            if std::env::args().nth(1).as_deref() == Some("hook") {
                println!("{}", serde_json::json!({"continue":false,"suppressOutput":true,"stopReason":"DOXA host hook broker unavailable; compaction blocked"}));
            } else { std::process::exit(1); }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    #[test]
    fn shell_args_reject_missing_extra_hardened_empty_nul_and_oversized() {
        assert!(validate_shell_args(&["shell".into()]).is_err());
        assert!(validate_shell_args(&["shell".into(), "echo".into(), "extra".into()]).is_err());
        assert!(validate_shell_args(&["shell".into(), String::new()]).is_err());
        assert!(validate_shell_args(&["shell".into(), "echo\0hi".into()]).is_err());
        assert!(validate_shell_args(&["shell".into(), "a".repeat(MAX_SHELL_COMMAND_BYTES + 1)]).is_err());
        assert_eq!(validate_shell_args(&["shell".into(), "a".repeat(MAX_SHELL_COMMAND_BYTES)]).unwrap().len(), MAX_SHELL_COMMAND_BYTES);
        assert_eq!(validate_shell_args(&["shell".into(), "echo 'hi'".into()]).unwrap(), "echo 'hi'");
        assert!(run_with_args(vec!["shell-hardened".into(), "echo hi".into()]).is_err());
        assert!(run_with_args(vec!["exec".into(), "/bin/bash".into()]).is_err());
        assert!(run_with_args(vec!["exec-offline".into(), "/bin/bash".into()]).is_err());
    }

    #[test]
    fn shell_command_construction_sets_minimal_env_cwd_and_noprofile_bash() {
        let command = build_shell_command("printf '%s' \"$HOME\"", Path::new("/workspace"));
        assert_eq!(command.get_program(), OsStr::new("/bin/bash"));
        let args: Vec<_> = command.get_args().map(|a| a.to_str().unwrap()).collect();
        assert_eq!(args, ["--noprofile", "--norc", "-c", "printf '%s' \"$HOME\""]);
        assert_eq!(command.get_current_dir(), Some(Path::new("/workspace")));
        let envs: Vec<_> = command
            .get_envs()
            .map(|(k, v)| (k.to_str().unwrap(), v.map(|val| val.to_str().unwrap())))
            .collect();
        assert_eq!(
            envs,
            [
                ("HOME", Some("/home/doxa")),
                ("PATH", Some("/usr/local/bin:/usr/bin:/bin")),
                ("TERM", Some("dumb")),
                ("TMPDIR", Some("/work-cache/tmp")),
            ]
        );
    }

    #[test]
    fn shell_runner_propagates_exit_code_and_does_not_hang_on_leaked_grandchild() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("bg.pid");
        let (writer, reader) = UnixStream::pair().unwrap();
        let stdin_eof = spawn_stdin_eof_watcher(reader);
        let started = Instant::now();
        let cmd = format!("sleep 30 & printf '%s' \"$!\" > {}; exit 42", pid_file.display());
        let child = build_shell_command(&cmd, dir.path()).spawn().unwrap();
        let code = wait_shell_child(child, &stdin_eof).unwrap();
        assert_eq!(code, 42);
        assert!(started.elapsed() < Duration::from_secs(2));
        if let Ok(raw) = std::fs::read_to_string(&pid_file) {
            if let Ok(pid) = raw.trim().parse::<i32>() {
                unsafe { libc::kill(pid, libc::SIGKILL); }
            }
        }
        drop(writer);
    }

    #[test]
    fn shell_runner_clears_inherited_env_and_kills_group_on_stdin_eof() {
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("DOXA_WORKER_SECRET_TEST", "must-not-leak");
        let (writer, reader) = UnixStream::pair().unwrap();
        let stdin_eof = spawn_stdin_eof_watcher(reader);
        let child = build_shell_command("test -z \"${DOXA_WORKER_SECRET_TEST:-}\"", dir.path())
            .spawn()
            .unwrap();
        assert_eq!(wait_shell_child(child, &stdin_eof).unwrap(), 0);
        drop(writer);

        let (writer, reader) = UnixStream::pair().unwrap();
        let stdin_eof = spawn_stdin_eof_watcher(reader);
        let pid_file = dir.path().join("child.pid");
        let tmp_pid_file = dir.path().join("child.pid.tmp");
        let cmd = format!(
            "trap '' TERM; printf '%s' \"$$\" > {tmp} && mv {tmp} {pid}; sleep 30",
            tmp = tmp_pid_file.display(),
            pid = pid_file.display(),
        );
        let child = build_shell_command(&cmd, dir.path()).spawn().unwrap();
        let stopper = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(2);
            while !pid_file.exists() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            drop(writer);
        });
        let started = Instant::now();
        let code = wait_shell_child(child, &stdin_eof).unwrap();
        stopper.join().unwrap();
        assert_eq!(code, 128 + libc::SIGKILL);
        assert!(started.elapsed() < Duration::from_secs(2));
        let pid: i32 = std::fs::read_to_string(dir.path().join("child.pid"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
    }
}
