//! Advisory locks on directory descriptors: no stale lockfiles to remove.
use std::fs::{File, OpenOptions};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use anyhow::{Context, Result, bail};

#[derive(Debug)]
pub struct BuildLock(File);

impl BuildLock {
    pub fn acquire(directory: &Path) -> Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(directory)
            .with_context(|| format!("cannot open build directory {}", directory.display()))?;
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::WouldBlock {
                bail!(
                    "another Archon process is using {}; wait for it to finish and retry",
                    directory.display()
                );
            }
            return Err(error).context("cannot lock build directory");
        }
        Ok(Self(file))
    }
}

impl Drop for BuildLock {
    fn drop(&mut self) {
        unsafe {
            libc::flock(self.0.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_special_files_and_symlinked_lock_directories() {
        let dir = tempfile::tempdir().unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(dir.path(), &link).unwrap();
        assert!(BuildLock::acquire(&link).is_err());

        let fifo = dir.path().join("fifo");
        let name = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        assert!(BuildLock::acquire(&fifo).is_err());
    }

    #[test]
    fn concurrent_builds_are_refused_and_lock_is_released_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let first = BuildLock::acquire(dir.path()).unwrap();
        assert!(
            BuildLock::acquire(dir.path())
                .unwrap_err()
                .to_string()
                .contains("another Archon process")
        );
        drop(first);
        assert!(BuildLock::acquire(dir.path()).is_ok());
    }
}
