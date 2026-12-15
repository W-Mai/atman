//! On-disk coordination directories shared by native hosts and the daemon.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

/// Prepare only on a write path. Host discovery must remain read-only.
pub fn prepare(data: &Path) -> io::Result<PathBuf> {
    let run = data.join("run");
    prepare_directory(&run, Directory::Run)?;
    Ok(run)
}

/// Create or tighten the host record and diagnostic directories under a prepared run directory.
pub fn prepare_host_dir(path: &Path) -> io::Result<()> {
    prepare_directory(path, Directory::Host)
}

/// Reject existing peer credential and authority directories with unsafe permissions.
pub fn require_private_dir(path: &Path) -> io::Result<()> {
    prepare_directory(path, Directory::Private)
}

enum Directory {
    Run,
    Host,
    Private,
}

fn prepare_directory(path: &Path, kind: Directory) -> io::Result<()> {
    ensure_directory(path, kind)
        .map_err(|e| io::Error::new(e.kind(), format!("preparing {}: {e}", path.display())))
}

fn ensure_directory(path: &Path, kind: Directory) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(matches!(kind, Directory::Run));
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    match builder.create(path) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};

        // Older hosts created run as an intermediate directory with the user's umask.
        // Check and chmod the same directory inode, never the target of a symlink.
        let dir = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(path)?;
        let metadata = dir.metadata()?;
        if metadata.uid() != unsafe { libc::geteuid() } {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "directory is owned by another user",
            ));
        }
        let forbidden = match kind {
            Directory::Run => 0o022,
            Directory::Host | Directory::Private => 0o077,
        };
        if metadata.mode() & forbidden != 0 {
            if !matches!(kind, Directory::Private) {
                dir.set_permissions(fs::Permissions::from_mode(metadata.mode() & 0o700))?;
            }
            if dir.metadata()?.mode() & forbidden != 0 {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "directory is not private",
                ));
            }
        }
    }
    #[cfg(not(unix))]
    {
        let metadata = fs::symlink_metadata(path)?;
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
            if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "run directory must not be a reparse point",
                ));
            }
        }
        if !metadata.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "expected a local directory",
            ));
        }
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};

    #[test]
    fn run_repair_does_not_follow_links_or_trust_exposed_secrets() {
        let root = tempfile::tempdir().unwrap();
        let outside = root.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::set_permissions(&outside, fs::Permissions::from_mode(0o775)).unwrap();
        symlink(&outside, root.path().join("run")).unwrap();
        assert!(prepare(root.path()).is_err());
        assert!(require_private_dir(&outside).is_err());
        assert_eq!(fs::metadata(&outside).unwrap().mode() & 0o777, 0o775);
    }
}
