//! Merge relation pages while keeping pagination and endpoint identity on the original Host.

use std::collections::BTreeSet;

use atman_runtime::flow_store::relation::FlowRelation;
use uuid::Uuid;

use super::{
    Action, HubRequest, RelationProgress,
    page::{self, Endpoint, Row, RowKey},
};
use crate::control::RemoteHost;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CatalogHost {
    Local,
    Remote(RemoteHost),
}

impl CatalogHost {
    pub fn alias(&self) -> &str {
        match self {
            Self::Local => "local",
            Self::Remote(host) => &host.alias,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectedLinksRequest {
    pub hidden: BTreeSet<String>,
    pub after: Vec<(CatalogHost, Uuid)>,
}

pub struct LinkBatch {
    pub source: CatalogHost,
    pub relations: Vec<FlowRelation>,
    pub progress: RelationProgress,
}

pub struct SelectedLinksPage {
    pub request: SelectedLinksRequest,
    pub batches: Vec<LinkBatch>,
    pub failures: Vec<(String, String)>,
}

impl SelectedLinksPage {
    pub(super) fn first(&self) -> HubRequest {
        HubRequest::SelectedHostLinks(SelectedLinksRequest {
            hidden: self.request.hidden.clone(),
            after: Vec::new(),
        })
    }

    pub(super) fn next(&self) -> Option<HubRequest> {
        let after = self
            .batches
            .iter()
            .filter_map(|batch| Some((batch.source.clone(), batch.progress.next?)))
            .collect::<Vec<_>>();
        (!after.is_empty()).then(|| {
            HubRequest::SelectedHostLinks(SelectedLinksRequest {
                hidden: self.request.hidden.clone(),
                after,
            })
        })
    }

    pub(super) fn append(&mut self, previous: Option<&mut Self>) -> Result<(), String> {
        if self.request.after.is_empty() {
            return Ok(());
        }
        let previous = previous.ok_or("Link directory changed. Refresh to restart.")?;
        self.merge(previous, false)
    }

    pub(super) fn merge(&mut self, previous: &mut Self, continued: bool) -> Result<(), String> {
        let first = self.request.after.is_empty();
        if (continued && previous.request != self.request)
            || (!continued
                && previous.next().as_ref()
                    != Some(&HubRequest::SelectedHostLinks(self.request.clone())))
        {
            return Err("Link directory cursor changed. Refresh to restart.".into());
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
                        || observed.and_then(|old| old.progress.next.as_ref()) != expected))
            {
                return Err("Link directory returned a different Host or cursor".into());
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
                .ok_or("Link directory source changed")?;
            slot.relations.append(&mut batch.relations);
            slot.progress.errors.append(&mut batch.progress.errors);
            slot.progress.scanned += batch.progress.scanned;
            slot.progress.total = batch.progress.total;
            slot.progress.next = batch.progress.next;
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
        self.batches.iter().map(|batch| batch.relations.len()).sum()
    }

    pub(super) fn status(&self, matches: usize) -> String {
        let scanned: usize = self
            .batches
            .iter()
            .map(|batch| batch.progress.scanned)
            .sum();
        let total: usize = self.batches.iter().map(|batch| batch.progress.total).sum();
        let failures = self.failures.len()
            + self
                .batches
                .iter()
                .map(|batch| batch.progress.errors.len())
                .sum::<usize>();
        format!("{scanned} read / {total} listed · {failures} errors · {matches} matches")
    }

    pub(super) fn rows(&self, endpoint: Endpoint) -> Vec<Row> {
        self.batches
            .iter()
            .flat_map(|batch| {
                let host = match &batch.source {
                    CatalogHost::Local => None,
                    CatalogHost::Remote(host) => Some(host),
                };
                batch
                    .relations
                    .iter()
                    .map(move |relation| {
                        let mut row = page::relation_row(relation, None, endpoint, host);
                        if host.is_none() {
                            row.detail = format!("local · {}", row.detail);
                        }
                        row
                    })
                    .chain(page::relation_errors(&batch.progress, host))
            })
            .chain(self.failures.iter().map(|(alias, error)| Row {
                key: RowKey::LinkHostFailure(alias.clone()),
                title: format!("{alias} · unavailable"),
                detail: error.clone(),
                action: Action::Load(self.first()),
            }))
            .collect()
    }
}
