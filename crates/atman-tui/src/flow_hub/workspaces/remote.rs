//! Worktree navigation and immutable checkout observations from one Host.

use atman_proto::{
    flows::FlowAddress,
    overview::WorkbenchCheckout,
    worktrees::{
        ChangeHostWorktree, HostWorktreeDirectoryPage, HostWorktreeRegistryView, WorktreeChange,
        WorktreeScanCursor, WorktreeSource,
    },
};

use crate::control::{RemoteHost, ViewAddress};
use crate::flow_hub::{
    Action, HubRequest,
    page::{Row, RowKey},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteWorktreeScope {
    pub host: RemoteHost,
    pub flow: Option<FlowAddress>,
}

impl RemoteWorktreeScope {
    pub fn request(&self, target: RemoteWorktreeTarget) -> HubRequest {
        HubRequest::RemoteWorktrees(RemoteWorktreesRequest {
            scope: self.clone(),
            target,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemoteWorktreeTarget {
    Directory { after: Option<WorktreeScanCursor> },
    Registry { source: WorktreeSource },
    Record { source: WorktreeSource, id: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteWorktreesRequest {
    pub scope: RemoteWorktreeScope,
    pub target: RemoteWorktreeTarget,
}

impl RemoteWorktreesRequest {
    pub(crate) fn first(&self) -> Self {
        let target = match &self.target {
            RemoteWorktreeTarget::Directory { .. } => {
                RemoteWorktreeTarget::Directory { after: None }
            }
            target => target.clone(),
        };
        Self {
            scope: self.scope.clone(),
            target,
        }
    }
}

#[derive(Clone, Debug)]
pub struct RemoteWorktreeChange {
    pub scope: RemoteWorktreeScope,
    pub change: ChangeHostWorktree,
}

impl RemoteWorktreeChange {
    pub fn details(&self) -> RemoteWorktreesRequest {
        RemoteWorktreesRequest {
            scope: self.scope.clone(),
            target: RemoteWorktreeTarget::Record {
                source: self.change.source.clone(),
                id: self.change.id.clone(),
            },
        }
    }
}

#[derive(Clone, Debug)]
pub struct RemoteWorktreeRemoval {
    pub request: RemoteWorktreeChange,
    pub checkout: String,
    pub repository: String,
    pub pending_force: Option<bool>,
}

pub enum RemoteWorktreesView {
    Directory(HostWorktreeDirectoryPage),
    Registry(HostWorktreeRegistryView),
}

pub struct RemoteWorktreesPage {
    pub request: RemoteWorktreesRequest,
    pub view: RemoteWorktreesView,
    pub title: String,
}

impl RemoteWorktreesPage {
    pub fn new(request: RemoteWorktreesRequest, view: RemoteWorktreesView) -> Self {
        let scope = &request.scope;
        let title = match &view {
            RemoteWorktreesView::Directory(_) => format!("Worktrees / {}", scope.host.alias),
            RemoteWorktreesView::Registry(page) => {
                format!("Worktrees / {} / {}", scope.host.alias, page.location.title)
            }
        };
        Self {
            request,
            view,
            title,
        }
    }

    pub(in crate::flow_hub) fn append(
        &mut self,
        previous: Option<&mut Self>,
    ) -> Result<(), String> {
        let RemoteWorktreeTarget::Directory { after: Some(after) } = &self.request.target else {
            return Ok(());
        };
        let Some(previous) = previous else {
            return Err("Worktrees directory changed; refresh to restart".into());
        };
        let (RemoteWorktreesView::Directory(page), RemoteWorktreesView::Directory(old)) =
            (&mut self.view, &mut previous.view)
        else {
            return Err("Worktrees directory changed; refresh to restart".into());
        };
        if previous.request.scope != self.request.scope || old.next.as_ref() != Some(after) {
            return Err("Worktrees cursor changed; refresh to restart".into());
        }
        let locations = std::mem::replace(&mut page.locations, std::mem::take(&mut old.locations));
        page.locations.extend(locations);
        page.errors.append(&mut old.errors);
        Ok(())
    }

    pub(in crate::flow_hub) fn first(&self) -> HubRequest {
        HubRequest::RemoteWorktrees(self.request.first())
    }

    pub(in crate::flow_hub) fn next(&self) -> Option<HubRequest> {
        let RemoteWorktreesView::Directory(page) = &self.view else {
            return None;
        };
        page.next.as_ref().map(|after| {
            self.request.scope.request(RemoteWorktreeTarget::Directory {
                after: Some(after.clone()),
            })
        })
    }

    pub(in crate::flow_hub) fn is_directory(&self) -> bool {
        matches!(self.view, RemoteWorktreesView::Directory(_))
    }

    pub(in crate::flow_hub) fn total(&self) -> usize {
        match (&self.view, &self.request.target) {
            (RemoteWorktreesView::Directory(page), _) => page.locations.len(),
            (RemoteWorktreesView::Registry(page), RemoteWorktreeTarget::Registry { .. }) => {
                page.entries.len()
            }
            _ => self.rows().len(),
        }
    }

    pub(in crate::flow_hub) fn rows(&self) -> Vec<Row> {
        let scope = &self.request.scope;
        match (&self.view, &self.request.target) {
            (RemoteWorktreesView::Directory(page), _) => page
                .locations
                .iter()
                .map(|location| Row {
                    key: RowKey::RemoteWorktreeLocation {
                        scope: scope.clone(),
                        source: location.source.clone(),
                    },
                    title: location.title.clone(),
                    detail: format!(
                        "{} · {} · {}",
                        scope.host.alias, location.repository, location.storage
                    ),
                    action: Action::Load(scope.request(RemoteWorktreeTarget::Registry {
                        source: location.source.clone(),
                    })),
                })
                .chain(page.errors.iter().map(|error| Row {
                    key: RowKey::WorkspaceError(error.clone()),
                    title: "Unavailable worktrees".into(),
                    detail: error.clone(),
                    action: Action::None,
                }))
                .collect(),
            (RemoteWorktreesView::Registry(page), RemoteWorktreeTarget::Registry { source }) => {
                if !page.registry_present {
                    return vec![field(
                        "registry",
                        "Registry missing",
                        page.location.storage.clone(),
                    )];
                }
                page.entries
                    .iter()
                    .map(|entry| Row {
                        key: RowKey::RemoteWorktreeRecord {
                            scope: scope.clone(),
                            source: source.clone(),
                            id: entry.id.clone(),
                        },
                        title: format!("{} · {}", entry.id, entry.state),
                        detail: format!(
                            "{} · {} live refs · {}",
                            checkout_label(&entry.checkout),
                            entry.references.len(),
                            entry.path
                        ),
                        action: Action::Load(scope.request(RemoteWorktreeTarget::Record {
                            source: source.clone(),
                            id: entry.id.clone(),
                        })),
                    })
                    .collect()
            }
            (RemoteWorktreesView::Registry(page), RemoteWorktreeTarget::Record { source, id }) => {
                let Some(entry) = page.entries.iter().find(|entry| &entry.id == id) else {
                    return vec![field("checkout", "Worktree unavailable", id.clone())];
                };
                let mut rows = vec![
                    field("checkout", "Checkout", entry.path.clone()),
                    field("repository", "Repository", page.location.repository.clone()),
                    field("state", "Registry state", entry.state.clone()),
                    field("head", "Git checkout", checkout_label(&entry.checkout)),
                    field(
                        "retention",
                        "Retention",
                        if entry.retained {
                            "Retain"
                        } else {
                            "Automatic"
                        }
                        .into(),
                    ),
                ];
                let request = |change| RemoteWorktreeChange {
                    scope: scope.clone(),
                    change: ChangeHostWorktree {
                        source: source.clone(),
                        id: id.clone(),
                        observed: entry.observed.clone(),
                        change,
                    },
                };
                if let Some(retained) = entry.retention_target {
                    rows.push(Row {
                        key: RowKey::WorkspaceField("retention-change"),
                        title: if retained {
                            "Retain checkout"
                        } else {
                            "Use automatic retention"
                        }
                        .into(),
                        detail: "Enter save".into(),
                        action: Action::ChangeRemoteWorktree(Box::new(request(
                            WorktreeChange::Retain { retained },
                        ))),
                    });
                } else {
                    rows.push(field(
                        "retention-unavailable",
                        "Retention control unavailable",
                        "Host does not allow changing retention for this checkout state".into(),
                    ));
                }
                if entry.releasable {
                    rows.push(Row {
                        key: RowKey::WorkspaceField("release"),
                        title: "Remove checkout".into(),
                        detail: "Enter review removal".into(),
                        action: Action::ReviewRemoteWorktreeRemoval(Box::new(
                            RemoteWorktreeRemoval {
                                request: request(WorktreeChange::Release {
                                    force: entry.pending_force.unwrap_or(false),
                                }),
                                checkout: entry.path.clone(),
                                repository: page.location.repository.clone(),
                                pending_force: entry.pending_force,
                            },
                        )),
                    });
                } else {
                    rows.push(field(
                        "release-unavailable",
                        "Checkout removal unavailable",
                        if !entry.references.is_empty() {
                            format!(
                                "Still referenced by {} Flow(s); close or release them first",
                                entry.references.len()
                            )
                        } else {
                            "Checkout is currently active or retained by the Host".into()
                        },
                    ));
                }
                rows.extend(entry.references.iter().map(|flow| {
                    let address = ViewAddress::Remote {
                        host: scope.host.clone(),
                        flow: atman_runtime::flow_store::FlowRef {
                            session_id: flow.session_id.0.into(),
                            instance_id: atman_rt::FlowInstanceId(flow.instance_id.into()),
                        },
                    };
                    Row {
                        key: RowKey::Flow(address.clone()),
                        title: "Open referencing Flow".into(),
                        detail: format!("{} / {}", flow.session_id.0, flow.instance_id),
                        action: Action::Focus(address),
                    }
                }));
                rows
            }
            _ => vec![],
        }
    }
}

fn field(key: &'static str, title: &str, detail: String) -> Row {
    Row {
        key: RowKey::WorkspaceField(key),
        title: title.into(),
        detail,
        action: Action::None,
    }
}

pub(super) fn checkout_label(checkout: &WorkbenchCheckout) -> String {
    match checkout {
        WorkbenchCheckout::Available {
            head,
            branch,
            dirty,
        } => format!(
            "{} · {} · {}",
            branch
                .as_ref()
                .map_or("detached HEAD", |branch| branch.text.as_str()),
            head.text,
            if *dirty { "Dirty" } else { "Clean" }
        ),
        WorkbenchCheckout::Missing => "Missing".into(),
        WorkbenchCheckout::Unregistered => "Unregistered".into(),
        WorkbenchCheckout::Unavailable { reason } => reason.text.clone(),
    }
}
