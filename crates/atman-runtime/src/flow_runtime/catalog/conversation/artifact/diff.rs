//! Query the original committed execution patch without an execution owner.

use crate::{
    event_log::journal::CommitReceipt, flow_store::branches::ConversationDiffPage,
    projection::flow::FlowRecordId,
};

use super::*;

pub struct ConversationDiffRequest {
    pub source: SourceSelection,
    pub head: HistoryHead,
    pub record: FlowRecordId,
    pub receipt: CommitReceipt,
    pub offset: usize,
    pub limit: usize,
}

pub type ConversationDiffResult = ConversationRecordResult<ConversationDiffPage>;

impl SessionCatalog {
    pub async fn read_conversation_diff(
        &self,
        request: ConversationDiffRequest,
        cache: Arc<ConversationArtifactSources>,
        authorize: impl Fn(&FlowRef) -> io::Result<()>,
    ) -> io::Result<ConversationDiffResult> {
        self.read_conversation_record(
            &request.source,
            &request.head,
            cache,
            authorize,
            move |source| {
                source.read_diff_record(
                    request.record,
                    &request.receipt,
                    request.offset,
                    request.limit,
                )
            },
        )
        .await
    }
}
