//! Confined workspace filesystem tools (Read, Write, Edit, Glob, Grep, legacy workspace_read).

use crate::output::{floor_char_boundary, truncate_middle_utf8, MAX_DETAIL_BYTES};
use crate::{as_opt_usize, ScrubFn, ToolOutcome};
use doxa_vendors::credentials::{is_credential_file, is_credential_path};
use regex::RegexBuilder;
use serde_json::{json, Map, Value};
use std::collections::HashSet;
use std::ffi::{CStr, CString, OsStr, OsString};
use std::fs::{File, Metadata, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

const MAX_PATH_COMPONENTS: usize = 32;
const MAX_PATH_BYTES: usize = 1024;
const MAX_READ_FILE_BYTES: usize = 2 * 1024 * 1024;
const MAX_WRITE_FILE_BYTES: usize = 1024 * 1024;
const MAX_GREP_FILE_BYTES: usize = 1024 * 1024;
const DEFAULT_READ_LINES: usize = 2000;
const MAX_READ_LINES: usize = 2000;
const MAX_SCAN_ENTRIES: usize = 10_000;
const MAX_GLOB_MATCHES: usize = 500;
const DEFAULT_GREP_RESULTS: usize = 50;
const MAX_GREP_RESULTS: usize = 200;
const MAX_GREP_LINE_BYTES: usize = 2000;
const MAX_REGEX_COMPILED_SIZE: usize = 1024 * 1024;
const LEGACY_MAX_READ_BYTES: u64 = 64 * 1024;
const LEGACY_MAX_COMPONENTS: usize = 16;

static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(0);

pub struct WorkspaceFs {
    root: PathBuf,
    logical_root: PathBuf,
    read_inodes: Mutex<HashSet<(PathBuf, u64, u64)>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DirEntryKind {
    File,
    Dir,
    Symlink,
    Other,
}

struct DirHandle(*mut libc::DIR);

impl Drop for DirHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` is an owned directory stream returned by `fdopendir`.
            unsafe {
                libc::closedir(self.0);
            }
        }
    }
}

struct TempUnlinkGuard<'a> {
    parent: &'a File,
    name: CString,
    armed: bool,
}

impl<'a> TempUnlinkGuard<'a> {
    fn new(parent: &'a File, name: CString) -> Self {
        Self {
            parent,
            name,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TempUnlinkGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            // SAFETY: `parent` is a live directory fd and `name` is a NUL-terminated child entry.
            unsafe {
                libc::unlinkat(self.parent.as_raw_fd(), self.name.as_ptr(), 0);
            }
        }
    }
}

enum OpenPathError {
    NotFound,
    Refused(String),
}

impl OpenPathError {
    fn from_io(err: io::Error, action: &str) -> Self {
        if err.kind() == io::ErrorKind::NotFound {
            Self::NotFound
        } else {
            Self::Refused(format!("{action}: {err}"))
        }
    }
}

fn has_normal_component(path: &Path) -> bool {
    path.components().any(|c| matches!(c, Component::Normal(_)))
}

/// Reject sensitive files and directories regardless of depth while allowing
/// benign dotfiles such as `.gitignore` or `.github/workflows/...`.
fn is_denied_component(name: &OsStr) -> bool {
    let Some(s) = name.to_str() else {
        return true;
    };
    matches!(
        s,
        ".git"
            | ".doxa"
            | ".env"
            | "credentials.json"
            | "decision-credentials.json"
            | ".ssh"
            | ".aws"
            | ".gnupg"
            | ".npmrc"
            | ".netrc"
            | ".pypirc"
            | ".docker"
    ) || s.starts_with(".env.")
        || s.starts_with("id_rsa")
        || s.starts_with("id_ed25519")
        || s.ends_with(".pem")
        || s.ends_with(".key")
}

fn is_denied_rel_path(rel: &Path) -> bool {
    rel.components().any(|c| match c {
        Component::Normal(name) => is_denied_component(name),
        _ => true,
    })
}

fn to_cstring(name: &OsStr) -> io::Result<CString> {
    CString::new(name.as_bytes()).map_err(|_| io::Error::from_raw_os_error(libc::EINVAL))
}

fn open_root_dir(root: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(root)
}

#[cfg(target_os = "linux")]
fn openat2_beneath(root: &File, rel: &Path, flags: i32) -> io::Result<Option<File>> {
    #[repr(C)]
    struct OpenHow {
        flags: u64,
        mode: u64,
        resolve: u64,
    }
    const RESOLVE_NO_MAGICLINKS: u64 = 0x02;
    const RESOLVE_NO_SYMLINKS: u64 = 0x04;
    const RESOLVE_BENEATH: u64 = 0x08;

    let c_rel = to_cstring(rel.as_os_str())?;
    let how = OpenHow {
        flags: flags as u64,
        mode: 0,
        resolve: RESOLVE_BENEATH | RESOLVE_NO_MAGICLINKS | RESOLVE_NO_SYMLINKS,
    };
    // SAFETY: `root` is an open directory fd, `c_rel` is NUL-terminated, and `how` matches kernel `open_how`.
    let fd = unsafe {
        libc::syscall(
            libc::SYS_openat2,
            root.as_raw_fd(),
            c_rel.as_ptr(),
            &how as *const OpenHow,
            std::mem::size_of::<OpenHow>(),
        )
    };
    if fd >= 0 {
        // SAFETY: positive syscall return is a newly owned fd.
        return Ok(Some(unsafe { File::from_raw_fd(fd as i32) }));
    }
    let err = io::Error::last_os_error();
    if err.raw_os_error() == Some(libc::ENOSYS) {
        return Ok(None);
    }
    Err(err)
}

fn openat_walk(root: &File, rel: &Path, leaf_flags: i32) -> io::Result<File> {
    let parts: Vec<&OsStr> = rel
        .components()
        .map(|c| match c {
            Component::Normal(s) => Ok(s),
            _ => Err(io::Error::from_raw_os_error(libc::EINVAL)),
        })
        .collect::<io::Result<_>>()?;
    if parts.is_empty() {
        return root.try_clone();
    }
    let mut cur = root.try_clone()?;
    for (idx, part) in parts.iter().enumerate() {
        let last = idx + 1 == parts.len();
        let flags = if last {
            leaf_flags | libc::O_NOFOLLOW | libc::O_CLOEXEC
        } else {
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC
        };
        let c_part = to_cstring(part)?;
        // SAFETY: `cur` is a live directory fd and `c_part` is a valid C string.
        let fd = unsafe { libc::openat(cur.as_raw_fd(), c_part.as_ptr(), flags) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: positive `openat` return is a newly owned fd.
        cur = unsafe { File::from_raw_fd(fd) };
    }
    Ok(cur)
}

fn open_beneath(root: &File, rel: &Path, leaf_flags: i32) -> io::Result<File> {
    if rel.as_os_str().is_empty() {
        return root.try_clone();
    }
    #[cfg(target_os = "linux")]
    if let Some(file) = openat2_beneath(root, rel, leaf_flags | libc::O_NOFOLLOW | libc::O_CLOEXEC)? {
        return Ok(file);
    }
    openat_walk(root, rel, leaf_flags)
}

fn open_or_create_parent_dir(root: &File, rel_parent: &Path) -> io::Result<File> {
    if rel_parent.as_os_str().is_empty() {
        return root.try_clone();
    }
    let dir_flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    match open_beneath(root, rel_parent, dir_flags) {
        Ok(dir) => return Ok(dir),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let mut cur = root.try_clone()?;
    for comp in rel_parent.components() {
        let Component::Normal(part) = comp else {
            return Err(io::Error::from_raw_os_error(libc::EINVAL));
        };
        let c_part = to_cstring(part)?;
        // SAFETY: `cur` is a live directory fd and `c_part` is NUL-terminated.
        let mut fd = unsafe { libc::openat(cur.as_raw_fd(), c_part.as_ptr(), dir_flags) };
        if fd < 0 && io::Error::last_os_error().kind() == io::ErrorKind::NotFound {
            // SAFETY: `cur` is a live directory fd and `c_part` is NUL-terminated.
            if unsafe { libc::mkdirat(cur.as_raw_fd(), c_part.as_ptr(), 0o755) } != 0
                && io::Error::last_os_error().kind() != io::ErrorKind::AlreadyExists
            {
                return Err(io::Error::last_os_error());
            }
            fd = unsafe { libc::openat(cur.as_raw_fd(), c_part.as_ptr(), dir_flags) };
        }
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: positive `openat` return is a newly owned fd.
        cur = unsafe { File::from_raw_fd(fd) };
    }
    Ok(cur)
}

fn fstatat_nofollow(dir: &File, c_name: &CStr) -> io::Result<libc::stat> {
    let mut st = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: `dir` is a live directory fd, `c_name` is NUL-terminated, `st` is valid writable memory.
    if unsafe {
        libc::fstatat(
            dir.as_raw_fd(),
            c_name.as_ptr(),
            st.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fstatat` succeeded and initialized `st`.
    Ok(unsafe { st.assume_init() })
}

fn split_parent_leaf(rel: &Path) -> Result<(&Path, &OsStr), &'static str> {
    let parent = rel.parent().unwrap_or_else(|| Path::new(""));
    let leaf = rel.file_name().ok_or("missing file name")?;
    Ok((parent, leaf))
}

fn read_bounded_utf8_file(file: &mut File, max_bytes: usize) -> Result<String, String> {
    let mut bytes = Vec::new();
    file.take(max_bytes as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("failed reading file: {e}"))?;
    if bytes.len() > max_bytes {
        return Err(format!("file exceeds {max_bytes} byte limit"));
    }
    if bytes.contains(&0) {
        return Err("binary file omitted".to_owned());
    }
    String::from_utf8(bytes).map_err(|_| "file is not valid UTF-8".to_owned())
}

fn create_temp_file_in(parent: &File, mode: u32) -> io::Result<(File, CString)> {
    let pid = std::process::id();
    for _ in 0..16 {
        let seq = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
        let name = format!(".doxa-tmp-{pid}-{seq}");
        let c_name = CString::new(name).expect("temp filename has no NUL");
        let flags = libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        // SAFETY: `parent` is a live directory fd and `c_name` is NUL-terminated.
        let fd = unsafe { libc::openat(parent.as_raw_fd(), c_name.as_ptr(), flags, mode) };
        if fd >= 0 {
            // SAFETY: positive `openat` return is a newly owned fd.
            return Ok((unsafe { File::from_raw_fd(fd) }, c_name));
        }
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::AlreadyExists {
            return Err(err);
        }
    }
    Err(io::Error::from_raw_os_error(libc::EEXIST))
}

fn atomic_replace_in_dir(
    parent: &File,
    leaf_c: &CStr,
    bytes: &[u8],
    mode: u32,
    expected_existing_id: Option<(u64, u64)>,
) -> io::Result<(u64, u64)> {
    let (mut tmp, tmp_name) = create_temp_file_in(parent, mode)?;
    let mut guard = TempUnlinkGuard::new(parent, tmp_name.clone());

    // Apply exact permission bits unaffected by umask when preserving mode.
    // SAFETY: `tmp` is a live owned file fd.
    if unsafe { libc::fchmod(tmp.as_raw_fd(), mode as libc::mode_t) } != 0 {
        return Err(io::Error::last_os_error());
    }
    tmp.write_all(bytes)?;
    tmp.sync_data()?;
    let tmp_meta = tmp.metadata()?;
    let new_id = (tmp_meta.dev(), tmp_meta.ino());
    drop(tmp);

    if let Some((exp_dev, exp_ino)) = expected_existing_id {
        let st = fstatat_nofollow(parent, leaf_c)?;
        if (st.st_mode & libc::S_IFMT) != libc::S_IFREG {
            return Err(io::Error::from_raw_os_error(libc::ELOOP));
        }
        #[allow(clippy::useless_conversion)]
        let cur_dev = u64::try_from(st.st_dev).map_err(|_| io::Error::from_raw_os_error(libc::EIO))?;
        #[allow(clippy::useless_conversion)]
        let cur_ino = u64::try_from(st.st_ino).map_err(|_| io::Error::from_raw_os_error(libc::EIO))?;
        if (cur_dev, cur_ino) != (exp_dev, exp_ino) {
            return Err(io::Error::other(
                "target file changed concurrently during edit",
            ));
        }
    }

    // SAFETY: both entries are single child names inside the same opened directory fd.
    if unsafe {
        libc::renameat(
            parent.as_raw_fd(),
            tmp_name.as_ptr(),
            parent.as_raw_fd(),
            leaf_c.as_ptr(),
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    guard.disarm();
    Ok(new_id)
}

fn clear_errno() {
    #[cfg(target_os = "linux")]
    // SAFETY: `__errno_location` returns a valid thread-local pointer on Linux.
    unsafe {
        *libc::__errno_location() = 0;
    }
    #[cfg(target_os = "macos")]
    // SAFETY: `__error` returns a valid thread-local pointer on macOS.
    unsafe {
        *libc::__error() = 0;
    }
}

fn stat_entry_kind(dir: &File, c_name: &CStr) -> DirEntryKind {
    let Ok(st) = fstatat_nofollow(dir, c_name) else {
        return DirEntryKind::Other;
    };
    match st.st_mode & libc::S_IFMT {
        libc::S_IFREG => DirEntryKind::File,
        libc::S_IFDIR => DirEntryKind::Dir,
        libc::S_IFLNK => DirEntryKind::Symlink,
        _ => DirEntryKind::Other,
    }
}

fn read_dir_entries(dir: &File) -> io::Result<Vec<(OsString, DirEntryKind)>> {
    // SAFETY: `dir` is a live directory fd; `F_DUPFD_CLOEXEC` creates a fresh fd for `fdopendir`.
    let dup_fd = unsafe { libc::fcntl(dir.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) };
    if dup_fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `dup_fd` is newly owned and refers to a directory.
    let raw_dir = unsafe { libc::fdopendir(dup_fd) };
    if raw_dir.is_null() {
        let err = io::Error::last_os_error();
        // SAFETY: `fdopendir` failed so `dup_fd` is still owned by us.
        unsafe {
            libc::close(dup_fd);
        }
        return Err(err);
    }
    let handle = DirHandle(raw_dir);
    let mut entries = Vec::new();
    loop {
        clear_errno();
        // SAFETY: `handle.0` is an active `DIR*` stream.
        let dirent = unsafe { libc::readdir(handle.0) };
        if dirent.is_null() {
            let err = io::Error::last_os_error();
            if err.raw_os_error().unwrap_or(0) != 0 {
                return Err(err);
            }
            break;
        }
        // SAFETY: `d_name` is a valid NUL-terminated buffer inside `dirent`.
        let c_name = unsafe { CStr::from_ptr((*dirent).d_name.as_ptr()) };
        let bytes = c_name.to_bytes();
        if bytes == b"." || bytes == b".." {
            continue;
        }
        let kind = match unsafe { (*dirent).d_type } {
            libc::DT_REG => DirEntryKind::File,
            libc::DT_DIR => DirEntryKind::Dir,
            libc::DT_LNK => DirEntryKind::Symlink,
            libc::DT_UNKNOWN => stat_entry_kind(dir, c_name),
            _ => DirEntryKind::Other,
        };
        entries.push((OsStr::from_bytes(bytes).to_os_string(), kind));
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(entries)
}

fn match_segment(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_pi, mut star_ti) = (None, 0usize);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_pi = Some(pi);
            star_ti = ti;
            pi += 1;
        } else if let Some(sp) = star_pi {
            star_ti += 1;
            ti = star_ti;
            pi = sp + 1;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn validate_glob_pattern(pattern: &str) -> Result<Vec<&str>, &'static str> {
    if pattern.is_empty() || pattern.len() > MAX_PATH_BYTES || pattern.as_bytes().contains(&0) {
        return Err("invalid glob pattern");
    }
    let trimmed = pattern.strip_prefix("./").unwrap_or(pattern);
    if trimmed.starts_with('/') {
        return Err("glob pattern must be relative");
    }
    let segs: Vec<&str> = trimmed.split('/').filter(|s| !s.is_empty() && *s != ".").collect();
    if segs.is_empty() || segs.len() > MAX_PATH_COMPONENTS || segs.contains(&"..") {
        return Err("invalid glob pattern");
    }
    Ok(segs)
}

fn glob_matches_segments(pat_segs: &[&str], rel: &Path) -> bool {
    let path_segs: Vec<&str> = rel
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => s.to_str(),
            _ => None,
        })
        .collect();
    let (mut pi, mut si) = (0usize, 0usize);
    let (mut star_pi, mut star_si) = (None, 0usize);
    while si < path_segs.len() {
        if pi < pat_segs.len() && pat_segs[pi] == "**" {
            while pi + 1 < pat_segs.len() && pat_segs[pi + 1] == "**" {
                pi += 1;
            }
            star_pi = Some(pi);
            star_si = si;
            pi += 1;
        } else if pi < pat_segs.len() && match_segment(pat_segs[pi], path_segs[si]) {
            pi += 1;
            si += 1;
        } else if let Some(sp) = star_pi {
            star_si += 1;
            si = star_si;
            pi = sp + 1;
        } else {
            return false;
        }
    }
    while pi < pat_segs.len() && pat_segs[pi] == "**" {
        pi += 1;
    }
    pi == pat_segs.len()
}

fn fs_err(summary: impl Into<String>, error_code: &'static str, category: &'static str) -> ToolOutcome {
    let msg = summary.into();
    ToolOutcome::err(
        msg.clone(),
        json!({"is_error": true, "error": error_code, "message": msg}),
        Some(category),
    )
}

fn walk_dirfd<F>(
    dir: &File,
    sub_rel: &Path,
    depth: usize,
    scanned: &mut usize,
    truncated: &mut bool,
    on_file: &mut F,
) -> Result<(), ()>
where
    F: FnMut(&File, &OsStr, &Path) -> Result<bool, ()>,
{
    if depth > MAX_PATH_COMPONENTS || *scanned >= MAX_SCAN_ENTRIES {
        if *scanned >= MAX_SCAN_ENTRIES {
            *truncated = true;
        }
        return Ok(());
    }
    let Ok(entries) = read_dir_entries(dir) else {
        return Ok(());
    };
    for (name, kind) in entries {
        if *scanned >= MAX_SCAN_ENTRIES {
            *truncated = true;
            break;
        }
        *scanned += 1;
        if is_denied_component(&name) || kind == DirEntryKind::Symlink || kind == DirEntryKind::Other {
            continue;
        }
        let child_rel = sub_rel.join(&name);
        match kind {
            DirEntryKind::File => {
                let keep_going = on_file(dir, &name, &child_rel)?;
                if !keep_going {
                    *truncated = true;
                    break;
                }
            }
            DirEntryKind::Dir => {
                let Ok(c_name) = to_cstring(&name) else {
                    continue;
                };
                let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
                // SAFETY: `dir` is a live directory fd and `c_name` is a single NUL-terminated child entry.
                let fd = unsafe { libc::openat(dir.as_raw_fd(), c_name.as_ptr(), flags) };
                if fd < 0 {
                    continue;
                }
                // SAFETY: positive `openat` return is a newly owned directory fd.
                let child_dir = unsafe { File::from_raw_fd(fd) };
                walk_dirfd(&child_dir, &child_rel, depth + 1, scanned, truncated, on_file)?;
                if *truncated {
                    break;
                }
            }
            DirEntryKind::Symlink | DirEntryKind::Other => {}
        }
    }
    Ok(())
}

impl WorkspaceFs {
    pub fn new(root: impl Into<PathBuf>, logical_root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            logical_root: logical_root.into(),
            read_inodes: Mutex::new(HashSet::new()),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn read_inodes_len(&self) -> usize {
        self.read_inodes.lock().map(|g| g.len()).unwrap_or(0)
    }

    /// Normalize a workspace-relative path or an absolute path under `root`,
    /// `logical_root`, or `"/workspace"` into strictly `Normal` relative components.
    pub fn normalize_relative_path(&self, raw: &str, allow_empty: bool) -> Result<PathBuf, &'static str> {
        if raw.as_bytes().contains(&0) {
            return Err("path contains NUL byte");
        }
        if raw.is_empty() {
            return if allow_empty {
                Ok(PathBuf::new())
            } else {
                Err("path must not be empty")
            };
        }
        let path = Path::new(raw);
        let stripped = if path.is_absolute() {
            let prefixes = [
                self.root.as_path(),
                self.logical_root.as_path(),
                Path::new("/workspace"),
            ];
            prefixes
                .into_iter()
                .filter(|prefix| prefix.is_absolute() && has_normal_component(prefix))
                .find_map(|prefix| path.strip_prefix(prefix).ok())
                .ok_or("absolute path escapes workspace")?
        } else {
            path
        };

        let mut normalized = PathBuf::new();
        let mut count = 0usize;
        for comp in stripped.components() {
            match comp {
                Component::CurDir => {}
                Component::Normal(seg) => {
                    if seg.is_empty() || seg.to_str().is_none() {
                        return Err("invalid path component");
                    }
                    count += 1;
                    if count > MAX_PATH_COMPONENTS {
                        return Err("path exceeds maximum component depth");
                    }
                    normalized.push(seg);
                }
                Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                    return Err("path must not contain '..' or root prefixes");
                }
            }
        }
        if !allow_empty && count == 0 {
            return Err("path must identify a file inside workspace");
        }
        if normalized.as_os_str().len() > MAX_PATH_BYTES {
            return Err("path exceeds maximum byte length");
        }
        Ok(normalized)
    }

    /// Validate `args["path"]` as an acceptable workspace write/edit target.
    pub fn is_valid_write_target(&self, args: &Map<String, Value>) -> Option<PathBuf> {
        let raw = args.get("path").and_then(Value::as_str)?;
        let rel = self.normalize_relative_path(raw, false).ok()?;
        if is_denied_rel_path(&rel) {
            return None;
        }
        Some(rel)
    }

    fn open_checked_regular_file(
        &self,
        rel_path: &Path,
        max_bytes: usize,
    ) -> Result<Result<(File, File, Metadata), OpenPathError>, ()> {
        if is_denied_rel_path(rel_path) {
            return Ok(Err(OpenPathError::Refused(
                "access to sensitive path refused".to_owned(),
            )));
        }
        let root_fd = match open_root_dir(&self.root) {
            Ok(fd) => fd,
            Err(e) => return Ok(Err(OpenPathError::from_io(e, "workspace root unavailable"))),
        };
        let Ok((parent_rel, leaf)) = split_parent_leaf(rel_path) else {
            return Ok(Err(OpenPathError::Refused("invalid file path".to_owned())));
        };
        let parent_dir = match open_beneath(
            &root_fd,
            parent_rel,
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        ) {
            Ok(dir) => dir,
            Err(e) => return Ok(Err(OpenPathError::from_io(e, "cannot open parent directory"))),
        };
        if is_credential_path(&parent_dir, leaf).map_err(|_| ())? {
            return Ok(Err(OpenPathError::Refused(
                "access to credential path refused".to_owned(),
            )));
        }
        let file = match open_beneath(
            &parent_dir,
            Path::new(leaf),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
        ) {
            Ok(f) => f,
            Err(e) => return Ok(Err(OpenPathError::from_io(e, "cannot open file"))),
        };
        let meta = match file.metadata() {
            Ok(m) => m,
            Err(e) => return Ok(Err(OpenPathError::Refused(format!("fstat failed: {e}")))),
        };
        if !meta.is_file() {
            return Ok(Err(OpenPathError::Refused(
                "target is not a regular file".to_owned(),
            )));
        }
        if meta.len() > max_bytes as u64 {
            return Ok(Err(OpenPathError::Refused(format!(
                "file exceeds {max_bytes} byte limit"
            ))));
        }
        if is_credential_file(&file).map_err(|_| ())? {
            return Ok(Err(OpenPathError::Refused(
                "access to credential file refused".to_owned(),
            )));
        }
        Ok(Ok((parent_dir, file, meta)))
    }

    fn record_read_inode(&self, rel_path: PathBuf, dev: u64, ino: u64) {
        if let Ok(mut guard) = self.read_inodes.lock() {
            guard.retain(|(p, _, _)| p != &rel_path);
            guard.insert((rel_path, dev, ino));
        }
    }

    fn update_read_inode_if_tracked(&self, rel_path: &Path, dev: u64, ino: u64) {
        if let Ok(mut guard) = self.read_inodes.lock() {
            if guard.iter().any(|(p, _, _)| p == rel_path) {
                guard.retain(|(p, _, _)| p != rel_path);
                guard.insert((rel_path.to_path_buf(), dev, ino));
            }
        }
    }

    /// Exact legacy `WorkspaceReadGate` semantics for `"workspace_read"`.
    pub fn legacy_read(&self, args: &Map<String, Value>, scrub: ScrubFn<'_>) -> Result<Value, ()> {
        let refused = || Ok(json!({"is_error": true, "error": "workspace_read_refused"}));
        if args.len() != 1 {
            return refused();
        }
        let Some(path) = args.get("path").and_then(Value::as_str) else {
            return refused();
        };
        let parts: Vec<_> = Path::new(path).components().collect();
        if parts.is_empty()
            || parts.len() > LEGACY_MAX_COMPONENTS
            || path.len() > MAX_PATH_BYTES
            || parts.iter().any(|part| {
                !matches!(part, Component::Normal(name) if !name.to_string_lossy().starts_with('.'))
            })
        {
            return refused();
        }
        let Ok(mut file) = open_root_dir(&self.root) else {
            return refused();
        };
        for (index, part) in parts.iter().enumerate() {
            let Component::Normal(name) = part else {
                return refused();
            };
            let last = index + 1 == parts.len();
            if last && is_credential_path(&file, name).map_err(|_| ())? {
                return refused();
            }
            let Ok(c_name) = to_cstring(name) else {
                return refused();
            };
            let flags = libc::O_RDONLY
                | libc::O_NOFOLLOW
                | libc::O_CLOEXEC
                | if last { libc::O_NONBLOCK } else { libc::O_DIRECTORY };
            // SAFETY: `file` is an open directory fd and `c_name` is a valid C string.
            let fd = unsafe { libc::openat(file.as_raw_fd(), c_name.as_ptr(), flags) };
            if fd < 0 {
                if io::Error::last_os_error().kind() == io::ErrorKind::NotFound {
                    return Ok(json!({"is_error": true, "error": "file_not_found"}));
                }
                return refused();
            }
            // SAFETY: positive `openat` return is a newly owned fd.
            file = unsafe { File::from_raw_fd(fd) };
        }
        let Ok(metadata) = file.metadata() else {
            return refused();
        };
        if !metadata.is_file() || metadata.len() > LEGACY_MAX_READ_BYTES {
            return refused();
        }
        if is_credential_file(&file).map_err(|_| ())? {
            return refused();
        }
        let mut bytes = Vec::new();
        if (&mut file)
            .take(LEGACY_MAX_READ_BYTES + 1)
            .read_to_end(&mut bytes)
            .is_err()
        {
            return refused();
        }
        if bytes.len() as u64 > LEGACY_MAX_READ_BYTES {
            return refused();
        }
        let Ok(content) = String::from_utf8(bytes) else {
            return refused();
        };
        let scrubbed = scrub(&content)?;
        Ok(json!({"path": path, "content": scrubbed}))
    }

    pub fn read(&self, args: &Map<String, Value>, scrub: ScrubFn<'_>) -> Result<ToolOutcome, ()> {
        let Some(raw_path) = args.get("path").and_then(Value::as_str) else {
            return Ok(fs_err("path string is required", "invalid_arguments", "fs_invalid_args"));
        };
        let offset = match args.get("offset") {
            None => 1usize,
            Some(_) => match as_opt_usize(args, "offset") {
                Some(n) if n >= 1 => n,
                _ => return Ok(fs_err("offset must be an integer >= 1", "invalid_arguments", "fs_invalid_args")),
            },
        };
        let limit = match args.get("limit") {
            None => DEFAULT_READ_LINES,
            Some(_) => match as_opt_usize(args, "limit") {
                Some(n) if n >= 1 => n.min(MAX_READ_LINES),
                _ => return Ok(fs_err("limit must be an integer >= 1", "invalid_arguments", "fs_invalid_args")),
            },
        };
        let rel_path = match self.normalize_relative_path(raw_path, false) {
            Ok(p) => p,
            Err(msg) => return Ok(fs_err(msg, "workspace_read_refused", "fs_refused")),
        };
        let (_, mut file, meta) = match self.open_checked_regular_file(&rel_path, MAX_READ_FILE_BYTES)? {
            Ok(found) => found,
            Err(OpenPathError::NotFound) => {
                return Ok(fs_err(
                    format!("file not found: {}", rel_path.display()),
                    "file_not_found",
                    "file_not_found",
                ))
            }
            Err(OpenPathError::Refused(msg)) => {
                return Ok(fs_err(msg, "workspace_read_refused", "fs_refused"))
            }
        };

        let raw_text = match read_bounded_utf8_file(&mut file, MAX_READ_FILE_BYTES) {
            Ok(t) => t,
            Err(msg) => return Ok(fs_err(msg, "workspace_read_refused", "fs_refused")),
        };

        // Scrub secrets BEFORE any line slicing or formatting.
        let scrubbed = scrub(&raw_text)?;
        let scrubbed_path = scrub(&rel_path.to_string_lossy())?;
        self.record_read_inode(rel_path, meta.dev(), meta.ino());

        let lines: Vec<&str> = scrubbed.lines().collect();
        let total_lines = lines.len();
        let start_idx = offset.saturating_sub(1);
        let end_idx = start_idx.saturating_add(limit).min(total_lines);
        let mut formatted = String::new();
        if start_idx < total_lines {
            for (idx, line) in lines[start_idx..end_idx].iter().enumerate() {
                if idx > 0 {
                    formatted.push('\n');
                }
                let line_no = start_idx + idx + 1;
                formatted.push_str(&format!("{line_no:>6}\t{line}"));
            }
        }
        let lines_returned = end_idx.saturating_sub(start_idx);
        let (bounded, byte_truncated) = truncate_middle_utf8(&formatted, MAX_DETAIL_BYTES);
        let truncated = end_idx < total_lines || byte_truncated;

        let summary = if lines_returned == 0 {
            format!("Read {scrubbed_path} (0 lines of {total_lines})")
        } else {
            format!(
                "Read {scrubbed_path} (lines {}..{} of {total_lines})",
                start_idx + 1,
                end_idx
            )
        };
        Ok(ToolOutcome {
            is_error: false,
            summary,
            body: json!({
                "path": scrubbed_path,
                "offset": offset,
                "limit": limit,
                "total_lines": total_lines,
                "lines_returned": lines_returned,
                "truncated": truncated,
                "content": bounded,
            }),
            detail: if bounded.is_empty() { None } else { Some(bounded) },
            failure_category: None,
        })
    }

    pub fn write(&self, args: &Map<String, Value>, scrub: ScrubFn<'_>) -> Result<ToolOutcome, ()> {
        let Some(raw_path) = args.get("path").and_then(Value::as_str) else {
            return Ok(fs_err("path string is required", "invalid_arguments", "fs_invalid_args"));
        };
        let Some(content) = args.get("content").and_then(Value::as_str) else {
            return Ok(fs_err("content string is required", "invalid_arguments", "fs_invalid_args"));
        };
        if content.len() > MAX_WRITE_FILE_BYTES {
            return Ok(fs_err(
                format!("content exceeds {MAX_WRITE_FILE_BYTES} byte limit"),
                "write_too_large",
                "fs_refused",
            ));
        }
        let rel_path = match self.normalize_relative_path(raw_path, false) {
            Ok(p) => p,
            Err(msg) => return Ok(fs_err(msg, "workspace_write_refused", "fs_refused")),
        };
        if is_denied_rel_path(&rel_path) {
            return Ok(fs_err(
                "access to sensitive path refused",
                "workspace_write_refused",
                "fs_refused",
            ));
        }
        let Ok(root_fd) = open_root_dir(&self.root) else {
            return Ok(fs_err("workspace root unavailable", "workspace_write_refused", "fs_refused"));
        };
        let Ok((parent_rel, leaf)) = split_parent_leaf(&rel_path) else {
            return Ok(fs_err("invalid file path", "workspace_write_refused", "fs_refused"));
        };
        let parent_dir = match open_or_create_parent_dir(&root_fd, parent_rel) {
            Ok(dir) => dir,
            Err(e) => {
                return Ok(fs_err(
                    format!("cannot prepare parent directory: {e}"),
                    "workspace_write_refused",
                    "fs_refused",
                ))
            }
        };
        if is_credential_path(&parent_dir, leaf).map_err(|_| ())? {
            return Ok(fs_err(
                "access to credential path refused",
                "workspace_write_refused",
                "fs_refused",
            ));
        }
        let Ok(leaf_c) = to_cstring(leaf) else {
            return Ok(fs_err("invalid file name", "workspace_write_refused", "fs_refused"));
        };

        let mode = match fstatat_nofollow(&parent_dir, &leaf_c) {
            Ok(st) => {
                match st.st_mode & libc::S_IFMT {
                    libc::S_IFLNK => {
                        return Ok(fs_err(
                            "refusing to write through symlink",
                            "workspace_write_refused",
                            "fs_refused",
                        ))
                    }
                    libc::S_IFDIR => {
                        return Ok(fs_err(
                            "target path is a directory",
                            "workspace_write_refused",
                            "fs_refused",
                        ))
                    }
                    libc::S_IFREG => {}
                    _ => {
                        return Ok(fs_err(
                            "target path is not a regular file",
                            "workspace_write_refused",
                            "fs_refused",
                        ))
                    }
                }
                let Ok(existing) = open_beneath(
                    &parent_dir,
                    Path::new(leaf),
                    libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
                ) else {
                    return Ok(fs_err(
                        "cannot inspect existing target file",
                        "workspace_write_refused",
                        "fs_refused",
                    ));
                };
                if is_credential_file(&existing).map_err(|_| ())? {
                    return Ok(fs_err(
                        "access to credential file refused",
                        "workspace_write_refused",
                        "fs_refused",
                    ));
                }
                #[allow(clippy::unnecessary_cast)]
                { (st.st_mode & 0o777) as u32 }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => 0o644,
            Err(e) => {
                return Ok(fs_err(
                    format!("cannot inspect target path: {e}"),
                    "workspace_write_refused",
                    "fs_refused",
                ))
            }
        };

        let (new_dev, new_ino) = match atomic_replace_in_dir(
            &parent_dir,
            &leaf_c,
            content.as_bytes(),
            mode,
            None,
        ) {
            Ok(id) => id,
            Err(e) => {
                return Ok(fs_err(
                    format!("write failed: {e}"),
                    "workspace_write_failed",
                    "fs_error",
                ))
            }
        };

        self.update_read_inode_if_tracked(&rel_path, new_dev, new_ino);
        let scrubbed_path = scrub(&rel_path.to_string_lossy())?;
        Ok(ToolOutcome {
            is_error: false,
            summary: format!("Wrote {scrubbed_path} ({} bytes)", content.len()),
            body: json!({
                "path": scrubbed_path,
                "bytes_written": content.len(),
            }),
            detail: None,
            failure_category: None,
        })
    }

    pub fn edit(&self, args: &Map<String, Value>, scrub: ScrubFn<'_>) -> Result<ToolOutcome, ()> {
        let Some(raw_path) = args.get("path").and_then(Value::as_str) else {
            return Ok(fs_err("path string is required", "invalid_arguments", "fs_invalid_args"));
        };
        let Some(old_string) = args.get("old_string").and_then(Value::as_str) else {
            return Ok(fs_err("old_string string is required", "invalid_arguments", "fs_invalid_args"));
        };
        let Some(new_string) = args.get("new_string").and_then(Value::as_str) else {
            return Ok(fs_err("new_string string is required", "invalid_arguments", "fs_invalid_args"));
        };
        let replace_all = match args.get("replace_all") {
            None => false,
            Some(Value::Bool(b)) => *b,
            Some(_) => {
                return Ok(fs_err("replace_all must be a boolean", "invalid_arguments", "fs_invalid_args"))
            }
        };
        if old_string.is_empty() {
            return Ok(fs_err(
                "old_string must not be empty",
                "invalid_arguments",
                "fs_invalid_args",
            ));
        }
        if old_string == new_string {
            return Ok(fs_err(
                "old_string and new_string must differ",
                "invalid_arguments",
                "fs_invalid_args",
            ));
        }

        let rel_path = match self.normalize_relative_path(raw_path, false) {
            Ok(p) => p,
            Err(msg) => return Ok(fs_err(msg, "workspace_edit_refused", "fs_refused")),
        };
        let (parent_dir, mut file, meta) =
            match self.open_checked_regular_file(&rel_path, MAX_READ_FILE_BYTES)? {
                Ok(found) => found,
                Err(OpenPathError::NotFound) => {
                    return Ok(fs_err(
                        format!("file not found: {}", rel_path.display()),
                        "file_not_found",
                        "file_not_found",
                    ))
                }
                Err(OpenPathError::Refused(msg)) => {
                    return Ok(fs_err(msg, "workspace_edit_refused", "fs_refused"))
                }
            };

        let expected_id = (rel_path.clone(), meta.dev(), meta.ino());
        let was_read = self
            .read_inodes
            .lock()
            .map(|guard| guard.contains(&expected_id))
            .unwrap_or(false);
        if !was_read {
            return Ok(fs_err(
                "Read file in this turn before editing",
                "read_before_edit_required",
                "read_before_edit_required",
            ));
        }

        let original = match read_bounded_utf8_file(&mut file, MAX_READ_FILE_BYTES) {
            Ok(text) => text,
            Err(msg) => return Ok(fs_err(msg, "workspace_edit_refused", "fs_refused")),
        };
        let match_count = original.match_indices(old_string).count();
        if match_count == 0 {
            return Ok(fs_err(
                "old_string not found in file",
                "old_string_not_found",
                "edit_no_match",
            ));
        }
        if !replace_all && match_count > 1 {
            return Ok(fs_err(
                format!(
                    "old_string matched {match_count} times; provide more context or set replace_all=true"
                ),
                "old_string_not_unique",
                "edit_ambiguous",
            ));
        }

        let updated = if replace_all {
            original.replace(old_string, new_string)
        } else {
            original.replacen(old_string, new_string, 1)
        };
        if updated.len() > MAX_READ_FILE_BYTES {
            return Ok(fs_err(
                format!("edited file exceeds {MAX_READ_FILE_BYTES} byte limit"),
                "edit_too_large",
                "fs_refused",
            ));
        }

        let leaf = rel_path.file_name().expect("non-empty relative path has leaf");
        let Ok(leaf_c) = to_cstring(leaf) else {
            return Ok(fs_err("invalid file name", "workspace_edit_refused", "fs_refused"));
        };
        let mode = meta.mode() & 0o777;
        let (new_dev, new_ino) = match atomic_replace_in_dir(
            &parent_dir,
            &leaf_c,
            updated.as_bytes(),
            mode,
            Some((meta.dev(), meta.ino())),
        ) {
            Ok(id) => id,
            Err(e) => {
                return Ok(fs_err(
                    format!("edit failed: {e}"),
                    "workspace_edit_failed",
                    "fs_error",
                ))
            }
        };

        self.record_read_inode(rel_path.clone(), new_dev, new_ino);
        let scrubbed_path = scrub(&rel_path.to_string_lossy())?;
        let replacements = if replace_all { match_count } else { 1 };
        Ok(ToolOutcome {
            is_error: false,
            summary: format!(
                "Edited {scrubbed_path} ({replacements} replacement{})",
                if replacements == 1 { "" } else { "s" }
            ),
            body: json!({
                "path": scrubbed_path,
                "replacements": replacements,
            }),
            detail: None,
            failure_category: None,
        })
    }

    fn parse_search_base(
        &self,
        args: &Map<String, Value>,
        refused_code: &'static str,
    ) -> Result<PathBuf, ToolOutcome> {
        let base_rel = match args.get("path") {
            None => PathBuf::new(),
            Some(Value::String(raw)) => self
                .normalize_relative_path(raw, true)
                .map_err(|msg| fs_err(msg, refused_code, "fs_refused"))?,
            Some(_) => {
                return Err(fs_err(
                    "path must be a string",
                    "invalid_arguments",
                    "fs_invalid_args",
                ))
            }
        };
        if !base_rel.as_os_str().is_empty() && is_denied_rel_path(&base_rel) {
            return Err(fs_err(
                "access to sensitive path refused",
                refused_code,
                "fs_refused",
            ));
        }
        Ok(base_rel)
    }

    pub fn glob(&self, args: &Map<String, Value>, scrub: ScrubFn<'_>) -> Result<ToolOutcome, ()> {
        let Some(pattern) = args.get("pattern").and_then(Value::as_str) else {
            return Ok(fs_err("pattern string is required", "invalid_arguments", "fs_invalid_args"));
        };
        let pat_segs = match validate_glob_pattern(pattern) {
            Ok(segs) => segs,
            Err(msg) => return Ok(fs_err(msg, "invalid_arguments", "fs_invalid_args")),
        };
        let base_rel = match self.parse_search_base(args, "workspace_glob_refused") {
            Ok(p) => p,
            Err(outcome) => return Ok(outcome),
        };
        let Ok(root_fd) = open_root_dir(&self.root) else {
            return Ok(fs_err("workspace root unavailable", "workspace_glob_refused", "fs_refused"));
        };
        let base_dir = match open_beneath(
            &root_fd,
            &base_rel,
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        ) {
            Ok(dir) => dir,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Ok(fs_err("search path not found", "file_not_found", "file_not_found"))
            }
            Err(e) => {
                return Ok(fs_err(
                    format!("cannot open search path: {e}"),
                    "workspace_glob_refused",
                    "fs_refused",
                ))
            }
        };

        let mut scanned = 0usize;
        let mut truncated = false;
        let mut matches = Vec::new();
        walk_dirfd(
            &base_dir,
            Path::new(""),
            0,
            &mut scanned,
            &mut truncated,
            &mut |parent_dir, name, sub_rel| {
                if is_credential_path(parent_dir, name).map_err(|_| ())? {
                    return Ok(true);
                }
                if glob_matches_segments(&pat_segs, sub_rel) {
                    let ws_rel = if base_rel.as_os_str().is_empty() {
                        sub_rel.to_path_buf()
                    } else {
                        base_rel.join(sub_rel)
                    };
                    let scrubbed = scrub(&ws_rel.to_string_lossy())?;
                    matches.push(scrubbed);
                    if matches.len() >= MAX_GLOB_MATCHES {
                        return Ok(false);
                    }
                }
                Ok(true)
            },
        )?;

        let detail_text = matches.join("\n");
        let (bounded_detail, _) = truncate_middle_utf8(&detail_text, MAX_DETAIL_BYTES);
        Ok(ToolOutcome {
            is_error: false,
            summary: format!(
                "Found {} matching file{}",
                matches.len(),
                if matches.len() == 1 { "" } else { "s" }
            ),
            body: json!({
                "matches": matches,
                "count": matches.len(),
                "scanned": scanned,
                "truncated": truncated,
            }),
            detail: if bounded_detail.is_empty() {
                None
            } else {
                Some(bounded_detail)
            },
            failure_category: None,
        })
    }

    pub fn grep(&self, args: &Map<String, Value>, scrub: ScrubFn<'_>) -> Result<ToolOutcome, ()> {
        let Some(raw_pattern) = args.get("pattern").and_then(Value::as_str) else {
            return Ok(fs_err("pattern string is required", "invalid_arguments", "fs_invalid_args"));
        };
        if raw_pattern.is_empty() {
            return Ok(fs_err(
                "pattern must not be empty",
                "invalid_arguments",
                "fs_invalid_args",
            ));
        }
        let regex = match RegexBuilder::new(raw_pattern)
            .size_limit(MAX_REGEX_COMPILED_SIZE)
            .build()
        {
            Ok(re) => re,
            Err(e) => {
                return Ok(fs_err(
                    format!("invalid regex pattern: {e}"),
                    "invalid_regex",
                    "fs_invalid_args",
                ))
            }
        };
        let glob_filter = match args.get("glob") {
            None => None,
            Some(Value::String(g)) => {
                let segs = match validate_glob_pattern(g) {
                    Ok(segs) => segs,
                    Err(msg) => return Ok(fs_err(msg, "invalid_arguments", "fs_invalid_args")),
                };
                Some((g.contains('/'), segs))
            }
            Some(_) => {
                return Ok(fs_err("glob must be a string", "invalid_arguments", "fs_invalid_args"))
            }
        };
        let max_results = match args.get("max_results") {
            None => DEFAULT_GREP_RESULTS,
            Some(_) => match as_opt_usize(args, "max_results") {
                Some(n) if n >= 1 => n.min(MAX_GREP_RESULTS),
                _ => {
                    return Ok(fs_err(
                        "max_results must be an integer >= 1",
                        "invalid_arguments",
                        "fs_invalid_args",
                    ))
                }
            },
        };
        let base_rel = match self.parse_search_base(args, "workspace_grep_refused") {
            Ok(p) => p,
            Err(outcome) => return Ok(outcome),
        };
        let Ok(root_fd) = open_root_dir(&self.root) else {
            return Ok(fs_err("workspace root unavailable", "workspace_grep_refused", "fs_refused"));
        };
        let mut base_obj = match open_beneath(
            &root_fd,
            &base_rel,
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
        ) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Ok(fs_err("search path not found", "file_not_found", "file_not_found"))
            }
            Err(e) => {
                return Ok(fs_err(
                    format!("cannot open search path: {e}"),
                    "workspace_grep_refused",
                    "fs_refused",
                ))
            }
        };
        let Ok(base_meta) = base_obj.metadata() else {
            return Ok(fs_err("cannot inspect search path", "workspace_grep_refused", "fs_refused"));
        };

        let mut matches = Vec::new();
        let mut detail_lines = Vec::new();
        let mut scanned = 0usize;
        let mut truncated = false;

        let search_one_file = |file: &mut File,
                               ws_rel: &Path,
                               matches: &mut Vec<Value>,
                               detail_lines: &mut Vec<String>,
                               truncated: &mut bool|
         -> Result<(), ()> {
            let Ok(meta) = file.metadata() else {
                return Ok(());
            };
            if !meta.is_file() || meta.len() > MAX_GREP_FILE_BYTES as u64 {
                return Ok(());
            }
            if is_credential_file(file).map_err(|_| ())? {
                return Ok(());
            }
            let Ok(text) = read_bounded_utf8_file(file, MAX_GREP_FILE_BYTES) else {
                return Ok(());
            };
            // Scrub file contents prior to matching and line formatting so secrets cannot
            // be matched via regex or split across truncation boundaries.
            let scrubbed_text = scrub(&text)?;
            let scrubbed_path = scrub(&ws_rel.to_string_lossy())?;
            for (idx, line) in scrubbed_text.lines().enumerate() {
                if !regex.is_match(line) {
                    continue;
                }
                let line_no = idx + 1;
                let trimmed_line = if line.len() > MAX_GREP_LINE_BYTES {
                    let cut = floor_char_boundary(line, MAX_GREP_LINE_BYTES);
                    format!("{}...", &line[..cut])
                } else {
                    line.to_owned()
                };
                detail_lines.push(format!("{scrubbed_path}:{line_no}:{trimmed_line}"));
                matches.push(json!({
                    "path": scrubbed_path,
                    "line": line_no,
                    "text": trimmed_line,
                }));
                if matches.len() >= max_results {
                    *truncated = true;
                    break;
                }
            }
            Ok(())
        };

        if base_meta.is_file() {
            if let Some((has_slash, ref pat_segs)) = glob_filter {
                let target = if has_slash {
                    base_rel.as_path()
                } else {
                    Path::new(base_rel.file_name().unwrap_or_default())
                };
                if !glob_matches_segments(pat_segs, target) {
                    return Ok(ToolOutcome {
                        is_error: false,
                        summary: "Found 0 matches".to_owned(),
                        body: json!({"matches": [], "count": 0, "scanned": 0, "truncated": false}),
                        detail: None,
                        failure_category: None,
                    });
                }
            }
            if let Ok((parent_rel, leaf)) = split_parent_leaf(&base_rel) {
                if let Ok(parent_dir) = open_beneath(
                    &root_fd,
                    parent_rel,
                    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                ) {
                    if is_credential_path(&parent_dir, leaf).map_err(|_| ())? {
                        return Ok(fs_err(
                            "access to credential path refused",
                            "workspace_grep_refused",
                            "fs_refused",
                        ));
                    }
                }
            }
            if is_credential_file(&base_obj).map_err(|_| ())? {
                return Ok(fs_err(
                    "access to credential file refused",
                    "workspace_grep_refused",
                    "fs_refused",
                ));
            }
            scanned = 1;
            search_one_file(&mut base_obj, &base_rel, &mut matches, &mut detail_lines, &mut truncated)?;
        } else if base_meta.is_dir() {
            walk_dirfd(
                &base_obj,
                Path::new(""),
                0,
                &mut scanned,
                &mut truncated,
                &mut |parent_dir, name, sub_rel| {
                    if is_credential_path(parent_dir, name).map_err(|_| ())? {
                        return Ok(true);
                    }
                    if let Some((has_slash, ref pat_segs)) = glob_filter {
                        let matched = if has_slash {
                            glob_matches_segments(pat_segs, sub_rel)
                        } else {
                            glob_matches_segments(pat_segs, Path::new(name))
                        };
                        if !matched {
                            return Ok(true);
                        }
                    }
                    let Ok(c_name) = to_cstring(name) else {
                        return Ok(true);
                    };
                    let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK;
                    // SAFETY: `parent_dir` is an open directory fd and `c_name` is a single child name.
                    let fd = unsafe { libc::openat(parent_dir.as_raw_fd(), c_name.as_ptr(), flags) };
                    if fd < 0 {
                        return Ok(true);
                    }
                    // SAFETY: positive `openat` return is a newly owned fd.
                    let mut file = unsafe { File::from_raw_fd(fd) };
                    let ws_rel = if base_rel.as_os_str().is_empty() {
                        sub_rel.to_path_buf()
                    } else {
                        base_rel.join(sub_rel)
                    };
                    let mut hit_cap = false;
                    search_one_file(&mut file, &ws_rel, &mut matches, &mut detail_lines, &mut hit_cap)?;
                    Ok(!hit_cap)
                },
            )?;
        } else {
            return Ok(fs_err(
                "search target is neither regular file nor directory",
                "workspace_grep_refused",
                "fs_refused",
            ));
        }

        let detail_text = detail_lines.join("\n");
        let (bounded_detail, detail_truncated) = truncate_middle_utf8(&detail_text, MAX_DETAIL_BYTES);
        let truncated = truncated || detail_truncated;
        Ok(ToolOutcome {
            is_error: false,
            summary: format!(
                "Found {} match{}",
                matches.len(),
                if matches.len() == 1 { "" } else { "es" }
            ),
            body: json!({
                "matches": matches,
                "count": matches.len(),
                "scanned": scanned,
                "truncated": truncated,
            }),
            detail: if bounded_detail.is_empty() {
                None
            } else {
                Some(bounded_detail)
            },
            failure_category: None,
        })
    }
}

pub fn legacy_definitions() -> Vec<Value> {
    vec![json!({"type":"function","function":{
        "name":"workspace_read",
        "description":"Read one UTF-8 regular file below the session workspace. Hidden paths and symlinks are unavailable; maximum 64 KiB. The file content is sent to the model provider.",
        "parameters":{"type":"object","properties":{"path":{"type":"string","description":"Relative path below the workspace"}},"required":["path"],"additionalProperties":false}
    }})]
}

pub fn coding_definitions() -> Vec<Value> {
    vec![
        json!({"type":"function","function":{
            "name":"Read",
            "description":"Read lines from a regular UTF-8 file inside the workspace. Secrets and .git internals are excluded.",
            "parameters":{"type":"object","properties":{"path":{"type":"string"},"offset":{"type":"integer","minimum":1},"limit":{"type":"integer","minimum":1,"maximum":2000}},"required":["path"],"additionalProperties":false}
        }}),
        json!({"type":"function","function":{
            "name":"Write",
            "description":"Create or overwrite a file inside the workspace atomically without following symlinks.",
            "parameters":{"type":"object","properties":{"path":{"type":"string"},"content":{"type":"string"}},"required":["path","content"],"additionalProperties":false}
        }}),
        json!({"type":"function","function":{
            "name":"Edit",
            "description":"Replace an exact string in a workspace file already read during this turn.",
            "parameters":{"type":"object","properties":{"path":{"type":"string"},"old_string":{"type":"string"},"new_string":{"type":"string"},"replace_all":{"type":"boolean"}},"required":["path","old_string","new_string"],"additionalProperties":false}
        }}),
        json!({"type":"function","function":{
            "name":"Glob",
            "description":"List workspace files matching a glob pattern without leaving the workspace root.",
            "parameters":{"type":"object","properties":{"pattern":{"type":"string"},"path":{"type":"string"}},"required":["pattern"],"additionalProperties":false}
        }}),
        json!({"type":"function","function":{
            "name":"Grep",
            "description":"Search regular UTF-8 workspace files with a regular expression.",
            "parameters":{"type":"object","properties":{"pattern":{"type":"string"},"path":{"type":"string"},"glob":{"type":"string"},"max_results":{"type":"integer","minimum":1,"maximum":200}},"required":["pattern"],"additionalProperties":false}
        }}),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::{symlink, PermissionsExt};

    fn map(v: Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    fn identity_scrub(text: &str) -> Result<String, ()> {
        Ok(text.to_owned())
    }

    #[test]
    fn path_normalization_and_write_target_validation() {
        let ws = tempfile::tempdir().unwrap();
        let logical = PathBuf::from("/home/user/project");
        let tool = WorkspaceFs::new(ws.path(), &logical);

        assert_eq!(
            tool.is_valid_write_target(&map(json!({"path": "src/main.rs"}))),
            Some(PathBuf::from("src/main.rs"))
        );
        assert_eq!(
            tool.is_valid_write_target(&map(json!({"path": "./.github/workflows/ci.yml"}))),
            Some(PathBuf::from(".github/workflows/ci.yml"))
        );
        assert_eq!(
            tool.is_valid_write_target(&map(json!({"path": "/workspace/a/b.txt"}))),
            Some(PathBuf::from("a/b.txt"))
        );
        assert_eq!(
            tool.is_valid_write_target(&map(json!({"path": ws.path().join("x.rs")}))),
            Some(PathBuf::from("x.rs"))
        );
        assert_eq!(
            tool.is_valid_write_target(&map(json!({"path": logical.join("y.rs")}))),
            Some(PathBuf::from("y.rs"))
        );

        for bad in [
            "",
            ".",
            "/workspace",
            "/workspace_evil/file.txt",
            "/etc/passwd",
            "../outside.txt",
            "src/../.env",
            "a\0b",
            ".git/config",
            ".doxa/state.json",
            ".env",
            ".env.local",
            "credentials.json",
            "decision-credentials.json",
            ".ssh/id_rsa",
            "keys/id_ed25519",
            ".aws/credentials",
            ".gnupg/secring.gpg",
            ".npmrc",
            ".netrc",
            ".pypirc",
            ".docker/config.json",
            "certs/dev.pem",
            "certs/private.key",
        ] {
            assert_eq!(
                tool.is_valid_write_target(&map(json!({"path": bad}))),
                None,
                "expected rejection for {bad}"
            );
        }

        let deep = vec!["d"; 33].join("/");
        assert_eq!(
            tool.is_valid_write_target(&map(json!({"path": deep}))),
            None
        );
        let too_long = "a".repeat(1025);
        assert_eq!(
            tool.is_valid_write_target(&map(json!({"path": too_long}))),
            None
        );
    }

    #[test]
    fn allows_benign_dotfiles_and_denies_secrets_before_scrub() {
        let ws = tempfile::tempdir().unwrap();
        fs::write(ws.path().join(".gitignore"), "target/\n").unwrap();
        fs::create_dir_all(ws.path().join(".github/workflows")).unwrap();
        fs::write(ws.path().join(".github/workflows/ci.yml"), "name: CI\n").unwrap();
        fs::write(ws.path().join(".env"), "API=SECRET").unwrap();
        fs::write(ws.path().join(".env.production"), "API=SECRET").unwrap();
        fs::create_dir_all(ws.path().join(".git")).unwrap();
        fs::write(ws.path().join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        fs::write(ws.path().join("credentials.json"), "{}").unwrap();
        fs::write(ws.path().join("decision-credentials.json"), "{}").unwrap();
        fs::write(ws.path().join("server.pem"), "PEM").unwrap();
        fs::write(ws.path().join("id_rsa_test"), "RSA").unwrap();

        let tool = WorkspaceFs::new(ws.path(), "/workspace");
        let calls = std::sync::atomic::AtomicUsize::new(0);
        let counting_scrub = |text: &str| {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(text.to_owned())
        };

        let ok1 = tool.read(&map(json!({"path": ".gitignore"})), &counting_scrub).unwrap();
        assert!(!ok1.is_error);
        assert!(ok1.body["content"].as_str().unwrap().contains("target/"));

        let ok2 = tool
            .read(&map(json!({"path": ".github/workflows/ci.yml"})), &counting_scrub)
            .unwrap();
        assert!(!ok2.is_error);
        assert!(ok2.body["content"].as_str().unwrap().contains("name: CI"));

        let calls_before = calls.load(std::sync::atomic::Ordering::SeqCst);
        for denied in [
            ".env",
            ".env.production",
            ".git/HEAD",
            "credentials.json",
            "decision-credentials.json",
            "server.pem",
            "id_rsa_test",
        ] {
            let res = tool.read(&map(json!({"path": denied})), &counting_scrub).unwrap();
            assert!(res.is_error, "expected refusal for {denied}");
        }
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::SeqCst),
            calls_before,
            "scrubber must not be called on denied paths"
        );
    }

    #[test]
    fn credential_file_hardlink_blocked_before_reading_or_scrubbing() {
        const CHILD: &str = "DOXA_FS_CREDENTIAL_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let doxa_home = tempfile::tempdir().unwrap();
            fs::set_permissions(doxa_home.path(), fs::Permissions::from_mode(0o700)).unwrap();
            let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
            cmd.args(["--exact", "fs::tests::credential_file_hardlink_blocked_before_reading_or_scrubbing"])
                .env(CHILD, "1")
                .env("DOXA_HOME", doxa_home.path());
            assert!(cmd.status().unwrap().success());
            return;
        }
        doxa_vendors::credentials::save(doxa_vendors::Vendor::DeepSeek, "sk-credential-fixture").unwrap();
        let doxa_home = PathBuf::from(std::env::var_os("DOXA_HOME").unwrap());

        let calls = std::sync::atomic::AtomicUsize::new(0);
        let counting_scrub = |text: &str| {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(text.to_owned())
        };
        // Direct credential path in DOXA_HOME refused before reading or scrubbing
        let home_tool = WorkspaceFs::new(&doxa_home, "/workspace");
        assert_eq!(
            home_tool.legacy_read(&map(json!({"path": "credentials.json"})), &counting_scrub).unwrap(),
            json!({"is_error": true, "error": "workspace_read_refused"})
        );
        assert!(home_tool.read(&map(json!({"path": "credentials.json"})), &counting_scrub).unwrap().is_error);
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);

        // Hardlink to credentials.json inside workspace fails closed before reading or scrubbing
        let ws = tempfile::tempdir().unwrap();
        fs::hard_link(doxa_home.join("credentials.json"), ws.path().join("alias.txt")).unwrap();
        let tool = WorkspaceFs::new(ws.path(), "/workspace");
        let outcome = tool.read(&map(json!({"path": "alias.txt"})), &counting_scrub);
        assert!(outcome.is_err() || outcome.unwrap().is_error);
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    #[test]
    fn symlink_escapes_refused_across_all_tools() {
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("secret.txt"), "outside-secret").unwrap();
        fs::create_dir_all(outside.path().join("sub")).unwrap();
        fs::write(outside.path().join("sub/file.txt"), "outside-sub").unwrap();

        let ws = tempfile::tempdir().unwrap();
        fs::write(ws.path().join("ok.txt"), "inside\n").unwrap();
        symlink(outside.path().join("secret.txt"), ws.path().join("link.txt")).unwrap();
        symlink(outside.path().join("sub"), ws.path().join("dir_link")).unwrap();

        let tool = WorkspaceFs::new(ws.path(), "/workspace");
        assert!(tool.read(&map(json!({"path": "link.txt"})), &identity_scrub).unwrap().is_error);
        assert!(tool.read(&map(json!({"path": "dir_link/file.txt"})), &identity_scrub).unwrap().is_error);
        assert!(tool.write(&map(json!({"path": "link.txt", "content": "pwn"})), &identity_scrub).unwrap().is_error);
        assert!(tool.write(&map(json!({"path": "dir_link/new.txt", "content": "pwn"})), &identity_scrub).unwrap().is_error);
        assert_eq!(fs::read_to_string(outside.path().join("secret.txt")).unwrap(), "outside-secret");
        assert!(!outside.path().join("sub/new.txt").exists());

        assert!(tool.edit(&map(json!({"path": "link.txt", "old_string": "outside", "new_string": "x"})), &identity_scrub).unwrap().is_error);

        let glob_res = tool.glob(&map(json!({"pattern": "**/*"})), &identity_scrub).unwrap();
        let matches = glob_res.body["matches"].as_array().unwrap();
        assert_eq!(matches, &[json!("ok.txt")]);

        let grep_res = tool.grep(&map(json!({"pattern": "outside"})), &identity_scrub).unwrap();
        assert_eq!(grep_res.body["count"], 0);
    }

    #[test]
    fn hardlink_target_safety_on_write_and_edit() {
        let outside = tempfile::tempdir().unwrap();
        let outside_file = outside.path().join("shared.txt");
        fs::write(&outside_file, "keep me intact\n").unwrap();

        let ws = tempfile::tempdir().unwrap();
        let linked = ws.path().join("linked.txt");
        fs::hard_link(&outside_file, &linked).unwrap();

        let tool = WorkspaceFs::new(ws.path(), "/workspace");
        assert!(!tool.read(&map(json!({"path": "linked.txt"})), &identity_scrub).unwrap().is_error);
        let edit_res = tool
            .edit(
                &map(json!({"path": "linked.txt", "old_string": "keep me intact", "new_string": "edited in ws"})),
                &identity_scrub,
            )
            .unwrap();
        assert!(!edit_res.is_error);
        assert_eq!(fs::read_to_string(&linked).unwrap(), "edited in ws\n");
        assert_eq!(fs::read_to_string(&outside_file).unwrap(), "keep me intact\n");

        // Now test Write on another hardlink
        let linked2 = ws.path().join("linked2.txt");
        fs::hard_link(&outside_file, &linked2).unwrap();
        let write_res = tool
            .write(&map(json!({"path": "linked2.txt", "content": "overwritten in ws"})), &identity_scrub)
            .unwrap();
        assert!(!write_res.is_error);
        assert_eq!(fs::read_to_string(&linked2).unwrap(), "overwritten in ws");
        assert_eq!(fs::read_to_string(&outside_file).unwrap(), "keep me intact\n");
    }

    #[test]
    fn fifo_rejected_nonblocking_without_hang() {
        let ws = tempfile::tempdir().unwrap();
        let fifo_path = ws.path().join("pipe.fifo");
        let c_fifo = CString::new(fifo_path.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) }, 0);

        let tool = WorkspaceFs::new(ws.path(), "/workspace");
        let start = std::time::Instant::now();
        let read_res = tool.read(&map(json!({"path": "pipe.fifo"})), &identity_scrub).unwrap();
        assert!(read_res.is_error);
        assert!(tool.write(&map(json!({"path": "pipe.fifo", "content": "x"})), &identity_scrub).unwrap().is_error);
        assert!(tool.grep(&map(json!({"pattern": "x", "path": "pipe.fifo"})), &identity_scrub).unwrap().is_error);
        assert!(start.elapsed() < std::time::Duration::from_secs(1));
    }

    #[test]
    fn read_edit_edit_chained_inode_tracking_and_external_swap_detection() {
        let ws = tempfile::tempdir().unwrap();
        let tool = WorkspaceFs::new(ws.path(), "/workspace");

        // Write creates missing dirs safely
        let w = tool
            .write(
                &map(json!({"path": "src/nested/app.rs", "content": "let a = 1;\nlet b = 2;\n"})),
                &identity_scrub,
            )
            .unwrap();
        assert!(!w.is_error);
        assert_eq!(tool.read_inodes_len(), 0);

        // Edit before Read must fail
        let e0 = tool
            .edit(
                &map(json!({"path": "src/nested/app.rs", "old_string": "let a = 1;", "new_string": "let a = 10;"})),
                &identity_scrub,
            )
            .unwrap();
        assert!(e0.is_error);
        assert_eq!(e0.failure_category, Some("read_before_edit_required"));

        // Read records inode
        assert!(!tool.read(&map(json!({"path": "src/nested/app.rs"})), &identity_scrub).unwrap().is_error);
        assert_eq!(tool.read_inodes_len(), 1);

        // Chained Edit 1 -> Edit 2 works because read_inodes updates to new (dev, ino)
        let e1 = tool
            .edit(
                &map(json!({"path": "src/nested/app.rs", "old_string": "let a = 1;", "new_string": "let a = 10;"})),
                &identity_scrub,
            )
            .unwrap();
        assert!(!e1.is_error);
        let e2 = tool
            .edit(
                &map(json!({"path": "src/nested/app.rs", "old_string": "let b = 2;", "new_string": "let b = 20;"})),
                &identity_scrub,
            )
            .unwrap();
        assert!(!e2.is_error);
        assert_eq!(
            fs::read_to_string(ws.path().join("src/nested/app.rs")).unwrap(),
            "let a = 10;\nlet b = 20;\n"
        );

        // External replacement invalidates tracked inode
        let tmp_ext = ws.path().join("src/nested/ext.tmp");
        fs::write(&tmp_ext, "let a = 99;\n").unwrap();
        fs::rename(&tmp_ext, ws.path().join("src/nested/app.rs")).unwrap();
        let e3 = tool
            .edit(
                &map(json!({"path": "src/nested/app.rs", "old_string": "let a = 99;", "new_string": "let a = 100;"})),
                &identity_scrub,
            )
            .unwrap();
        assert!(e3.is_error);
        assert_eq!(e3.failure_category, Some("read_before_edit_required"));
    }

    #[test]
    fn read_scrubs_before_line_slicing_and_handles_offset_limit_and_binary() {
        let ws = tempfile::tempdir().unwrap();
        fs::write(ws.path().join("lines.txt"), "one\nmy-secret-val\nthree\nfour\n").unwrap();
        fs::write(ws.path().join("bin.dat"), b"abc\0def").unwrap();

        let tool = WorkspaceFs::new(ws.path(), "/workspace");
        let scrub = |text: &str| Ok(text.replace("my-secret-val", "***"));
        let res = tool
            .read(&map(json!({"path": "lines.txt", "offset": 2, "limit": 2})), &scrub)
            .unwrap();
        assert!(!res.is_error);
        let content = res.body["content"].as_str().unwrap();
        assert!(!content.contains("one"));
        assert!(content.contains("2\t***"));
        assert!(content.contains("3\tthree"));
        assert!(!content.contains("four"));
        assert_eq!(res.body["truncated"], true);

        let bin = tool.read(&map(json!({"path": "bin.dat"})), &scrub).unwrap();
        assert!(bin.is_error);
    }

    #[test]
    fn glob_and_grep_skip_denied_and_scrub_outputs() {
        let ws = tempfile::tempdir().unwrap();
        fs::create_dir_all(ws.path().join("src/nested")).unwrap();
        fs::create_dir_all(ws.path().join(".github/workflows")).unwrap();
        fs::create_dir_all(ws.path().join(".git")).unwrap();
        fs::write(ws.path().join(".gitignore"), "*.log\n").unwrap();
        fs::write(ws.path().join(".github/workflows/ci.yml"), "run: cargo test\n").unwrap();
        fs::write(ws.path().join(".git/config"), "token=SECRET_KEY\n").unwrap();
        fs::write(ws.path().join(".env"), "token=SECRET_KEY\n").unwrap();
        fs::write(ws.path().join("src/lib.rs"), "pub fn alpha() {}\n").unwrap();
        fs::write(ws.path().join("src/nested/mod.rs"), "const K: &str = \"SECRET_KEY\";\n").unwrap();
        fs::write(ws.path().join("src/bin.o"), b"\0SECRET_KEY").unwrap();

        let tool = WorkspaceFs::new(ws.path(), "/workspace");
        let scrub = |t: &str| Ok(t.replace("SECRET_KEY", "***"));

        let glob_rs = tool.glob(&map(json!({"pattern": "**/*.rs"})), &scrub).unwrap();
        assert_eq!(
            glob_rs.body["matches"],
            json!(["src/lib.rs", "src/nested/mod.rs"])
        );

        let glob_gh = tool
            .glob(&map(json!({"pattern": "workflows/*.yml", "path": ".github"})), &scrub)
            .unwrap();
        assert_eq!(glob_gh.body["matches"], json!([".github/workflows/ci.yml"]));

        let grep_res = tool
            .grep(&map(json!({"pattern": "const|token", "glob": "*.rs"})), &scrub)
            .unwrap();
        assert_eq!(grep_res.body["count"], 1);
        assert_eq!(grep_res.body["matches"][0]["path"], "src/nested/mod.rs");
        assert!(grep_res.body["matches"][0]["text"].as_str().unwrap().contains("***"));
        assert!(!grep_res.detail.as_deref().unwrap().contains("SECRET_KEY"));
    }

    #[test]
    fn legacy_read_matches_workspace_read_gate_semantics() {
        let ws = tempfile::tempdir().unwrap();
        fs::create_dir_all(ws.path().join("src")).unwrap();
        fs::write(ws.path().join("src/main.rs"), "secret text").unwrap();
        fs::write(ws.path().join(".gitignore"), "target/").unwrap();
        fs::write(ws.path().join("large.txt"), vec![b'a'; LEGACY_MAX_READ_BYTES as usize + 1]).unwrap();
        symlink("/etc/passwd", ws.path().join("link")).unwrap();

        let scrub = |t: &str| Ok(t.replace("secret", "***"));
        let tool = WorkspaceFs::new(ws.path(), "/workspace");

        assert_eq!(
            tool.legacy_read(&map(json!({"path": "src/main.rs"})), &scrub).unwrap(),
            json!({"path": "src/main.rs", "content": "*** text"})
        );
        for refused in [".gitignore", ".env", "../etc/passwd", "/etc/passwd", "link", "src", "large.txt"] {
            assert_eq!(
                tool.legacy_read(&map(json!({"path": refused})), &scrub).unwrap(),
                json!({"is_error": true, "error": "workspace_read_refused"}),
                "{refused}"
            );
        }
        assert_eq!(
            tool.legacy_read(&map(json!({"path": "src/main.rs", "extra": 1})), &scrub).unwrap(),
            json!({"is_error": true, "error": "workspace_read_refused"})
        );
        assert_eq!(
            tool.legacy_read(&map(json!({"path": "missing.txt"})), &scrub).unwrap(),
            json!({"is_error": true, "error": "file_not_found"})
        );
        let fail_scrub = |_: &str| Err(());
        assert!(tool.legacy_read(&map(json!({"path": "src/main.rs"})), &fail_scrub).is_err());
    }

    #[test]
    fn openat_walk_fallback_matches_confined_traversal() {
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("outside.txt"), "nope").unwrap();
        let ws = tempfile::tempdir().unwrap();
        fs::create_dir_all(ws.path().join("a/b")).unwrap();
        fs::write(ws.path().join("a/b/c.txt"), "hello").unwrap();
        symlink(outside.path(), ws.path().join("escape")).unwrap();

        let root_fd = open_root_dir(ws.path()).unwrap();
        let mut f = openat_walk(
            &root_fd,
            Path::new("a/b/c.txt"),
            libc::O_RDONLY | libc::O_NONBLOCK,
        )
        .unwrap();
        let mut s = String::new();
        f.read_to_string(&mut s).unwrap();
        assert_eq!(s, "hello");
        assert!(openat_walk(
            &root_fd,
            Path::new("escape/outside.txt"),
            libc::O_RDONLY | libc::O_NONBLOCK,
        )
        .is_err());
    }

    #[test]
    fn write_updates_tracked_inode_and_edit_enforces_uniqueness_and_replace_all() {
        let ws = tempfile::tempdir().unwrap();
        fs::write(ws.path().join("items.txt"), "foo\nfoo\nbar\n").unwrap();
        let tool = WorkspaceFs::new(ws.path(), "/workspace");

        assert!(!tool.read(&map(json!({"path": "items.txt"})), &identity_scrub).unwrap().is_error);
        // Overwriting a tracked file with Write updates read_inodes so subsequent Edit works
        assert!(!tool.write(&map(json!({"path": "items.txt", "content": "foo\nfoo\nbaz\n"})), &identity_scrub).unwrap().is_error);
        assert_eq!(tool.read_inodes_len(), 1);

        // Non-unique match rejected unless replace_all = true
        let ambig = tool
            .edit(&map(json!({"path": "items.txt", "old_string": "foo", "new_string": "qux"})), &identity_scrub)
            .unwrap();
        assert!(ambig.is_error);
        assert_eq!(ambig.failure_category, Some("edit_ambiguous"));

        let all = tool
            .edit(&map(json!({"path": "items.txt", "old_string": "foo", "new_string": "qux", "replace_all": true})), &identity_scrub)
            .unwrap();
        assert!(!all.is_error);
        assert_eq!(all.body["replacements"], 2);
        assert_eq!(fs::read_to_string(ws.path().join("items.txt")).unwrap(), "qux\nqux\nbaz\n");
    }

    #[test]
    fn glob_and_grep_enforce_result_caps() {
        let ws = tempfile::tempdir().unwrap();
        for i in 0..510 {
            fs::write(ws.path().join(format!("f_{i:03}.txt")), "hit\n").unwrap();
        }
        let tool = WorkspaceFs::new(ws.path(), "/workspace");
        let glob_res = tool.glob(&map(json!({"pattern": "*.txt"})), &identity_scrub).unwrap();
        assert_eq!(glob_res.body["count"], MAX_GLOB_MATCHES);
        assert_eq!(glob_res.body["truncated"], true);

        let grep_res = tool
            .grep(&map(json!({"pattern": "hit", "max_results": 5})), &identity_scrub)
            .unwrap();
        assert_eq!(grep_res.body["count"], 5);
        assert_eq!(grep_res.body["truncated"], true);
    }

    #[test]
    fn symlink_workspace_root_is_refused() {
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("x.txt"), "hello").unwrap();
        let holder = tempfile::tempdir().unwrap();
        let link_root = holder.path().join("ws_link");
        symlink(outside.path(), &link_root).unwrap();

        let tool = WorkspaceFs::new(&link_root, "/workspace");
        assert!(tool.read(&map(json!({"path": "x.txt"})), &identity_scrub).unwrap().is_error);
        assert!(tool.write(&map(json!({"path": "y.txt", "content": "hi"})), &identity_scrub).unwrap().is_error);
        assert!(tool.glob(&map(json!({"pattern": "*"})), &identity_scrub).unwrap().is_error);
        assert!(tool.grep(&map(json!({"pattern": "hello"})), &identity_scrub).unwrap().is_error);
        assert_eq!(
            tool.legacy_read(&map(json!({"path": "x.txt"})), &identity_scrub).unwrap(),
            json!({"is_error": true, "error": "workspace_read_refused"})
        );
    }
}
