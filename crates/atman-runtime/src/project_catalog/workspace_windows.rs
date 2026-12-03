//! Workspace directories and completions on Windows local drive paths.

use std::{
    ffi::OsString,
    fs::{File, OpenOptions},
    io::{self, Read},
    mem::{MaybeUninit, offset_of},
    os::windows::{
        ffi::OsStringExt,
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
    path::{Component, Path, PathBuf, Prefix},
};

use tokio_util::sync::CancellationToken;
use windows_sys::Win32::Foundation::ERROR_NO_MORE_FILES;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DEVICE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_SYSTEM, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_FULL_DIR_INFO, FILE_SHARE_READ, FileFullDirectoryInfo,
    FileFullDirectoryRestartInfo, GetFileInformationByHandle, GetFileInformationByHandleEx,
    GetFinalPathNameByHandleW, VOLUME_NAME_DOS,
};

use super::workspace::DirectoryTrail;
pub use super::workspace_policy::BrowseError;
use super::workspace_policy::{
    self, DIRECTORY_READER, MAX_SCANNED, POLICY_BYTES, Root, image_name, valid_name, valid_path,
};

mod trusted;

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
    let directory = open_configured(config, data, &root, parts)?;
    let before = directory.identity()?;
    let mut rows = read_directory(directory.handle(), prefix, include_files, cancel)?;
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

fn open_configured(
    config: &Path,
    data: &Path,
    root: &DrivePath,
    parts: &[String],
) -> Result<LockedDirectory> {
    if !valid_path(parts) {
        return Err(BrowseError::Unavailable);
    }
    let mut directory = LockedDirectory::open(root)?;
    let root_identity = directory.identity()?;
    let canonical_root =
        DrivePath::parse(&final_path(directory.handle()).map_err(|_| BrowseError::Unavailable)?)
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
    if !parts.is_empty() {
        let selected = final_path(directory.handle()).map_err(|_| BrowseError::Changed)?;
        if root_identity[0] != before[0]
            || !DrivePath::parse(&selected).is_some_and(|path| canonical_root.contains(&path))
        {
            return Err(BrowseError::Changed);
        }
    }
    Ok(directory)
}

pub(super) fn observe_folders(
    config: &Path,
    data: &Path,
    root: &Root,
    parts: &[String],
    policy: [u8; 32],
    cancel: &CancellationToken,
) -> Result<(Vec<String>, DirectoryTrail, blake3::Hash)> {
    let root = DrivePath::parse(&root.path).ok_or(BrowseError::InvalidPolicy)?;
    let directory = open_configured(config, data, &root, parts)?;
    let timestamp = |file: &File| {
        file.metadata()
            .map(|metadata| metadata.last_write_time())
            .map_err(|_| BrowseError::Changed)
    };
    let before = timestamp(directory.handle())?;
    let trail = directory.trail()?;
    let mut names = read_directory(directory.handle(), "", false, cancel)?
        .into_iter()
        .filter_map(|(name, directory)| directory.then_some(name))
        .collect::<Vec<_>>();
    if before != timestamp(directory.handle())? || read_policy(config)?.1.as_bytes() != &policy {
        return Err(BrowseError::Changed);
    }
    names.sort_unstable();
    let mut hash = blake3::Hasher::new();
    hash.update(&before.to_le_bytes());
    for name in &names {
        hash.update(name.as_bytes()).update(b"\0");
    }
    Ok((names, trail, hash.finalize()))
}

pub(super) fn verify_project(
    config: &Path,
    data: &Path,
    root: &Root,
    parts: &[String],
    expected: &DirectoryTrail,
) -> Result<(PathBuf, LockedDirectory, Vec<File>)> {
    let root = DrivePath::parse(&root.path).ok_or(BrowseError::InvalidPolicy)?;
    let directory = open_configured(config, data, &root, parts)?;
    if &directory.trail()? != expected {
        return Err(BrowseError::Changed);
    }
    let configuration = trusted::project_configuration(directory.handle(), &directory.path)?;
    let path = crate::fs_access::canonicalize_stable(&directory.path);
    Ok((path, directory, configuration))
}

#[repr(align(8))]
struct DirectoryBuffer([u8; 16 * 1024]);

fn read_directory(
    directory: &File,
    prefix: &str,
    include_files: bool,
    cancel: &CancellationToken,
) -> Result<Vec<(String, bool)>> {
    let mut buffer = DirectoryBuffer([0; 16 * 1024]);
    let mut class = FileFullDirectoryRestartInfo;
    let mut scanned = 0;
    let needle = prefix.to_ascii_lowercase();
    let mut rows = Vec::new();
    loop {
        if cancel.is_cancelled() {
            return Err(BrowseError::Unavailable);
        }
        buffer.0.fill(0);
        // SAFETY: the original directory handle and the aligned writable buffer are live.
        let success = unsafe {
            GetFileInformationByHandleEx(
                directory.as_raw_handle(),
                class,
                buffer.0.as_mut_ptr().cast(),
                buffer.0.len() as u32,
            )
        };
        if success == 0 {
            if io::Error::last_os_error().raw_os_error() == Some(ERROR_NO_MORE_FILES as i32) {
                return Ok(rows);
            }
            return Err(BrowseError::Unavailable);
        }
        class = FileFullDirectoryInfo;
        visit_directory_records(&buffer.0, |attributes, name| {
            if matches!(name, [b'.', 0] | [b'.', 0, b'.', 0]) {
                return Ok(());
            }
            scanned += 1;
            if scanned > MAX_SCANNED {
                return Err(BrowseError::TooLarge);
            }
            if attributes
                & (FILE_ATTRIBUTE_REPARSE_POINT
                    | FILE_ATTRIBUTE_HIDDEN
                    | FILE_ATTRIBUTE_SYSTEM
                    | FILE_ATTRIBUTE_DEVICE)
                != 0
            {
                return Ok(());
            }
            let words = name
                .chunks_exact(2)
                .map(|word| u16::from_le_bytes([word[0], word[1]]));
            let Ok(name) = char::decode_utf16(words).collect::<std::result::Result<String, _>>()
            else {
                return Ok(());
            };
            let is_dir = attributes & FILE_ATTRIBUTE_DIRECTORY != 0;
            if valid_name(&name)
                && name.to_ascii_lowercase().starts_with(&needle)
                && (is_dir || include_files || image_name(&name))
            {
                rows.push((name, is_dir));
            }
            Ok(())
        })?;
    }
}

fn visit_directory_records(
    mut bytes: &[u8],
    mut visit: impl FnMut(u32, &[u8]) -> Result<()>,
) -> Result<()> {
    const HEADER: usize = offset_of!(FILE_FULL_DIR_INFO, FileName);
    loop {
        let head = bytes.get(..HEADER).ok_or(BrowseError::Changed)?;
        let read = |offset: usize| {
            u32::from_le_bytes(
                head[offset..offset + 4]
                    .try_into()
                    .expect("Windows directory field width"),
            )
        };
        let next = read(offset_of!(FILE_FULL_DIR_INFO, NextEntryOffset)) as usize;
        let length = read(offset_of!(FILE_FULL_DIR_INFO, FileNameLength)) as usize;
        let end = HEADER.checked_add(length).ok_or(BrowseError::Changed)?;
        if length == 0 || length % 2 != 0 || (next != 0 && (next < end || next % 8 != 0)) {
            return Err(BrowseError::Changed);
        }
        let name = bytes.get(HEADER..end).ok_or(BrowseError::Changed)?;
        visit(read(offset_of!(FILE_FULL_DIR_INFO, FileAttributes)), name)?;
        if next == 0 {
            return Ok(());
        }
        bytes = bytes.get(next..).ok_or(BrowseError::Changed)?;
    }
}

fn final_path(file: &File) -> io::Result<PathBuf> {
    let mut path = vec![0u16; 32_768];
    // SAFETY: both the borrowed handle and the wide-character output buffer are live.
    let size = unsafe {
        GetFinalPathNameByHandleW(
            file.as_raw_handle(),
            path.as_mut_ptr(),
            path.len() as u32,
            VOLUME_NAME_DOS,
        )
    } as usize;
    match size {
        0 => Err(io::Error::last_os_error()),
        size if size < path.len() => Ok(PathBuf::from(OsString::from_wide(&path[..size]))),
        _ => Err(io::Error::from(io::ErrorKind::InvalidData)),
    }
}

pub(super) fn read_policy(directory: &Path) -> Result<(workspace_policy::Config, blake3::Hash)> {
    let path = directory.join("workspace-roots.toml");
    let mut bytes = String::new();
    let mut stamp = blake3::Hasher::new();
    match open_locked(&path, false) {
        Ok(file) => {
            for value in identity(&file).map_err(|_| BrowseError::InvalidPolicy)? {
                stamp.update(&value.to_le_bytes());
            }
            stamp.update(
                &file
                    .metadata()
                    .map_err(|_| BrowseError::InvalidPolicy)?
                    .last_write_time()
                    .to_le_bytes(),
            );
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
    Ok((config, stamp.update(bytes.as_bytes()).finalize()))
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

pub(super) struct LockedDirectory {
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
        identity(self.handle()).map_err(|_| BrowseError::Unavailable)
    }

    fn trail(&self) -> Result<DirectoryTrail> {
        self.chain
            .iter()
            .map(|file| {
                let [volume, high, low] = identity(file).map_err(|_| BrowseError::Changed)?;
                Ok((u64::from(volume), (u64::from(high) << 32) | u64::from(low)))
            })
            .collect()
    }

    fn handle(&self) -> &File {
        self.chain.last().expect("directory chain owns its drive")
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
    let info = file_information(file)?;
    Ok([
        info.dwVolumeSerialNumber,
        info.nFileIndexHigh,
        info.nFileIndexLow,
    ])
}

fn file_information(
    file: &File,
) -> io::Result<windows_sys::Win32::Storage::FileSystem::BY_HANDLE_FILE_INFORMATION> {
    let mut info = MaybeUninit::uninit();
    // SAFETY: the handle is borrowed while open; the output is initialized on success.
    unsafe {
        if GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr()) == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(info.assume_init())
    }
}

#[cfg(test)]
#[test]
fn directory_record_offsets_cannot_alias_another_name_or_leave_the_buffer() {
    const HEADER: usize = offset_of!(FILE_FULL_DIR_INFO, FileName);
    const LENGTH: usize = offset_of!(FILE_FULL_DIR_INFO, FileNameLength);
    let mut first = [0u8; 160];
    first[..4].copy_from_slice(&80u32.to_le_bytes());
    first[LENGTH..LENGTH + 4].copy_from_slice(&2u32.to_le_bytes());
    first[HEADER..HEADER + 2].copy_from_slice(&[b'a', 0]);
    first[80 + LENGTH..80 + LENGTH + 4].copy_from_slice(&2u32.to_le_bytes());
    first[80 + HEADER..80 + HEADER + 2].copy_from_slice(&[b'b', 0]);
    let mut names = Vec::new();
    visit_directory_records(&first, |_, name| {
        names.push(name[0]);
        Ok(())
    })
    .unwrap();
    assert_eq!(names, [b'a', b'b']);
    for next in [64u32, 81, 168] {
        first[..4].copy_from_slice(&next.to_le_bytes());
        assert!(matches!(
            visit_directory_records(&first, |_, _| Ok(())),
            Err(BrowseError::Changed)
        ));
    }
}

#[cfg(test)]
#[test]
fn completes_drive_paths_and_rejects_escape_from_the_configured_root() {
    use std::{
        fs,
        process::{Command, Stdio},
    };

    let fixture = tempfile::tempdir().unwrap();
    let config = fixture.path().join("config");
    let data = fixture.path().join("data");
    let workspace = fixture.path().join("workspace");
    let outside = fixture.path().join("outside");
    let sub = workspace.join("sub");
    for directory in [&config, &data, &outside, &sub] {
        fs::create_dir_all(directory).unwrap();
    }
    fs::write(sub.join("Note.txt"), "text").unwrap();
    fs::write(sub.join("Notice.png"), "test").unwrap();
    fs::write(sub.join(".notes"), "hidden").unwrap();
    fs::write(outside.join("private-image.png"), "outside").unwrap();

    let mut command = Command::new("cmd.exe");
    command
        .args(["/d", "/c", "mklink", "/j", "workspace\\linked", "outside"])
        .current_dir(fixture.path())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let junction = crate::platform::with_process_creation(|| command.spawn())
        .unwrap()
        .wait_with_output()
        .unwrap();
    assert!(
        junction.status.success(),
        "cannot create directory junction: {} {}",
        String::from_utf8_lossy(&junction.stdout),
        String::from_utf8_lossy(&junction.stderr)
    );
    let link = workspace.join("linked");
    assert_ne!(
        fs::symlink_metadata(&link).unwrap().file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT,
        0
    );
    assert_eq!(
        fs::read(link.join("private-image.png")).unwrap(),
        b"outside"
    );

    let write_policy = |root: &Path| {
        fs::write(
            config.join("workspace-roots.toml"),
            format!(
                "[roots.main]\nlabel = \"Work\"\npath = {}\n",
                serde_json::to_string(root).unwrap()
            ),
        )
        .unwrap();
    };
    write_policy(&workspace);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let complete = |prefix: &str, files| {
        runtime.block_on(path_completions(
            config.clone(),
            data.clone(),
            Some(workspace.clone()),
            prefix.into(),
            files,
        ))
    };
    assert_eq!(
        complete("sub\\no", false).unwrap(),
        vec![("Notice.png".into(), false)]
    );
    assert_eq!(complete("sub/no", true).unwrap().len(), 2);
    assert!(complete("sub\\..\\no", true).is_err());
    assert!(matches!(
        complete(&format!("{}\\", outside.display()), true),
        Err(BrowseError::UnknownRoot)
    ));
    assert!(complete("li", true).unwrap().is_empty());
    assert!(matches!(
        complete("linked\\private", false),
        Err(BrowseError::Unavailable)
    ));
    write_policy(&link);
    assert!(matches!(
        complete(&format!("{}\\private", link.display()), true),
        Err(BrowseError::Unavailable)
    ));
    write_policy(fixture.path());
    assert!(matches!(
        complete("", true),
        Err(BrowseError::InvalidPolicy)
    ));
    fs::remove_dir(&link).unwrap();
    assert_eq!(
        fs::read(outside.join("private-image.png")).unwrap(),
        b"outside"
    );
}
