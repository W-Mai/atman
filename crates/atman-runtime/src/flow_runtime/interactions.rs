use std::io;

use super::FlowWorker;
use crate::{
    flow_store::{FlowRef, branches::HistoryHead},
    session::{CompactReviewDecision, CompactReviewReceipt, PendingCompactReview},
};

impl FlowWorker {
    /// Check the original User queues without copying private request bodies.
    pub fn awaits_user(
        &self,
        forms: impl IntoIterator<Item = std::sync::Arc<crate::session::FormRegistry>>,
    ) -> bool {
        let context = self.context();
        let inbox = context.deferred_form_inbox();
        let Some(head) = inbox.history_head() else {
            return false;
        };
        let waiting = std::iter::once(context.forms())
            .chain(forms)
            .any(|registry| {
                !registry
                    .inspect_for_flow(&inbox, &head, 1, |_, _| ())
                    .is_empty()
            })
            || self.inspect_compact_review(&head, |_| ()).is_some()
            || context
                .permission_broker()
                .inspect_user_queue(&context.id().to_string(), 1, |requests, groups| {
                    !requests.is_empty() || !groups.is_empty()
                })
                .unwrap_or(true);
        waiting && inbox.history_head().as_ref() == Some(&head)
    }

    /// Observe the current review from the history selection used to prepare its summary.
    pub fn inspect_compact_review<T>(
        &self,
        head: &HistoryHead,
        project: impl FnOnce(&PendingCompactReview) -> T,
    ) -> Option<T> {
        let context = self.context();
        if context.history_head().as_ref() != Some(head) {
            return None;
        }
        context.compact_reviews().inspect_at(head, project)
    }

    /// Deliver a decision to the current review under this Flow's authority fence.
    pub async fn decide_compact_review(
        &self,
        review_id: String,
        head: HistoryHead,
        decision: CompactReviewDecision,
    ) -> io::Result<bool> {
        Ok(self
            .decide_compact_review_with_receipt(review_id, head, decision)
            .await?
            .is_some())
    }

    /// Deliver the decision and observe the originating compaction's eventual checkpoint.
    pub async fn decide_compact_review_with_receipt(
        &self,
        review_id: String,
        head: HistoryHead,
        decision: CompactReviewDecision,
    ) -> io::Result<Option<CompactReviewReceipt>> {
        self.decide_compact_review_authorized(review_id, head, decision, |_| Ok(()))
            .await
    }

    /// Check scoped access before consuming the original review under its writer.
    pub async fn decide_compact_review_authorized(
        &self,
        review_id: String,
        head: HistoryHead,
        decision: CompactReviewDecision,
        authorize: impl FnOnce(&FlowRef) -> io::Result<()> + Send + 'static,
    ) -> io::Result<Option<CompactReviewReceipt>> {
        let reviews = self.context().compact_reviews();
        self.request(move |store| {
            authorize(store.state().address())?;
            Ok((store.history_head() == head)
                .then(|| reviews.decide_at(&review_id, &head, decision))
                .flatten())
        })
        .await
    }
}
