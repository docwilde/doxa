use doxa_state::*;
use serde_json::json;
use std::{fs, os::unix::fs::PermissionsExt};
use std::os::unix::ffi::OsStrExt;

#[test]
fn busy_config_lock_refuses_without_editing_then_allows_explicit_retry() {
    use std::{os::fd::AsRawFd, sync::mpsc, time::{Duration, Instant}};
    let dir = tempfile::tempdir().unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let path = dir.path().join("config.toml");
    fs::write(&path, "counter = 1\n").unwrap();
    let lock = fs::OpenOptions::new().read(true).write(true).create(true)
        .open(dir.path().join(".config.toml.lock")).unwrap();
    assert_eq!(unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) }, 0);
    let (release, wait) = mpsc::channel();
    // A broken blocking implementation is released after500ms, so this
    // regression fails instead of stranding the whole suite indefinitely.
    let holder = std::thread::spawn(move || { let _ = wait.recv_timeout(Duration::from_millis(500)); drop(lock); });
    let started = Instant::now();
    let mut edited = false;
    let result = update_config(&path, |_| { edited = true; Ok(()) });
    assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
    assert!(started.elapsed() < Duration::from_millis(400));
    assert!(!edited); assert_eq!(fs::read_to_string(&path).unwrap(), "counter = 1\n");
    release.send(()).unwrap(); holder.join().unwrap();
    update_config(&path, |table| { table.insert("counter".into(), toml::Value::Integer(2)); Ok(()) }).unwrap();
    assert_eq!(load_config_checked(&path).unwrap()["counter"].as_integer(), Some(2));
}

#[test]
fn overlapping_config_edits_refuse_contention_then_retry_without_losing_the_first_write() {
    use std::{sync::mpsc, time::Duration};
    let dir = tempfile::tempdir().unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let path = dir.path().join("config.toml"); fs::write(&path, "counter = 0\n").unwrap();
    let worker_path = path.clone(); let (entered, ready) = mpsc::channel();
    let (release, held) = mpsc::channel();
    let worker = std::thread::spawn(move || update_config(&worker_path, |table| {
        let before = table["counter"].as_integer().unwrap();
        entered.send(()).unwrap();
        held.recv_timeout(Duration::from_secs(5)).unwrap();
        table.insert("counter".into(), toml::Value::Integer(before + 1)); Ok(())
    }));
    ready.recv_timeout(Duration::from_secs(5)).unwrap();
    let mut edited = false;
    assert_eq!(update_config(&path, |_| { edited = true; Ok(()) }).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock);
    assert!(!edited);
    assert_eq!(fs::read_to_string(&path).unwrap(), "counter = 0\n");
    release.send(()).unwrap();
    worker.join().unwrap().unwrap();
    update_config(&path, |table| {
        assert_eq!(table["counter"].as_integer(), Some(1));
        table.insert("counter".into(), toml::Value::Integer(2)); Ok(())
    }).unwrap();
    assert_eq!(load_config_checked(&path).unwrap()["counter"].as_integer(), Some(2));
}

#[test]
fn claude_startup_deadlines_cover_sdk_initialize_retry_and_user_override() {
    assert_eq!(claude_startup_seconds(None), Ok((135, 150)));
    assert_eq!(claude_startup_seconds(Some("1")), Ok((135, 150)));
    assert_eq!(claude_startup_seconds(Some("-1")), Ok((135, 150)));
    assert_eq!(claude_startup_seconds(Some("120000")), Ok((255, 270)));
    assert_eq!(claude_startup_seconds(Some("120001")), Ok((257, 272)));
    assert_eq!(claude_startup_seconds(Some("300000")), Ok((615, 630)));
    for invalid in ["", "bad", "300001", "999999999999999999999999"] {
        assert!(claude_startup_seconds(Some(invalid)).is_err());
    }
}

#[test]
fn python_session_id_examples_and_path_attacks() {
    for id in ["a", "abc-123", &"A".repeat(128)] { assert!(valid_session_id(id)); }
    for id in ["", "-x", "..", "a/b", "a\\b", "a*b", "a_b", "é", &"A".repeat(129)] {
        assert!(!valid_session_id(id), "{id}");
    }
}

#[test]
fn tabset_filename_matches_python_sha256_scheme() {
    assert_eq!(
        tabset_path(std::path::Path::new("/state"), "/repo", "abc"),
        std::path::PathBuf::from("/state/tabsets/816fc349d3faebf805d1bed7-ba7816bf8f01.json")
    );
}

#[test]
fn legacy_flat_record_and_future_layout_survive_save() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tabsets/test.json");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::set_permissions(path.parent().unwrap(), fs::Permissions::from_mode(0o750)).unwrap();
    fs::write(&path, json!({
        "scope_key":"/repo", "active_session_id":"s2",
        "tabs":[{"session_id":"../bad"},{"session_id":"s1","pinned_name":"one","cwd":"/repo"},{"session_id":"s2"}],
        "layout":{"kind":"tabs","trees":[{"kind":"future"}]},
        "collections":[{"name":"work","sessions":["s1"]}], "future_key":{"x":1}
    }).to_string()).unwrap();
    let record = load_tabset(&path, "/repo").unwrap();
    assert_eq!(record.tabs.len(), 2);
    assert_eq!(record.active_session_id.as_deref(), Some("s2"));
    save_tabset(&path, &record).unwrap();
    let saved: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(saved["layout"]["trees"][0]["kind"], "future");
    assert_eq!(saved["collections"][0]["sessions"][0], "s1");
    assert_eq!(saved["future_key"]["x"], 1);
    assert_eq!(saved["tabs"].as_array().unwrap().len(), 2);
    assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
    assert_eq!(fs::metadata(path.parent().unwrap()).unwrap().permissions().mode() & 0o777, 0o750);
}

#[test]
fn empty_tabset_retains_raw_layout_and_collections() {
    let dir = tempfile::tempdir().unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let path = dir.path().join("empty.json");
    let original = json!({"scope_key":"/repo","tabs":[],"active_session_id":null,
        "layout":{"kind":"tabs","tabs":[],"future_layout":"keep"},
        "collections":[{"name":"Archive","sessions":[]}],"future_key":{"keep":true}});
    fs::write(&path, original.to_string()).unwrap();
    let record = load_tabset(&path, "/repo").expect("valid empty tabset");
    assert!(record.tabs.is_empty());
    assert_eq!(record.raw["collections"], original["collections"]);
    save_tabset(&path, &record).unwrap();
    let saved: serde_json::Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert_eq!(saved["layout"]["future_layout"], "keep");
    assert_eq!(saved["collections"], original["collections"]);
    assert_eq!(saved["future_key"], original["future_key"]);
}

#[test]
fn config_precedence_and_parse_failure() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o750)).unwrap();
    fs::write(&path, "flag = true\nmodel = 'sonnet'\n[projects]\n'/repo' = { colour = 'blue' }\n").unwrap();
    let cfg = load_config(&path);
    assert_eq!(raw_setting(None, &cfg, "flag"), "1");
    assert_eq!(raw_setting(Some("opus"), &cfg, "model"), "opus");
    save_config(&path, &cfg).unwrap();
    assert_eq!(load_config(&path)["projects"]["/repo"]["colour"].as_str(), Some("blue"));
    fs::write(&path, "broken = [").unwrap();
    assert!(load_config(&path).is_empty());
}

#[test]
fn an_unusable_config_names_the_file_and_the_reason() {
    let dir = tempfile::tempdir().unwrap();
    let (path, other) = (dir.path().join("config.toml"), dir.path().join("other.toml"));
    assert!(load_config_checked(&path).unwrap().is_empty());
    let problem = |reason: &str| {
        let shown = load_config_checked(&path).unwrap_err().to_string();
        assert!(shown.contains(path.to_str().unwrap()) && shown.contains(reason), "{shown}");
        shown
    };
    std::os::unix::fs::symlink(&other, &path).unwrap();
    problem("symbolic link");
    fs::write(&other, "lore = '0'\n").unwrap();
    problem("symbolic link");
    fs::remove_file(&path).unwrap();
    fs::hard_link(&other, &path).unwrap();
    problem("hard link");
    fs::remove_file(&other).unwrap();
    assert_eq!(load_config_checked(&path).unwrap()["lore"].as_str(), Some("0"));
    fs::write(&path, "one = 1\nprivate = 'value\n").unwrap();
    assert!(!problem("line 2").contains("value"));
}

/// Settings that cannot be read might say that memory is off.
#[test]
fn an_unusable_config_never_turns_memory_on() {
    if std::env::var_os("DOXA_TEST_LORE_SWITCH").is_some() {
        println!("memory={}", lore_enabled_default());
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let memory = |lore: &str| {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "an_unusable_config_never_turns_memory_on", "--nocapture"])
            .env("DOXA_TEST_LORE_SWITCH", "1").env("DOXA_HOME", dir.path()).env("DOXA_LORE", lore).output().unwrap();
        String::from_utf8_lossy(&output.stdout).contains("memory=true")
    };
    assert!(memory(""), "no config means defaults");
    std::os::unix::fs::symlink(dir.path().join("dotfiles.toml"), &path).unwrap();
    assert!(!memory(""));
    assert!(memory("1"), "an explicit environment value needs no config");
}

#[test]
fn checked_config_update_preserves_future_values_and_refuses_bad_source() {
    let dir = tempfile::tempdir().unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let path = dir.path().join("config.toml");
    fs::write(&path, "future_date = 2026-09-25\n[projects]\n'/repo' = 'keep'\n").unwrap();
    update_config(&path, |table| {
        table.insert("linger_secs".into(), toml::Value::Float(42.0));
        Ok(())
    }).unwrap();
    let config = load_config_checked(&path).unwrap();
    assert_eq!(config["future_date"].as_datetime().unwrap().to_string(), "2026-09-25");
    assert_eq!(config["projects"]["/repo"].as_str(), Some("keep"));
    assert_eq!(config["linger_secs"].as_float(), Some(42.0));
    assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
    assert_eq!(fs::metadata(dir.path().join(".config.toml.lock")).unwrap().permissions().mode() & 0o777, 0o600);

    fs::write(&path, "broken = [").unwrap();
    assert!(update_config(&path, |table| { table.clear(); Ok(()) }).is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), "broken = [");
}

#[test]
fn registry_filters_dead_and_malformed_entries() {
    let dir = tempfile::tempdir().unwrap();
    let now = time::OffsetDateTime::now_utc();
    let stamp = now.format(&time::macros::format_description!("[year]-[month]-[day]T[hour]:[minute]:[second].[subsecond digits:6]Z")).unwrap();
    let entry = json!({"session_id":"s1","pid":std::process::id(),"socket_path":"/tmp/sock","cwd":"/repo","repo_root":"/repo","title":"ok","started_at":stamp,"heartbeat_at":stamp,"daemon_socket":"/tmp/daemon"});
    fs::write(dir.path().join("ok.json"), entry.to_string()).unwrap();
    fs::write(dir.path().join("bad.json"), "{").unwrap();
    assert_eq!(list_daemons(dir.path(), Some("/repo"), str::to_owned).unwrap().len(), 1);
    assert!(list_daemons(dir.path(), Some("/other"), str::to_owned).unwrap().is_empty());
}

#[test]
fn registry_rejects_symlinks_oversize_and_bad_ids_and_scrubs_display_text() {
    let dir = tempfile::tempdir().unwrap();
    let now = time::OffsetDateTime::now_utc();
    let stamp = now.format(&time::macros::format_description!("[year]-[month]-[day]T[hour]:[minute]:[second].[subsecond digits:6]Z")).unwrap();
    let mut entry = json!({"session_id":"safe","pid":std::process::id(),"socket_path":"/tmp/sock","cwd":"/repo/SECRET","repo_root":"/repo","title":"SECRET","provider":"SECRET","started_at":stamp,"heartbeat_at":stamp,"daemon_socket":"/tmp/daemon","future":{"label":"SECRET"}});
    fs::write(dir.path().join("safe.json"), entry.to_string()).unwrap();
    entry["session_id"] = json!("../bad");
    fs::write(dir.path().join("bad-id.json"), entry.to_string()).unwrap();
    fs::write(dir.path().join("huge.json"), vec![b'a'; MAX_REGISTRY_BYTES as usize + 1]).unwrap();
    std::os::unix::fs::symlink(dir.path().join("safe.json"), dir.path().join("link.json")).unwrap();
    let found = list_daemons(dir.path(), Some("/repo"), |s| s.replace("SECRET", "[redacted]")).unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].display.title, "[redacted]");
    assert_eq!(found[0].display.cwd, "/repo/[redacted]");
    assert_eq!(found[0].display.provider.as_deref(), Some("[redacted]"));
    assert_eq!(found[0].route.scope_key, "/repo");
    assert_eq!(found[0].route.session_id, "safe");
}

#[test]
fn tabset_refuses_membership_change_with_unparsed_layout() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("record.json");
    let original = json!({"scope_key":"/repo","tabs":[{"session_id":"s1"}],"layout":{"kind":"tabs","groups":{"kind":"future"}},"collections":[{"name":"work","sessions":["s1"]}]});
    fs::write(&path, original.to_string()).unwrap();
    let mut record = load_tabset(&path, "/repo").unwrap();
    record.tabs.clear();
    record.tabs.push(Tab { session_id: "s2".into(), pinned_name: None, cwd: None });
    assert!(save_tabset(&path, &record).is_err());
    assert_eq!(serde_json::from_slice::<serde_json::Value>(&fs::read(path).unwrap()).unwrap(), original);
}

#[test]
fn layout_only_tabset_preserves_membership_with_collections() {
    let dir = tempfile::tempdir().unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o750)).unwrap();
    let path = dir.path().join("record.json");
    let original = json!({"scope_key":"/repo","layout":{"kind":"tabs","tabs":[{"session_id":"s1"}],"groups":{"kind":"future"}},"collections":[{"sessions":["s1"]}]});
    fs::write(&path, original.to_string()).unwrap();
    let mut record = load_tabset(&path, "/repo").unwrap();
    save_tabset(&path, &record).unwrap();
    let saved: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(saved["tabs"][0]["session_id"], "s1");
    assert_eq!(saved["layout"]["groups"], original["layout"]["groups"]);
    record.tabs[0].session_id = "s2".into();
    assert!(save_tabset(&path, &record).is_err());
}

#[test]
fn existing_state_directory_keeps_its_mode() {
    let dir = tempfile::tempdir().unwrap();
    let parent = dir.path().join("existing");
    fs::create_dir(&parent).unwrap();
    fs::set_permissions(&parent, fs::Permissions::from_mode(0o750)).unwrap();
    save_config(&parent.join("config.toml"), &Default::default()).unwrap();
    assert_eq!(fs::metadata(&parent).unwrap().permissions().mode() & 0o777, 0o750);
    fs::set_permissions(&parent, fs::Permissions::from_mode(0o770)).unwrap();
    assert!(save_config(&parent.join("config.toml"), &Default::default()).is_err());
    assert_eq!(fs::metadata(&parent).unwrap().permissions().mode() & 0o777, 0o770);
}

#[test]
fn writes_reject_bad_ids_and_symlinked_state_directory() {
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().join("real");
    fs::create_dir(&real).unwrap();
    let alias = dir.path().join("alias");
    std::os::unix::fs::symlink(&real, &alias).unwrap();
    let mut record = TabSet {
        scope_key: "/repo".into(), active_session_id: None,
        tabs: vec![Tab { session_id: "../escape".into(), pinned_name: None, cwd: None }],
        raw: Default::default(),
    };
    assert!(save_tabset(&real.join("tab.json"), &record).is_err());
    assert!(!real.join("tab.json").exists());
    record.tabs[0].session_id = "safe-id".into();
    assert!(save_tabset(&alias.join("tab.json"), &record).is_err());
    assert!(!real.join("tab.json").exists());
}

#[test]
fn state_readers_reject_oversize_symlink_and_fifo_inputs() {
    let dir = tempfile::tempdir().unwrap();
    let tabset = dir.path().join("tabset.json");
    let config = dir.path().join("config.toml");
    let machine = dir.path().join("machine-id");
    fs::File::create(&tabset).unwrap().set_len(MAX_TABSET_BYTES + 1).unwrap();
    fs::File::create(&config).unwrap().set_len(MAX_CONFIG_BYTES + 1).unwrap();
    fs::File::create(&machine).unwrap().set_len(MAX_MACHINE_ID_BYTES + 1).unwrap();
    assert!(load_tabset(&tabset, "/repo").is_none());
    assert!(load_config(&config).is_empty());
    assert!(machine_id(dir.path()).is_err());

    fs::remove_file(&tabset).unwrap();
    fs::remove_file(&config).unwrap();
    fs::remove_file(&machine).unwrap();
    let source = dir.path().join("source");
    fs::write(&source, "valid").unwrap();
    for path in [&tabset, &config, &machine] {
        std::os::unix::fs::symlink(&source, path).unwrap();
    }
    assert!(load_tabset(&tabset, "/repo").is_none());
    assert!(load_config(&config).is_empty());
    assert!(machine_id(dir.path()).is_err());

    fs::remove_file(&tabset).unwrap();
    let fifo = std::ffi::CString::new(tabset.as_os_str().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
    assert!(load_tabset(&tabset, "/repo").is_none());
}


#[test]
fn common_registry_reader_checks_opened_inode_and_private_attach_policy() {
    let dir = tempfile::tempdir().unwrap();
    let normal = dir.path().join("normal.json");
    fs::write(&normal, b"{}").unwrap();
    fs::set_permissions(&normal, fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(read_registry_entry(&normal, false).unwrap(), b"{}");
    assert!(read_registry_entry(&normal, true).is_err());
    fs::set_permissions(&normal, fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(read_registry_entry(&normal, true).unwrap(), b"{}");
    let link = dir.path().join("link.json");
    std::os::unix::fs::symlink(&normal, &link).unwrap();
    assert!(read_registry_entry(&link, false).is_err());
    let hard = dir.path().join("hard.json");
    fs::hard_link(&normal, &hard).unwrap();
    assert!(read_registry_entry(&hard, false).is_err());
    assert!(read_registry_entry(&normal, false).is_err());
    let huge = dir.path().join("huge.json");
    fs::File::create(&huge).unwrap().set_len(MAX_REGISTRY_BYTES + 1).unwrap();
    assert!(read_registry_entry(&huge, false).is_err());
    let fifo = dir.path().join("fifo.json");
    let name = std::ffi::CString::new(fifo.as_os_str().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    let start = std::time::Instant::now();
    assert!(read_registry_entry(&fifo, false).is_err());
    assert!(start.elapsed() < std::time::Duration::from_secs(1));
}

#[test]
fn registry_enumeration_counts_all_names_and_never_returns_partial_success() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("b.json"), b"{}").unwrap();
    fs::write(dir.path().join("a.json"), b"{}").unwrap();
    for index in 2..MAX_REGISTRY_ENTRIES {
        fs::File::create(dir.path().join(format!("noise-{index}"))).unwrap();
    }
    let paths = registry_paths(dir.path()).unwrap();
    assert_eq!(paths, vec![dir.path().join("a.json"), dir.path().join("b.json")]);
    fs::File::create(dir.path().join("overflow")).unwrap();
    let start = std::time::Instant::now();
    assert_eq!(registry_paths(dir.path()).unwrap_err().kind(), std::io::ErrorKind::InvalidData);
    assert!(list_daemons(dir.path(), None, str::to_owned).is_err());
    assert!(start.elapsed() < std::time::Duration::from_secs(2));
    assert!(list_daemons(&dir.path().join("absent"), None, str::to_owned).unwrap().is_empty());
}
