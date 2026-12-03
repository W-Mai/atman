//! One worktree directory for the Hosts selected in Projects.

use std::collections::BTreeSet;

use atman_proto::worktrees::WorktreeScanCursor;

use crate::flow_hub::{
    Action, CatalogHost, HubRequest,
    page::{Row, RowKey},
};

use super::{
    WorkspaceCursor, WorkspaceDirectory,
    remote::{RemoteWorktreeTarget, RemoteWorktreesPage, RemoteWorktreesView},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectedWorktreeCursor {
    pub local: Option<WorkspaceCursor>,
    pub remote: Vec<(CatalogHost, WorktreeScanCursor)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectedWorktreeRequest {
    pub hidden: BTreeSet<String>,
    pub after: Option<SelectedWorktreeCursor>,
}

impl SelectedWorktreeRequest {
    pub(in crate::flow_hub) fn first(&self) -> Self {
        Self {
            hidden: self.hidden.clone(),
            after: None,
        }
    }
}

pub struct SelectedWorktreesPage {
    pub request: SelectedWorktreeRequest,
    pub local: Option<WorkspaceDirectory>,
    pub remotes: Vec<RemoteWorktreesPage>,
    pub failures: Vec<(String, String)>,
}

impl SelectedWorktreesPage {
    pub(in crate::flow_hub) fn first(&self) -> HubRequest {
        HubRequest::SelectedWorktrees(self.request.first())
    }

    fn next_cursor(&self) -> Option<SelectedWorktreeCursor> {
        let local = self.local.as_ref().and_then(|page| page.next.clone());
        let remote = self
            .remotes
            .iter()
            .filter_map(|batch| {
                let RemoteWorktreesView::Directory(page) = &batch.view else {
                    return None;
                };
                Some((
                    CatalogHost::Remote(batch.request.scope.host.clone()),
                    page.next.clone()?,
                ))
            })
            .collect::<Vec<_>>();
        (local.is_some() || !remote.is_empty()).then_some(SelectedWorktreeCursor { local, remote })
    }

    pub(in crate::flow_hub) fn next(&self) -> Option<HubRequest> {
        Some(HubRequest::SelectedWorktrees(SelectedWorktreeRequest {
            hidden: self.request.hidden.clone(),
            after: Some(self.next_cursor()?),
        }))
    }

    pub(in crate::flow_hub) fn append(
        &mut self,
        previous: Option<&mut Self>,
    ) -> Result<(), String> {
        let Some(cursor) = &self.request.after else {
            return Ok(());
        };
        let previous = previous.ok_or("Worktree directory changed. Refresh to restart.")?;
        if previous.next_cursor().as_ref() != Some(cursor)
            || previous.request.hidden != self.request.hidden
            || self.remotes.iter().any(|incoming| {
                let host = &incoming.request.scope.host;
                let RemoteWorktreeTarget::Directory { after: Some(after) } =
                    &incoming.request.target
                else {
                    return true;
                };
                !cursor.remote.iter().any(|(source, next)| {
                    *source == CatalogHost::Remote(host.clone()) && next == after
                })
            })
            || self
                .local
                .as_ref()
                .is_some_and(|page| page.after != cursor.local)
        {
            return Err("Worktree directory cursor changed. Refresh to restart.".into());
        }
        if let Some(local) = &mut self.local {
            local.append(previous.local.as_mut())?;
        } else {
            self.local = previous.local.take();
        }
        let mut remotes = std::mem::take(&mut previous.remotes);
        for mut incoming in std::mem::take(&mut self.remotes) {
            let old = remotes
                .iter_mut()
                .find(|page| page.request.scope == incoming.request.scope)
                .ok_or("Worktree Host no longer matches its directory")?;
            incoming.append(Some(old))?;
            *old = incoming;
        }
        self.remotes = remotes;
        self.failures
            .extend(previous.failures.drain(..).filter(|(alias, _)| {
                !(alias == "local" && cursor.local.is_some())
                    && !cursor.remote.iter().any(|(host, _)| host.alias() == alias)
            }));
        Ok(())
    }

    pub(in crate::flow_hub) fn total(&self) -> usize {
        self.local.as_ref().map_or(0, |page| page.locations.len())
            + self
                .remotes
                .iter()
                .map(RemoteWorktreesPage::total)
                .sum::<usize>()
    }

    pub(in crate::flow_hub) fn rows(&self) -> Vec<Row> {
        let mut rows = Vec::new();
        if let Some(local) = &self.local {
            rows.extend(local.rows().into_iter().map(|mut row| {
                row.detail = format!("local · {}", row.detail);
                row
            }));
        }
        for page in &self.remotes {
            rows.extend(page.rows());
        }
        rows.extend(self.failures.iter().map(|(alias, error)| Row {
            key: RowKey::WorkspaceError(alias.clone()),
            title: format!("{alias} · unavailable"),
            detail: error.clone(),
            action: Action::Load(self.first()),
        }));
        rows
    }
}
