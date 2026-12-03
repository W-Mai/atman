//! Profile-configured, handle-relative discovery of host workspaces.

#[cfg(unix)]
use std::{
    collections::BTreeMap,
    fs::{Metadata, OpenOptions},
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Component,
};
use std::{
    io,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::VerifiedWorkspace;
use crate::flow_store::profile::ProfileStore;

#[cfg(unix)]
mod unix;
#[cfg(windows)]
use super::workspace_windows as windows;

#[cfg(unix)]
use super::workspace_policy::{self, MAX_SCANNED, POLICY_BYTES, Root, valid_name};
pub use super::workspace_policy::{BrowseError, root_id, valid_path};
use super::workspace_policy::{Config, DIRECTORY_READER};

type Result<T> = std::result::Result<T, BrowseError>;
pub(super) type DirectoryTrail = Vec<(u64, u64)>;

pub struct ObservedFolders {
    pub boundary: DirectoryBoundary,
    pub names: Vec<String>,
}

/// Revision of the configured root and the actual objects opened during observation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DirectoryBoundary {
    grant: DirectoryGrant,
    profile: Uuid,
    revision: blake3::Hash,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DirectoryGrant {
    policy: [u8; 32],
    trail: DirectoryTrail,
}

#[derive(Clone)]
pub struct WorkspaceSelection {
    pub root_id: String,
    pub components: Vec<String>,
    pub boundary: DirectoryBoundary,
}

/// The recorded authority for an accepted workspace operation.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct WorkspaceGrant {
    pub(crate) root_id: String,
    pub(crate) components: Vec<String>,
    directory: DirectoryGrant,
}

#[derive(Clone)]
pub struct WorkspaceReader {
    config_dir: PathBuf,
    data_dir: PathBuf,
}

impl WorkspaceReader {
    pub fn new(config_dir: PathBuf, data_dir: PathBuf) -> Self {
        Self {
            config_dir,
            data_dir,
        }
    }

    pub async fn roots(self) -> Result<Vec<(String, String)>> {
        self.read(false, |reader, _| {
            let (config, _) = reader.policy()?;
            Ok(config
                .roots
                .into_iter()
                .map(|(id, root)| (id, root.label))
                .collect())
        })
        .await
    }

    pub async fn folders(self, root: String, parts: Vec<String>) -> Result<ObservedFolders> {
        self.read(false, move |reader, cancelled| {
            reader.observe(&root, &parts, &cancelled)
        })
        .await
    }

    pub async fn image_paths(
        self,
        base: Option<PathBuf>,
        prefix: String,
    ) -> Result<Vec<(String, bool)>> {
        self.path_completions(base, prefix, false).await
    }

    pub async fn path_completions(
        self,
        base: Option<PathBuf>,
        prefix: String,
        include_files: bool,
    ) -> Result<Vec<(String, bool)>> {
        #[cfg(windows)]
        return windows::path_completions(
            self.config_dir,
            self.data_dir,
            base,
            prefix,
            include_files,
        )
        .await;
        #[cfg(unix)]
        self.read(false, move |reader, cancelled| {
            let (parent, name) = prefix.split_at(prefix.rfind('/').map_or(0, |i| i + 1));
            let path = if Path::new(parent).is_absolute() {
                PathBuf::from(parent)
            } else {
                base.ok_or(BrowseError::Unavailable)?.join(parent)
            };
            let profile = reader.profile()?;
            let (config, policy) = reader.policy()?;
            // The browser supplies a prefix, never a new browsing root. Walk only from an existing grant.
            let root = config
                .roots
                .values()
                .filter(|root| path.starts_with(&root.path))
                .max_by_key(|root| root.path.components().count())
                .ok_or(BrowseError::UnknownRoot)?;
            let mut parts = Vec::new();
            for part in path
                .strip_prefix(&root.path)
                .map_err(|_| BrowseError::UnknownRoot)?
                .components()
            {
                match part {
                    Component::Normal(name) => {
                        parts.push(name.to_str().ok_or(BrowseError::Unavailable)?.to_owned())
                    }
                    Component::CurDir => (),
                    _ => return Err(BrowseError::Unavailable),
                }
            }
            let prefix = name.to_ascii_lowercase();
            let (mut rows, _, _) =
                reader.observe_directory(root, &parts, profile, policy, |dir| {
                    unix::entries(dir, Some(&prefix), include_files, &cancelled)
                })?;
            rows.sort_unstable();
            rows.truncate(32);
            Ok(rows)
        })
        .await
    }

    pub async fn check_selection(self, selection: WorkspaceSelection) -> Result<()> {
        self.read(true, move |reader, _| {
            let profile = reader.profile()?;
            let grant = reader.grant(selection, profile, false)?;
            reader.verify_grant(&grant, profile).map(drop)
        })
        .await
    }

    async fn read<T: Send + 'static>(
        self,
        wait: bool,
        work: impl FnOnce(Self, CancellationToken) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let permit = if wait {
            DIRECTORY_READER
                .acquire()
                .await
                .map_err(|_| BrowseError::Unavailable)?
        } else {
            DIRECTORY_READER
                .try_acquire()
                .map_err(|_| BrowseError::Busy)?
        };
        let cancellation = CancellationToken::new();
        let cancel = cancellation.clone().drop_guard();
        let result = crate::read_work::capture(move || {
            let _permit = permit;
            work(self, cancellation)
        })
        .await
        .map_err(|_| BrowseError::Unavailable)?;
        drop(cancel);
        result
    }

    fn profile(&self) -> Result<Uuid> {
        match ProfileStore::inspect_identity(&self.data_dir) {
            Ok(profile) => Ok(profile),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Uuid::nil()),
            Err(_) => Err(BrowseError::InvalidPolicy),
        }
    }

    #[cfg(unix)]
    fn policy(&self) -> Result<(Config, [u8; 32])> {
        let path = self.config_dir.join("workspace-roots.toml");
        let mut file = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(path)
        {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok((
                    Config {
                        roots: BTreeMap::new(),
                    },
                    *blake3::hash(b"").as_bytes(),
                ));
            }
            Err(_) => return Err(BrowseError::InvalidPolicy),
        };
        let before = file.metadata().map_err(|_| BrowseError::InvalidPolicy)?;
        if !before.is_file() || before.len() > POLICY_BYTES {
            return Err(BrowseError::InvalidPolicy);
        }
        let mut bytes = String::new();
        (&mut file)
            .take(POLICY_BYTES + 1)
            .read_to_string(&mut bytes)
            .map_err(|_| BrowseError::InvalidPolicy)?;
        let after = file.metadata().map_err(|_| BrowseError::InvalidPolicy)?;
        if bytes.len() as u64 > POLICY_BYTES || changed(&before, &after) {
            return Err(BrowseError::InvalidPolicy);
        }
        let config = workspace_policy::parse(&bytes)?;
        let private = self.private_paths();
        if config.roots.values().any(|root| {
            private
                .iter()
                .any(|path| root.path.starts_with(path) || path.starts_with(&root.path))
        }) {
            return Err(BrowseError::InvalidPolicy);
        }
        let mut revision = blake3::Hasher::new();
        stamp(&mut revision, &before);
        revision.update(bytes.as_bytes());
        Ok((config, *revision.finalize().as_bytes()))
    }

    #[cfg(windows)]
    fn policy(&self) -> Result<(Config, [u8; 32])> {
        let (config, revision) = windows::read_policy(&self.config_dir)?;
        Ok((config, *revision.as_bytes()))
    }

    fn observe(
        &self,
        root_id: &str,
        parts: &[String],
        cancelled: &CancellationToken,
    ) -> Result<ObservedFolders> {
        let profile = self.profile()?;
        let (config, policy) = self.policy()?;
        let root = config.roots.get(root_id).ok_or(BrowseError::UnknownRoot)?;
        #[cfg(unix)]
        let (names, trail, revision) = {
            let (mut names, trail, before) =
                self.observe_directory(root, parts, profile, policy, |dir| {
                    unix::names(dir, cancelled)
                })?;
            names.sort_unstable();
            let mut revision = blake3::Hasher::new();
            stamp(&mut revision, &before);
            for name in &names {
                revision.update(name.as_bytes()).update(b"\0");
            }
            (names, trail, revision.finalize())
        };
        #[cfg(windows)]
        let (names, trail, revision) = windows::observe_folders(
            &self.config_dir,
            &self.data_dir,
            root,
            parts,
            policy,
            cancelled,
        )?;
        #[cfg(windows)]
        if self.profile()? != profile {
            return Err(BrowseError::Changed);
        }
        Ok(ObservedFolders {
            boundary: DirectoryBoundary {
                grant: DirectoryGrant { policy, trail },
                profile,
                revision,
            },
            names,
        })
    }

    #[cfg(unix)]
    fn observe_directory<T>(
        &self,
        root: &Root,
        parts: &[String],
        profile: Uuid,
        policy: [u8; 32],
        read: impl FnOnce(&std::fs::File) -> Result<T>,
    ) -> Result<(T, DirectoryTrail, Metadata)> {
        if !valid_path(parts) {
            return Err(BrowseError::Unavailable);
        }
        let (directory, trail) = unix::walk(&root.path, parts).map_err(directory_error)?;
        self.check_private_identity(&trail, parts.len())?;
        let before = directory.metadata().map_err(directory_error)?;
        let value = read(&directory)?;
        let (reopened, current) =
            unix::walk(&root.path, parts).map_err(|_| BrowseError::Changed)?;
        if trail != current
            || changed(&before, &reopened.metadata().map_err(directory_error)?)
            || self.policy()?.1 != policy
            || self.profile()? != profile
        {
            return Err(BrowseError::Changed);
        }
        self.check_private_identity(&current, parts.len())?;
        Ok((value, trail, before))
    }

    pub(crate) fn grant(
        &self,
        selection: WorkspaceSelection,
        profile: Uuid,
        cold_profile: bool,
    ) -> Result<WorkspaceGrant> {
        if selection.boundary.profile != profile
            && !(cold_profile && selection.boundary.profile.is_nil())
        {
            return Err(BrowseError::Changed);
        }
        Ok(WorkspaceGrant {
            root_id: selection.root_id,
            components: selection.components,
            directory: selection.boundary.grant,
        })
    }

    pub(crate) fn verify_grant(
        &self,
        grant: &WorkspaceGrant,
        profile: Uuid,
    ) -> Result<VerifiedWorkspace> {
        if !root_id(&grant.root_id) || !valid_path(&grant.components) || self.profile()? != profile
        {
            return Err(BrowseError::Changed);
        }
        let (config, policy) = self.policy()?;
        let root = config
            .roots
            .get(&grant.root_id)
            .ok_or(BrowseError::Changed)?;
        if !root.allow_open {
            return Err(BrowseError::ReadOnlyRoot);
        }
        if policy != grant.directory.policy {
            return Err(BrowseError::Changed);
        }
        #[cfg(unix)]
        let verified = {
            let (directory, trail) =
                unix::walk_trusted(&root.path, &grant.components).map_err(directory_error)?;
            self.check_private_identity(&trail, grant.components.len())?;
            if trail != grant.directory.trail {
                return Err(BrowseError::Changed);
            }
            unix::check_project_config(&directory).map_err(directory_error)?;
            let mut path: PathBuf = root.path.components().collect();
            path.extend(&grant.components);
            VerifiedWorkspace { path }
        };
        #[cfg(windows)]
        let verified = {
            let (path, directory, configuration) = windows::verify_project(
                &self.config_dir,
                &self.data_dir,
                root,
                &grant.components,
                &grant.directory.trail,
            )?;
            VerifiedWorkspace {
                path,
                _directory: directory,
                _configuration: configuration,
            }
        };
        if self.policy()?.1 != policy || self.profile()? != profile {
            return Err(BrowseError::Changed);
        }
        Ok(verified)
    }

    pub(crate) fn config_dir(&self) -> &Path {
        &self.config_dir
    }

    #[cfg(unix)]
    fn private_paths(&self) -> [PathBuf; 2] {
        [&self.config_dir, &self.data_dir].map(|path| crate::fs_access::canonicalize_stable(path))
    }

    #[cfg(unix)]
    fn check_private_identity(&self, trail: &[(u64, u64)], depth: usize) -> Result<()> {
        let root = trail[trail.len() - depth - 1];
        for private in self.private_paths() {
            // Platform aliases can give an existing directory two absolute paths.
            if private
                .metadata()
                .is_ok_and(|metadata| trail.contains(&identity(&metadata)))
                || private.ancestors().skip(1).any(|path| {
                    path.metadata()
                        .is_ok_and(|metadata| identity(&metadata) == root)
                })
            {
                return Err(BrowseError::InvalidPolicy);
            }
        }
        Ok(())
    }
}

#[cfg(unix)]
fn stamp(hasher: &mut blake3::Hasher, metadata: &Metadata) {
    for value in [
        metadata.dev(),
        metadata.ino(),
        metadata.mtime() as u64,
        metadata.mtime_nsec() as u64,
        metadata.ctime() as u64,
        metadata.ctime_nsec() as u64,
    ] {
        hasher.update(&value.to_le_bytes());
    }
}

#[cfg(unix)]
fn identity(metadata: &Metadata) -> (u64, u64) {
    (metadata.dev(), metadata.ino())
}

#[cfg(unix)]
fn changed(before: &Metadata, after: &Metadata) -> bool {
    (
        before.dev(),
        before.ino(),
        before.mtime(),
        before.mtime_nsec(),
        before.ctime(),
        before.ctime_nsec(),
    ) != (
        after.dev(),
        after.ino(),
        after.mtime(),
        after.mtime_nsec(),
        after.ctime(),
        after.ctime_nsec(),
    )
}

#[cfg(unix)]
fn directory_error(error: io::Error) -> BrowseError {
    if error.raw_os_error() == Some(libc::ENOSYS) {
        BrowseError::Unsupported
    } else {
        BrowseError::Unavailable
    }
}

#[cfg(all(test, windows))]
#[test]
fn windows_workspace_grant_retains_directory_and_configuration_handles() {
    let temporary = tempfile::tempdir().unwrap();
    let config = temporary.path().join("config");
    let data = temporary.path().join("data");
    let root = temporary.path().join("root");
    let selected = root.join("project");
    std::fs::create_dir(&config).unwrap();
    std::fs::create_dir_all(selected.join(".atman")).unwrap();
    let project_config = selected.join(".atman/config.toml");
    std::fs::write(&project_config, "").unwrap();
    std::fs::write(
        config.join("workspace-roots.toml"),
        format!(
            "[roots.test]\nlabel = 'Test'\npath = {}\nallow_open = true\n",
            serde_json::to_string(&root).unwrap(),
        ),
    )
    .unwrap();
    let reader = WorkspaceReader::new(config, data);
    let components = vec!["project".into()];
    let observed = reader
        .observe("test", &components, &CancellationToken::new())
        .unwrap();
    let grant = reader
        .grant(
            WorkspaceSelection {
                root_id: "test".into(),
                components,
                boundary: observed.boundary,
            },
            Uuid::nil(),
            false,
        )
        .unwrap();
    let verified = reader.verify_grant(&grant, Uuid::nil()).unwrap();
    let moved = root.join("moved");
    assert!(std::fs::rename(&selected, &moved).is_err());
    assert!(std::fs::write(&project_config, "changed").is_err());
    drop(verified);
    std::fs::rename(&selected, &moved).unwrap();
    std::fs::create_dir(&selected).unwrap();
    assert!(matches!(
        reader.verify_grant(&grant, Uuid::nil()),
        Err(BrowseError::Changed)
    ));
}
