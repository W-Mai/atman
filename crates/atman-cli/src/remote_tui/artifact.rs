use anyhow::{Result, bail, ensure};
use atman_client::HttpClient;
use atman_proto::conversation::{
    ArtifactVerification, ConversationTextKind, ConversationTextPosition,
    ReadConversationArtifactRequest, ReadConversationArtifactResponse as Artifact,
    ReadConversationMessageResponse as Message, ReadRecordedMessageRequest,
};
use atman_tui::window::output_panel::remote::{Page, Read, Source};
use std::time::Duration;
use uuid::Uuid;

pub(super) async fn read(client: HttpClient, read: Read) {
    let Read {
        target,
        offset,
        cancel,
        reply,
    } = read;
    let (result, artifact) = match target.source {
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
            (result, Some(request))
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
    };
    if let Some(result) = result {
        let _ = reply.send(result.map_err(|error| error.to_string()));
    } else if let Some(mut request) = artifact
        && let Some(step) = &mut request.verification
    {
        step.cancel = true;
        let _ = tokio::time::timeout(
            Duration::from_secs(1),
            client.conversation_artifact(&request),
        )
        .await;
    }
}

async fn read_artifact(
    client: &HttpClient,
    request: &ReadConversationArtifactRequest,
    bytes: usize,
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
                ensure!(total_bytes == bytes, "Stored output size changed");
                return Ok(Page {
                    content,
                    offset,
                    next: has_more.then_some(next_offset),
                });
            }
            Artifact::Verifying { total_bytes, .. } => {
                ensure!(total_bytes == bytes, "Stored output size changed");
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
    bytes: usize,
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
            && extent.bytes == bytes
            && next.is_none_or(|next| next.part == position.part
                && Some(next.offset) == end
                && next.offset > position.offset)
            && end.is_some_and(|end| end <= bytes && next.is_some() == (end < bytes)),
        "Host returned a different recorded output range",
    );
    Ok(Page {
        content: text,
        offset: position.offset,
        next: next.map(|next| next.offset),
    })
}
