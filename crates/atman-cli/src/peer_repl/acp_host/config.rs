//! A per-user installation can locate its own configuration when launched with a
//! fresh HOME. Never use the editor's identity, workspace or PATH for discovery.

use std::{
    ffi::{CStr, OsStr},
    mem::MaybeUninit,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

pub(super) fn directory(default: PathBuf) -> PathBuf {
    let explicit = std::env::var_os("ATMAN_CONFIG_DIR").is_some()
        || std::env::var_os("XDG_CONFIG_HOME").is_some()
        || (cfg!(debug_assertions) && std::env::var_os("ATMAN_TEST_CONFIG_DIR").is_some());
    discover(&default, explicit, || {
        Some((account_home()?, std::env::current_exe().ok()?))
    })
    .unwrap_or(default)
}

fn discover(
    default: &Path,
    explicit: bool,
    installation: impl FnOnce() -> Option<(PathBuf, PathBuf)>,
) -> Option<PathBuf> {
    // An empty directory, unreadable path or broken link is still a local choice.
    if explicit
        || !matches!(default.symlink_metadata(), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
    {
        return None;
    }
    let (home, executable) = installation()?;
    let relative = executable.strip_prefix(&home).ok()?;
    if relative != Path::new(".cargo/bin/atman") && relative != Path::new(".local/bin/atman") {
        return None;
    }
    let config = home.join(".config/atman");
    (config.join("config.toml").is_file() || config.join("auth.json").is_file()).then_some(config)
}

fn account_home() -> Option<PathBuf> {
    // Query the OS for the invoking account without changing HOME in this
    // multithreaded process. Do not cross a real/effective user boundary.
    let uid = unsafe { libc::getuid() };
    if uid != unsafe { libc::geteuid() } {
        return None;
    }
    let mut entry = MaybeUninit::<libc::passwd>::uninit();
    let mut result = std::ptr::null_mut();
    let mut buffer = vec![0u8; 16 * 1024];
    // SAFETY: getpwuid_r initializes the entry on success and its strings live
    // in buffer. Copy pw_dir while both are live, only for a matching record.
    unsafe {
        let status = libc::getpwuid_r(
            uid,
            entry.as_mut_ptr(),
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            &mut result,
        );
        if status != 0 || result.is_null() || (*result).pw_dir.is_null() {
            return None;
        }
        let home = PathBuf::from(OsStr::from_bytes(
            CStr::from_ptr((*result).pw_dir).to_bytes(),
        ));
        home.is_absolute().then_some(home)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_user_installation_with_existing_settings_can_supply_a_fallback() {
        let tmp = tempfile::tempdir().unwrap();
        let account = tmp.path().join("account");
        let default = tmp.path().join("scratch/.config/atman");
        let config = account.join(".config/atman");
        std::fs::create_dir_all(&config).unwrap();
        let resolve = |binary: &str| {
            discover(&default, false, || {
                Some((account.clone(), account.join(binary)))
            })
        };
        assert_eq!(resolve(".cargo/bin/atman"), None);
        std::fs::write(config.join("config.toml"), "").unwrap();
        assert_eq!(resolve(".cargo/bin/atman").as_ref(), Some(&config));
        assert_eq!(resolve("/usr/bin/atman"), None);
        assert_eq!(resolve("project/.cargo/bin/atman"), None);
        std::fs::remove_file(config.join("config.toml")).unwrap();
        std::fs::write(config.join("auth.json"), "{}").unwrap();
        assert_eq!(resolve(".local/bin/atman").as_ref(), Some(&config));
        assert!(!default.exists());
    }

    #[test]
    fn local_configuration_stops_discovery_before_account_lookup() {
        let tmp = tempfile::tempdir().unwrap();
        let default = tmp.path().join("atman");
        let unexpected = || panic!("must not inspect the account");
        assert_eq!(discover(&default, true, unexpected), None);
        std::fs::create_dir(&default).unwrap();
        assert_eq!(discover(&default, false, unexpected), None);
        std::fs::remove_dir(&default).unwrap();
        std::os::unix::fs::symlink("missing", &default).unwrap();
        assert_eq!(discover(&default, false, unexpected), None);
    }
}
