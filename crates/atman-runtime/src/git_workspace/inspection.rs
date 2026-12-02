//! Recorded ownership and independently observed checkout availability.

use std::{
    fs,
    path::{Component, Path, PathBuf},
};

use serde::Serialize;

use super::{WorkspaceError, WorkspaceManager, WorkspaceRecord, canonicalize, validate_id};

#[derive(Clone, Debug, Serialize)]
pub struct WorkspaceSnapshot {
    pub repository_root: PathBuf,
    pub storage_root: PathBuf,
    pub registry_present: bool,
    pub workspaces: Vec<WorkspaceInspection>,
}

#[derive(Clone, Debug, Serialize)]
pub struct WorkspaceInspection {
    pub record: WorkspaceRecord,
    pub checkout: WorkspaceCheckout,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum WorkspaceCheckout {
    Available {
        head: String,
        branch: Option<String>,
        dirty: bool,
    },
    Missing,
    Unavailable {
        reason: String,
    },
}

impl WorkspaceManager {
    /// Inspect a known repository and storage location without creating metadata, acquiring execution ownership, reconciling leases, or releasing references. Callers authorize both paths before reading. Registry records form one snapshot; checkout observations may change independently.
    pub fn inspect(
        repository_root: &Path,
        storage_root: &Path,
    ) -> Result<WorkspaceSnapshot, WorkspaceError> {
        let manager = Self::at_recorded_location(repository_root, storage_root)?;
        let repository_root = manager.repository_root.clone();
        let storage_root = canonicalize(storage_root);
        let registry = manager.load_existing()?;
        let registry_present = registry.is_some();
        let mut identities = std::collections::HashSet::new();
        let mut workspaces = Vec::new();
        for record in registry
            .into_iter()
            .flat_map(|registry| registry.workspaces)
        {
            manager.validate_record_scope(&record)?;
            if !identities.insert(record.id.clone()) {
                return Err(WorkspaceError::Invalid(
                    "duplicate workspace identity".into(),
                ));
            }
            let checkout = manager.observe_checkout(&record);
            workspaces.push(WorkspaceInspection { record, checkout });
        }
        Ok(WorkspaceSnapshot {
            repository_root,
            storage_root,
            registry_present,
            workspaces,
        })
    }

    /// Inspect the registry entry named by a trusted, recorded Flow binding.
    pub(crate) fn inspect_binding(
        binding: &super::WorkspaceBinding,
    ) -> Result<Option<WorkspaceInspection>, WorkspaceError> {
        let storage =
            binding.path.ancestors().nth(3).ok_or_else(|| {
                WorkspaceError::Invalid("invalid workspace storage location".into())
            })?;
        let manager = Self::at_recorded_location(&binding.repository_root, storage)?;
        if manager.managed_root.join(&binding.workspace_id) != binding.path {
            return Err(WorkspaceError::Invalid(
                "workspace storage binding mismatch".into(),
            ));
        }
        let Some(registry) = manager.load_existing()? else {
            return Ok(None);
        };
        let mut rows = registry
            .workspaces
            .into_iter()
            .filter(|row| row.id == binding.workspace_id);
        let Some(record) = rows.next() else {
            return Ok(None);
        };
        manager.validate_record_scope(&record)?;
        if rows.next().is_some() || record.worktree_path != binding.path {
            return Err(WorkspaceError::Invalid(
                "workspace registry binding mismatch".into(),
            ));
        }
        let checkout = manager.observe_checkout(&record);
        Ok(Some(WorkspaceInspection { record, checkout }))
    }

    fn observe_checkout(&self, record: &WorkspaceRecord) -> WorkspaceCheckout {
        match fs::metadata(&record.worktree_path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                WorkspaceCheckout::Missing
            }
            Err(error) => WorkspaceCheckout::Unavailable {
                reason: error.to_string(),
            },
            Ok(_) => self.inspect_checkout(record).unwrap_or_else(|error| {
                WorkspaceCheckout::Unavailable {
                    reason: error.to_string(),
                }
            }),
        }
    }

    pub(super) fn at_recorded_location(
        repository_root: &Path,
        storage_root: &Path,
    ) -> Result<Self, WorkspaceError> {
        for path in [repository_root, storage_root] {
            if !path.is_absolute()
                || path
                    .components()
                    .any(|part| matches!(part, Component::ParentDir))
            {
                return Err(WorkspaceError::Invalid(
                    "workspace inspection requires absolute root paths without parent traversal"
                        .into(),
                ));
            }
        }
        let repository_root = canonicalize(repository_root);
        let storage_root = canonicalize(storage_root);
        if storage_root != repository_root {
            super::validate_external_storage(&storage_root)?;
        }
        Ok(Self {
            repository_root: repository_root.clone(),
            managed_root: storage_root.join(".atman/worktrees"),
            registry_path: storage_root.join(".atman/workspaces.json"),
            registry_lock_path: storage_root.join(".atman/workspaces.lock"),
        })
    }

    pub(super) fn validate_record_scope(
        &self,
        record: &WorkspaceRecord,
    ) -> Result<(), WorkspaceError> {
        validate_id(&record.id)?;
        if record.repository_root != self.repository_root
            || record.worktree_path != self.managed_root.join(&record.id)
        {
            return Err(WorkspaceError::Invalid(
                "workspace registry identity or path does not match inspection scope".into(),
            ));
        }
        Ok(())
    }

    fn inspect_checkout(
        &self,
        record: &WorkspaceRecord,
    ) -> Result<WorkspaceCheckout, WorkspaceError> {
        self.validate_worktree(record)?;
        let repo =
            git2::Repository::open(&record.worktree_path).map_err(crate::git::GitError::from)?;
        let head = repo.head().map_err(crate::git::GitError::from)?;
        let oid = head
            .target()
            .ok_or_else(|| WorkspaceError::Invalid("workspace HEAD has no commit".into()))?;
        let branch = head
            .is_branch()
            .then(|| head.shorthand().map(str::to_owned))
            .flatten();
        let dirty = crate::git::has_changes(&record.worktree_path)?;
        Ok(WorkspaceCheckout::Available {
            head: oid.to_string(),
            branch,
            dirty,
        })
    }
}
