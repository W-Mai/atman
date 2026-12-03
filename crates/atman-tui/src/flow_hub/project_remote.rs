//! Browse remote workspace roots using the Host's path components and selection receipts.

use atman_proto::projects::{WorkspaceFolderPage, WorkspaceRoot};
use uuid::Uuid;

use crate::control::RemoteHost;

use super::{
    Action, HubRequest,
    page::{Row, RowKey},
};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RemoteProjectPath {
    pub host: RemoteHost,
    pub root_id: String,
    pub label: String,
    pub components: Vec<String>,
}

impl RemoteProjectPath {
    fn browse(self, after: Option<Uuid>) -> HubRequest {
        HubRequest::RemoteProject(RemoteProjectRequest::Folders { path: self, after })
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RemoteProjectRequest {
    Roots(RemoteHost),
    Folders {
        path: RemoteProjectPath,
        after: Option<Uuid>,
    },
}

impl RemoteProjectRequest {
    pub(super) fn first(&self) -> Self {
        match self {
            Self::Roots(_) => self.clone(),
            Self::Folders { path, .. } => Self::Folders {
                path: path.clone(),
                after: None,
            },
        }
    }
}

#[derive(Clone)]
pub struct RemoteProjectOpen {
    pub host: RemoteHost,
    pub selection: Uuid,
    pub operation: Uuid,
}

pub enum RemoteProjectPage {
    Roots {
        host: RemoteHost,
        roots: Vec<WorkspaceRoot>,
        title: String,
    },
    Folders {
        path: RemoteProjectPath,
        page: WorkspaceFolderPage,
        operation: Uuid,
        title: String,
    },
}

impl RemoteProjectPage {
    pub(super) fn first(&self) -> HubRequest {
        match self {
            Self::Roots { host, .. } => {
                HubRequest::RemoteProject(RemoteProjectRequest::Roots(host.clone()))
            }
            Self::Folders { path, .. } => path.clone().browse(None),
        }
    }

    pub(super) fn title(&self) -> &str {
        match self {
            Self::Roots { title, .. } | Self::Folders { title, .. } => title,
        }
    }

    pub(super) fn next(&self) -> Option<HubRequest> {
        let Self::Folders { path, page, .. } = self else {
            return None;
        };
        Some(path.clone().browse(Some(page.after?)))
    }

    pub(super) fn total(&self) -> usize {
        match self {
            Self::Roots { roots, .. } => roots.len(),
            Self::Folders { page, .. } => page.folders.len() + 2,
        }
    }

    pub(super) fn rows(&self) -> Vec<Row> {
        match self {
            Self::Roots { host, roots, .. } => roots
                .iter()
                .map(|root| Row {
                    key: RowKey::RemoteFolder(root.id.clone()),
                    title: root.label.clone(),
                    detail: format!("{} · Workspace root", host.alias),
                    action: Action::Load(
                        RemoteProjectPath {
                            host: host.clone(),
                            root_id: root.id.clone(),
                            label: root.label.clone(),
                            components: vec![],
                        }
                        .browse(None),
                    ),
                })
                .collect(),
            Self::Folders {
                path,
                page,
                operation,
                ..
            } => {
                let mut parent = path.clone();
                let (parent, parent_label) = if parent.components.pop().is_some() {
                    (parent.browse(None), "Parent directory")
                } else {
                    (
                        HubRequest::RemoteProject(RemoteProjectRequest::Roots(path.host.clone())),
                        "Workspace roots",
                    )
                };
                let mut rows = vec![
                    Row {
                        key: RowKey::WorkspaceField("workspace parent"),
                        title: "↑ Parent".into(),
                        detail: parent_label.into(),
                        action: Action::Load(parent),
                    },
                    Row {
                        key: RowKey::WorkspaceField("workspace open"),
                        title: "Open this project".into(),
                        detail: format!("Create and open a Session on {}", path.host.alias),
                        action: Action::OpenRemoteProject(Box::new(RemoteProjectOpen {
                            host: path.host.clone(),
                            selection: page.selection,
                            operation: *operation,
                        })),
                    },
                ];
                rows.extend(page.folders.iter().map(|folder| {
                    let mut child = path.clone();
                    child.components.push(folder.clone());
                    Row {
                        key: RowKey::RemoteFolder(folder.clone()),
                        title: folder.clone(),
                        detail: "Directory".into(),
                        action: Action::Load(child.browse(None)),
                    }
                }));
                rows
            }
        }
    }
}
