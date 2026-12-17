//! Small platform adapters shared by runtime persistence and process setup.

use std::io;
use std::path::{Path, PathBuf};

#[cfg(windows)]
static PROCESS_CREATION_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Coordinate synchronous native handle duplication and process creation on Windows.
///
/// ConPTY creation temporarily creates inheritable handles. Owned ConPTY creation and broadly inheriting child creation must share this boundary. Embedders must use the same boundary for their own broadly inheriting child creation.
///
/// The closure must return after creation. Waiting, output collection, permission checks and async suspension belong outside this boundary. Calls must not nest.
pub fn with_process_creation<T>(create: impl FnOnce() -> T) -> T {
    #[cfg(windows)]
    let _creation = PROCESS_CREATION_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    create()
}

/// Exclusive file ownership released even when another descriptor retains the file.
pub struct ExclusiveFileLease(crate::file_lock::FileLock);

impl ExclusiveFileLease {
    /// Try ownership without waiting. The caller opens and validates its own file.
    pub fn try_acquire(file: std::fs::File) -> io::Result<Self> {
        crate::file_lock::FileLock::try_exclusive(file).map(Self)
    }

    /// Inspect the retained file without reopening its pathname.
    pub fn file(&self) -> &std::fs::File {
        &self.0
    }
}

/// Retain a file for positioned reads, with a separate file cursor on Windows.
pub(crate) fn positioned_reader(file: &std::fs::File) -> io::Result<std::fs::File> {
    #[cfg(not(windows))]
    {
        file.try_clone()
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::{AsRawHandle, FromRawHandle};
        use windows_sys::Win32::{
            Foundation::{GENERIC_READ, INVALID_HANDLE_VALUE},
            Storage::FileSystem::{
                FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, ReOpenFile,
            },
        };
        // Reopen the existing file object rather than its path. A replaced pathname must
        // not redirect a retained snapshot, and DuplicateHandle would share its cursor.
        let handle = unsafe {
            ReOpenFile(
                file.as_raw_handle(),
                GENERIC_READ,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                0,
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            Err(io::Error::last_os_error())
        } else {
            Ok(unsafe { std::fs::File::from_raw_handle(handle) })
        }
    }
}

/// Resolve the current user's home directory without assuming a Unix-only environment variable.
pub fn user_home_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("USERPROFILE")
            .or_else(|| std::env::var_os("HOME"))
            .map(PathBuf::from)
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("HOME").map(PathBuf::from)
    }
}

/// Write bytes to a same-directory temporary file and atomically install them at `path`.
pub fn atomic_replace(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("file");
    let temporary = parent.join(format!(
        ".{name}.atman-tmp-{}.tmp",
        uuid::Uuid::new_v4().simple()
    ));
    let result = (|| {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        // The replacement keeps the mode of the file it replaces, so a 0600 file that holds a key
        // never becomes readable by others, not even for the moment before the rename.
        #[cfg(unix)]
        let kept = std::fs::metadata(path).ok().map(|meta| meta.permissions());
        #[cfg(unix)]
        if let Some(kept) = &kept {
            use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
            options.mode(kept.mode() & 0o777);
        }
        let mut file = options.open(&temporary)?;
        #[cfg(unix)]
        if let Some(kept) = kept {
            // The umask may have removed bits at creation. Put back exactly the old ones.
            file.set_permissions(kept)?;
        }
        use std::io::Write;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        install_replacement(&temporary, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}

#[cfg(unix)]
fn install_replacement(temporary: &Path, destination: &Path) -> io::Result<()> {
    std::fs::rename(temporary, destination)
}

/// Open a snapshot published by `atomic_replace`. On Windows the new name can
/// become visible while ReplaceFileW still holds the replacement exclusively.
pub fn open_replaceable_file(path: &Path) -> io::Result<std::fs::File> {
    #[cfg(windows)]
    return retry_file_contention(|| std::fs::File::open(path));
    #[cfg(not(windows))]
    std::fs::File::open(path)
}

#[cfg(windows)]
fn retry_file_contention<T>(mut operation: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    use windows_sys::Win32::Foundation::{
        ERROR_ACCESS_DENIED, ERROR_LOCK_VIOLATION, ERROR_SHARING_VIOLATION,
    };

    for _ in 1..8 {
        match operation() {
            Err(error)
                if matches!(
                    error.raw_os_error().map(|code| code as u32),
                    Some(ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION | ERROR_ACCESS_DENIED)
                ) =>
            {
                std::thread::sleep(std::time::Duration::from_millis(10))
            }
            result => return result,
        }
    }
    operation()
}

#[cfg(windows)]
fn install_replacement(temporary: &Path, destination: &Path) -> io::Result<()> {
    use windows_sys::Win32::Storage::FileSystem::{REPLACEFILE_WRITE_THROUGH, ReplaceFileW};

    let destination_path = destination.to_path_buf();
    let temporary_path = temporary.to_path_buf();
    let destination = wide_path(&destination_path);
    let temporary = wide_path(&temporary_path);
    if destination_path_exists(destination.as_ptr()) {
        retry_file_contention(|| {
            let result = unsafe {
                ReplaceFileW(
                    destination.as_ptr(),
                    temporary.as_ptr(),
                    std::ptr::null(),
                    REPLACEFILE_WRITE_THROUGH,
                    std::ptr::null(),
                    std::ptr::null(),
                )
            };
            if result != 0 {
                return Ok(());
            }
            Err(io::Error::last_os_error())
        })
    } else {
        std::fs::rename(temporary_path, destination_path)
    }
}

#[cfg(windows)]
fn wide_path(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;

    path.as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

#[cfg(windows)]
fn destination_path_exists(path: *const u16) -> bool {
    use windows_sys::Win32::Storage::FileSystem::GetFileAttributesW;
    const INVALID_FILE_ATTRIBUTES: u32 = u32::MAX;
    unsafe { GetFileAttributesW(path) != INVALID_FILE_ATTRIBUTES }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn snapshot_open_recovers_from_a_transient_sharing_violation() {
        use std::os::windows::fs::OpenOptionsExt;
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("host.json");
        atomic_replace(&path, b"published").unwrap();
        let mut exclusive = Some(
            std::fs::OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(&path)
                .unwrap(),
        );
        let file = retry_file_contention(|| {
            let result = std::fs::File::open(&path);
            if let Some(blocker) = exclusive.take() {
                assert_eq!(result.as_ref().unwrap_err().raw_os_error(), Some(32));
                drop(blocker);
            }
            result
        })
        .unwrap();
        assert_eq!(std::io::read_to_string(file).unwrap(), "published");
    }

    #[test]
    fn atomic_replace_writes_new_file() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("nested").join("value.txt");
        atomic_replace(&path, b"first").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"first");
    }

    #[cfg(unix)]
    #[test]
    fn atomic_replace_keeps_the_mode_of_the_file_it_replaces() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        for mode in [0o600, 0o640, 0o644] {
            let path = root.path().join(format!("f{mode:o}"));
            std::fs::write(&path, "old").unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
            atomic_replace(&path, b"new").unwrap();
            assert_eq!(std::fs::read_to_string(&path).unwrap(), "new");
            let kept = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(kept, mode, "{mode:o}");
        }
    }

    #[test]
    fn atomic_replace_replaces_existing_file() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("value.txt");
        std::fs::write(&path, b"before").unwrap();
        atomic_replace(&path, b"after").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"after");
    }
}
