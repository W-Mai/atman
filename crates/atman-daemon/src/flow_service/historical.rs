//! Operator review and explicit, deferred continuation of historical ownership partitions.
use super::*;
use anyhow::ensure;
use atman_proto::{indexed_history::*, methods::Method};
use atman_runtime::flow_store::SessionConfiguration;
use atman_runtime::{
    event_log::legacy::LegacyFlowKey,
    flow_store::history::LegacyArchive,
    message::{Message, MessageRole},
    projection::flow::{HistoricalSelection, HistoricalSource},
};

fn partition(key: &LegacyFlowKey) -> HistoryPartition {
    match key {
        LegacyFlowKey::Default => HistoryPartition::Default,
        LegacyFlowKey::Unassigned => HistoryPartition::Unassigned,
        LegacyFlowKey::Agent { owner } => HistoryPartition::Agent {
            owner: owner.clone(),
        },
        LegacyFlowKey::SpawnedRun { run_id } => HistoryPartition::SpawnedRun {
            run_id: run_id.clone(),
        },
    }
}
fn runtime_owner(value: &HistoryPartition) -> Result<LegacyFlowKey> {
    Ok(match value {
        HistoryPartition::Default => LegacyFlowKey::Default,
        HistoryPartition::Unassigned => LegacyFlowKey::Unassigned,
        HistoryPartition::Agent { owner } => {
            ensure!(
                !owner.is_empty() && owner.len() <= 8192,
                "Invalid agent partition"
            );
            LegacyFlowKey::Agent {
                owner: owner.clone(),
            }
        }
        HistoryPartition::SpawnedRun { run_id } => {
            ensure!(
                !run_id.is_empty() && run_id.len() <= 8192,
                "Invalid run partition"
            );
            LegacyFlowKey::SpawnedRun {
                run_id: run_id.clone(),
            }
        }
    })
}
fn selection(
    source: &HistoricalSession,
    owner: Option<&HistoryPartition>,
) -> Result<HistoricalSource> {
    let owner = owner.map(runtime_owner).transpose()?;
    Ok(match source {
        HistoricalSession::Original { session } => {
            ensure!(!session.is_nil(), "Missing original Session");
            HistoricalSource::Original(*session, owner)
        }
        HistoricalSession::Archive { session, instance } => {
            ensure!(
                !session.is_nil() && instance.is_none_or(|id| !id.is_nil()),
                "Missing archive"
            );
            HistoricalSource::Archive(
                *session,
                instance.map(|id| atman_rt::FlowInstanceId(id.into())),
            )
        }
    })
}

fn preview(message: &Message) -> HistoricalPreview {
    let mut parts = conversation::display_parts(message, conversation::TextMode::Preview)
        .map(|(kind, text)| match kind {
            atman_proto::conversation::ConversationTextKind::Image => "[Image]",
            _ => text,
        })
        .filter(|s| !s.is_empty())
        .peekable();
    let mut text = String::new();
    let mut remaining = 600;
    let mut truncated = false;
    while let Some(part) = parts.next() {
        let mut chars = part.chars();
        for ch in chars.by_ref().take(remaining) {
            text.push(ch);
            remaining -= 1;
        }
        if chars.next().is_some() || (remaining == 0 && parts.peek().is_some()) {
            truncated = true;
            break;
        }
        if remaining > 0 && parts.peek().is_some() {
            text.push('\n');
            remaining -= 1;
        }
    }
    let role = match message.role {
        MessageRole::User => "User",
        MessageRole::Assistant => "Assistant",
        MessageRole::System => "System",
        MessageRole::Tool => "Tool",
    };
    HistoricalPreview {
        role: role.into(),
        text,
        truncated,
    }
}

async fn read(
    state: &DaemonState,
    query: HistoricalSessionQuery,
) -> Result<HistoricalSessionReview> {
    let selected = selection(&query.source, query.owner.as_ref())?;
    ensure!(
        (query.offset == 0 && query.partition_offset == 0) || query.digest.is_some(),
        "A history page requires its original snapshot"
    );
    HistoricalSelection::read(state.data_dir().to_owned(), selected, move |history| {
        let seed = history.seed;
        let source = &seed.source;
        ensure!(
            query
                .digest
                .as_ref()
                .is_none_or(|d| d == &source.source.sha256)
                && query
                    .owner
                    .as_ref()
                    .is_none_or(|k| k == &partition(&source.owner)),
            "History changed. Review it again."
        );
        let messages = &seed.transcript.context;
        let destination = (!messages.is_empty() && source.owner != LegacyFlowKey::Unassigned)
            .then(|| LegacyArchive::continuation_id(source.session_id, &source.owner))
            .transpose()?;
        // Page backwards from the latest retained model context. Display each page in reading order.
        let end = messages.len().saturating_sub(query.offset);
        Ok(HistoricalSessionReview {
            source: query.source,
            owner: partition(&source.owner),
            source_session: source.session_id,
            title: history.title,
            digest: source.source.sha256.clone(),
            records: source.records,
            context_messages: messages.len(),
            omitted_records: seed.transcript.unparsed.len(),
            destination,
            offset: query.offset,
            preview: messages[end.saturating_sub(12)..end]
                .iter()
                .map(preview)
                .collect(),
            partition_count: history.partitions.len(),
            partition_offset: query.partition_offset,
            partitions: history
                .partitions
                .into_iter()
                .skip(query.partition_offset)
                .take(32)
                .map(|(owner, records)| HistoricalPartitionEntry {
                    owner: partition(&owner),
                    records,
                })
                .collect(),
        })
    })
    .await
}

async fn message_page(
    state: &DaemonState,
    request: HistoricalMessageQuery,
    mode: conversation::TextMode,
) -> Result<HistoricalMessagePage> {
    let selected = selection(&request.source, Some(&request.owner))?;
    ensure!(
        request.digest.len() == 64 && request.digest.bytes().all(|b| b.is_ascii_hexdigit()),
        "Invalid history snapshot"
    );
    HistoricalSelection::read(state.data_dir().to_owned(), selected, move |history| {
        let source = &history.seed.source;
        ensure!(
            request.digest == source.source.sha256 && request.owner == partition(&source.owner),
            "History changed. Reopen the message."
        );
        let message = history
            .seed
            .transcript
            .context
            .get(request.message)
            .context("Historical message is outside the retained context")?;
        let (role, kind, text, next) =
            conversation::message_slice(message, request.position, mode)?;
        Ok(HistoricalMessagePage {
            request,
            role,
            kind,
            text,
            next,
        })
    })
    .await
}

async fn continue_session(
    state: &Arc<DaemonState>,
    request: ContinueHistoricalSession,
) -> Result<HistoricalContinuation> {
    let target = selection(&request.source, Some(&request.owner))?;
    let owner = runtime_owner(&request.owner)?;
    ensure!(
        owner != LegacyFlowKey::Unassigned
            && request.digest.len() == 64
            && request.digest.bytes().all(|b| b.is_ascii_hexdigit())
            && !request.source_session.is_nil()
            && LegacyArchive::continuation_id(request.source_session, &owner)?
                == request.destination,
        "Invalid history continuation identity"
    );
    let service = service(state);
    let _operation = service.host.retain_host_operation()?;
    ensure!(!state.is_stopping(), "daemon is stopping");
    let id = request.destination;
    let instance = atman_rt::FlowInstanceId(id.into());
    let flow = FlowAddress {
        session_id: atman_proto::SessionId(id),
        instance_id: id,
    };
    let receipt = HistoricalContinuation {
        source: request.source.clone(),
        owner: request.owner.clone(),
        digest: request.digest.clone(),
        flow,
    };
    let existing = match service.host.open_session(state.data_dir(), id).await {
        Ok(session) => Some(session),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(err) => return Err(err.into()),
    };
    let committed = if let Some(session) = &existing
        && session
            .snapshot()
            .await?
            .catalog
            .flows
            .iter()
            .any(|f| f.id == instance)
    {
        session.open_flow(instance).await?.launch_record().await?
    } else {
        None
    };
    if let HistoricalSession::Original { session } = &request.source {
        ensure!(
            *session == request.source_session,
            "Original Session does not match this review"
        );
        if let Some(record) = &committed {
            // A committed continuation owns its context even after the original log is removed.
            let original = state
                .data_dir()
                .join("sessions")
                .join(session.to_string())
                .join("events.jsonl");
            let path = atman_runtime::fs_access::canonicalize_stable(&original);
            ensure!(
                record
                    .input
                    .continued_from
                    .as_ref()
                    .is_some_and(|archive| archive.session_id == *session
                        && archive.owner == owner
                        && archive.source.sha256 == request.digest
                        && archive.source.path == path),
                "Continuation belongs to another source revision"
            );
            return Ok(receipt);
        }
    }
    let history = HistoricalSelection::read(state.data_dir().to_owned(), target, Ok).await?;
    let archive = &history.seed.source;
    ensure!(
        archive.session_id == request.source_session
            && archive.owner == owner
            && archive.source.sha256 == request.digest
            && !history.seed.transcript.context.is_empty(),
        "Historical context changed. Review it again."
    );
    if let Some(record) = committed {
        ensure!(
            record.input.continued_from.as_ref() == Some(archive),
            "Continuation belongs to another source revision"
        );
        return Ok(receipt);
    }
    let config = crate::bootstrap::resolve_config_hub(
        state
            .launcher()
            .as_ref()
            .and_then(|l| l.config_dir.as_deref()),
    )?;
    let project = history.project.resolve(&config, state.data_dir())?;
    let descriptor = SessionDescriptor {
        id,
        title: format!("{} · continued", history.title),
        project,
        configuration: SessionConfiguration::Atman(config.source()),
    };
    let session = match existing {
        Some(session) => session,
        None => {
            service
                .host
                .create_session(state.data_dir(), descriptor.clone())
                .await?
        }
    };
    let snapshot = session.snapshot().await?;
    ensure!(
        snapshot.catalog.descriptor == descriptor,
        "Session creation identity conflicts with the historical source"
    );
    service
        .bootstrap_scoped(
            state,
            BootstrapSessionRequest {
                session_id: atman_proto::SessionId(id),
                expected_catalog: events::cursor(&snapshot.cursor),
            },
            human::BootstrapScope::History(Box::new(history.seed)),
        )
        .await?;
    Ok(receipt)
}

async fn continuation_origin(
    state: &Arc<DaemonState>,
    query: ContinuationOriginQuery,
) -> Result<ContinuationOrigin> {
    let session = service(state).session(query.session)?;
    use atman_runtime::flow_store::RuntimeStore;
    let data = state.data_dir().to_owned();
    let local = match session.historical_origin().await? {
        Some(origin)
            if RuntimeStore::local_original_available(data.clone(), origin.clone()).await? =>
        {
            Some(origin)
        }
        _ => None,
    };
    let original = local.as_ref().map(|s| s.session_id);
    let removal = if query.review_removal {
        let source = local.context("This Session has no local original history to delete")?;
        let (title, removal, cleanup_pending) =
            RuntimeStore::review_legacy_edit(data.clone(), source.session_id, true).await?;
        let review = removal.context("Original history deletion receipt is missing")?;
        let digest = review.digest.clone();
        let id = review.session_id;
        RuntimeStore::verify_continuation_removal(data, source, review, cleanup_pending).await?;
        Some(OriginalHistoryReview {
            session: id,
            title,
            removal_digest: Some(digest),
            cleanup_pending,
        })
    } else {
        None
    };
    Ok(ContinuationOrigin {
        session: query.session,
        original,
        removal,
    })
}

pub(crate) async fn dispatch(
    state: &Arc<DaemonState>,
    method: Method,
    params: Value,
    principal: &str,
) -> Result<Value, JsonRpcError> {
    authorize_operator(principal)?;
    let invalid = |_| JsonRpcError::invalid_params("Invalid historical Session selection");
    match method {
        Method::ContinuationOrigin => serde_json::to_value(
            continuation_origin(state, serde_json::from_value(params).map_err(invalid)?)
                .await
                .map_err(wire::application_error)?,
        ),
        Method::HistoricalSessionReview => serde_json::to_value(
            read(state, serde_json::from_value(params).map_err(invalid)?)
                .await
                .map_err(wire::application_error)?,
        ),
        Method::HistoricalMessage | Method::HistoricalRecordedMessage => serde_json::to_value(
            message_page(
                state,
                serde_json::from_value(params).map_err(invalid)?,
                if method == Method::HistoricalRecordedMessage {
                    conversation::TextMode::Recorded
                } else {
                    conversation::TextMode::Preview
                },
            )
            .await
            .map_err(wire::application_error)?,
        ),
        Method::HistoricalSessionContinue => {
            let request = serde_json::from_value(params).map_err(invalid)?;
            let state = state.clone();
            let receipt = tokio::spawn(async move { continue_session(&state, request).await })
                .await
                .map_err(|_| JsonRpcError::application("Continuation outcome unavailable"))?
                .map_err(wire::application_error)?;
            serde_json::to_value(receipt)
        }
        _ => unreachable!(),
    }
    .map_err(|_| JsonRpcError::internal("Historical Session receipt could not be encoded"))
}
