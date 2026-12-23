//! A worktree supplies its own Git configuration and directory tree. These
//! tests drive every scan entry point over worktrees that try to use either
//! to run a program on this host or to move the scan somewhere else.
use super::*;
use std::os::unix::fs::{symlink, PermissionsExt};
use tempfile::TempDir;

type Entry = (&'static str, Box<dyn Fn(&Path) -> Result<(), String>>);

fn git(root: &Path, args: &[&str]) {
    let output = Command::new("git").args(["-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid"])
        .args(args).current_dir(root).env("GIT_CONFIG_NOSYSTEM", "1").env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output().unwrap();
    assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
}

/// One committed Rust and one Python source below `root`.
fn repository(root: &Path) {
    fs::create_dir_all(root.join("nested")).unwrap();
    git(root, &["init", "-q"]);
    fs::write(root.join("a.rs"), "fn caller() { target(); }\nfn target() {}\n").unwrap();
    fs::write(root.join("nested/service.py"), "def serve():\n    pass\n").unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-qm", "test: fixture"]);
}

fn executable(path: &Path, body: &str) {
    fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

/// Every public or crate-internal way to reach Git from this crate.
fn entry_points() -> Vec<Entry> {
    fn ask(name: &'static str, request: Query) -> Entry {
        (name, Box::new(move |root| query(root, request.clone()).map(drop)))
    }
    let mut entries = vec![
        ask("query file", Query::File("a.rs".into())),
        ask("query symbol", Query::Symbol("target".into())),
        ask("query imports", Query::Imports("a.rs".into())),
        ask("query calls", Query::Calls("a.rs".into())),
        ask("query modules", Query::Modules("a.rs".into())),
        ("worktree root", Box::new(|root| worktree_root(root).map(drop))),
        ("command line", Box::new(|root| query_cli(&["--root".into(), root.to_str().unwrap().into(),
            "symbol".into(), "target".into()]).map(drop))),
        ("index preparation", Box::new(|root| cache::ReadOnlyQueryCache::default().prepare(root).map(drop))),
        ("cache revalidation", Box::new(|root| {
            let mut cache = cache::ReadOnlyQueryCache::default();
            cache.query(root, Query::File("a.rs".into()))?;
            cache.query(root, Query::File("a.rs".into())).map(drop)
        })),
        ("Rust scan inputs", Box::new(|root| current_scan_input_sha256(root).map(drop))),
        ("Python scan inputs", Box::new(|root| current_python_scan_input_sha256(root).map(drop))),
        ("semantic plan", Box::new(|root| semantic_producer::plan_rust_analyzer(root,
            &format!("fixture@sha256:{}", "a".repeat(64)), "unix:///run/user/1/docker.sock", true).map(drop))),
        ("semantic evidence", Box::new(|root| {
            let sha256 = String::new();
            let candidate = CallCandidate { file: "a.rs".into(), line: 2, qualified: "target".into(),
                sha256: sha256.clone(), read_unix_ms: 0 };
            let edge = CallEdge { file: "a.rs".into(), line: 1, column: 15, caller: "caller".into(),
                target: "target".into(), form: "function_path", binding: "unresolved", reason: "fixture",
                candidates: vec![candidate.clone()], omitted_candidates: 0, sha256, read_unix_ms: 0 };
            let value = serde_json::json!({});
            semantic_evidence::inspect_definition_reply(root, &edge, &candidate, &value, &value).map(drop)
        })),
    ];
    #[cfg(target_os = "linux")]
    entries.push(("whole worktree scan", Box::new(|root| whole_scan::current_whole_worktree_sha256(root).map(drop))));
    entries
}

/// Names of the entry points that let the worktree create `marker`.
fn escapes(root: &Path, marker: &Path) -> Vec<&'static str> {
    entry_points().into_iter().filter_map(|(name, run)| {
        let _ = run(root);
        fs::remove_file(marker).is_ok().then_some(name)
    }).collect()
}

/// Run one `#[ignore]`d test of this file alone, with its own environment.
fn rerun(name: &str, environment: &[(&str, &std::ffi::OsStr)]) {
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &format!("worktree_git_tests::{name}"), "--ignored", "--nocapture"])
        .envs(environment.iter().copied()).output().unwrap();
    let text = format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    assert!(output.status.success() && text.contains("1 passed"), "{text}");
}

struct Hostile { _directory: TempDir, root: PathBuf, marker: PathBuf, monitor: String }

fn hostile() -> Hostile {
    let directory = tempfile::tempdir().unwrap();
    let base = directory.path().canonicalize().unwrap();
    let (root, marker) = (base.join("worktree"), base.join("ran-on-host"));
    fs::create_dir(&root).unwrap();
    repository(&root);
    executable(&base.join("monitor"), &format!("touch '{}'; exit 1", marker.display()));
    let monitor = format!("[core]\n\tfsmonitor = \"{}\"\n", base.join("monitor").display());
    Hostile { _directory: directory, root, marker, monitor }
}

fn append(path: &Path, text: &str) {
    use std::io::Write;
    fs::OpenOptions::new().append(true).create(true).open(path).unwrap().write_all(text.as_bytes()).unwrap();
}

#[test]
fn worktree_fsmonitor_never_runs_from_any_entry_point() {
    let fixture = hostile();
    append(&fixture.root.join(".git/config"), &fixture.monitor);
    assert_eq!(escapes(&fixture.root, &fixture.marker), Vec::<&str>::new());
    // The scan itself still works and sees the same sources.
    let answer = query(&fixture.root, Query::Symbol("target".into())).unwrap();
    assert_eq!(answer.rows.len(), 1);
    assert_eq!(answer.coverage.enumerated_files, 2);
}

#[test]
fn included_and_redirected_worktree_configuration_never_runs() {
    let mut escaped = Vec::new();
    for case in ["include", "includeIf", "worktree config", "gitdir file", "hooks"] {
        let fixture = hostile();
        let (root, git_dir) = (&fixture.root, fixture.root.join(".git"));
        let elsewhere = root.with_file_name("elsewhere");
        match case {
            "include" => {
                fs::write(&elsewhere, &fixture.monitor).unwrap();
                append(&git_dir.join("config"), &format!("[include]\n\tpath = {}\n", elsewhere.display()));
            }
            "includeIf" => {
                fs::write(&elsewhere, &fixture.monitor).unwrap();
                append(&git_dir.join("config"),
                    &format!("[includeIf \"gitdir:**\"]\n\tpath = {}\n", elsewhere.display()));
            }
            "worktree config" => {
                git(root, &["config", "extensions.worktreeConfig", "true"]);
                fs::write(git_dir.join("config.worktree"), &fixture.monitor).unwrap();
            }
            "gitdir file" => {
                append(&git_dir.join("config"), &fixture.monitor);
                fs::rename(&git_dir, &elsewhere).unwrap();
                fs::write(&git_dir, format!("gitdir: {}\n", elsewhere.display())).unwrap();
            }
            _ => {
                fs::create_dir(&elsewhere).unwrap();
                for hook in ["post-index-change", "fsmonitor-watchman", "reference-transaction", "post-checkout"] {
                    executable(&elsewhere.join(hook), &format!("touch '{}'", fixture.marker.display()));
                }
                git(root, &["config", "core.hooksPath", elsewhere.to_str().unwrap()]);
                git(root, &["config", "core.untrackedCache", "true"]);
                fs::write(root.join("a.rs"), "fn target() {}\n").unwrap();
            }
        }
        escaped.extend(escapes(root, &fixture.marker).into_iter().map(|entry| (case, entry)));
    }
    assert!(escaped.is_empty(), "{escaped:?}");
}

/// Expanding a sparse index reads tree objects. A partial clone fetches the
/// missing ones, and the worktree names the transport program for that.
#[test]
fn missing_objects_are_never_fetched_through_worktree_configuration() {
    let mut escaped = Vec::new();
    for case in ["ext", "ssh"] {
        let fixture = hostile();
        let root = &fixture.root;
        git(root, &["sparse-checkout", "init", "--cone", "--sparse-index"]);
        assert_eq!(listed_files(root).unwrap().len(), 2);
        let tree = Command::new("git").args(["rev-parse", "HEAD:nested"]).current_dir(root).output().unwrap().stdout;
        let tree = String::from_utf8(tree).unwrap();
        fs::remove_file(root.join(".git/objects").join(&tree[..2]).join(tree[2..].trim())).unwrap();
        let program = format!("touch '{}'; false", fixture.marker.display());
        append(&root.join(".git/config"), &format!("[core]\n\trepositoryformatversion = 1\n\tsshCommand = \"{program}\"\n\
            [extensions]\n\tpartialClone = remote\n[protocol \"ext\"]\n\tallow = always\n[protocol \"ssh\"]\n\tallow = always\n\
            [remote \"remote\"]\n\tpromisor = true\n\turl = {}\n", match case {
                "ext" => format!("ext::touch {}", fixture.marker.display()),
                _ => "ssh://host.invalid/repository".into(),
            }));
        escaped.extend(escapes(root, &fixture.marker).into_iter().map(|entry| (case, entry)));
        // Git exits with success here although it left `nested` out.
        assert!(listed_files(root).is_err_and(|error| error.contains("no partial answer")), "{case}");
    }
    assert!(escaped.is_empty(), "{escaped:?}");
}

#[test]
fn configured_worktree_never_moves_the_scan_root() {
    let outside = tempfile::tempdir().unwrap();
    let outside = outside.path().canonicalize().unwrap();
    repository(&outside);
    fs::write(outside.join("private.rs"), "fn private_name() {}\n").unwrap();
    let inner = outside.join("inner");
    fs::create_dir(&inner).unwrap();
    repository(&inner);
    let sibling = tempfile::tempdir().unwrap();
    let sibling = sibling.path().canonicalize().unwrap();
    repository(&sibling);
    // An unrelated directory, and a parent that is itself a repository.
    for root in [&sibling, &inner] {
        git(root, &["config", "core.worktree", outside.to_str().unwrap()]);
        for (name, run) in entry_points() {
            let error = run(root).expect_err(name);
            assert!(error.contains("core.worktree"), "{name}: {error}");
            assert!(!error.contains("private"), "{name}: {error}");
        }
    }
    // The configured value may repeat the directory Git already uses.
    git(&inner, &["config", "core.worktree", inner.to_str().unwrap()]);
    assert_eq!(worktree_root(&inner.join("nested")).unwrap(), inner);
}

#[test]
fn native_worktree_layouts_keep_their_own_root_and_listing() {
    let base = tempfile::tempdir().unwrap();
    let base = base.path().canonicalize().unwrap();
    let main = base.join("main");
    fs::create_dir(&main).unwrap();
    repository(&main);
    git(&main, &["worktree", "add", "-q", "--detach", "../linked"]);
    git(&main, &["clone", "-q", ".", "../library"]);
    git(&main, &["-c", "protocol.file.allow=always", "submodule", "--quiet", "add", "../library", "library"]);
    git(&base, &["clone", "-q", "--separate-git-dir", "separate.git", "main", "separate"]);
    // An empty .git directory is not a repository; Git keeps looking above it.
    fs::create_dir_all(main.join("nested/.git")).unwrap();
    for root in [main.clone(), base.join("linked"), main.join("library"), base.join("separate")] {
        assert_eq!(worktree_root(&root).unwrap(), root);
        assert_eq!(worktree_root(&root.join("nested")).unwrap(), root);
        let answer = query(&root.join("nested"), Query::Symbol("target".into())).unwrap();
        assert_eq!(answer.scope, root.to_str().unwrap());
        assert_eq!(answer.rows.len(), 1, "{}", root.display());
    }
    let plain = base.join("plain");
    fs::create_dir(&plain).unwrap();
    assert!(worktree_root(&plain).is_err());
}

#[test]
fn owner_configuration_applies_and_repository_environment_does_not() {
    let base = tempfile::tempdir().unwrap();
    let base = base.path().canonicalize().unwrap();
    for name in ["worktree", "other"] {
        fs::create_dir(base.join(name)).unwrap();
        repository(&base.join(name));
    }
    fs::write(base.join("other/other.rs"), "fn other() {}\n").unwrap();
    git(&base.join("other"), &["add", "."]);
    fs::write(base.join("worktree/owner_ignored.rs"), "fn owner_ignored() {}\n").unwrap();
    fs::write(base.join("excludes"), "owner_ignored.rs\n").unwrap();
    fs::write(base.join("gitconfig"), format!("[core]\n\texcludesFile = {}\n", base.join("excludes").display())).unwrap();
    let other = base.join("other/.git");
    rerun("owner_configuration_child", &[("DOXA_TEST_WORKTREE", base.join("worktree").as_os_str()),
        ("GIT_CONFIG_GLOBAL", base.join("gitconfig").as_os_str()), ("GIT_DIR", other.as_os_str()),
        ("GIT_INDEX_FILE", other.join("index").as_os_str()), ("GIT_WORK_TREE", base.join("other").as_os_str())]);
}

#[test]
#[ignore = "run by owner_configuration_applies_and_repository_environment_does_not"]
fn owner_configuration_child() {
    let root = PathBuf::from(std::env::var_os("DOXA_TEST_WORKTREE").unwrap());
    assert_eq!(worktree_root(&root).unwrap(), root);
    assert_eq!(listed_files(&root).unwrap().into_iter().collect::<Vec<_>>(), ["a.rs", "nested/service.py"]);
}

/// A Docker session's checkout with a stand-in `docker` that runs Git the way
/// the container does, and a host `git` that only records that it was started.
#[cfg(target_os = "linux")]
fn docker_session(base: &Path, running: bool) -> PathBuf {
    use doxa_isolation::{Manifest, Policy, Profile};
    let session = base.join("isolation/session");
    let checkout = session.join("checkout");
    for directory in ["checkout", "home", "cache", "broker"] { fs::create_dir_all(session.join(directory)).unwrap(); }
    for directory in [&session, &checkout, &session.join("home"), &session.join("cache"), &session.join("broker")] {
        fs::set_permissions(directory, fs::Permissions::from_mode(0o700)).unwrap();
    }
    repository(&checkout);
    let policy = Policy { image: format!("sha256:{}", "a".repeat(64)), docker_host: "unix:///run/user/1/fixture.sock".into(),
        memory_bytes: 1024 * 1024 * 1024, cpus: 1.0, pids: 128, disk_soft_limit_bytes: None, disk_free_floor_bytes: None };
    let hash = format!("{:x}", Sha256::digest(serde_json::to_vec(&(&policy, Profile::DockerOffline)).unwrap()));
    let metadata = fs::metadata(&checkout).unwrap();
    let manifest = Manifest { version: 1, session_id: "session".into(), profile: Profile::DockerOffline,
        policy: Some(policy.clone()), policy_hash: hash.clone(), source: base.join("source"), checkout: checkout.clone(),
        context_cwd: None, provider_rollout: None, creation_policy_hash: hash.clone(),
        checkout_device: metadata.dev(), checkout_inode: metadata.ino(), base_sha: String::new(), branch: String::new(),
        private_home: session.join("home"), cache: session.join("cache"), broker: session.join("broker"),
        container_id: Some("b".repeat(64)), nonce: "c".repeat(48), state: "ready".into() };
    fs::write(session.join("manifest.json"), serde_json::to_vec(&manifest).unwrap()).unwrap();
    fs::set_permissions(session.join("manifest.json"), fs::Permissions::from_mode(0o600)).unwrap();
    let mount = |source: &str, target: &str, writable: bool| serde_json::json!({"Type": "bind",
        "Source": session.join(source), "Destination": target, "RW": writable});
    let inspect = serde_json::json!([{"Id": "b".repeat(64), "State": {"Running": running},
        "NetworkSettings": {"Networks": {"none": {}}},
        "Config": {"Image": policy.image, "User": "0:0", "Labels": {"doxa.session": "session",
            "doxa.nonce": "c".repeat(48), "doxa.policy": hash}},
        "HostConfig": {"Privileged": false, "ReadonlyRootfs": true, "Memory": policy.memory_bytes,
            "MemorySwap": policy.memory_bytes, "NanoCpus": 1_000_000_000u64, "PidsLimit": 128, "PidMode": "",
            "IpcMode": "private", "CgroupnsMode": "private", "CapDrop": ["ALL"], "CapAdd": [],
            "SecurityOpt": ["no-new-privileges:true"], "Devices": []},
        "Mounts": [mount("checkout", "/workspace", true), mount("home", "/home/doxa", true),
            mount("cache", "/work-cache", true), mount("broker", "/run/doxa/session", false)]}]);
    fs::write(base.join("inspect.json"), inspect.to_string()).unwrap();
    fs::create_dir(base.join("bin")).unwrap();
    executable(&base.join("bin/git"), &format!("touch '{}'; exit 1", base.join("host-git").display()));
    executable(&base.join("bin/docker"), &format!("shift 2\n\
        [ \"$1\" != inspect ] || exec cat '{base}/inspect.json'\n\
        while [ \"$1\" != /usr/bin/git ]; do\n\
        [ \"$1\" != --workdir ] || directory=${{2#/workspace}}\n\
        shift\ndone\nshift\ntouch '{base}/container-git'\ncd '{checkout}'\"$directory\" || exit 1\n\
        /usr/bin/git \"$@\" | sed '1s#^{checkout}#/workspace#'", base = base.display(), checkout = checkout.display()));
    checkout
}

#[test]
#[cfg(target_os = "linux")]
fn docker_checkout_uses_container_git_and_never_host_git() {
    for (name, running) in [("docker_checkout_child", true), ("stopped_docker_checkout_child", false)] {
        let base = tempfile::tempdir().unwrap();
        let base = base.path().canonicalize().unwrap();
        docker_session(&base, running);
        let path = std::env::join_paths([base.join("bin"), "/usr/bin".into(), "/bin".into()]).unwrap();
        rerun(name, &[("DOXA_TEST_BASE", base.as_os_str()), ("PATH", &path)]);
        assert!(!base.join("host-git").exists(), "{name}: host Git inspected a Docker checkout");
        assert_eq!(base.join("container-git").exists(), running);
    }
}

#[test]
#[cfg(target_os = "linux")]
#[ignore = "run by docker_checkout_uses_container_git_and_never_host_git"]
fn docker_checkout_child() {
    let base = PathBuf::from(std::env::var_os("DOXA_TEST_BASE").unwrap());
    let checkout = base.join("isolation/session/checkout");
    for directory in [&checkout, &checkout.join("nested")] {
        assert_eq!(&worktree_root(directory).unwrap(), &checkout);
        let answer = query(directory, Query::Symbol("target".into())).unwrap();
        assert_eq!(answer.scope, checkout.to_str().unwrap());
        assert_eq!((answer.rows.len(), answer.coverage.enumerated_files), (1, 2));
    }
    for (name, run) in entry_points() {
        let result = run(&checkout);
        // The evidence entry has no valid reply here; it must fail after Git.
        assert!(result.is_ok() || matches!(name, "semantic evidence"), "{name}: {result:?}");
    }
    // A path inside the checkout may not lead the scan to another repository.
    let outside = tempfile::tempdir_in(&base).unwrap();
    symlink(outside.path(), checkout.join("link")).unwrap();
    fs::create_dir(outside.path().join(".git")).unwrap();
    fs::write(outside.path().join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    let error = worktree_root(&checkout.join("link")).unwrap_err();
    assert!(error.contains("leaves"), "{error}");
    // Container Git may only name the checkout it was started in.
    append(&checkout.join(".git/config"), "[core]\n\tworktree = /usr\n");
    let error = worktree_root(&checkout).unwrap_err();
    assert!(error.contains("core.worktree"), "{error}");
    // Lost isolation metadata is not permission to use host Git.
    fs::remove_file(base.join("isolation/session/manifest.json")).unwrap();
    for (name, run) in entry_points() { assert!(run(&checkout).is_err(), "{name}"); }
}

#[test]
#[cfg(target_os = "linux")]
#[ignore = "run by docker_checkout_uses_container_git_and_never_host_git"]
fn stopped_docker_checkout_child() {
    let base = PathBuf::from(std::env::var_os("DOXA_TEST_BASE").unwrap());
    for (name, run) in entry_points() {
        let error = run(&base.join("isolation/session/checkout")).expect_err(name);
        assert!(error.contains("container is stopped"), "{name}: {error}");
    }
}

#[test]
fn special_files_neither_block_nor_reach_an_answer() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path().canonicalize().unwrap();
    repository(&root);
    // Git keeps listing a tracked path after its file became a FIFO.
    for path in ["nested/service.py", "untracked.rs"] {
        let _ = fs::remove_file(root.join(path));
        let path = CString::new(root.join(path).as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
    }
    // A blocked read would report its deadline instead of the file type.
    let answer = query(&root, Query::Symbol("target".into())).unwrap();
    assert_eq!(answer.rows.len(), 1);
    assert!(answer.coverage.skipped.examples.iter().any(|issue|
        issue.file == "nested/service.py" && issue.reason.contains("not a regular file")));
    assert!(answer.python_scan_input_sha256.is_none());
}

#[test]
fn tracked_directory_replaced_by_a_link_is_not_followed() {
    let base = tempfile::tempdir().unwrap();
    let base = base.path().canonicalize().unwrap();
    let (root, outside) = (base.join("worktree"), base.join("outside"));
    fs::create_dir(&root).unwrap();
    fs::create_dir(&outside).unwrap();
    repository(&root);
    fs::write(outside.join("service.py"), "def private_name():\n    pass\n").unwrap();
    fs::remove_dir_all(root.join("nested")).unwrap();
    symlink(&outside, root.join("nested")).unwrap();
    let answer = query(&root, Query::Symbol("private_name".into())).unwrap();
    assert!(answer.rows.is_empty());
    assert!(answer.coverage.skipped.examples.iter().any(|issue| issue.file == "nested/service.py"));
}

/// The same swap above an already resolved root, for a nested repository.
#[test]
#[cfg(target_os = "linux")]
fn link_above_a_resolved_root_is_not_followed() {
    let base = tempfile::tempdir().unwrap();
    let base = base.path().canonicalize().unwrap();
    fs::create_dir_all(base.join("outside/deep")).unwrap();
    fs::write(base.join("outside/deep/a.rs"), "fn private_name() {}\n").unwrap();
    symlink(base.join("outside"), base.join("nested")).unwrap();
    assert!(read_file_bytes(&base.join("outside/deep"), "a.rs", MAX_SOURCE_BYTES).is_ok());
    assert!(read_file_bytes(&base.join("nested/deep"), "a.rs", MAX_SOURCE_BYTES).is_err());
    for open in [open_worktree, open_worktree_by_name] {
        assert!(open(&base.join("outside/deep")).is_ok());
        assert!(open(&base.join("nested/deep")).is_err());
    }
}
