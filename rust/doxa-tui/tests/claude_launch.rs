use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;

fn fixture() -> (
    tempfile::TempDir,
    std::path::PathBuf,
    std::path::PathBuf,
    std::path::PathBuf,
) {
    let dir = tempfile::tempdir().unwrap();
    let daemon = dir.path().join("fake-daemon");
    let capture = dir.path().join("argv.txt");
    let sidecar = dir.path().join("claude cli");
    fs::write(
        &daemon,
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$DOXA_CAPTURE_ARGS\"\nexit 1\n",
    )
    .unwrap();
    fs::set_permissions(&daemon, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(&sidecar, "#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(&sidecar,fs::Permissions::from_mode(0o700)).unwrap();
    (dir, daemon, capture, sidecar)
}

#[test]
fn new_claude_passes_explicit_identity_and_paths_to_native_daemon() {
    let (dir, daemon, capture, sidecar) = fixture();
    let output = Command::new(env!("CARGO_BIN_EXE_doxa-rs"))
        .args([
            "new",
            "--engine",
            "claude",
            "--claude-bin",
            sidecar.to_str().unwrap(),
            "--resume",
            "session-1",
            "--model",
            "claude-test",
        ])
        .env("DOXA_DAEMON_BIN", &daemon)
        .env("DOXA_CAPTURE_ARGS", &capture)
        .env("DOXA_RUNTIME_DIR", dir.path().join("runtime"))
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(
        !output.status.success(),
        "fake daemon intentionally exits before registration"
    );
    let args: Vec<_> = fs::read_to_string(capture)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    assert!(args.windows(2).any(|w| w == ["--engine", "claude"]));
    assert!(args.windows(2).any(|w| w == ["--session-id", "session-1"]));
    assert!(args.windows(2).any(|w| w == ["--resume", "true"]));
    assert!(args.windows(2).any(|w| w == ["--model", "claude-test"]));
    assert!(args
        .windows(2)
        .any(|w| w == ["--claude-bin", sidecar.to_str().unwrap()]));
    assert!(!args
        .iter()
        .any(|arg| arg == "--codex-bin" || arg == "--lore-python"));
    assert!(String::from_utf8_lossy(&output.stderr).contains("Claude CLI and authentication"));
}

#[test]
fn claude_doctor_checks_selected_dependencies_and_relative_script_is_rejected() {
    let (dir, daemon, capture, sidecar) = fixture();
    let doctor = Command::new(env!("CARGO_BIN_EXE_doxa-rs"))
        .args([
            "doctor",
            "--engine",
            "claude",
            "--claude-bin",
            sidecar.to_str().unwrap(),
        ])
        .env("DOXA_DAEMON_BIN", &daemon)
        .env("DOXA_RUNTIME_DIR", dir.path().join("runtime"))
        .output()
        .unwrap();
    assert!(
        doctor.status.success(),
        "{}",
        String::from_utf8_lossy(&doctor.stderr)
    );
    let output = String::from_utf8_lossy(&doctor.stdout);
    assert!(output.contains("ok claude:"));
    assert!(!output.contains("codex:"));
    let invalid = Command::new(env!("CARGO_BIN_EXE_doxa-rs"))
        .args([
            "new",
            "--engine",
            "claude",
            "--claude-bin",
            "missing-cli",
        ])
        .env("DOXA_DAEMON_BIN", &daemon)
        .env("DOXA_CAPTURE_ARGS", &capture)
        .env("DOXA_RUNTIME_DIR", dir.path().join("runtime"))
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(!invalid.status.success());
    assert!(!capture.exists(), "invalid launch must not start a daemon");
}

/// The settings of a config.toml that cannot be read may not vanish silently:
/// the spending limit, the memory switch and every default live there.
#[test]
fn an_unusable_config_stops_the_start_and_says_why() {
    let good = "engine = 'claude'\nsession_budget_usd = 5.0\nlore = '0'\n";
    for (case, reason) in [("regular", ""), ("missing", ""), ("symlink", "symbolic link"), ("dangling", "symbolic link"),
        ("hard link", "hard link"), ("directory", "not a regular file"), ("large", "larger than 1 MiB"), ("syntax", "line 4")] {
        for args in [vec![], vec!["new"], vec!["--engine", "claude"]] {
            let (dir, daemon, capture, claude) = fixture();
            let home = dir.path().join("home");
            fs::create_dir(&home).unwrap();
            fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).unwrap();
            let (config, other) = (home.join("config.toml"), dir.path().join("dotfiles.toml"));
            match case {
                "missing" => {}
                "symlink" => { fs::write(&other, good).unwrap(); std::os::unix::fs::symlink(&other, &config).unwrap(); }
                "dangling" => std::os::unix::fs::symlink(&other, &config).unwrap(),
                "hard link" => { fs::write(&other, good).unwrap(); fs::hard_link(&other, &config).unwrap(); }
                "directory" => fs::create_dir(&config).unwrap(),
                "large" => fs::write(&config, format!("{good}#{}", "x".repeat(1024 * 1024))).unwrap(),
                "syntax" => fs::write(&config, format!("{good}[project_labels\n")).unwrap(),
                _ => fs::write(&config, good).unwrap(),
            }
            // Claude Code is found on PATH; the machine running this may have none.
            let bin = dir.path().join("bin");
            fs::create_dir(&bin).unwrap();
            fs::rename(&claude, bin.join("claude")).unwrap();
            let path = std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap()))).unwrap();
            fs::write(&daemon, "#!/bin/sh\nprintf '%s' \"${DOXA_SESSION_BUDGET_USD-unset}\" > \"$DOXA_CAPTURE_ARGS\"\nexit 1\n").unwrap();
            let output = Command::new(env!("CARGO_BIN_EXE_doxa-rs")).args(&args)
                .env("DOXA_DAEMON_BIN", &daemon).env("PATH", path).env("DOXA_CAPTURE_ARGS", &capture)
                .env("DOXA_RUNTIME_DIR", dir.path().join("runtime")).env("DOXA_HOME", &home)
                .env_remove("DOXA_SESSION_BUDGET_USD").current_dir(dir.path()).output().unwrap();
            let shown = String::from_utf8_lossy(&output.stderr);
            assert!(!output.status.success());
            if reason.is_empty() {
                assert_eq!(fs::read_to_string(&capture).unwrap(), if case == "regular" { "5" } else { "unset" }, "{args:?}: {shown}");
            } else {
                assert!(!capture.exists(), "{case} {args:?} started a daemon");
                assert!(shown.contains(config.to_str().unwrap()) && shown.contains(reason), "{case} {args:?}: {shown}");
                // Reviewers and limits of a fleet are defaults from this file too.
                for command in ["start", "resume", "preflight"] {
                    let fleet = Command::new(env!("CARGO_BIN_EXE_doxa-rs")).args(["fleet", command, "run"])
                        .env("DOXA_HOME", &home).current_dir(dir.path()).output().unwrap();
                    assert!(String::from_utf8_lossy(&fleet.stderr).contains(reason), "{case} fleet {command}");
                }
            }
        }
    }
}
