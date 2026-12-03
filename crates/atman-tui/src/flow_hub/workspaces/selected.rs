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
        if self.request.after.is_none() {
            return Ok(());
        }
        let previous = previous.ok_or("Worktree directory changed. Refresh to restart.")?;
        self.merge(previous, false)
    }

    pub(in crate::flow_hub) fn merge(
        &mut self,
        previous: &mut Self,
        continued: bool,
    ) -> Result<(), String> {
        let observed = previous.next_cursor();
        if (continued && previous.request != self.request)
            || (!continued
                && (previous.request.hidden != self.request.hidden
                    || observed != self.request.after))
        {
            return Err("Worktree directory cursor changed. Refresh to restart.".into());
        }
        let updated: BTreeSet<_> = self
            .remotes
            .iter()
            .map(|page| page.request.scope.host.alias.to_string())
            .chain(self.local.is_some().then(|| "local".to_owned()))
            .chain(self.failures.iter().map(|(alias, _)| alias.clone()))
            .collect();
        if let Some(local) = &self.local {
            match (&self.request.after, &observed) {
                (None, _) if local.after.is_none() && previous.local.is_none() => {}
                (Some(expected), Some(observed))
                    if local.after.is_some()
                        && local.after == expected.local
                        && expected.local == observed.local => {}
                _ => return Err("Local worktree cursor changed. Refresh to restart.".into()),
            }
        }
        for incoming in &self.remotes {
            let RemoteWorktreeTarget::Directory { after } = &incoming.request.target else {
                return Err("Expected a Host worktree directory".into());
            };
            let source = CatalogHost::Remote(incoming.request.scope.host.clone());
            let lookup = |cursor: &SelectedWorktreeCursor| {
                cursor
                    .remote
                    .iter()
                    .find(|(host, _)| *host == source)
                    .map(|(_, next)| next.clone())
            };
            let expected = self.request.after.as_ref().and_then(lookup);
            let current = observed.as_ref().and_then(lookup);
            if &expected != after
                || current != expected
                || (after.is_none()
                    && previous
                        .remotes
                        .iter()
                        .any(|page| page.request.scope == incoming.request.scope))
                || (after.is_none() && self.request.after.is_some())
            {
                return Err("Worktree directory returned a different Host or cursor".into());
            }
        }
        if let Some(local) = &mut self.local {
            local.append(previous.local.as_mut())?;
        } else {
            self.local = previous.local.take();
        }
        let mut remotes = std::mem::take(&mut previous.remotes);
        for mut incoming in std::mem::take(&mut self.remotes) {
            if self.request.after.is_none() {
                remotes.push(incoming);
                continue;
            }
            let old = remotes
                .iter_mut()
                .find(|page| page.request.scope == incoming.request.scope)
                .ok_or("Worktree Host no longer matches its directory")?;
            incoming.append(Some(old))?;
            *old = incoming;
        }
        remotes.sort_by(|left, right| {
            left.request
                .scope
                .host
                .alias
                .cmp(&right.request.scope.host.alias)
        });
        self.remotes = remotes;
        self.failures.extend(
            previous
                .failures
                .drain(..)
                .filter(|(alias, _)| !updated.contains(alias)),
        );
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
