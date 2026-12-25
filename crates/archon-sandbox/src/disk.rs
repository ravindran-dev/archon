//! Build workspace accounting. Kernel quotas, when configured on the host
//! filesystem, still apply independently of this sampled budget.

use std::collections::HashSet;
use std::fs::{self, File, Metadata, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::time::{Duration, Instant};

const MIB: u64 = 1024 * 1024;
const MIN_FREE: u64 = 256 * MIB;

pub struct BuildDiskBudget {
    bytes: u64,
    next_check: Instant,
}

impl BuildDiskBudget {
    pub fn new() -> io::Result<Self> {
        let bytes = match std::env::var("ARCHON_BUILD_DISK_MIB") {
            Ok(value) => value
                .parse::<u64>()
                .ok()
                .and_then(|mib| mib.checked_mul(MIB))
                .filter(|bytes| *bytes > 0)
                .ok_or_else(|| {
                    io::Error::other("ARCHON_BUILD_DISK_MIB must be a positive integer")
                })?,
            Err(std::env::VarError::NotPresent) => 32 * 1024 * MIB,
            Err(error) => return Err(io::Error::other(error)),
        };
        Ok(Self {
            bytes,
            next_check: Instant::now(),
        })
    }

    /// makepkg locks its `pkg` directory while it compiles and leaves it locked
    /// when that fails. Makes it readable again, so the next try can be measured.
    pub fn unlock_leftover(checkout: &Path) -> io::Result<()> {
        let opened = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_PATH | libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(checkout.join("pkg"));
        let directory = match opened {
            Ok(directory) => directory,
            // no earlier build, or not a directory: nothing of makepkg's
            Err(error)
                if matches!(
                    error.raw_os_error(),
                    Some(libc::ENOENT | libc::ELOOP | libc::ENOTDIR)
                ) =>
            {
                return Ok(());
            }
            Err(error) => return Err(error),
        };
        if directory.metadata()?.mode() & 0o777 == 0o111 {
            fs::set_permissions(
                format!("/proc/self/fd/{}", directory.as_raw_fd()),
                fs::Permissions::from_mode(0o755),
            )?;
        }
        Ok(())
    }

    pub fn check_due(&mut self, checkout: &Path, sources: Option<&Path>) -> io::Result<()> {
        if Instant::now() >= self.next_check {
            self.check_workspace(checkout, sources, true)?;
            self.next_check = Instant::now() + Duration::from_secs(1);
        }
        Ok(())
    }

    pub fn check(&self, checkout: &Path, sources: Option<&Path>) -> io::Result<()> {
        self.check_workspace(checkout, sources, false)
    }

    fn check_workspace(
        &self,
        checkout: &Path,
        sources: Option<&Path>,
        active: bool,
    ) -> io::Result<()> {
        let mut usage = Usage {
            allocated: 0,
            limit: self.bytes,
            seen_links: HashSet::new(),
            active,
        };
        for path in std::iter::once(checkout).chain(sources) {
            let directory = open_dir(path)?;
            let mut stats: libc::statvfs = unsafe { std::mem::zeroed() };
            if unsafe { libc::fstatvfs(directory.as_raw_fd(), &mut stats) } != 0 {
                return Err(io::Error::last_os_error());
            }
            if (stats.f_bavail as u128) * (stats.f_frsize as u128) < u128::from(MIN_FREE) {
                return Err(io::Error::other(format!(
                    "build stopped to preserve {} MiB of free space on the filesystem holding {}",
                    MIN_FREE / MIB,
                    path.display()
                )));
            }
            usage.directory(&directory, 0)?;
        }
        Ok(())
    }
}

fn open_dir(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
}

struct Usage {
    allocated: u64,
    limit: u64,
    seen_links: HashSet<(u64, u64)>,
    active: bool,
}

impl Usage {
    fn count(&mut self, meta: &Metadata) -> io::Result<()> {
        if meta.is_file() && meta.nlink() > 1 && !self.seen_links.insert((meta.dev(), meta.ino())) {
            return Ok(());
        }
        self.allocated = self
            .allocated
            .saturating_add(meta.blocks().saturating_mul(512));
        if self.allocated > self.limit {
            return Err(io::Error::other(format!(
                "build workspace exceeds its aggregate disk budget of {} MiB",
                self.limit / MIB
            )));
        }
        Ok(())
    }

    fn directory(&mut self, directory: &File, depth: usize) -> io::Result<()> {
        if depth > 128 {
            return Err(io::Error::other(
                "build workspace exceeds the disk accounting depth limit",
            ));
        }
        self.count(&directory.metadata()?)?;
        for entry in fs::read_dir(format!("/proc/self/fd/{}", directory.as_raw_fd()))? {
            let path = entry?.path();
            let meta = match fs::symlink_metadata(&path) {
                Ok(meta) => meta,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            };
            if meta.is_dir() {
                // Anchor traversal to the opened directory. A recipe replacing
                // an entry with a symlink cannot redirect an accounting scan.
                match open_dir(&path) {
                    Ok(child) => self.directory(&child, depth + 1)?,
                    Err(error)
                        if matches!(
                            error.raw_os_error(),
                            Some(libc::ENOENT | libc::ELOOP | libc::ENOTDIR)
                        ) => {}
                    // makepkg briefly removes read permissions from its pkg
                    // directory before fakeroot restores them. The final
                    // post-stage check requires the full tree to be readable.
                    Err(error)
                        if self.active && error.kind() == io::ErrorKind::PermissionDenied => {}
                    Err(error) => return Err(error),
                }
            } else {
                self.count(&meta)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_build_does_not_block_the_next_one() {
        let checkout = tempfile::tempdir().unwrap();
        BuildDiskBudget::unlock_leftover(checkout.path()).unwrap();
        let pkg = checkout.path().join("pkg");
        fs::create_dir(&pkg).unwrap();
        fs::set_permissions(&pkg, fs::Permissions::from_mode(0o111)).unwrap();
        BuildDiskBudget::unlock_leftover(checkout.path()).unwrap();
        BuildDiskBudget::new()
            .unwrap()
            .check(checkout.path(), None)
            .unwrap();

        // never through a link a recipe left there
        let other = tempfile::tempdir().unwrap();
        fs::set_permissions(other.path(), fs::Permissions::from_mode(0o111)).unwrap();
        fs::remove_dir(&pkg).unwrap();
        std::os::unix::fs::symlink(other.path(), &pkg).unwrap();
        BuildDiskBudget::unlock_leftover(checkout.path()).unwrap();
        let mode = fs::metadata(other.path()).unwrap().mode() & 0o777;
        fs::set_permissions(other.path(), fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(mode, 0o111);
    }

    #[test]
    fn counts_both_workspace_roots_and_ignores_link_targets() {
        let checkout = tempfile::tempdir().unwrap();
        let sources = tempfile::tempdir().unwrap();
        let file = checkout.path().join("payload");
        fs::write(&file, vec![0u8; MIB as usize]).unwrap();
        fs::hard_link(&file, checkout.path().join("same-payload")).unwrap();
        std::os::unix::fs::symlink(sources.path(), checkout.path().join("link")).unwrap();
        fs::write(sources.path().join("download"), vec![0u8; MIB as usize]).unwrap();
        let budget = BuildDiskBudget {
            bytes: MIB + MIB / 2,
            next_check: Instant::now(),
        };
        budget.check(checkout.path(), None).unwrap();
        assert!(
            budget
                .check(checkout.path(), Some(sources.path()))
                .unwrap_err()
                .to_string()
                .contains("aggregate disk budget")
        );
    }
}
