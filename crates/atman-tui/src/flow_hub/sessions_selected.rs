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
        let Some(cursor) = &self.request.after else {
            return Ok(());
        };
        let previous = previous.ok_or("Session directory changed. Refresh to restart.")?;
        if previous.next_cursor().as_ref() != Some(cursor)
            || previous.request.hidden != self.request.hidden
            || self.batches.iter().any(|(source, _)| match source {
                CatalogHost::Local => cursor.local.is_none(),
                _ => !cursor.remotes.iter().any(|(host, _)| host == source),
            })
        {
            return Err("Session directory cursor changed. Refresh to restart.".into());
        }
        let mut batches = std::mem::take(&mut previous.batches);
        for (source, incoming) in std::mem::take(&mut self.batches) {
            let (_, current) = batches
                .iter_mut()
                .find(|(host, _)| *host == source)
                .ok_or("Observed Session directory Host changed")?;
            current.sessions.extend(incoming.sessions);
            current.next = incoming.next;
            current.total = incoming.total;
        }
        self.batches = batches;
        self.failures
            .extend(previous.failures.drain(..).filter(|(alias, _)| {
                !(alias == "local" && cursor.local.is_some())
                    && !cursor.remotes.iter().any(|(host, _)| host.alias() == alias)
            }));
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
