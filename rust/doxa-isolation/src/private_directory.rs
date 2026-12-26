//! A private folder that programs of the session can write to.
use std::{
    ffi::CString,
    fs::{File, OpenOptions},
    io::{self, Write},
    os::fd::{AsRawFd, FromRawFd},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

/// Every step goes through the open directory, so a folder swapped for a link
/// leads nowhere, and a link in place of a file is replaced, not followed.
pub struct PrivateDirectory(File);
impl PrivateDirectory {
    pub fn open(path: &Path) -> io::Result<Self> {
        let directory = OpenOptions::new().read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW).open(path)?;
        if directory.metadata()?.uid() != unsafe { libc::geteuid() } {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "private folder has another owner"));
        }
        Ok(Self(directory))
    }
    /// Replaces the file as a whole. Only its owner can read it.
    pub fn write(&self, name: &str, data: &[u8]) -> io::Result<()> {
        let (target, at) = (plain(name)?, self.0.as_raw_fd());
        let temporary = plain(&format!(".{name}.{}.{}", std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |now| now.as_nanos())))?;
        let flags = libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        let fd = unsafe { libc::openat(at, temporary.as_ptr(), flags, 0o600) };
        if fd < 0 { return Err(io::Error::last_os_error()); }
        // SAFETY: a new descriptor that nothing else owns.
        let mut file = unsafe { File::from_raw_fd(fd) };
        let written = file.write_all(data).and_then(|()| file.sync_all()).and_then(|()| {
            if unsafe { libc::renameat(at, temporary.as_ptr(), at, target.as_ptr()) } == 0 { Ok(()) }
            else { Err(io::Error::last_os_error()) }
        });
        if written.is_err() { unsafe { libc::unlinkat(at, temporary.as_ptr(), 0); } }
        written
    }
    pub fn remove(&self, name: &str) -> io::Result<()> {
        if unsafe { libc::unlinkat(self.0.as_raw_fd(), plain(name)?.as_ptr(), 0) } == 0 { return Ok(()); }
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::NotFound { Ok(()) } else { Err(error) }
    }
}
fn plain(name: &str) -> io::Result<CString> {
    if name.is_empty() || name.contains('/') || matches!(name, "." | "..") {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a plain file name"));
    }
    CString::new(name).map_err(io::Error::other)
}
