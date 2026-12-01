//! A manual request and its latest receipt belong to the original Flow context.
use std::sync::{Arc, Mutex};

use uuid::Uuid;

use super::CompactOutcome;
use crate::{RuntimeError, Session, flow_store::branches::HistoryHead, provider::ProviderRegistry};

#[derive(Clone, Debug)]
pub enum ManualState {
    Idle,
    Running,
    Finished(CompactOutcome),
    Failed,
}

#[derive(Clone, Debug)]
pub struct ManualReceipt {
    pub revision: Uuid,
    pub request_id: Option<Uuid>,
    pub head: Option<HistoryHead>,
    pub state: ManualState,
    previous: Option<Uuid>,
}

pub struct ManualCompactions(Mutex<ManualReceipt>);

impl Default for ManualCompactions {
    fn default() -> Self {
        Self(Mutex::new(ManualReceipt {
            revision: Uuid::now_v7(),
            request_id: None,
            head: None,
            state: ManualState::Idle,
            previous: None,
        }))
    }
}

impl ManualCompactions {
    pub fn snapshot(&self) -> ManualReceipt {
        self.0.lock().unwrap().clone()
    }

    pub fn begin(
        self: &Arc<Self>,
        expected: Uuid,
        request: Uuid,
        head: Option<HistoryHead>,
    ) -> Result<(ManualReceipt, Option<ManualCompaction>), RuntimeError> {
        let mut receipt = self.0.lock().unwrap();
        if receipt.request_id == Some(request)
            && receipt.previous == Some(expected)
            && receipt.head == head
        {
            return Ok((receipt.clone(), None));
        }
        if receipt.revision != expected || receipt.request_id == Some(request) {
            return Err(RuntimeError::ToolFailed(
                "Compaction source changed. Refresh the Flow.".into(),
            ));
        }
        if matches!(receipt.state, ManualState::Running) {
            return Err(RuntimeError::ToolFailed(
                "Context compaction is already running.".into(),
            ));
        }
        *receipt = ManualReceipt {
            revision: Uuid::now_v7(),
            request_id: Some(request),
            head: head.clone(),
            state: ManualState::Running,
            previous: Some(expected),
        };
        Ok((
            receipt.clone(),
            Some(ManualCompaction {
                owner: self.clone(),
                head,
                revision: receipt.revision,
            }),
        ))
    }
}

pub struct ManualCompaction {
    owner: Arc<ManualCompactions>,
    revision: Uuid,
    head: Option<HistoryHead>,
}

impl ManualCompaction {
    pub async fn run(
        self,
        session: &Session,
        model: &str,
        providers: &ProviderRegistry,
    ) -> Result<CompactOutcome, RuntimeError> {
        if !Arc::ptr_eq(&self.owner, &session.compaction.manual) {
            return Err(RuntimeError::ToolFailed(
                "Compaction belongs to another Flow".into(),
            ));
        }
        let _guard = session.acquire_compact_lock().await;
        let result = super::compact_locked(
            session,
            model,
            providers,
            Default::default(),
            true,
            self.head.as_ref(),
        )
        .await;
        if let Ok(outcome) = &result {
            self.owner.0.lock().unwrap().state = ManualState::Finished(outcome.clone());
        }
        result
    }
}

impl Drop for ManualCompaction {
    fn drop(&mut self) {
        let mut receipt = self.owner.0.lock().unwrap();
        if receipt.revision == self.revision && matches!(receipt.state, ManualState::Running) {
            receipt.state = ManualState::Failed;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_retry_observes_its_receipt_and_an_older_view_cannot_start_another_job() {
        let owner = Arc::new(ManualCompactions::default());
        let original = owner.snapshot().revision;
        let id = Uuid::now_v7();
        let (receipt, task) = owner.begin(original, id, None).unwrap();
        let (replayed, duplicate) = owner.begin(original, id, None).unwrap();
        assert_eq!(replayed.revision, receipt.revision);
        assert!(duplicate.is_none());
        assert!(owner.begin(receipt.revision, Uuid::now_v7(), None).is_err());
        drop(task);
        let (failed, duplicate) = owner.begin(original, id, None).unwrap();
        assert!(matches!(failed.state, ManualState::Failed) && duplicate.is_none());
        let (_, next) = owner.begin(receipt.revision, Uuid::now_v7(), None).unwrap();
        assert!(next.is_some() && owner.begin(original, id, None).is_err());
    }
}
