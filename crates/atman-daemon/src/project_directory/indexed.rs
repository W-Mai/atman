//! The independent, read-only history index sits outside the normal Session directory.
use super::{DaemonState, JsonRpcError, Value, lower_hex};
use anyhow::{Result, ensure};
use atman_proto::{indexed_history::*, methods::Method};
use atman_runtime::history_index::{self, IndexedSession, IndexedSource};
use serde::de::DeserializeOwned;

fn decode<T: DeserializeOwned>(params: Value) -> Result<T, JsonRpcError> {
    serde_json::from_value(params)
        .map_err(|_| JsonRpcError::invalid_params("Invalid indexed history request"))
}

fn key(row: &IndexedSource) -> IndexedHistorySource {
    IndexedHistorySource {
        session: row.session,
        index: blake3::hash(row.index.as_os_str().as_encoded_bytes())
            .to_hex()
            .to_string(),
    }
}

fn valid(source: &IndexedHistorySource) -> bool {
    !source.session.is_nil() && lower_hex(&source.index, 64)
}

async fn resolve(state: &DaemonState, source: IndexedHistorySource) -> Result<IndexedSource> {
    state.indexed_history.clone().browse(state.data_dir().to_owned(),move |rows| {
        rows.into_iter().find(|row| row.source.session == source.session && key(&row.source) == source)
            .map(|row| row.source).ok_or_else(||anyhow::anyhow!("Indexed history changed or the original log is now available. Refresh the directory."))
    }).await
}

fn page(rows: Vec<IndexedSession>, query: IndexedHistoryQuery) -> Result<IndexedHistoryPage> {
    let needle = query.query.trim().to_lowercase();
    let mut entries = Vec::new();
    for row in rows {
        let title = row.title();
        let source = key(&row.source);
        let project = row
            .project
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned());
        if !needle.is_empty()
            && ![
                title.as_str(),
                &source.session.to_string(),
                project.as_deref().unwrap_or(""),
            ]
            .iter()
            .any(|v| v.to_lowercase().contains(&needle))
        {
            continue;
        }
        entries.push(IndexedHistoryEntry {
            source,
            title,
            project,
            messages: row.user_messages,
            updated_at: row.updated_at.chars().take(128).collect(),
        });
    }
    entries.sort_by(|a, b| {
        b.updated_at
            .cmp(&a.updated_at)
            .then(a.source.session.cmp(&b.source.session))
            .then(a.source.index.cmp(&b.source.index))
    });
    let mut hash = blake3::Hasher::new();
    serde_json::to_writer(&mut hash, &(&query.query, &entries))?;
    let revision = hash.finalize().to_hex().to_string();
    ensure!(
        query.revision.as_ref().is_none_or(|r| r == &revision),
        "Indexed history directory changed. Refresh the list."
    );
    Ok(IndexedHistoryPage {
        revision,
        query: query.query,
        offset: query.offset,
        total: entries.len(),
        entries: entries.into_iter().skip(query.offset).take(32).collect(),
    })
}

pub(crate) async fn handle(
    state: &DaemonState,
    method: Method,
    params: Value,
    principal: &str,
) -> Result<Value, JsonRpcError> {
    crate::flow_service::authorize_operator(principal)?;
    let failed = |e: anyhow::Error| JsonRpcError::application(e.to_string());
    let result = match method {
        Method::IndexedHistoryList => {
            let query: IndexedHistoryQuery = decode(params)?;
            if query.query.len() > 1024
                || (query.offset > 0 && query.revision.is_none())
                || query.revision.as_ref().is_some_and(|r| !lower_hex(r, 64))
            {
                return Err(JsonRpcError::invalid_params(
                    "Invalid indexed directory selection",
                ));
            }
            let page = state
                .indexed_history
                .clone()
                .browse(state.data_dir().to_owned(), move |rows| page(rows, query))
                .await
                .map_err(failed)?;
            serde_json::to_value(page)
        }
        Method::IndexedHistoryReview => {
            let source: IndexedHistorySource = decode(params)?;
            if !valid(&source) {
                return Err(JsonRpcError::invalid_params("Unknown history source"));
            }
            let indexed = resolve(state, source.clone()).await.map_err(failed)?;
            let review = history_index::read_review(state.data_dir().to_owned(), indexed)
                .await
                .map_err(failed)?;
            serde_json::to_value(IndexedHistoryReview {
                source,
                digest: review.digest,
                records: review.records,
                gaps: review.gaps,
                missing_images: review.missing_images,
                missing_outputs: review.missing_outputs,
                preview: review.preview,
            })
        }
        Method::IndexedHistoryRecover => {
            let request: RecoverIndexedHistoryRequest = decode(params)?;
            if !valid(&request.source) || !lower_hex(&request.digest, 64) {
                return Err(JsonRpcError::invalid_params(
                    "Invalid reviewed index identity",
                ));
            }
            let indexed = resolve(state, request.source.clone())
                .await
                .map_err(failed)?;
            let host = state.runtime_host();
            let owner = host
                .retain_host_operation()
                .map_err(|e| JsonRpcError::application(e.to_string()))?;
            let data = state.data_dir().to_owned();
            let config = crate::bootstrap::resolve_config_hub(
                state
                    .launcher()
                    .as_ref()
                    .and_then(|l| l.config_dir.as_deref()),
            )
            .map_err(failed)?;
            let digest = request.digest.clone();
            let session = tokio::task::spawn_blocking(move || {
                let _owner = owner;
                history_index::recover_digest(&data, &indexed, &digest, &config)
            })
            .await
            .map_err(|_| JsonRpcError::application("History recovery outcome unavailable"))?
            .map_err(failed)?;
            serde_json::to_value(RecoveredIndexedHistory {
                source: request.source,
                digest: request.digest,
                session,
            })
        }
        _ => unreachable!(),
    };
    result.map_err(|_| JsonRpcError::internal("Indexed history receipt could not be encoded"))
}
