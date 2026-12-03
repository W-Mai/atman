use atman_proto::history::{
    HostHistorySearchRequest, HostHistorySearchResponse, SearchHistoryHit, SearchHistoryRequest,
    SearchHistoryResponse, SearchHistoryScope,
};
use atman_runtime::history_search::{SearchRequest, SearchResults, SearchScope, SearchSource};

use super::*;

pub(super) fn bounded(mut value: String, bytes: usize) -> String {
    if value.len() > bytes {
        value.truncate(floor_char_boundary(&value, bytes));
        value.push('…');
    }
    value
}

pub(crate) fn validate_query(query: &str) -> Result<(), JsonRpcError> {
    if query.trim().is_empty() || query.chars().count() > 512 {
        return Err(JsonRpcError::invalid_params(
            "enter a history query of up to 512 characters",
        ));
    }
    Ok(())
}

pub(crate) async fn read_host(
    state: &DaemonState,
    request: HostHistorySearchRequest,
) -> anyhow::Result<HostHistorySearchResponse> {
    let results = state
        .history_search
        .search(
            state.data_dir().to_path_buf(),
            SearchSource::Catalog,
            SearchRequest {
                query: request.query.clone(),
                scope: SearchScope::Catalog,
            },
            state.shutdown_signal().child_token(),
        )
        .await?;
    let (hits, warnings) = wire_results(results);
    Ok(HostHistorySearchResponse {
        query: request.query,
        hits,
        warnings,
    })
}

pub(super) async fn read(
    state: &DaemonState,
    request: SearchHistoryRequest,
) -> anyhow::Result<Value> {
    let scope = match request.scope {
        SearchHistoryScope::Session => SearchScope::Session,
        SearchHistoryScope::Project => SearchScope::Project,
    };
    let results = state
        .history_search
        .search(
            state.data_dir().to_path_buf(),
            SearchSource::Instance(core_address(request.flow.clone())),
            SearchRequest {
                query: request.query.clone(),
                scope,
            },
            state.shutdown_signal().child_token(),
        )
        .await?;
    let (hits, warnings) = wire_results(results);
    Ok(serde_json::to_value(SearchHistoryResponse {
        flow: request.flow,
        scope: request.scope,
        query: request.query,
        hits,
        warnings,
    })?)
}

fn wire_results(results: SearchResults) -> (Vec<SearchHistoryHit>, Vec<String>) {
    (
        results
            .hits
            .into_iter()
            .map(|hit| SearchHistoryHit {
                session: hit.session_id,
                sequence: hit.seq,
                time: hit.ts,
                kind: bounded(hit.kind, 128),
                snippet: bounded(hit.snippet, 512),
                preview: hit
                    .preview
                    .into_iter()
                    .take(8)
                    .map(|line| {
                        let bytes = if line.starts_with('▶') { 4096 } else { 512 };
                        bounded(line, bytes)
                    })
                    .collect(),
            })
            .collect(),
        results
            .warnings
            .into_iter()
            .take(50)
            .map(|warning| bounded(warning, 512))
            .collect(),
    )
}
