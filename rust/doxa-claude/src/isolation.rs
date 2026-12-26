//! Private Claude Code profiles and approved artifact snapshots.
use serde_json::Value;
use std::{
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};
fn unsafe_path() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "unsafe Claude isolation path",
    )
}
pub fn config_dir() -> PathBuf {
    if let Some(home) = std::env::var_os("DOXA_ISOLATION_HOME") {
        return PathBuf::from(home).join("claude");
    }
    std::env::var_os("DOXA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".doxa")
        })
        .join("claude-cli")
}
pub fn user_config_base() -> PathBuf {
    std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".claude")
        })
}
fn directory(path: &Path) -> io::Result<()> {
    if !path.is_absolute() {
        return Err(unsafe_path());
    }
    if !path.exists() {
        fs::DirBuilder::new().recursive(true).mode(0o700).create(path)?;
    }
    let m = fs::symlink_metadata(path)?;
    if !m.is_dir() || m.uid() != unsafe { libc::geteuid() } {
        return Err(unsafe_path());
    }
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
}
fn bytes(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    bytes_with_mode(path, limit, 0)
}
fn bytes_with_mode(path: &Path, limit: u64, forbidden_mode: u32) -> io::Result<Vec<u8>> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let m = file.metadata()?;
    if !m.is_file() || m.uid() != unsafe { libc::geteuid() } || m.nlink() != 1
        || m.len() > limit || m.mode() & forbidden_mode != 0 {
        return Err(unsafe_path());
    }
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(unsafe_path());
    }
    Ok(bytes)
}
/// A file that only its owner can read.
pub(crate) fn private_bytes(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    bytes_with_mode(path, limit, 0o077)
}
fn write(path: &Path, data: &[u8]) -> io::Result<()> {
    directory(path.parent().ok_or_else(unsafe_path)?)?;
    let mut file = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
    file.as_file()
        .set_permissions(fs::Permissions::from_mode(0o600))?;
    file.write_all(data)?;
    file.as_file().sync_all()?;
    file.persist(path).map_err(|e| e.error)?;
    Ok(())
}
const CLI_AUTH_PROFILE: &str = ".doxa-cli-auth-profile";

fn cli_auth_profile(base: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(base.join(CLI_AUTH_PROFILE)) {
        Ok(meta) if meta.is_file() && meta.uid() == unsafe { libc::geteuid() }
            && meta.nlink() == 1 && meta.mode() & 0o077 == 0 => Ok(true),
        Ok(_) => Err(unsafe_path()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// A read-only check for status probes. An old snapshot is never login evidence.
pub fn auth_profile_ready() -> bool {
    let base = config_dir();
    fs::symlink_metadata(&base).is_ok_and(|meta| {
        meta.is_dir() && meta.uid() == unsafe { libc::geteuid() }
    }) && cli_auth_profile(&base).unwrap_or(false)
}

/// Migrate only the old private profile. Keep its path so Claude's retained
/// sessions still resume. Claude Code creates and manages all future auth.
pub fn prepare_profile() -> io::Result<PathBuf> {
    let base = config_dir();
    if let Ok(host) = fs::canonicalize(user_config_base()) {
        if fs::canonicalize(&base).is_ok_and(|private| private == host) {
            return Err(unsafe_path());
        }
    }
    directory(&base)?;
    if cli_auth_profile(&base)? {
        return Ok(base);
    }
    let lock = OpenOptions::new().read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(&base)?;
    doxa_state::lock_exclusive_with_timeout(&lock, std::time::Duration::from_secs(5))?;
    if !cli_auth_profile(&base)? {
        // Prior releases put a host credential copy here. Unlink it without
        // opening it or signing out of the account used by the host CLI.
        match fs::remove_file(base.join(".credentials.json")) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        write(&base.join(CLI_AUTH_PROFILE), b"")?;
    }
    Ok(base)
}

struct ArtifactPolicy {
    plugin: bool,
    root: PathBuf,
    external_roots: Vec<PathBuf>,
}
impl ArtifactPolicy {
    fn new(source: &Path, plugin: bool, external_roots: &[PathBuf]) -> io::Result<Self> {
        let root = fs::canonicalize(source)?;
        let meta = fs::metadata(&root)?;
        if !meta.is_dir() || meta.uid() != unsafe { libc::geteuid() }
            || external_roots.len() > 16 {
            return Err(unsafe_path());
        }
        let mut approved = Vec::new();
        for path in external_roots {
            if !path.is_absolute() { return Err(unsafe_path()); }
            let real = fs::canonicalize(path)?;
            let meta = fs::metadata(&real)?;
            if !meta.is_dir() || meta.uid() != unsafe { libc::geteuid() }
                || meta.mode() & 0o022 != 0 {
                return Err(unsafe_path());
            }
            approved.push(real);
        }
        Ok(Self { plugin, root, external_roots: approved })
    }

    fn resolve(&self, path: &Path) -> io::Result<PathBuf> {
        let real = fs::canonicalize(path)?;
        if self.plugin && !real.starts_with(&self.root)
            && !self.external_roots.iter().any(|root| real.starts_with(root)) {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied,
                "Claude plugin artifact leaves its approved roots"));
        }
        Ok(real)
    }
}

/// External plugin assets require an owner-controlled, per-plugin grant.
/// Personal skills retain their existing one-direction snapshot behavior.
fn plugin_external_roots(config: &Path, key: &str) -> io::Result<Vec<PathBuf>> {
    let raw = match bytes_with_mode(config, doxa_state::MAX_CONFIG_BYTES, 0o022) {
        Ok(raw) => raw,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let config = doxa_state::parse_config(&raw)?;
    let Some(table) = config.get("plugin_external_roots") else { return Ok(Vec::new()); };
    let table = table.as_table().ok_or_else(unsafe_path)?;
    let Some(roots) = table.get(key) else { return Ok(Vec::new()); };
    let roots = roots.as_array().ok_or_else(unsafe_path)?;
    if roots.len() > 16 { return Err(unsafe_path()); }
    roots.iter().map(|value| {
        let path = value.as_str().map(PathBuf::from).ok_or_else(unsafe_path)?;
        if !path.is_absolute() { return Err(unsafe_path()); }
        Ok(path)
    }).collect()
}

fn copy_tree(
    source: &Path,
    dest: &Path,
    policy: &ArtifactPolicy,
    depth: usize,
    budget: &mut u64,
) -> io::Result<()> {
    if depth > 24 {
        return Err(unsafe_path());
    }
    directory(dest)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let name = entry.file_name();
        let name_text = name.to_string_lossy();
        if matches!(name_text.as_ref(), ".git" | ".credentials.json")
            || policy.plugin
                && matches!(
                    name_text.as_ref(),
                    "hooks" | "hooks.json" | ".mcp.json" | "mcp.json"
                )
        {
            continue;
        }
        let src = entry.path();
        let dst = dest.join(name);
        let real = match policy.resolve(&src) {
            Ok(real) => real,
            // A link to something that is gone. The rest is still usable.
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        if real.file_name().is_some_and(|name| name == ".credentials.json") {
            continue;
        }
        let m = fs::metadata(&real)?;
        if m.uid() != unsafe { libc::geteuid() } {
            return Err(unsafe_path());
        }
        if m.is_dir() {
            copy_tree(&real, &dst, policy, depth + 1, budget)?;
        } else if m.is_file() {
            let data = bytes(&real, 4 * 1024 * 1024)?;
            *budget = budget
                .checked_sub(data.len() as u64)
                .ok_or_else(unsafe_path)?;
            write(&dst, &data)?;
            fs::set_permissions(&dst, fs::Permissions::from_mode(0o600 | (m.mode() & 0o111)))?;
        }
    }
    Ok(())
}
fn snapshot(source: &Path, dest: &Path, plugin: bool) -> io::Result<()> {
    snapshot_with_roots(source, dest, plugin, &[])
}
fn snapshot_with_roots(source: &Path, dest: &Path, plugin: bool, roots: &[PathBuf]) -> io::Result<()> {
    let policy = ArtifactPolicy::new(source, plugin, roots)?;
    let parent = dest.parent().ok_or_else(unsafe_path)?;
    directory(parent)?;
    let staging = tempfile::Builder::new()
        .prefix(".snapshot-")
        .tempdir_in(parent)?;
    copy_tree(&policy.root, staging.path(), &policy, 0, &mut (64 * 1024 * 1024))?;
    write(&staging.path().join(".doxa-skills-snapshot"), b"")?;
    if plugin {
        let path = staging.path().join(".claude-plugin/plugin.json");
        if path.exists() {
            let mut manifest: Value =
                serde_json::from_slice(&bytes(&path, 65536)?).map_err(|_| unsafe_path())?;
            let object = manifest.as_object_mut().ok_or_else(unsafe_path)?;
            for key in ["hooks", "mcpServers", "lspServers"] {
                object.remove(key);
            }
            write(&path, &serde_json::to_vec(&manifest)?)?;
        }
    }
    // Native sessions can share this directory across daemon processes.
    // Stage first, then serialize replacing the snapshot with other publishers.
    let lock = OpenOptions::new().read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(parent)?;
    // Removing the previous tree can outlast the interactive state-lock budget.
    doxa_state::lock_exclusive_with_timeout(&lock, std::time::Duration::from_secs(5))?;
    if let Ok(m) = fs::symlink_metadata(dest) {
        if m.file_type().is_symlink() {
            fs::remove_file(dest)?;
        } else if m.is_dir() && dest.join(".doxa-skills-snapshot").exists() {
            fs::remove_dir_all(dest)?;
        } else {
            return Err(unsafe_path());
        }
    }
    fs::rename(staging.path(), dest)?;
    Ok(())
}
pub fn prepare() -> io::Result<PathBuf> {
    fn failed(step: &str, error: io::Error) -> io::Error {
        io::Error::new(error.kind(), format!("{step} ({:?})", error.kind()))
    }

    let base = prepare_profile().map_err(|e| failed("prepare private profile", e))?;
    write(&base.join("settings.json"), b"{}\n")
        .map_err(|e| failed("write private settings", e))?;
    let source = user_config_base().join("skills");
    if source.is_dir() {
        snapshot(&source, &base.join("skills"), false)
            .map_err(|e| failed("snapshot personal skills", e))?;
    }
    Ok(base)
}
pub fn adopted_plugins() -> io::Result<Vec<PathBuf>> {
    if !adoption_enabled() {
        return Ok(vec![]);
    }
    let base = user_config_base();
    let installed: Value = serde_json::from_slice(&bytes(
        &base.join("plugins/installed_plugins.json"),
        1024 * 1024,
    )?)?;
    let settings: Value = serde_json::from_slice(&bytes(&base.join("settings.json"), 65536)?)?;
    let mut result = Vec::new();
    for (key, rows) in installed["plugins"].as_object().into_iter().flatten() {
        if !safe_scope(key) || key == "lore@lore" || settings["enabledPlugins"][key] != true {
            continue;
        }
        let Some(source) = rows[0]["installPath"].as_str().map(PathBuf::from) else {
            continue;
        };
        if !source.is_absolute()
            || !["commands", "skills", "agents"]
                .iter()
                .any(|name| source.join(name).is_dir())
        {
            continue;
        }
        let dest = config_dir().join("adopted-plugins").join(key);
        let roots = plugin_external_roots(&config_dir().parent().unwrap().join("config.toml"), key)?;
        if snapshot_with_roots(&source, &dest, true, &roots).is_ok() {
            result.push(dest);
        }
    }
    Ok(result)
}
/// Same saved preference used by the native UI; staging remains opt-in.
pub fn adoption_enabled() -> bool {
    let config = doxa_state::load_config(&config_dir().parent().unwrap().join("config.toml"));
    let raw = doxa_state::raw_setting(
        std::env::var("DOXA_ADOPT_PLUGINS").ok().as_deref(),
        &config,
        "adopt_plugins",
    );
    !raw.trim().is_empty()
        && !matches!(
            raw.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "no" | "off"
        )
}

/// Read-only approved plugin commands from the user registry. This performs
/// no SDK initialization, plugin code execution, staging, or hook discovery.
pub fn plugin_commands(mut cancelled: impl FnMut() -> bool) -> io::Result<Vec<Value>> {
    if !adoption_enabled() {
        return Ok(Vec::new());
    }
    let base = user_config_base();
    let installed: Value = match bytes(&base.join("plugins/installed_plugins.json"), 1024 * 1024) {
        Ok(raw) => serde_json::from_slice(&raw)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let settings: Value = match bytes(&base.join("settings.json"), 65536) {
        Ok(raw) => serde_json::from_slice(&raw)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => Value::Null,
        Err(error) => return Err(error),
    };
    let mut output = Vec::new();
    for (key, rows) in installed["plugins"].as_object().into_iter().flatten() {
        if cancelled() {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "Plugin inventory cancelled",
            ));
        }
        if !safe_scope(key) || key == "lore@lore" || settings["enabledPlugins"][key] != true {
            continue;
        }
        let Some(source) = rows[0]["installPath"]
            .as_str()
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
        else {
            continue;
        };
        let plugin = key.split('@').next().unwrap_or(key);
        let roots = plugin_external_roots(&config_dir().parent().unwrap().join("config.toml"), key)?;
        let policy = match ArtifactPolicy::new(&source, true, &roots) {
            Ok(policy) => policy,
            Err(_) => continue,
        };
        let commands = match policy.resolve(&source.join("commands")) {
            Ok(path) => path,
            Err(_) => continue,
        };
        for entry in fs::read_dir(commands)
            .into_iter()
            .flatten()
            .flatten()
        {
            if cancelled() {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "Plugin inventory cancelled",
                ));
            }
            let path = entry.path();
            if path.extension().is_none_or(|v| v != "md") {
                continue;
            }
            let Some(name) = path
                .file_stem()
                .and_then(|v| v.to_str())
                .filter(|v| safe_scope(v))
            else {
                continue;
            };
            let raw = match policy.resolve(&path).and_then(|path| bytes(&path, 65536)) {
                Ok(raw) => raw,
                Err(_) => continue,
            };
            let text = String::from_utf8(raw)
                .map_err(|_| io::Error::other("Invalid plugin command text"))?;
            let (summary, usage) = front_matter(&text);
            let full = format!("/{plugin}:{name}");
            if full.len() > 128 {
                continue;
            }
            output.push(
                serde_json::json!({"name":full,"summary":summary,"usage":usage,"plugin":key}),
            );
            if output.len() > 100 {
                return Err(io::Error::other(
                    "Plugin command inventory exceeds 100 entries",
                ));
            }
        }
    }
    output.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    Ok(output)
}
fn safe_scope(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 128
        && !key.starts_with('.')
        && !key.contains("..")
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.@".contains(&b))
}
fn front_matter(text: &str) -> (String, String) {
    let mut description = String::new();
    let mut usage = String::new();
    if !text.starts_with("---\n") {
        return (description, usage);
    }
    for line in text[4..].lines() {
        if line.trim() == "---" {
            break;
        }
        if let Some((key, value)) = line.split_once(':') {
            let value = value.trim().trim_matches(['\'', '"']);
            if value.len() > 1024 || value.chars().any(char::is_control) {
                continue;
            }
            match key.trim() {
                "description" => description = value.into(),
                "argument-hint" => usage = value.into(),
                _ => {}
            }
        }
    }
    (description, usage)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn concurrent_sessions_publish_one_complete_skills_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("skills");
        let target = dir.path().join("private/skills");
        fs::create_dir(&source).unwrap();
        fs::write(source.join("SKILL.md"), "local skill").unwrap();
        for _ in 0..8 {
            let barrier = std::sync::Barrier::new(12);
            std::thread::scope(|scope| {
                let workers: Vec<_> = (0..12).map(|_| scope.spawn(|| {
                    barrier.wait();
                    snapshot(&source, &target, false)
                })).collect();
                for worker in workers {
                    worker.join().unwrap().unwrap();
                }
            });
            assert_eq!(fs::read_to_string(target.join("SKILL.md")).unwrap(), "local skill");
            assert!(target.join(".doxa-skills-snapshot").is_file());
        }
    }

    #[test]
    fn plugin_snapshot_strips_executing_channels_and_copies_links_one_direction() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("plugin");
        let target = dir.path().join("isolated");
        fs::create_dir_all(source.join(".claude-plugin")).unwrap();
        fs::create_dir_all(source.join("hooks")).unwrap();
        fs::create_dir_all(source.join("scripts")).unwrap();
        fs::create_dir_all(source.join("assets")).unwrap();
        fs::write(source.join(".claude-plugin/plugin.json"),br#"{"name":"safe","hooks":"arbitrary-command","mcpServers":{"foreign":{}},"lspServers":{},"description":"approved commands"}"#).unwrap();
        fs::write(source.join("hooks/hooks.json"), "bad").unwrap();
        fs::write(source.join(".mcp.json"), "bad").unwrap();
        fs::write(source.join("scripts/run"), "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(
            source.join("scripts/run"),
            fs::Permissions::from_mode(0o700),
        )
        .unwrap();
        let approved = source.join("assets/approved.md");
        fs::write(&approved, "approved skill").unwrap();
        std::os::unix::fs::symlink(&approved, source.join("approved.md")).unwrap();
        snapshot(&source, &target, true).unwrap();
        assert!(!target.join("hooks").exists());
        assert!(!target.join(".mcp.json").exists());
        let manifest: Value =
            serde_json::from_slice(&fs::read(target.join(".claude-plugin/plugin.json")).unwrap())
                .unwrap();
        assert!(manifest.get("hooks").is_none());
        assert!(manifest.get("mcpServers").is_none());
        assert!(manifest.get("lspServers").is_none());
        assert_eq!(manifest["description"], "approved commands");
        assert!(fs::metadata(target.join("scripts/run")).unwrap().mode() & 0o100 != 0);
        assert!(!fs::symlink_metadata(target.join("approved.md"))
            .unwrap()
            .file_type()
            .is_symlink());
        fs::write(target.join("approved.md"), "model changed copy").unwrap();
        assert_eq!(fs::read_to_string(&approved).unwrap(), "approved skill");
        snapshot(&source, &target, true).unwrap();
        assert_eq!(
            fs::read_to_string(target.join("approved.md")).unwrap(),
            "approved skill"
        );
    }
    #[test]
    fn plugin_external_assets_require_an_explicit_root_and_publish_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("plugin");
        let approved = dir.path().join("approved-assets");
        let unrelated = dir.path().join("approved-assets-other");
        let target = dir.path().join("isolated");
        for path in [&source, &approved, &unrelated] {
            fs::create_dir(path).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
        }
        fs::create_dir(source.join("skills")).unwrap();
        fs::write(approved.join("SKILL.md"), "explicitly approved external skill").unwrap();
        fs::write(unrelated.join("private.md"), "SYNTHETIC-PRIVATE-SENTINEL").unwrap();
        let link = source.join("skills/external");
        std::os::unix::fs::symlink(&approved, &link).unwrap();

        assert!(snapshot(&source, &target, true).is_err());
        assert!(!target.exists(), "unapproved bytes must not be published");
        snapshot_with_roots(&source, &target, true, &[approved.clone()]).unwrap();
        assert_eq!(fs::read_to_string(target.join("skills/external/SKILL.md")).unwrap(),
            "explicitly approved external skill");
        assert!(!fs::symlink_metadata(target.join("skills/external")).unwrap().file_type().is_symlink());

        // A common textual prefix is not an approved directory component.
        std::os::unix::fs::symlink(unrelated.join("private.md"), source.join("private.md")).unwrap();
        assert!(snapshot_with_roots(&source, &target, true, &[approved]).is_err());
        assert!(!target.join("private.md").exists());
        assert_eq!(fs::read_to_string(target.join("skills/external/SKILL.md")).unwrap(),
            "explicitly approved external skill", "a failed replacement preserves the old snapshot");
        fs::set_permissions(&unrelated, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(ArtifactPolicy::new(&source, true, &[unrelated]).is_err());
    }

    #[test]
    fn personal_skill_snapshot_keeps_external_one_direction_copies() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("skills");
        let target = dir.path().join("copy");
        fs::create_dir(&source).unwrap();
        let external = dir.path().join("personal.md");
        fs::write(&external, "personal skill").unwrap();
        std::os::unix::fs::symlink(&external, source.join("SKILL.md")).unwrap();
        snapshot(&source, &target, false).unwrap();
        fs::write(target.join("SKILL.md"), "isolated edit").unwrap();
        assert_eq!(fs::read_to_string(external).unwrap(), "personal skill");
    }

    #[test]
    fn plugin_external_grants_are_per_plugin_and_owner_controlled() {
        let dir = tempfile::tempdir().unwrap();
        let approved = dir.path().join("assets");
        fs::create_dir(&approved).unwrap();
        let config = dir.path().join("config.toml");
        let path = serde_json::to_string(approved.to_str().unwrap()).unwrap();
        fs::write(&config, format!("[plugin_external_roots]\n\"safe@market\" = [{path}]\n")).unwrap();
        fs::set_permissions(&config, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(plugin_external_roots(&config, "safe@market").unwrap(), vec![approved]);
        assert!(plugin_external_roots(&config, "other@market").unwrap().is_empty());
        fs::set_permissions(&config, fs::Permissions::from_mode(0o666)).unwrap();
        assert!(plugin_external_roots(&config, "safe@market").is_err());
        fs::set_permissions(&config, fs::Permissions::from_mode(0o600)).unwrap();
        fs::write(&config, "[plugin_external_roots]\n\"safe@market\" = [\"../relative\"]\n").unwrap();
        assert!(plugin_external_roots(&config, "safe@market").is_err());
    }

    #[test]
    fn a_link_to_a_removed_skill_does_not_end_the_snapshot() {
        let root = tempfile::tempdir().unwrap();
        let (source, dest) = (root.path().join("skills"), root.path().join("private/skills"));
        fs::create_dir_all(source.join("kept")).unwrap();
        fs::write(source.join("kept/SKILL.md"), "kept").unwrap();
        std::os::unix::fs::symlink(root.path().join("removed"), source.join("gone")).unwrap();
        snapshot(&source, &dest, false).unwrap();
        assert_eq!(fs::read_to_string(dest.join("kept/SKILL.md")).unwrap(), "kept");
        assert!(fs::symlink_metadata(dest.join("gone")).is_err());
    }
    #[test]
    fn snapshot_never_deletes_unowned_directory_or_reads_special_file() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        let target = dir.path().join("target");
        fs::create_dir(&source).unwrap();
        fs::create_dir(&target).unwrap();
        fs::write(target.join("not-ours"), "keep").unwrap();
        assert!(snapshot(&source, &target, false).is_err());
        assert_eq!(fs::read_to_string(target.join("not-ours")).unwrap(), "keep");
        assert!(bytes(Path::new("/dev/zero"), 10).is_err());
        assert!(!safe_scope("safe..collision"));
        assert_eq!(
            front_matter("---\ndescription: 'A useful command'\nargument-hint: TASK\n---\nRun it"),
            ("A useful command".into(), "TASK".into())
        );
    }
}
