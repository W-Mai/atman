//! A terminal view of committed conversation pages from an authenticated host.

use std::{io, sync::Arc};

use atman_proto::conversation::{
    ConversationBody, ConversationItem, ConversationItemId, ConversationPage, ConversationPart,
    ConversationRole,
};
use atman_runtime::{
    flow_store::branches::HistoryHead,
    user_input::{QuoteSnapshot, UserInputPresentation},
};
use tokio::sync::watch;

use super::FlowViewContent;
use crate::{
    app::{Disclosure, NoteLevel, OutputItem},
    control::ViewAddress,
    flow_view::FlowViewModel,
};

#[derive(Clone)]
pub struct RemoteConversation {
    pub page: ConversationPage,
    pub activity: String,
    pub turn_active: bool,
    pub goal: Option<String>,
    pub context: Option<RemoteResources>,
    pub disconnected: Option<String>,
}

#[derive(Clone)]
pub struct RemoteResources {
    pub context: atman_runtime::ContextSnapshot,
    pub mcp_counts: Option<(usize, usize)>,
}

impl RemoteConversation {
    pub(crate) fn head(&self) -> HistoryHead {
        HistoryHead {
            branch: self.page.head.branch.into(),
            version: self.page.head.version.into(),
        }
    }
}

pub struct RemoteSource {
    pub(super) address: ViewAddress,
    latest: watch::Receiver<Arc<RemoteConversation>>,
    delivered: bool,
}

impl RemoteSource {
    pub(super) fn new(
        address: ViewAddress,
        latest: watch::Receiver<Arc<RemoteConversation>>,
    ) -> Self {
        Self {
            address,
            latest,
            delivered: false,
        }
    }

    pub(super) fn current(&mut self) -> FlowViewContent<'static> {
        self.delivered = true;
        FlowViewContent::Remote(self.latest.borrow_and_update().clone())
    }

    pub(super) async fn next(&mut self) -> io::Result<FlowViewContent<'static>> {
        if self.delivered {
            self.latest.changed().await.map_err(io::Error::other)?;
        }
        Ok(self.current())
    }
}

#[derive(Default)]
pub(crate) struct RemoteDocument {
    pub(crate) head: Option<HistoryHead>,
    tail: Option<ConversationItemId>,
    pub(crate) mcp_counts: Option<(usize, usize)>,
    pub(crate) turn_active: bool,
}

impl FlowViewModel {
    pub(super) fn sync_remote(&mut self, remote: &RemoteConversation) -> io::Result<bool> {
        let head = remote.head();
        let current = &self.remote;
        let start = if current.head.as_ref() == Some(&head) {
            match current.tail {
                Some(tail) => remote
                    .page
                    .items
                    .iter()
                    .position(|item| item.id == tail)
                    .map(|index| index + 1),
                None => Some(0),
            }
        } else {
            None
        };
        // A retained boundary preserves document item IDs when the latest page advances.
        if start.is_none() {
            self.replace(Vec::new());
        }
        let fresh = &remote.page.items[start.unwrap_or_default()..];
        for item in fresh {
            for output in items(item) {
                self.push(output);
            }
        }
        self.remote.head = Some(head);
        self.remote.turn_active = remote.turn_active && remote.disconnected.is_none();
        if let Some(resources) = &remote.context {
            self.remote.mcp_counts = resources.mcp_counts;
        }
        self.remote.tail = remote.page.items.last().map(|item| item.id);
        Ok(start.is_none() || !fresh.is_empty())
    }
}

fn items(item: &ConversationItem) -> Vec<OutputItem> {
    let ConversationBody::Message { role, parts, .. } = &item.body else {
        return vec![OutputItem::SystemNote {
            text: "Message exceeds this conversation page’s size limit".into(),
            level: NoteLevel::Warn,
        }];
    };
    if *role == ConversationRole::User {
        let text = parts
            .iter()
            .filter_map(|part| match part {
                ConversationPart::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<String>();
        let quote = parts.iter().find_map(|part| match part {
            ConversationPart::Quote { text } => Some(QuoteSnapshot { text: text.clone() }),
            _ => None,
        });
        let images = parts
            .iter()
            .filter(|part| matches!(part, ConversationPart::Image))
            .map(|_| "Remote image".into())
            .collect();
        return vec![OutputItem::UserTurn {
            presentation: Some(UserInputPresentation {
                prompt: text.clone(),
                quote,
                image_offsets: Vec::new(),
            }),
            text,
            images,
        }];
    }
    parts
        .iter()
        .filter_map(|part| match part {
            ConversationPart::Text { text } if *role == ConversationRole::Assistant => {
                Some(OutputItem::AssistantMd {
                    md: text.clone(),
                    streaming: false,
                    retried: false,
                })
            }
            ConversationPart::Text { text } => Some(OutputItem::SystemNote {
                text: text.clone(),
                level: NoteLevel::Info,
            }),
            ConversationPart::Thinking { text } => Some(OutputItem::Thinking {
                text: text.clone(),
                done: true,
                disclosure: Disclosure::Summary,
                retried: false,
            }),
            ConversationPart::ToolResult {
                failed,
                preview: Some(text),
                ..
            } => Some(OutputItem::SystemNote {
                text: text.clone(),
                level: if *failed {
                    NoteLevel::Error
                } else {
                    NoteLevel::Info
                },
            }),
            _ => None,
        })
        .collect()
}
