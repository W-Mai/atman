use anyhow::{Result, bail, ensure};
use atman_client::HttpClient;
use atman_proto::conversation::{
    ArtifactVerification, ConversationTextKind, ConversationTextPosition,
    ReadConversationArtifactRequest, ReadConversationArtifactResponse as Artifact,
    ReadConversationDiffRequest, ReadConversationDiffResponse as Diff, ReadConversationLogRequest,
    ReadConversationLogResponse as Log, ReadConversationMessageResponse as Message,
    ReadRecordedMessageRequest,
};
use atman_tui::window::output_panel::remote::{Page, Read, Source};
use std::time::Duration;
use uuid::Uuid;

enum Verification {
    Artifact(ReadConversationArtifactRequest),
    Log(ReadConversationLogRequest),
}

pub(super) async fn read(client: HttpClient, read: Read) {
    let Read {
        target,
        offset,
        cancel,
        reply,
    } = read;
    let (result, verification) = match target.source {
        Source::Artifact(locator) => {
            let request = ReadConversationArtifactRequest {
                locator,
                offset,
                limit: 32768,
                verification: Some(ArtifactVerification {
                    id: Uuid::now_v7(),
                    cancel: false,
                }),
            };
            let result = tokio::select! {
                biased;
                _ = cancel.cancelled() => None,
                result = read_artifact(&client, &request, target.bytes) => Some(result),
            };
            (result, Some(Verification::Artifact(request)))
        }
        Source::Recorded { locator, part } => {
            let request = ReadRecordedMessageRequest {
                locator,
                position: ConversationTextPosition { part, offset },
                tool_only: true,
                seek: None,
            };
            let result = tokio::select! {
                biased;
                _ = cancel.cancelled() => None,
                result = read_recorded(&client, &request, target.bytes) => Some(result),
            };
            (result, None)
        }
        Source::Diff { locator, .. } => {
            let request = ReadConversationDiffRequest {
                locator,
                offset,
                limit: 64,
            };
            let result = tokio::select! {
                biased;
                _ = cancel.cancelled() => None,
                result = read_diff(&client, &request) => Some(result),
            };
            (result, None)
        }
        Source::Log(locator) => {
            let request = ReadConversationLogRequest {
                locator,
                offset,
                limit: 32768,
                verification: ArtifactVerification {
                    id: Uuid::now_v7(),
                    cancel: false,
                },
            };
            let result = tokio::select! {
                biased;
                _ = cancel.cancelled() => None,
                result = read_log(&client, &request, target.bytes) => Some(result),
            };
            (result, Some(Verification::Log(request)))
        }
    };
    if let Some(result) = result {
        let _ = reply.send(result.map_err(|error| error.to_string()));
    } else if let Some(verification) = verification {
        let _ = tokio::time::timeout(Duration::from_secs(1), async {
            match verification {
                Verification::Artifact(mut request) => {
                    if let Some(step) = &mut request.verification {
                        step.cancel = true;
                        let _ = client.conversation_artifact(&request).await;
                    }
                }
                Verification::Log(mut request) => {
                    request.verification.cancel = true;
                    let _ = client.conversation_log(&request).await;
                }
            }
        })
        .await;
    }
}

async fn read_artifact(
    client: &HttpClient,
    request: &ReadConversationArtifactRequest,
    bytes: Option<usize>,
) -> Result<Page> {
    loop {
        match client.conversation_artifact(request).await? {
            Artifact::Ready {
                content,
                offset,
                next_offset,
                has_more,
                total_bytes,
                ..
            } => {
                ensure!(bytes == Some(total_bytes), "Stored output size changed");
                return Ok(Page {
                    content,
                    offset,
                    next: has_more.then_some(next_offset),
                    total: total_bytes,
                });
            }
            Artifact::Verifying { total_bytes, .. } => {
                ensure!(bytes == Some(total_bytes), "Stored output size changed");
                tokio::time::sleep(Duration::from_millis(32)).await;
            }
            Artifact::SourceChanged => bail!("Conversation changed. Reopen the output"),
            Artifact::ContentChanged => bail!("Stored output changed"),
            Artifact::Capacity { .. } | Artifact::VerificationBudget { .. } => {
                bail!("Host output capacity reached")
            }
            _ => bail!("Stored output is unavailable"),
        }
    }
}

async fn read_recorded(
    client: &HttpClient,
    request: &ReadRecordedMessageRequest,
    bytes: Option<usize>,
) -> Result<Page> {
    let Message::Ready {
        text,
        position,
        next,
        kind: ConversationTextKind::ToolOutput,
        extent: Some(extent),
        ..
    } = client.recorded_message(request).await?
    else {
        bail!("Recorded tool output is unavailable");
    };
    let end = position.offset.checked_add(text.len());
    ensure!(
        position == request.position
            && extent.start == position.offset
            && bytes == Some(extent.bytes)
            && next.is_none_or(|next| next.part == position.part
                && Some(next.offset) == end
                && next.offset > position.offset)
            && end.is_some_and(|end| end <= extent.bytes && next.is_some() == (end < extent.bytes)),
        "Host returned a different recorded output range",
    );
    Ok(Page {
        content: text,
        offset: position.offset,
        next: next.map(|next| next.offset),
        total: extent.bytes,
    })
}

async fn read_log(
    client: &HttpClient,
    request: &ReadConversationLogRequest,
    bytes: Option<usize>,
) -> Result<Page> {
    loop {
        match client.conversation_log(request).await? {
            Log::Ready {
                content,
                offset,
                next_offset,
                total_bytes,
                has_more,
                ..
            } => {
                ensure!(
                    bytes.is_none_or(|bytes| bytes == total_bytes),
                    "Process log checkpoint changed"
                );
                return Ok(Page {
                    content,
                    offset,
                    next: has_more.then_some(next_offset),
                    total: total_bytes,
                });
            }
            Log::Verifying { total_bytes, .. } => {
                ensure!(
                    bytes.is_none_or(|bytes| bytes == total_bytes),
                    "Process log checkpoint changed"
                );
                tokio::time::sleep(Duration::from_millis(32)).await;
            }
            Log::SourceChanged => bail!("Conversation changed. Reopen the log"),
            Log::ContentChanged => bail!("Process log changed"),
            Log::Capacity { .. } | Log::VerificationBudget { .. } => {
                bail!("Host log capacity reached")
            }
            _ => bail!("Process log is unavailable"),
        }
    }
}

async fn read_diff(client: &HttpClient, request: &ReadConversationDiffRequest) -> Result<Page> {
    match client.conversation_diff(request).await? {
        Diff::Ready {
            offset,
            next_offset,
            total_lines,
            lines,
            ..
        } => {
            use atman_proto::conversation::ConversationDiffLineKind::Hunk;
            use std::fmt::Write;
            let mut content = String::new();
            // When paging starts inside a hunk, seed the native diff renderer with the
            // first verified coordinates from the remaining lines in that hunk.
            let remaining = lines
                .iter()
                .take_while(|line| line.kind != Hunk)
                .collect::<Vec<_>>();
            let before = remaining
                .iter()
                .filter_map(|line| line.before)
                .collect::<Vec<_>>();
            let after = remaining
                .iter()
                .filter_map(|line| line.after)
                .collect::<Vec<_>>();
            if !before.is_empty() || !after.is_empty() {
                let _ = writeln!(
                    content,
                    "@@ -{},{} +{},{} @@",
                    before.first().copied().unwrap_or_default(),
                    before.len(),
                    after.first().copied().unwrap_or_default(),
                    after.len()
                );
            }
            for line in lines {
                let suffix = if line.truncated { "…" } else { "" };
                let _ = writeln!(content, "{}{suffix}", line.text);
            }
            Ok(Page {
                content,
                offset,
                next: (next_offset < total_lines).then_some(next_offset),
                total: total_lines,
            })
        }
        Diff::SourceChanged => bail!("Conversation changed. Reopen the diff"),
        Diff::Capacity { .. } => bail!("Host diff capacity reached"),
        _ => bail!("Stored diff is unavailable"),
    }
}
