use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use atman_proto::worktrees::*;
use atman_runtime::{
    flow_runtime::catalog::{FlowCatalogCursor, SessionCatalog, WorkspaceCatalogEntry},
    flow_store::workspace::WorkspaceRequest,
    git_workspace::{WorkspaceInspection, WorkspaceManager},
    project_catalog::{ProjectCatalog, ProjectCatalogStore},
};
use serde_json::Value;

use super::{address, core_address, overview};
use crate::DaemonState;

const PAGE_SIZE: usize = 8;

pub(super) async fn directory(
    state: &DaemonState,
    request: ReadWorktreeDirectory,
) -> Result<Value> {
    let catalog = overview::catalog(state);
    let mut page = WorktreeDirectoryPage {
        flow: request.flow,
        next: None,
        locations: Vec::new(),
        errors: Vec::new(),
    };
    match request.after {
        Some(WorktreeScanCursor::Flows { session_id, before }) => {
            let after = session_id.map(|session_id| FlowCatalogCursor {
                session_id,
                before: before.map(|id| atman_rt::FlowInstanceId(id.into())),
            });
            let result = catalog
                .workspace_page(after, PAGE_SIZE, |_| Ok(true), |_| Ok(()))
                .await?;
            page.next = result.next.map(|next| WorktreeScanCursor::Flows {
                session_id: Some(next.session_id),
                before: next.before.map(|id| id.0.0),
            });
            for entry in result.entries {
                match entry {
                    WorkspaceCatalogEntry::Flow {
                        owner, snapshot, ..
                    } => match snapshot {
                        Ok(snapshot) => {
                            if let Some(binding) = snapshot.workspace {
                                let source = WorktreeSource::Flow {
                                    flow: address(&owner),
                                };
                                match Registry::bound(source, snapshot.title, binding) {
                                    Ok(location) => page.locations.push(location.view()),
                                    Err(error) => page.errors.push(error.to_string()),
                                }
                            }
                        }
                        Err(error) => page.errors.push(format!("{}: {error}", owner.instance_id)),
                    },
                    WorkspaceCatalogEntry::SessionUnavailable { session_id, error } => {
                        page.errors.push(format!("{session_id}: {error}"));
                    }
                }
            }
        }
        Some(WorktreeScanCursor::Sessions { before }) => {
            session_locations(state, &catalog, Some(before), &mut page).await?;
        }
        selected => {
            let before = match selected {
                Some(WorktreeScanCursor::Projects { before }) => Some(before),
                _ => None,
            };
            match projects(state).await {
                Ok(result) => {
                    let mut rows = result.projects;
                    rows.sort_unstable_by(|a, b| b.fingerprint.cmp(&a.fingerprint));
                    let mut rows = rows.into_iter().filter(|row| {
                        before
                            .as_ref()
                            .is_none_or(|before| &row.fingerprint < before)
                    });
                    let mut last = None;
                    for row in rows.by_ref().take(PAGE_SIZE) {
                        last = Some(row.fingerprint.clone());
                        let source = WorktreeSource::Project {
                            fingerprint: row.fingerprint,
                        };
                        match Registry::project(state, source, row.display_name, row.root).await {
                            Ok(location) => page.locations.push(location.view()),
                            Err(error) => page.errors.push(error.to_string()),
                        }
                    }
                    if rows.next().is_some() {
                        page.next = last.map(|before| WorktreeScanCursor::Projects { before });
                    } else {
                        session_locations(state, &catalog, None, &mut page).await?;
                    }
                }
                Err(error) => {
                    page.errors.push(format!("Project catalog: {error}"));
                    session_locations(state, &catalog, None, &mut page).await?;
                }
            }
        }
    }
    Ok(serde_json::to_value(page)?)
}

async fn session_locations(
    state: &DaemonState,
    catalog: &SessionCatalog,
    before: Option<uuid::Uuid>,
    page: &mut WorktreeDirectoryPage,
) -> Result<()> {
    let result = catalog.page(before, PAGE_SIZE, |_| Ok(true)).await?;
    for row in result.sessions {
        if let Some(error) = row.unavailable {
            page.errors.push(format!("{}: {error}", row.session_id));
        }
        if let Some(root) = row.project_root {
            let source = WorktreeSource::Session {
                session_id: row.session_id,
            };
            match Registry::project(
                state,
                source,
                row.title.unwrap_or_else(|| title(&root)),
                root,
            )
            .await
            {
                Ok(location) => page.locations.push(location.view()),
                Err(error) => page.errors.push(error.to_string()),
            }
        }
    }
    page.next = Some(result.next.map_or(
        WorktreeScanCursor::Flows {
            session_id: None,
            before: None,
        },
        |before| WorktreeScanCursor::Sessions { before },
    ));
    Ok(())
}

struct Registry {
    source: WorktreeSource,
    title: String,
    repository: PathBuf,
    storage: PathBuf,
}

impl Registry {
    async fn project(
        state: &DaemonState,
        source: WorktreeSource,
        title: String,
        root: PathBuf,
    ) -> Result<Self> {
        let config_dir = state
            .launcher()
            .and_then(|launcher| launcher.config_dir.clone());
        tokio::task::spawn_blocking(move || {
            let config = crate::bootstrap::resolve_config_hub(config_dir.as_deref())?;
            let (repository, storage) =
                atman_runtime::flow_workspace::configured_bare_workspace(&config, &root)
                    .with_context(|| format!("Read worktree storage for {}", root.display()))?
                    .unwrap_or_else(|| (root.clone(), root));
            Ok(Self {
                source,
                title,
                storage,
                repository,
            })
        })
        .await?
    }

    fn bound(source: WorktreeSource, title: String, request: WorkspaceRequest) -> Result<Self> {
        let binding = request.binding;
        let storage = binding
            .path
            .ancestors()
            .nth(3)
            .context("invalid recorded workspace storage")?
            .to_owned();
        Ok(Self {
            source,
            title,
            repository: binding.repository_root,
            storage,
        })
    }

    fn view(&self) -> WorktreeLocation {
        WorktreeLocation {
            source: self.source.clone(),
            title: self.title.clone(),
            repository: self.repository.display().to_string(),
            storage: self.storage.display().to_string(),
        }
    }
}

fn title(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

async fn projects(state: &DaemonState) -> Result<ProjectCatalog> {
    let catalog = ProjectCatalogStore::new(state.data_dir());
    Ok(tokio::task::spawn_blocking(move || catalog.load()).await??)
}

async fn resolve(state: &DaemonState, source: WorktreeSource) -> Result<Registry> {
    // Paths come only from recorded bindings and known project roots, never RPC-supplied paths.
    match &source {
        WorktreeSource::Project { fingerprint } => {
            let row = projects(state)
                .await?
                .projects
                .into_iter()
                .find(|project| &project.fingerprint == fingerprint)
                .context("Project is no longer registered")?;
            Registry::project(state, source, row.display_name, row.root).await
        }
        WorktreeSource::Session { session_id } => {
            let row = overview::catalog(state)
                .overview(*session_id)
                .await?
                .summary;
            let root = row.project_root.context("Session has no project root")?;
            Registry::project(
                state,
                source,
                row.title.unwrap_or_else(|| title(&root)),
                root,
            )
            .await
        }
        WorktreeSource::Flow { flow } => {
            let receipt = overview::catalog(state)
                .inspect_flow(&core_address(flow.clone()), |_| Ok(()))
                .await?;
            let request = receipt
                .workspace
                .context("Flow has no recorded worktree binding")?;
            Registry::bound(source, receipt.descriptor.content.title().into(), request)
        }
    }
}

fn observation(workspace: &WorkspaceInspection) -> Result<String> {
    let bytes = serde_json::to_vec(workspace)?;
    Ok(blake3::hash(&bytes).to_hex().to_string())
}

fn entry(workspace: WorkspaceInspection) -> Result<WorktreeEntry> {
    let observed = observation(&workspace)?;
    let record = workspace.record;
    Ok(WorktreeEntry {
        retention_target: record.retention_target(),
        releasable: record.can_remove_checkout(),
        pending_force: record.release.as_ref().map(|intent| intent.force),
        references: record
            .instances
            .iter()
            .filter(|item| !item.released)
            .map(|item| address(&item.owner))
            .collect(),
        id: record.id,
        path: record.worktree_path.display().to_string(),
        state: record.state,
        retained: record.retained,
        checkout: overview::checkout_view(workspace.checkout),
        observed,
    })
}

pub(super) async fn registry(state: &DaemonState, request: ReadWorktreeRegistry) -> Result<Value> {
    let location = resolve(state, request.source).await?;
    let response = tokio::task::spawn_blocking(move || -> Result<WorktreeRegistryView> {
        let snapshot = WorkspaceManager::inspect(&location.repository, &location.storage)?;
        Ok(WorktreeRegistryView {
            flow: request.flow,
            location: location.view(),
            registry_present: snapshot.registry_present,
            entries: snapshot
                .workspaces
                .into_iter()
                .map(entry)
                .collect::<Result<_>>()?,
        })
    })
    .await??;
    Ok(serde_json::to_value(response)?)
}

pub(super) async fn change(state: &DaemonState, request: ChangeWorktree) -> Result<Value> {
    let location = resolve(state, request.source).await?;
    let result = tokio::task::spawn_blocking(move || -> Result<WorktreeChangeResponse> {
        let snapshot = WorkspaceManager::inspect(&location.repository, &location.storage)?;
        let workspace = snapshot
            .workspaces
            .into_iter()
            .find(|row| row.record.id == request.id)
            .context("worktree is no longer registered")?;
        ensure!(
            observation(&workspace)? == request.observed,
            "worktree changed; refresh before changing it"
        );
        let record = &workspace.record;
        let updated = match request.change {
            WorktreeChange::Retain { retained } => {
                ensure!(
                    record.retention_target() == Some(retained),
                    "retention change is unavailable"
                );
                WorkspaceManager::retain_observed(
                    &location.repository,
                    &location.storage,
                    record,
                    retained,
                )?
            }
            WorktreeChange::Release { force } => {
                ensure!(
                    record.can_remove_checkout(),
                    "worktree removal is unavailable"
                );
                WorkspaceManager::release_observed(
                    &location.repository,
                    &location.storage,
                    record,
                    force,
                )?
            }
        };
        Ok(WorktreeChangeResponse {
            flow: request.flow,
            source: location.source,
            id: updated.id,
            state: updated.state,
            retained: updated.retained,
        })
    })
    .await??;
    Ok(serde_json::to_value(result)?)
}
