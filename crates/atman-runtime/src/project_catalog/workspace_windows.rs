//! Read-only workspace completions on Windows local drive paths.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read},
    mem::MaybeUninit,
    os::windows::{
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
    path::{Component, Path, PathBuf, Prefix},
};

use tokio_util::sync::CancellationToken;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_SYSTEM,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
    GetFileInformationByHandle,
};

pub use super::workspace_policy::BrowseError;
use super::workspace_policy::{
    self, DIRECTORY_READER, MAX_SCANNED, POLICY_BYTES, image_name, valid_name, valid_path,
};

type Result<T> = std::result::Result<T, BrowseError>;

pub async fn path_completions(
    config: PathBuf,
    data: PathBuf,
    base: Option<PathBuf>,
    prefix: String,
    include_files: bool,
) -> Result<Vec<(String, bool)>> {
    let permit = DIRECTORY_READER
        .try_acquire()
        .map_err(|_| BrowseError::Busy)?;
    let cancellation = CancellationToken::new();
    let cancel = cancellation.clone().drop_guard();
    let result = crate::read_work::capture(move || {
        let _permit = permit;
        complete(
            &config,
            &data,
            base.as_deref(),
            &prefix,
            include_files,
            &cancellation,
        )
    })
    .await
    .map_err(|_| BrowseError::Unavailable)?;
    drop(cancel);
    result
}

fn complete(
    config: &Path,
    data: &Path,
    base: Option<&Path>,
    prefix: &str,
    include_files: bool,
    cancel: &CancellationToken,
) -> Result<Vec<(String, bool)>> {
    let (parent, prefix) = prefix.split_at(prefix.rfind(['/', '\\']).map_or(0, |index| index + 1));
    let parent = if Path::new(parent).is_absolute() {
        PathBuf::from(parent)
    } else {
        base.ok_or(BrowseError::Unavailable)?.join(parent)
    };
    let target = DrivePath::parse(&parent).ok_or(BrowseError::Unavailable)?;
    let (policy, stamp) = read_policy(config)?;
    let root = policy
        .roots
        .values()
        .filter_map(|root| DrivePath::parse(&root.path))
        .filter(|root| root.contains(&target))
        .max_by_key(|root| root.parts.len())
        .ok_or(BrowseError::UnknownRoot)?;
    let parts = &target.parts[root.parts.len()..];
    if !valid_path(parts) {
        return Err(BrowseError::Unavailable);
    }
    let mut directory = LockedDirectory::open(&root)?;
    let canonical_root = DrivePath::parse(
        &directory
            .path
            .canonicalize()
            .map_err(|_| BrowseError::Unavailable)?,
    )
    .ok_or(BrowseError::Unavailable)?;
    for private in [config, data] {
        let private = crate::fs_access::canonicalize_stable(private);
        let private = DrivePath::parse(&private).ok_or(BrowseError::InvalidPolicy)?;
        if canonical_root.contains(&private) || private.contains(&canonical_root) {
            return Err(BrowseError::InvalidPolicy);
        }
    }
    for part in parts {
        directory.descend(part)?;
    }
    let before = directory.identity()?;
    let needle = prefix.to_ascii_lowercase();
    let mut rows = Vec::new();
    for (index, entry) in fs::read_dir(&directory.path)
        .map_err(|_| BrowseError::Unavailable)?
        .enumerate()
    {
        if cancel.is_cancelled() {
            return Err(BrowseError::Unavailable);
        }
        if index >= MAX_SCANNED {
            return Err(BrowseError::TooLarge);
        }
        let entry = entry.map_err(|_| BrowseError::Changed)?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if !valid_name(&name) || !name.to_ascii_lowercase().starts_with(&needle) {
            continue;
        }
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if metadata.file_attributes()
            & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM)
            != 0
        {
            continue;
        }
        if metadata.is_dir() || (metadata.is_file() && (include_files || image_name(&name))) {
            rows.push((name, metadata.is_dir()));
        }
    }
    if cancel.is_cancelled() {
        return Err(BrowseError::Unavailable);
    }
    let reopened = open_locked(&directory.path, true).map_err(|_| BrowseError::Changed)?;
    if before != identity(&reopened).map_err(|_| BrowseError::Changed)?
        || read_policy(config)?.1 != stamp
    {
        return Err(BrowseError::Changed);
    }
    rows.sort_unstable();
    rows.truncate(32);
    Ok(rows)
}

fn read_policy(directory: &Path) -> Result<(workspace_policy::Config, blake3::Hash)> {
    let path = directory.join("workspace-roots.toml");
    let mut bytes = String::new();
    match open_locked(&path, false) {
        Ok(file) => {
            file.take(POLICY_BYTES + 1)
                .read_to_string(&mut bytes)
                .map_err(|_| BrowseError::InvalidPolicy)?;
            if bytes.len() as u64 > POLICY_BYTES {
                return Err(BrowseError::InvalidPolicy);
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(_) => return Err(BrowseError::InvalidPolicy),
    }
    let config = workspace_policy::parse(&bytes)?;
    if config
        .roots
        .values()
        .any(|root| DrivePath::parse(&root.path).is_none())
    {
        return Err(BrowseError::InvalidPolicy);
    }
    Ok((config, blake3::hash(bytes.as_bytes())))
}

struct DrivePath {
    drive: u8,
    parts: Vec<String>,
}

impl DrivePath {
    fn parse(path: &Path) -> Option<Self> {
        let mut components = path.components();
        let Component::Prefix(prefix) = components.next()? else {
            return None;
        };
        let drive = match prefix.kind() {
            Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => letter.to_ascii_uppercase(),
            _ => return None,
        };
        if components.next()? != Component::RootDir {
            return None;
        }
        let mut parts = Vec::new();
        for part in components {
            match part {
                Component::Normal(name) => {
                    let name = name.to_str()?;
                    if !valid_name(name)
                        && (!name.starts_with('.') || !valid_name(name.trim_start_matches('.')))
                    {
                        return None;
                    }
                    parts.push(name.into());
                }
                Component::CurDir => {}
                _ => return None,
            }
        }
        Some(Self { drive, parts })
    }

    fn contains(&self, other: &Self) -> bool {
        self.drive == other.drive
            && self.parts.len() <= other.parts.len()
            && self
                .parts
                .iter()
                .zip(&other.parts)
                .all(|(left, right)| left.to_lowercase() == right.to_lowercase())
    }
}

struct LockedDirectory {
    path: PathBuf,
    chain: Vec<File>,
}

impl LockedDirectory {
    fn open(root: &DrivePath) -> Result<Self> {
        let path = PathBuf::from(format!("{}:\\", char::from(root.drive)));
        let drive = open_locked(&path, true).map_err(|_| BrowseError::Unavailable)?;
        let mut directory = Self {
            path,
            chain: vec![drive],
        };
        for part in &root.parts {
            directory.descend(part)?;
        }
        Ok(directory)
    }

    fn descend(&mut self, name: &str) -> Result<()> {
        self.path.push(name);
        self.chain
            .push(open_locked(&self.path, true).map_err(|_| BrowseError::Unavailable)?);
        Ok(())
    }

    fn identity(&self) -> Result<[u32; 3]> {
        identity(self.chain.last().expect("directory chain owns its drive"))
            .map_err(|_| BrowseError::Unavailable)
    }
}

fn open_locked(path: &Path, directory: bool) -> io::Result<File> {
    // Keep each ancestor open without write/delete sharing while using its name below.
    let file = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)?;
    let metadata = file.metadata()?;
    if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || (if directory {
            !metadata.is_dir()
        } else {
            !metadata.is_file()
        })
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "workspace path is redirected",
        ));
    }
    Ok(file)
}

fn identity(file: &File) -> io::Result<[u32; 3]> {
    let mut info = MaybeUninit::uninit();
    // SAFETY: the handle is borrowed while open; the output is initialized on success.
    let info = unsafe {
        if GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr()) == 0 {
            return Err(io::Error::last_os_error());
        }
        info.assume_init()
    };
    Ok([
        info.dwVolumeSerialNumber,
        info.nFileIndexHigh,
        info.nFileIndexLow,
    ])
}

#[cfg(test)]
#[test]
fn completes_drive_paths_and_rejects_escape_from_the_configured_root() {
    let config = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let sub = workspace.path().join("sub");
    fs::create_dir(&sub).unwrap();
    fs::write(sub.join("Note.txt"), "text").unwrap();
    fs::write(sub.join("Notice.png"), "test").unwrap();
    fs::write(sub.join(".notes"), "hidden").unwrap();
    let policy = format!(
        "[roots.main]\nlabel = \"Work\"\npath = {}\n",
        serde_json::to_string(workspace.path()).unwrap()
    );
    fs::write(config.path().join("workspace-roots.toml"), policy).unwrap();
    let complete = |prefix: &str, files| {
        complete(
            config.path(),
            data.path(),
            Some(workspace.path()),
            prefix,
            files,
            &CancellationToken::new(),
        )
    };
    assert_eq!(
        complete("sub\\no", false).unwrap(),
        vec![("Notice.png".into(), false)]
    );
    assert_eq!(complete("sub/no", true).unwrap().len(), 2);
    assert!(complete("sub\\..\\no", true).is_err());
    let outside = format!("{}/", data.path().display());
    assert!(matches!(
        complete(&outside, true),
        Err(BrowseError::UnknownRoot)
    ));
    if std::os::windows::fs::symlink_dir(data.path(), workspace.path().join("linked")).is_ok() {
        assert!(complete("linked\\", true).is_err());
    }
}
