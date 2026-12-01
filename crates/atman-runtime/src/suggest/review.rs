//! A proposal is owned by the originating loaded Flow. Only its retained source can be installed.
use super::Proposal;
use crate::flow_store::branches::HistoryHead;
use anyhow::{Result, ensure};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

#[derive(Clone, Debug)]
pub enum Outcome {
    Idle,
    Generating,
    NoneFound,
    Review {
        proposal: Arc<Proposal>,
        directory: PathBuf,
        expires: Instant,
        closed: CancellationToken,
    },
    Installing,
    Installed {
        name: String,
        path: PathBuf,
    },
    Discarded,
    Expired,
    Failed,
}

#[derive(Clone, Debug)]
pub struct Receipt {
    pub revision: Uuid,
    pub head: Option<HistoryHead>,
    pub request: Option<Uuid>,
    pub outcome: Outcome,
    previous: Option<Uuid>,
}

impl Receipt {
    fn set(&mut self, outcome: Outcome) {
        if let Outcome::Review { closed, .. } = &self.outcome {
            closed.cancel();
        }
        self.outcome = outcome;
    }
}

pub struct Suggestions(Mutex<Receipt>);
impl Default for Suggestions {
    fn default() -> Self {
        Self(Mutex::new(Receipt {
            revision: Uuid::now_v7(),
            head: None,
            request: None,
            previous: None,
            outcome: Outcome::Idle,
        }))
    }
}

impl Suggestions {
    fn current(&self) -> std::sync::MutexGuard<'_, Receipt> {
        let mut receipt = self.0.lock().unwrap();
        if matches!(&receipt.outcome, Outcome::Review { expires, .. } if *expires <= Instant::now())
        {
            receipt.set(Outcome::Expired);
        }
        receipt
    }

    pub fn snapshot(&self) -> Receipt {
        self.current().clone()
    }

    pub fn begin(
        self: &Arc<Self>,
        revision: Uuid,
        request: Uuid,
        head: HistoryHead,
    ) -> Result<(Receipt, Option<Pending>)> {
        let mut receipt = self.current();
        if receipt.request == Some(request)
            && receipt.previous == Some(revision)
            && receipt.head.as_ref() == Some(&head)
        {
            return Ok((receipt.clone(), None));
        }
        ensure!(
            receipt.revision == revision && receipt.request != Some(request),
            "The suggestion changed. Refresh this Flow."
        );
        ensure!(
            !matches!(receipt.outcome, Outcome::Generating | Outcome::Installing)
                && !(receipt.head.as_ref() == Some(&head)
                    && matches!(receipt.outcome, Outcome::Review { .. })),
            "A suggestion is already pending."
        );
        receipt.set(Outcome::Generating);
        receipt.previous = Some(revision);
        receipt.revision = Uuid::now_v7();
        receipt.request = Some(request);
        receipt.head = Some(head);
        Ok((
            receipt.clone(),
            Some(Pending {
                owner: self.clone(),
                revision: receipt.revision,
                finished: false,
            }),
        ))
    }

    pub fn discard(&self, revision: Uuid, head: &HistoryHead) -> Result<Receipt> {
        let mut receipt = self.current();
        ensure!(
            receipt.revision == revision && receipt.head.as_ref() == Some(head),
            "Suggestion source changed."
        );
        ensure!(
            matches!(receipt.outcome, Outcome::Review { .. } | Outcome::Discarded),
            "This suggestion cannot be discarded."
        );
        receipt.set(Outcome::Discarded);
        Ok(receipt.clone())
    }

    pub fn install(
        self: &Arc<Self>,
        revision: Uuid,
        head: &HistoryHead,
    ) -> Result<(Receipt, Option<Installation>)> {
        let mut receipt = self.current();
        ensure!(
            receipt.revision == revision && receipt.head.as_ref() == Some(head),
            "Suggestion source changed."
        );
        if matches!(
            receipt.outcome,
            Outcome::Installing | Outcome::Installed { .. }
        ) {
            return Ok((receipt.clone(), None));
        }
        let Outcome::Review {
            proposal,
            directory,
            ..
        } = &receipt.outcome
        else {
            anyhow::bail!("This proposal is no longer available for installation.");
        };
        let installation = Installation {
            pending: Pending {
                owner: self.clone(),
                revision,
                finished: false,
            },
            proposal: proposal.clone(),
            directory: directory.clone(),
        };
        receipt.set(Outcome::Installing);
        Ok((receipt.clone(), Some(installation)))
    }
}

pub struct Pending {
    owner: Arc<Suggestions>,
    revision: Uuid,
    finished: bool,
}
impl Pending {
    pub async fn review(self, proposal: Option<Proposal>, directory: PathBuf) {
        let Some(proposal) = proposal else {
            self.finish(Outcome::NoneFound);
            return;
        };
        let closed = CancellationToken::new();
        let expires = Instant::now() + Duration::from_secs(300);
        // Keep the original Session admission through review. Host shutdown cancels this future.
        let _review = ReviewLifetime {
            owner: self.owner.clone(),
            revision: self.revision,
        };
        self.finish(Outcome::Review {
            proposal: Arc::new(proposal),
            directory,
            expires,
            closed: closed.clone(),
        });
        tokio::select! { _ = closed.cancelled() => {}, _ = tokio::time::sleep_until(expires.into()) => {} }
    }
    fn finish(mut self, outcome: Outcome) {
        let mut receipt = self.owner.0.lock().unwrap();
        if receipt.revision == self.revision {
            receipt.set(outcome);
        }
        self.finished = true;
    }
}
impl Drop for Pending {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        let mut receipt = self.owner.0.lock().unwrap();
        if self.revision == receipt.revision
            && matches!(receipt.outcome, Outcome::Generating | Outcome::Installing)
        {
            receipt.outcome = Outcome::Failed;
        }
    }
}

struct ReviewLifetime {
    owner: Arc<Suggestions>,
    revision: Uuid,
}
impl Drop for ReviewLifetime {
    fn drop(&mut self) {
        let mut receipt = self.owner.0.lock().unwrap();
        if receipt.revision == self.revision && matches!(receipt.outcome, Outcome::Review { .. }) {
            receipt.set(Outcome::Expired);
        }
    }
}

pub struct Installation {
    pending: Pending,
    proposal: Arc<Proposal>,
    directory: PathBuf,
}
impl Installation {
    pub fn commit(self) -> Result<()> {
        let (name, path) = self.proposal.install(&self.directory)?;
        self.pending.finish(Outcome::Installed { name, path });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flow_store::source_capture::ConversationBranchId;

    #[tokio::test]
    async fn retiring_a_review_expires_only_an_unclaimed_proposal() {
        let owner = Arc::new(Suggestions::default());
        let directory = tempfile::tempdir().unwrap();
        let head = HistoryHead {
            branch: ConversationBranchId::random(),
            version: 0.into(),
        };
        for install in [false, true] {
            let previous = owner.snapshot().revision;
            let request = Uuid::now_v7();
            let (receipt, pending) = owner.begin(previous, request, head.clone()).unwrap();
            assert!(
                owner
                    .begin(previous, request, head.clone())
                    .unwrap()
                    .1
                    .is_none()
            );
            let proposal = Proposal {
                name: "example".into(),
                source: "flow example() -> string { return \"ok\" }".into(),
            };
            let mut review = Box::pin(
                pending
                    .unwrap()
                    .review(Some(proposal), directory.path().to_owned()),
            );
            assert!(futures::poll!(review.as_mut()).is_pending());
            if install {
                let (_, installation) = owner.install(receipt.revision, &head).unwrap();
                assert!(owner.install(receipt.revision, &head).unwrap().1.is_none());
                review.await;
                assert!(matches!(owner.snapshot().outcome, Outcome::Installing));
                installation.unwrap().commit().unwrap();
                assert!(matches!(
                    owner.snapshot().outcome,
                    Outcome::Installed { .. }
                ));
            } else {
                drop(review);
                assert!(matches!(owner.snapshot().outcome, Outcome::Expired));
                assert!(owner.install(receipt.revision, &head).is_err());
            }
        }
    }
}
