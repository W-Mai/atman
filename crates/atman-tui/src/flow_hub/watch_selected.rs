//! Selected Host subscription directory and independent pagination cursors.

use std::collections::BTreeSet;

use atman_proto::directories::{HostWatchDirectoryPage, WatchDirectoryPosition};
use atman_runtime::flow_store::FlowRef;

use super::{
    Action, CatalogHost, HubRequest, RemoteWatchOwner,
    page::{Row, RowKey},
};
use crate::control::ViewAddress;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WatchOrigin {
    Local(FlowRef),
    Remote(RemoteWatchOwner),
}

impl WatchOrigin {
    pub(super) fn request(&self) -> HubRequest {
        match self {
            Self::Local(owner) => HubRequest::Watchers {
                owner: owner.clone(),
            },
            Self::Remote(owner) => owner.request(),
        }
    }

    pub(super) fn flow(&self) -> FlowRef {
        match self {
            Self::Local(owner) => owner.clone(),
            Self::Remote(owner) => owner.flow_ref(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectedWatchRequest {
    pub origin: WatchOrigin,
    pub hidden: BTreeSet<String>,
    pub after: Vec<(CatalogHost, WatchDirectoryPosition)>,
}

impl SelectedWatchRequest {
    pub(super) fn first(&self) -> Self {
        Self {
            after: Vec::new(),
            ..self.clone()
        }
    }
}

pub struct WatchBatch {
    pub source: CatalogHost,
    pub page: HostWatchDirectoryPage,
}

pub struct SelectedWatchPage {
    pub request: SelectedWatchRequest,
    pub batches: Vec<WatchBatch>,
    pub failures: Vec<(String, String)>,
}

impl SelectedWatchPage {
    pub(super) fn first(&self) -> HubRequest {
        HubRequest::SelectedWatchCatalog(self.request.first())
    }

    fn next_request(&self) -> Option<SelectedWatchRequest> {
        let after = self
            .batches
            .iter()
            .filter_map(|batch| Some((batch.source.clone(), batch.page.next.clone()?)))
            .collect::<Vec<_>>();
        (!after.is_empty()).then(|| SelectedWatchRequest {
            after,
            ..self.request.first()
        })
    }

    pub(super) fn next(&self) -> Option<HubRequest> {
        self.next_request().map(HubRequest::SelectedWatchCatalog)
    }

    pub(super) fn append(&mut self, previous: Option<&mut Self>) -> Result<(), String> {
        if self.request.after.is_empty() {
            return Ok(());
        }
        let previous = previous.ok_or("Watch directory changed. Refresh to restart.")?;
        self.merge(previous, false)
    }

    pub(super) fn merge(&mut self, previous: &mut Self, continued: bool) -> Result<(), String> {
        let first = self.request.after.is_empty();
        if (continued && previous.request != self.request)
            || (!continued
                && previous.next().as_ref()
                    != Some(&HubRequest::SelectedWatchCatalog(self.request.clone())))
        {
            return Err("Watch directory cursor changed. Refresh to restart.".into());
        }
        let updated: BTreeSet<_> = self
            .batches
            .iter()
            .map(|batch| batch.source.alias().to_owned())
            .chain(self.failures.iter().map(|(alias, _)| alias.clone()))
            .collect();
        for batch in &self.batches {
            let observed = previous
                .batches
                .iter()
                .find(|old| old.source == batch.source);
            let expected = self
                .request
                .after
                .iter()
                .find(|(source, _)| *source == batch.source)
                .map(|(_, cursor)| cursor);
            if (first && observed.is_some())
                || (!first
                    && (expected.is_none()
                        || observed.and_then(|old| old.page.next.as_ref()) != expected))
            {
                return Err("Watch directory returned a different Host or cursor".into());
            }
        }
        let mut batches = std::mem::take(&mut previous.batches);
        for mut batch in std::mem::take(&mut self.batches) {
            if first {
                batches.push(batch);
                continue;
            }
            let slot = batches
                .iter_mut()
                .find(|old| old.source == batch.source)
                .ok_or("Watch directory source changed")?;
            let page = &mut slot.page;
            page.next = batch.page.next.take();
            page.total_sessions = batch.page.total_sessions;
            page.inspected += batch.page.inspected;
            for owner in batch.page.owners.drain(..) {
                if let Some(existing) = page
                    .owners
                    .iter_mut()
                    .find(|existing| existing.owner == owner.owner)
                {
                    *existing = owner;
                } else {
                    page.owners.push(owner);
                }
            }
            page.failures.append(&mut batch.page.failures);
        }
        batches.sort_by(|left, right| left.source.alias().cmp(right.source.alias()));
        self.batches = batches;
        self.failures.extend(
            previous
                .failures
                .drain(..)
                .filter(|(alias, _)| !updated.contains(alias)),
        );
        Ok(())
    }

    pub(super) fn total(&self) -> usize {
        self.batches
            .iter()
            .flat_map(|batch| &batch.page.owners)
            .map(|row| row.total)
            .sum()
    }

    pub(super) fn status(&self, matches: usize) -> String {
        let errors = self.failures.len()
            + self
                .batches
                .iter()
                .map(|batch| batch.page.failures.len())
                .sum::<usize>();
        format!(
            "{} Hosts · {} subscriptions · {errors} errors · {matches} matches",
            self.batches.len(),
            self.total()
        )
    }

    pub(super) fn rows(&self) -> Vec<Row> {
        let mut rows = Vec::new();
        for batch in &self.batches {
            let alias = batch.source.alias();
            for row in &batch.page.owners {
                let (address, request) = match &batch.source {
                    CatalogHost::Local => {
                        let flow = FlowRef {
                            session_id: row.owner.session_id.0.into(),
                            instance_id: atman_rt::FlowInstanceId(row.owner.instance_id.into()),
                        };
                        let request = HubRequest::Watchers {
                            owner: flow.clone(),
                        };
                        (ViewAddress::Instance(flow), request)
                    }
                    CatalogHost::Remote(host) => {
                        let owner = RemoteWatchOwner {
                            host: host.clone(),
                            flow: row.owner.clone(),
                        };
                        let address = ViewAddress::Remote {
                            host: host.clone(),
                            flow: owner.flow_ref(),
                        };
                        (address, owner.request())
                    }
                };
                rows.push(Row {
                    key: RowKey::WatchCatalogOwner(address),
                    title: row.title.clone(),
                    detail: format!(
                        "{alias} · {} active / {} subscriptions",
                        row.active, row.total
                    ),
                    action: Action::Load(request),
                });
            }
            rows.extend(
                batch
                    .page
                    .failures
                    .iter()
                    .map(|error| self.failure(alias, error)),
            );
        }
        rows.extend(
            self.failures
                .iter()
                .map(|(alias, error)| self.failure(alias, error)),
        );
        rows
    }

    fn failure(&self, alias: &str, error: &str) -> Row {
        Row {
            key: RowKey::WatchCatalogFailure(alias.to_owned(), error.to_owned()),
            title: format!("{alias} · unavailable"),
            detail: error.to_owned(),
            action: Action::Load(self.first()),
        }
    }
}
