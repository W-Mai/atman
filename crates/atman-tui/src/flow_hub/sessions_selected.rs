//! FlowHub Session listings from the selected Hosts.

use std::collections::BTreeSet;

use atman_proto::SessionId;

use super::{
    Action, CatalogHost, HubRequest, SessionDirectory,
    page::{Row, RowKey, session_row},
};
use crate::project_hub::SessionTarget;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectedSessionCursor {
    pub local: Option<SessionTarget>,
    pub remotes: Vec<(CatalogHost, SessionId)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectedSessionsRequest {
    pub hidden: BTreeSet<String>,
    pub after: Option<SelectedSessionCursor>,
}

impl SelectedSessionsRequest {
    pub(super) fn first(&self) -> Self {
        Self {
            hidden: self.hidden.clone(),
            after: None,
        }
    }
}

pub struct SelectedSessionsPage {
    pub request: SelectedSessionsRequest,
    pub batches: Vec<(CatalogHost, SessionDirectory)>,
    pub failures: Vec<(String, String)>,
}

impl SelectedSessionsPage {
    pub(super) fn first(&self) -> HubRequest {
        HubRequest::SelectedSessions(self.request.first())
    }

    fn next_cursor(&self) -> Option<SelectedSessionCursor> {
        let local = self.batches.iter().find_map(|(source, page)| {
            (*source == CatalogHost::Local)
                .then(|| page.next.clone())
                .flatten()
        });
        let remotes = self
            .batches
            .iter()
            .filter_map(|(source, page)| {
                let SessionTarget::Remote { host, session } = page.next.as_ref()? else {
                    return None;
                };
                (*source == CatalogHost::Remote(host.clone()))
                    .then(|| (source.clone(), SessionId(*session)))
            })
            .collect::<Vec<_>>();
        (local.is_some() || !remotes.is_empty()).then_some(SelectedSessionCursor { local, remotes })
    }

    pub(super) fn next(&self) -> Option<HubRequest> {
        Some(HubRequest::SelectedSessions(SelectedSessionsRequest {
            after: Some(self.next_cursor()?),
            ..self.request.first()
        }))
    }

    pub(super) fn append(&mut self, previous: Option<&mut Self>) -> Result<(), String> {
        if self.request.after.is_none() {
            return Ok(());
        }
        let previous = previous.ok_or("Session directory changed. Refresh to restart.")?;
        self.merge(previous, false)
    }

    pub(super) fn merge(&mut self, previous: &mut Self, continued: bool) -> Result<(), String> {
        let observed = previous.next_cursor();
        if (continued && previous.request != self.request)
            || (!continued
                && (previous.request.hidden != self.request.hidden
                    || observed != self.request.after))
        {
            return Err("Session directory cursor changed. Refresh to restart.".into());
        }
        let updated: BTreeSet<_> = self
            .batches
            .iter()
            .map(|(source, _)| source.alias().to_owned())
            .chain(self.failures.iter().map(|(alias, _)| alias.clone()))
            .collect();
        for (source, _) in &self.batches {
            let matches = match (&self.request.after, &observed, source) {
                (None, _, _) => !previous.batches.iter().any(|(host, _)| host == source),
                (Some(expected), Some(observed), CatalogHost::Local) => {
                    expected.local.is_some() && expected.local == observed.local
                }
                (Some(expected), Some(observed), CatalogHost::Remote(_)) => {
                    expected.remotes.iter().any(|(host, cursor)| {
                        host == source
                            && observed
                                .remotes
                                .iter()
                                .any(|(current, next)| current == host && next == cursor)
                    })
                }
                _ => false,
            };
            if !matches {
                return Err("Session directory cursor changed. Refresh to restart.".into());
            }
        }
        for (source, incoming) in std::mem::take(&mut self.batches) {
            if self.request.after.is_none() {
                previous.batches.push((source, incoming));
                continue;
            }
            let (_, current) = previous
                .batches
                .iter_mut()
                .find(|(host, _)| *host == source)
                .ok_or("Observed Session directory Host changed")?;
            current.sessions.extend(incoming.sessions);
            current.next = incoming.next;
            current.total = incoming.total;
        }
        self.batches = std::mem::take(&mut previous.batches);
        self.batches
            .sort_by(|(left, _), (right, _)| left.alias().cmp(right.alias()));
        self.failures.extend(
            previous
                .failures
                .drain(..)
                .filter(|(alias, _)| !updated.contains(alias)),
        );
        Ok(())
    }

    pub(super) fn total(&self) -> usize {
        self.batches.iter().map(|(_, page)| page.total).sum()
    }

    pub(super) fn rows(&self) -> Vec<Row> {
        self.batches
            .iter()
            .flat_map(|(host, page)| {
                page.sessions.iter().map(|record| {
                    let mut row = session_row(record);
                    row.detail = format!("{} · {}", host.alias(), row.detail);
                    row
                })
            })
            .chain(self.failures.iter().map(|(alias, error)| Row {
                key: RowKey::SessionHostFailure(alias.clone()),
                title: format!("{alias} · unavailable"),
                detail: error.clone(),
                action: Action::Load(self.first()),
            }))
            .chain(std::iter::once(Row {
                key: RowKey::ManagementField("Directory"),
                title: "Management".into(),
                detail: "Selected Hosts and their Profile permissions".into(),
                action: Action::Load(HubRequest::SelectedManagement {
                    hidden: self.request.hidden.clone(),
                }),
            }))
            .collect()
    }
}
