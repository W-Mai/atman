use super::*;
use atman_proto::{flows::FlowAddress, history::*};

impl HttpClient {
    pub async fn search_host_history(
        &self,
        request: &HostHistorySearchRequest,
    ) -> Result<HostHistorySearchResponse> {
        let page: HostHistorySearchResponse =
            self.typed(Method::HostHistorySearch, request).await?;
        if page.query != request.query || page.hits.len() > 50 {
            return Err(ClientError::ResponseSource);
        }
        Ok(page)
    }

    pub async fn search_history(
        &self,
        request: &SearchHistoryRequest,
    ) -> Result<SearchHistoryResponse> {
        flow_identity(&request.flow)?;
        let result: SearchHistoryResponse = self.typed(Method::FlowHistorySearch, request).await?;
        if result.flow != request.flow
            || result.scope != request.scope
            || result.query != request.query
            || result.hits.len() > 50
        {
            return Err(ClientError::ResponseSource);
        }
        Ok(result)
    }

    pub async fn history_branches(
        &self,
        request: &HistoryBranchesRequest,
    ) -> Result<HistoryBranchesResponse> {
        let page: HistoryBranchesResponse =
            self.typed(Method::FlowHistoryBranches, request).await?;
        if page.flow != request.flow
            || page.head != request.expected_head
            || page.observed.journal_id != request.flow.instance_id
            || page.branches.len() > request.limit as usize
            || page.next_offset.is_some_and(|next| next <= request.offset)
        {
            return Err(ClientError::ResponseSource);
        }
        Ok(page)
    }

    pub async fn pending_history(
        &self,
        request: &FlowRequest,
    ) -> Result<Option<HistoryOperationRecord>> {
        let response: HistoryPendingResponse =
            self.typed(Method::FlowHistoryPending, request).await?;
        if response.flow != request.flow
            || response.operation.as_ref().is_some_and(|operation| {
                operation.request.flow != request.flow || operation.request.request_id.is_nil()
            })
        {
            return Err(ClientError::ResponseSource);
        }
        Ok(response.operation)
    }

    pub async fn review_history(
        &self,
        request: &HistoryReviewRequest,
    ) -> Result<HistoryReviewResponse> {
        let review: HistoryReviewResponse = self.typed(Method::FlowHistoryReview, request).await?;
        let actual = &review.request;
        if actual.flow != request.flow
            || actual.request_id != request.request_id
            || actual.expected_head != request.expected_head
            || actual.target != request.target
        {
            return Err(ClientError::ResponseSource);
        }
        Ok(review)
    }

    pub async fn begin_history(
        &self,
        request: &HistoryOperationRequest,
    ) -> Result<HistoryOperationRecord> {
        let record: HistoryOperationRecord = self.typed(Method::FlowHistoryBegin, request).await?;
        if record.request != *request {
            return Err(ClientError::ResponseSource);
        }
        Ok(record)
    }

    pub async fn change_history(
        &self,
        method: Method,
        request: &HistoryOperationQuery,
    ) -> Result<HistoryOperationRecord> {
        if !matches!(
            method,
            Method::FlowHistoryStop | Method::FlowHistoryApply | Method::FlowHistoryAbort
        ) {
            return Err(ClientError::InvalidRequest("unsupported history action"));
        }
        let record: HistoryOperationRecord = self.typed(method, request).await?;
        if !matches_operation(&record, request) {
            return Err(ClientError::ResponseSource);
        }
        Ok(record)
    }

    pub async fn history_status(
        &self,
        request: &HistoryOperationQuery,
    ) -> Result<Option<HistoryOperationRecord>> {
        let status: HistoryStatusResponse = self.typed(Method::FlowHistoryStatus, request).await?;
        if status.flow != request.flow
            || status.request_id != request.request_id
            || status
                .operation
                .as_ref()
                .is_some_and(|operation| !matches_operation(operation, request))
        {
            return Err(ClientError::ResponseSource);
        }
        Ok(status.operation)
    }

    pub async fn recover_history_input(
        &self,
        request: &HistoryRecoverInputRequest,
    ) -> Result<HistoryRecoveredInput> {
        let recovered: HistoryRecoveredInput =
            self.typed(Method::FlowHistoryRecoverInput, request).await?;
        if recovered.flow != request.flow
            || recovered.head != request.applied_head
            || recovered.request_id != request.request_id
            || recovered.input != request.input
        {
            return Err(ClientError::ResponseSource);
        }
        Ok(recovered)
    }
}

fn matches_operation(record: &HistoryOperationRecord, request: &HistoryOperationQuery) -> bool {
    let flow: &FlowAddress = &request.flow;
    record.request.flow == *flow && record.request.request_id == request.request_id
}
