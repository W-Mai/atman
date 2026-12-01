//! A loaded Flow's current organization review. Store writes consume the exact reviewed proposals.
use super::{MemoryId, confession::ConfessionChange, organization::OrganizationProposal};
use anyhow::{Result, ensure};
use std::{collections::HashSet, sync::Mutex};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

#[derive(Default)]
pub struct OrganizationReview(Mutex<Record>);

#[derive(Default)]
pub enum Stage {
    #[default]
    Idle,
    Generating {
        completed: usize,
        total: usize,
        stop: CancellationToken,
    },
    Review(Vec<OrganizationProposal>),
    Applying,
    Applied(usize),
    Cancelled,
    GenerationFailed,
    ApplyFailed,
}

pub struct Record {
    pub revision: Uuid,
    pub stage: Stage,
    pub request: Option<Uuid>,
    store: String,
    previous: Option<Uuid>,
    selection: Option<(bool, HashSet<MemoryId>)>,
}

impl Default for Record {
    fn default() -> Self {
        Self {
            revision: Uuid::now_v7(),
            stage: Stage::Idle,
            request: None,
            store: String::new(),
            previous: None,
            selection: None,
        }
    }
}

impl OrganizationReview {
    pub fn inspect<T>(&self, store: &str, f: impl FnOnce(&Record) -> T) -> Result<T> {
        let record = self.0.lock().unwrap();
        ensure!(
            record.store.is_empty() || record.store == store,
            "Organization project changed"
        );
        Ok(f(&record))
    }

    pub fn begin(
        &self,
        store: &str,
        previous: Uuid,
        request: Uuid,
    ) -> Result<Option<(Uuid, CancellationToken)>> {
        let mut record = self.0.lock().unwrap();
        if record.store == store
            && record.request == Some(request)
            && record.previous == Some(previous)
        {
            return Ok(None);
        }
        ensure!(
            record.revision == previous
                && record.request != Some(request)
                && !matches!(record.stage, Stage::Generating { .. } | Stage::Applying),
            "Organization changed. Refresh the review."
        );
        let stop = CancellationToken::new();
        let revision = Uuid::now_v7();
        *record = Record {
            revision,
            request: Some(request),
            previous: Some(previous),
            store: store.into(),
            selection: None,
            stage: Stage::Generating {
                completed: 0,
                total: 0,
                stop: stop.clone(),
            },
        };
        Ok(Some((revision, stop)))
    }

    pub fn progress(&self, revision: Uuid, done: usize, count: usize) {
        let mut record = self.0.lock().unwrap();
        if record.revision == revision
            && let Stage::Generating {
                completed, total, ..
            } = &mut record.stage
        {
            *completed = done;
            *total = count;
        }
    }

    pub fn finish(&self, revision: Uuid, proposals: Option<Vec<OrganizationProposal>>) {
        let mut record = self.0.lock().unwrap();
        if record.revision == revision && matches!(record.stage, Stage::Generating { .. }) {
            record.stage = proposals.map_or(Stage::GenerationFailed, Stage::Review);
        }
    }

    pub fn cancel(&self, store: &str, revision: Uuid) -> Result<()> {
        let mut record = self.0.lock().unwrap();
        ensure!(
            record.store == store && record.revision == revision,
            "Organization changed"
        );
        match &record.stage {
            Stage::Generating { stop, .. } => stop.cancel(),
            Stage::Review(_) | Stage::Cancelled => (),
            _ => anyhow::bail!("Organization cannot be cancelled now"),
        }
        record.stage = Stage::Cancelled;
        Ok(())
    }

    pub fn apply(
        &self,
        store: &str,
        revision: Uuid,
        except: bool,
        ids: HashSet<MemoryId>,
    ) -> Result<Option<Vec<ConfessionChange>>> {
        let mut record = self.0.lock().unwrap();
        ensure!(
            record.store == store && record.revision == revision,
            "Organization changed"
        );
        if matches!(record.stage, Stage::Applying | Stage::Applied(_)) {
            ensure!(
                record.selection.as_ref() == Some(&(except, ids)),
                "Another selection was applied"
            );
            return Ok(None);
        }
        let Stage::Review(proposals) = &record.stage else {
            anyhow::bail!("Proposals are unavailable")
        };
        ensure!(
            proposals.iter().filter(|p| ids.contains(&p.id)).count() == ids.len(),
            "Unknown organization record"
        );
        let now = chrono::Utc::now();
        let changes = proposals
            .iter()
            .filter(|p| ids.contains(&p.id) != except)
            .map(|p| ConfessionChange::Organized {
                id: p.id.clone(),
                base_revision: p.base_revision,
                category: p.category.clone(),
                related_ids: p.related_ids.clone(),
                changed_at: now,
            })
            .collect::<Vec<_>>();
        ensure!(!changes.is_empty(), "Select records first");
        record.stage = Stage::Applying;
        record.selection = Some((except, ids));
        Ok(Some(changes))
    }

    pub fn applied(&self, revision: Uuid, count: Option<usize>) {
        let mut record = self.0.lock().unwrap();
        if record.revision == revision && matches!(record.stage, Stage::Applying) {
            record.stage = count.map_or(Stage::ApplyFailed, Stage::Applied);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancelled_work_cannot_replace_a_new_review_or_apply_its_selection() {
        let review = OrganizationReview::default();
        let snapshot = || review.inspect("project", |r| r.revision).unwrap();
        let previous = snapshot();
        let first = Uuid::now_v7();
        let (old, stop) = review.begin("project", previous, first).unwrap().unwrap();
        assert!(review.begin("project", previous, first).unwrap().is_none());
        review.cancel("project", old).unwrap();
        assert!(stop.is_cancelled());
        let (current, _) = review
            .begin("project", old, Uuid::now_v7())
            .unwrap()
            .unwrap();
        let id = MemoryId::now();
        let proposal = OrganizationProposal {
            id: id.clone(),
            title: "Entry".into(),
            base_revision: 3,
            category: "Category".into(),
            reason: String::new(),
            related_ids: Vec::new(),
        };
        review.finish(current, Some(vec![proposal]));
        review.finish(old, None);
        assert!(review.apply("project", old, true, HashSet::new()).is_err());
        assert!(
            review
                .apply("project", current, true, HashSet::from([MemoryId::now()]))
                .is_err()
        );
        let picked = HashSet::from([id]);
        let changes = review
            .apply("project", current, false, picked.clone())
            .unwrap()
            .unwrap();
        assert!(matches!(
            &changes[..],
            [ConfessionChange::Organized {
                base_revision: 3,
                ..
            }]
        ));
        assert!(review.cancel("project", current).is_err());
        review.applied(current, Some(1));
        assert!(
            review
                .apply("project", current, false, picked)
                .unwrap()
                .is_none()
        );
        assert!(
            review
                .apply("project", current, true, HashSet::new())
                .is_err()
        );
    }
}
