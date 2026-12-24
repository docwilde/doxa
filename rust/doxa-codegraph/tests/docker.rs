//! Explicit task-local rootless Engine smoke for the code graph of a Docker
//! session. This never uses a system Engine.
use doxa_codegraph::{cache::ReadOnlyQueryCache, query, worktree_root, Query};
use doxa_isolation::{Profile, Runtime};
use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Command};

fn git(path: &Path, args: &[&str]) {
    let output = Command::new("/usr/bin/git").args(args).current_dir(path)
        .env("GIT_CONFIG_NOSYSTEM", "1").env("GIT_CONFIG_GLOBAL", "/dev/null").output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
}

struct Container { host: String, id: String }
impl Drop for Container {
    fn drop(&mut self) {
        let _ = Command::new("docker").args(["--host", &self.host, "stop", "--time", "1", &self.id]).output();
        let _ = Command::new("docker").args(["--host", &self.host, "rm", &self.id]).output();
    }
}

#[test]
#[ignore = "requires explicit DOXA_ISOLATION_TEST_IMAGE and DOXA_ISOLATION_TEST_HOST task-local rootless Engine"]
fn docker_session_code_graph_runs_git_in_its_container() {
    let image = std::env::var("DOXA_ISOLATION_TEST_IMAGE").expect("explicit reviewed test image");
    let host = std::env::var("DOXA_ISOLATION_TEST_HOST").expect("explicit task-local test Engine");
    assert!(host.starts_with("unix:///run/user/"));
    assert!(!host.ends_with("/docker.sock"));
    let root = tempfile::tempdir().unwrap();
    let path = fs::canonicalize(root.path()).unwrap();
    let source = path.join("source");
    fs::create_dir(&source).unwrap();
    git(&source, &["init", "-q"]);
    fs::write(source.join("a.rs"), "fn caller() { target(); }\nfn target() {}\n").unwrap();
    git(&source, &["add", "a.rs"]);
    git(&source, &["-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", "commit", "-qm", "feat: smoke"]);
    let home = path.join("home");
    fs::create_dir(&home).unwrap();
    fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(home.join("config.toml"), format!(
        "docker_image = {image:?}\ndocker_host = {host:?}\ndocker_memory_bytes = 1073741824\ndocker_cpus = 1.0\ndocker_pids = 128\n")).unwrap();
    let mut runtime = Runtime::prepare(&home, &format!("codegraph-smoke-{}", std::process::id()), &source,
        Some(Profile::DockerOffline), false, None).unwrap();
    let _container = Container { host: host.clone(), id: runtime.manifest().container_id.clone().unwrap() };
    let checkout = fs::canonicalize(runtime.checkout()).unwrap();

    // From here on no host Git is reachable: every answer below comes from the
    // container's Git, or the call fails.
    let blocked = path.join("no-host-git");
    fs::create_dir(&blocked).unwrap();
    fs::write(blocked.join("git"), "#!/bin/sh\nexit 97\n").unwrap();
    fs::set_permissions(blocked.join("git"), fs::Permissions::from_mode(0o700)).unwrap();
    std::env::set_var("PATH", format!("{}:{}", blocked.display(), std::env::var("PATH").unwrap()));
    assert_eq!(Command::new("git").arg("--version").status().unwrap().code(), Some(97));

    assert_eq!(worktree_root(&checkout).unwrap(), checkout);
    let answer = query(&checkout, Query::File("a.rs".into())).unwrap();
    assert!(!answer.rows.is_empty(), "{answer:?}");
    ReadOnlyQueryCache::default().prepare(&checkout).unwrap();

    runtime.stop().unwrap();
    let error = query(&checkout, Query::File("a.rs".into())).unwrap_err();
    assert!(error.contains("stopped"), "{error}");
}
