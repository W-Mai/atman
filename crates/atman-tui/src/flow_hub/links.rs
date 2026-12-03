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
        let Some(previous) = previous else {
            return Err("Link directory changed; refresh to restart".into());
        };
        if previous.next() != Some(HubRequest::SelectedHostLinks(self.request.clone()))
            || self.batches.iter().any(|batch| {
                !self
                    .request
                    .after
                    .iter()
                    .any(|(source, _)| source == &batch.source)
            })
        {
            return Err("Link directory cursors changed; refresh to restart".into());
        }
        let mut current = std::mem::take(&mut previous.batches);
        for mut batch in std::mem::take(&mut self.batches) {
            let slot = current
                .iter_mut()
                .find(|slot| slot.source == batch.source)
                .expect("observed Host batch");
            slot.relations.append(&mut batch.relations);
            slot.progress.errors.append(&mut batch.progress.errors);
            slot.progress.scanned += batch.progress.scanned;
            slot.progress.total = batch.progress.total;
            slot.progress.next = batch.progress.next;
        }
        self.batches = current;
        self.failures
            .extend(
                std::mem::take(&mut previous.failures)
                    .into_iter()
                    .filter(|(alias, _)| {
                        !self
                            .request
                            .after
                            .iter()
                            .any(|(source, _)| source.alias() == alias)
                    }),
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
