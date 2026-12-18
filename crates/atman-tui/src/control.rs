//! View-bound host commands. A queued operation retains its original destination and reply channel.

use atman_runtime::event_log::legacy::LegacyFlowKey;
use atman_runtime::flow_store::FlowRef;
use atman_runtime::flow_store::branches::HistoryHead;
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::{TuiCommand, TuiControl};

mod work;
pub(crate) use work::{Completion, ControlWork};

fn durable(command: &TuiControl) -> bool {
    match command {
        TuiControl::ConversationHistory(command) => command.durable(),
        TuiControl::RemoteMcp(command) => {
            matches!(command, crate::mcp_manager::remote::Command::Reload)
        }
        TuiControl::OrganizeRemoteKnowledge(request) => !matches!(
            request.action,
            atman_proto::knowledge::KnowledgeOrganizationAction::Inspect
        ),
        TuiControl::Question(
            crate::quick_ask::Command::Open(_) | crate::quick_ask::Command::SwitchModel { .. },
        ) => false,
        TuiControl::Question(crate::quick_ask::Command::Retry(
            crate::quick_ask::Retry::Handoff { .. },
        )) => false,
        TuiControl::OpenProjectDirectory { .. } | TuiControl::OpenRemoteProjectDirectory { .. } => {
            true
        }
        TuiControl::SearchHistory { .. }
        | TuiControl::SearchSelectedHistory { .. }
        | TuiControl::BrowseProjectFolders { .. }
        | TuiControl::BrowseRemoteProjectFolders { .. }
        | TuiControl::CancelProjectFolderRead { .. }
        | TuiControl::RefreshInputPreferences
        | TuiControl::RequestPromptSuggestion { .. }
        | TuiControl::ReadRemoteSettings { .. }
        | TuiControl::ReadRemoteDirectory(_)
        | TuiControl::ReadEarlierConversation(_)
        | TuiControl::ReadInheritedLogs(_)
        | TuiControl::CompleteRemotePaths { .. }
        | TuiControl::ReadRemoteToolOutput(_)
        | TuiControl::StartHostLogin(_)
        | TuiControl::ListSessionChoices
        | TuiControl::ListRemoteSessionChoices { .. }
        | TuiControl::LoadSessionDetails { .. }
        | TuiControl::LoadIndexedSessions { .. }
        | TuiControl::OpenLegacySession(_)
        | TuiControl::OpenSession(_)
        | TuiControl::OpenRemoteSession { .. }
        | TuiControl::RetryHostDirectory(_)
        | TuiControl::ReadHostRegistrations
        | TuiControl::BrowseFlows(_)
        | TuiControl::FocusFlow { .. }
        | TuiControl::SwitchSession { .. }
        | TuiControl::OpenAliasManager { .. }
        | TuiControl::TestProviderConnection(_)
        | TuiControl::TestModel(_)
        | TuiControl::TermResize { .. }
        | TuiControl::McpTest { .. }
        | TuiControl::McpListResources { .. }
        | TuiControl::McpListPrompts { .. }
        | TuiControl::ListKnowledge { .. }
        | TuiControl::ReadRemoteKnowledge(_)
        | TuiControl::ReloadRules { .. }
        | TuiControl::GetConfessionHistory { .. }
        | TuiControl::SuggestOrganization { .. }
        | TuiControl::CancelOrganization => false,
        TuiControl::Projects(request) => request.mutation.is_some(),
        TuiControl::ResolveHandoffConflict { settle_stale, .. } => *settle_stale,
        TuiControl::Submit(submission) => {
            submission.control_command().map(str::trim) != Some(":suggest")
        }
        TuiControl::PreviewInteract(_) => true,
        _ => true,
    }
}

/// A view location, independent of the flow's execution or default designation.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum FlowPlacement {
    #[default]
    Main,
    Floating,
}

/// A display destination. Original history addresses carry no execution authority or persistent instance identity.
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub enum ViewAddress {
    /// Projects navigation without an attached Session or execution owner.
    Directory {
        host: std::sync::Arc<str>,
    },
    Instance(FlowRef),
    Remote {
        host: RemoteHost,
        flow: FlowRef,
    },
    Legacy {
        session: Uuid,
        owner: LegacyFlowKey,
    },
    /// An independent composer without an execution instance or historical owner.
    QuestionDraft {
        session: Uuid,
        id: Uuid,
    },
}

/// A configured connection and the durable Profile authenticated behind it.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct RemoteHost {
    pub alias: std::sync::Arc<str>,
    pub profile: Uuid,
}

impl From<FlowRef> for ViewAddress {
    fn from(flow: FlowRef) -> Self {
        Self::Instance(flow)
    }
}

impl ViewAddress {
    pub fn flow_ref(&self) -> Option<FlowRef> {
        match self {
            Self::Instance(flow) | Self::Remote { flow, .. } => Some(flow.clone()),
            _ => None,
        }
    }

    pub fn session_target(&self) -> Option<crate::project_hub::SessionTarget> {
        use crate::project_hub::SessionTarget;
        Some(match self {
            Self::Directory { .. } => return None,
            Self::Instance(flow) => SessionTarget::Persistent(flow.session_id.0),
            Self::Remote { host, flow } => SessionTarget::Remote {
                host: host.clone(),
                session: flow.session_id.0,
            },
            Self::QuestionDraft { session, .. } => SessionTarget::Persistent(*session),
            Self::Legacy { session, .. } => SessionTarget::Legacy(session.to_string()),
        })
    }
    pub fn directory(&self) -> crate::flow_hub::HubRequest {
        match self {
            Self::Directory { .. } => crate::flow_hub::HubRequest::Sessions { before: None },
            Self::Instance(flow) => crate::flow_hub::HubRequest::SessionOverview {
                session: flow.session_id.0,
                after: None,
            },
            Self::Remote { host, flow } => crate::flow_hub::HubRequest::RemoteFlows {
                host: host.clone(),
                session: flow.session_id.0,
                before: None,
            },
            Self::QuestionDraft { session, .. } => crate::flow_hub::HubRequest::SessionOverview {
                session: *session,
                after: None,
            },
            Self::Legacy { session, .. } => crate::flow_hub::HubRequest::LegacyFlows {
                session: *session,
                after: None,
            },
        }
    }
    pub(crate) fn inbox_request(&self) -> Option<crate::flow_hub::HubRequest> {
        use crate::flow_hub::HubRequest;
        match self {
            Self::Instance(owner) => Some(HubRequest::Inbox {
                owner: owner.clone(),
                side: atman_runtime::flow_store::inbox_view::InboxSide::Received,
                before: None,
            }),
            Self::Remote { host, flow } => Some(HubRequest::RemoteInbox {
                host: host.clone(),
                flow: atman_proto::flows::FlowAddress {
                    session_id: atman_proto::SessionId(flow.session_id.0),
                    instance_id: flow.instance_id.0.0,
                },
                side: atman_proto::inbox::InboxHistoryDirection::Received,
                before: None,
            }),
            _ => None,
        }
    }
    pub(crate) fn links_request(&self) -> Option<crate::flow_hub::HubRequest> {
        use crate::flow_hub::{HubRequest, RelationRange, RemoteLinksSource};
        match self {
            Self::Instance(flow) => Some(HubRequest::Relations {
                session: flow.session_id.0,
                focus: Some(flow.clone()),
                range: RelationRange::Session,
            }),
            Self::Remote { host, flow } => Some(HubRequest::RemoteLinks {
                source: RemoteLinksSource {
                    host: host.clone(),
                    flow: atman_proto::flows::FlowAddress {
                        session_id: atman_proto::SessionId(flow.session_id.0),
                        instance_id: flow.instance_id.0.0,
                    },
                },
                focus: Some(flow.clone()),
                range: RelationRange::Session,
            }),
            _ => None,
        }
    }
    pub(crate) fn watch_request(&self) -> Option<crate::flow_hub::HubRequest> {
        use crate::flow_hub::{HubRequest, RemoteWatchOwner};
        match self {
            Self::Instance(flow) => Some(HubRequest::Watchers {
                owner: flow.clone(),
            }),
            Self::Remote { host, flow } => Some(HubRequest::RemoteWatchers {
                owner: RemoteWatchOwner {
                    host: host.clone(),
                    flow: atman_proto::flows::FlowAddress {
                        session_id: atman_proto::SessionId(flow.session_id.0),
                        instance_id: flow.instance_id.0.0,
                    },
                },
                before: None,
            }),
            _ => None,
        }
    }
    pub(crate) fn worktrees_request(&self) -> crate::flow_hub::HubRequest {
        use crate::flow_hub::{HubRequest, RemoteWorktreeScope, RemoteWorktreeTarget};
        match self {
            Self::Remote { host, flow } => RemoteWorktreeScope {
                host: host.clone(),
                flow: Some(atman_proto::flows::FlowAddress {
                    session_id: atman_proto::SessionId(flow.session_id.0),
                    instance_id: flow.instance_id.0.0,
                }),
            }
            .request(RemoteWorktreeTarget::Directory { after: None }),
            _ => HubRequest::Workspaces { after: None },
        }
    }
    pub fn session_id(&self) -> Option<Uuid> {
        match self {
            Self::Directory { .. } => None,
            Self::Instance(flow) | Self::Remote { flow, .. } => Some(flow.session_id.0),
            Self::Legacy { session, .. } | Self::QuestionDraft { session, .. } => Some(*session),
        }
    }
    pub fn instance(&self) -> Option<&FlowRef> {
        match self {
            Self::Instance(flow) => Some(flow),
            _ => None,
        }
    }
    pub(crate) fn workspace_request(&self) -> Option<crate::flow_hub::HubRequest> {
        use crate::flow_hub::HubRequest;
        match self {
            Self::Instance(flow) => Some(HubRequest::FlowWorkspace {
                owner: flow.clone(),
            }),
            Self::Remote { host, flow } => Some(HubRequest::RemoteFlowWorkspace {
                host: host.clone(),
                owner: flow.clone(),
            }),
            _ => None,
        }
    }
    pub fn label(&self) -> String {
        match self {
            Self::Directory { host } => format!("{host} · Projects"),
            Self::Instance(flow) => format!("Flow {}", flow.instance_id),
            Self::Remote { host, flow } => format!("{} · Flow {}", host.alias, flow.instance_id),
            Self::QuestionDraft { .. } => "Quick Ask".into(),
            Self::Legacy { owner, .. } => match owner {
                LegacyFlowKey::Default => "Default flow history".into(),
                LegacyFlowKey::Agent { owner } => format!("Agent history · {owner}"),
                LegacyFlowKey::SpawnedRun { run_id } => format!("Flow history · {run_id}"),
                LegacyFlowKey::Unassigned => "Unassigned history".into(),
            },
        }
    }
}

/// A client view's selection, independent of the instance's execution revision.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ViewBinding {
    pub view_id: Uuid,
    pub revision: u64,
    pub flow: ViewAddress,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ControlTicket {
    pub binding: ViewBinding,
    pub request_id: Uuid,
    /// Conversation displayed when the intent was sent, independent of the window binding.
    pub history_head: Option<HistoryHead>,
}

pub struct ControlReply {
    pub ticket: ControlTicket,
    pub command: TuiCommand,
}

/// The host authenticates and authorizes the command before dispatch. The binding is a destination, not an authority grant.
pub struct BoundControl {
    pub ticket: ControlTicket,
    pub command: TuiControl,
    pub replies: ControlReplies,
}

/// An immutable reply address captured with the original request.
#[derive(Clone)]
pub struct ControlReplies {
    ticket: ControlTicket,
    tx: mpsc::UnboundedSender<ControlReply>,
    work: ControlWork,
    completion: std::sync::Arc<std::sync::OnceLock<Option<std::sync::Arc<Completion>>>>,
}

impl ControlReplies {
    pub async fn closed(&self) {
        self.tx.closed().await;
    }

    pub fn history_head(&self) -> Option<&HistoryHead> {
        self.ticket.history_head.as_ref()
    }

    /// Deliver later observations to the original requester without retaining mutation completion or admitting another publication.
    pub fn observation(&self) -> Self {
        Self {
            ticket: self.ticket.clone(),
            tx: self.tx.clone(),
            work: self.work.clone(),
            completion: std::sync::Arc::new(std::sync::OnceLock::from(None)),
        }
    }
    /// Retains this request while it publishes a mutation. Read-only preparation does not delay exit; publication cannot start after workspace shutdown admission closes. Clones share a single completion guard.
    pub fn begin_publication(&self) -> Option<Self> {
        self.completion
            .get_or_init(|| self.work.begin_publication())
            .as_ref()?;
        Some(self.clone())
    }

    pub fn send(
        &self,
        command: TuiCommand,
    ) -> Result<(), mpsc::error::SendError<Box<ControlReply>>> {
        self.tx
            .send(ControlReply {
                ticket: self.ticket.clone(),
                command,
            })
            .map_err(|error| mpsc::error::SendError(Box::new(error.0)))
    }
}

#[derive(Clone)]
pub struct ControlSender(Transport);

#[derive(Clone)]
enum Transport {
    Session(mpsc::UnboundedSender<TuiControl>),
    Flow {
        binding: ViewBinding,
        history_head: std::sync::Arc<std::sync::Mutex<Option<HistoryHead>>>,
        tx: mpsc::UnboundedSender<BoundControl>,
        replies: mpsc::UnboundedSender<ControlReply>,
        work: ControlWork,
    },
}

impl From<mpsc::UnboundedSender<TuiControl>> for ControlSender {
    fn from(tx: mpsc::UnboundedSender<TuiControl>) -> Self {
        Self(Transport::Session(tx))
    }
}

impl ControlSender {
    /// Existing session hosts retain their direct command receiver.
    pub fn channel() -> (Self, mpsc::UnboundedReceiver<TuiControl>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (tx.into(), rx)
    }

    /// Each binding owns its reply mailbox. Retain it with that view when focus changes.
    pub fn for_flow(
        binding: ViewBinding,
        tx: mpsc::UnboundedSender<BoundControl>,
    ) -> (Self, mpsc::UnboundedReceiver<ControlReply>) {
        let (replies, rx) = mpsc::unbounded_channel();
        (
            Self(Transport::Flow {
                binding,
                history_head: Default::default(),
                tx,
                replies,
                work: ControlWork::default(),
            }),
            rx,
        )
    }

    pub fn binding(&self) -> Option<&ViewBinding> {
        match &self.0 {
            Transport::Session(_) => None,
            Transport::Flow { binding, .. } => Some(binding),
        }
    }

    /// Only an installed document may advance this view's observation; queued tickets stay immutable.
    pub(crate) fn observe_history(&self, flow: &FlowRef, head: Option<&HistoryHead>) -> bool {
        let Transport::Flow {
            binding,
            history_head,
            ..
        } = &self.0
        else {
            return false;
        };
        let address = match &binding.flow {
            ViewAddress::Remote { flow, .. } => Some(flow),
            original => original.instance(),
        };
        if address != Some(flow) {
            return false;
        }
        *history_head.lock().unwrap() = head.cloned();
        true
    }

    pub fn send(&self, command: TuiControl) -> Result<(), mpsc::error::SendError<Box<TuiControl>>> {
        self.send_tracked(command).map(|_| ())
    }

    pub(crate) fn control_work(&self) -> Option<ControlWork> {
        match &self.0 {
            Transport::Flow { work, .. } => Some(work.clone()),
            Transport::Session(_) => None,
        }
    }

    pub(crate) fn bind_work(&mut self, shared: ControlWork) {
        if let Transport::Flow { work, .. } = &mut self.0 {
            *work = shared;
        }
    }

    /// Returns the request identity for a flow command. Failure returns the original payload so the view can retain its draft and attachments.
    pub fn send_tracked(
        &self,
        command: TuiControl,
    ) -> Result<Option<ControlTicket>, mpsc::error::SendError<Box<TuiControl>>> {
        match &self.0 {
            Transport::Session(tx) => tx
                .send(command)
                .map(|_| None)
                .map_err(|error| mpsc::error::SendError(Box::new(error.0))),
            Transport::Flow {
                binding,
                history_head,
                tx,
                replies,
                work,
            } => {
                let ticket = ControlTicket {
                    binding: binding.clone(),
                    request_id: Uuid::now_v7(),
                    history_head: history_head.lock().unwrap().clone(),
                };
                let destination = ControlReplies {
                    ticket: ticket.clone(),
                    tx: replies.clone(),
                    work: work.clone(),
                    completion: std::sync::Arc::new(if durable(&command) {
                        std::sync::OnceLock::from(Some(work.begin()))
                    } else {
                        std::sync::OnceLock::new()
                    }),
                };
                tx.send(BoundControl {
                    ticket: ticket.clone(),
                    command,
                    replies: destination,
                })
                .map_err(|error| mpsc::error::SendError(Box::new(error.0.command)))?;
                Ok(Some(ticket))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_intents_retain_observed_heads_across_view_updates_and_receipts() {
        let flow = FlowRef {
            session_id: Uuid::now_v7().into(),
            instance_id: atman_runtime::flow_store::FlowInstanceId::now(),
        };
        let binding = ViewBinding {
            view_id: Uuid::now_v7(),
            revision: 1,
            flow: flow.clone().into(),
        };
        let initial = HistoryHead::initial(&flow, Uuid::now_v7());
        let selected = HistoryHead {
            branch: atman_runtime::flow_store::source_capture::ConversationBranchId::random(),
            version: 1.into(),
        };
        let (host, mut incoming) = mpsc::unbounded_channel();
        let (sender, mut receipts) = ControlSender::for_flow(binding.clone(), host.clone());
        let (sibling, _) = ControlSender::for_flow(
            ViewBinding {
                view_id: Uuid::now_v7(),
                ..binding
            },
            host,
        );
        assert!(sender.observe_history(&flow, Some(&initial)));
        assert!(sibling.observe_history(&flow, Some(&initial)));
        let retained = sender.clone();
        let first = retained
            .send_tracked(TuiControl::CancelFlow)
            .unwrap()
            .unwrap();
        let pending = incoming.try_recv().unwrap();
        let observation = pending.replies.observation();
        assert!(sender.observe_history(&flow, Some(&selected)));
        let foreign = FlowRef {
            instance_id: atman_runtime::flow_store::FlowInstanceId::now(),
            ..flow.clone()
        };
        assert!(!sender.observe_history(&foreign, None));
        let next = retained
            .send_tracked(TuiControl::CancelFlow)
            .unwrap()
            .unwrap();
        let independent = sibling
            .send_tracked(TuiControl::CancelFlow)
            .unwrap()
            .unwrap();
        assert_eq!(first.history_head, Some(initial.clone()));
        assert_eq!(next.history_head, Some(selected));
        assert_eq!(independent.history_head, Some(initial.clone()));
        assert_eq!(first.binding, next.binding);
        assert_eq!(pending.replies.history_head(), Some(&initial));
        assert_eq!(observation.history_head(), Some(&initial));
        observation
            .send(TuiCommand::GoalSaved {
                request_id: 1,
                result: Ok(()),
            })
            .unwrap();
        assert_eq!(receipts.try_recv().unwrap().ticket, first);
    }

    #[tokio::test]
    async fn conditional_publication_shares_one_guard_and_cannot_start_after_shutdown() {
        let (host, mut incoming) = mpsc::unbounded_channel();
        let (sender, _observation) = ControlSender::for_flow(
            ViewBinding {
                view_id: Uuid::now_v7(),
                revision: 1,
                flow: ViewAddress::Legacy {
                    session: Uuid::now_v7(),
                    owner: LegacyFlowKey::Default,
                },
            },
            host,
        );
        let work = sender.control_work().unwrap();
        let suggest = |text: &str| {
            TuiControl::Submit(crate::TuiSubmission {
                text: text.into(),
                images: vec![],
                reasoning: None,
                presentation: None,
            })
        };
        sender.send(suggest(":suggest")).unwrap();
        sender.send(suggest(" :suggest  \n")).unwrap();
        let waiting = incoming.recv().await.unwrap();
        let never_started = incoming.recv().await.unwrap();
        assert!(
            !work.is_waiting(),
            "model and confirmation preparation must not hold exit"
        );
        let publication = waiting.replies.begin_publication().unwrap();
        let observation = publication.observation();
        assert!(
            observation.begin_publication().is_none(),
            "observation cannot acquire publication authority"
        );
        let shared = waiting.replies.begin_publication().unwrap();
        assert!(std::sync::Arc::ptr_eq(
            publication.completion.get().unwrap().as_ref().unwrap(),
            shared.completion.get().unwrap().as_ref().unwrap(),
        ));
        work.close_publications();
        assert!(never_started.replies.begin_publication().is_none());
        drop(waiting);
        drop(shared);
        assert!(work.is_waiting());
        drop(publication);
        work.settled().await;
        assert!(!work.is_waiting());
        assert!(
            observation
                .send(TuiCommand::Toast {
                    message: "prepared".into(),
                    level: crate::app::NoteLevel::Info
                })
                .is_ok()
        );
        assert!(never_started.replies.begin_publication().is_none());
    }

    #[tokio::test]
    async fn durable_replies_retain_one_request_until_the_actual_worker_finishes() {
        let (host, mut incoming) = mpsc::unbounded_channel();
        let binding = ViewBinding {
            view_id: Uuid::now_v7(),
            revision: 1,
            flow: ViewAddress::Legacy {
                session: Uuid::now_v7(),
                owner: LegacyFlowKey::Default,
            },
        };
        let (sender, observation) = ControlSender::for_flow(binding, host);
        let work = sender.control_work().unwrap();
        sender
            .send(TuiControl::MutateSettings(
                crate::settings::SettingsMutationRequest {
                    id: Uuid::now_v7(),
                    action: crate::settings::SettingsMutation::MathRendering { enabled: false },
                },
            ))
            .unwrap();
        let request = incoming.recv().await.unwrap();
        let completion = request.replies.clone();
        drop(request);
        drop(observation);
        assert!(work.is_waiting());
        let (started, entered) = tokio::sync::oneshot::channel();
        let (release, blocked) = std::sync::mpsc::channel();
        let job = tokio::spawn(async move {
            tokio::task::spawn_blocking(move || {
                let _completion = completion;
                started.send(()).unwrap();
                let _ = blocked.recv();
            })
            .await
            .unwrap();
        });
        entered.await.unwrap();
        job.abort();
        assert!(job.await.unwrap_err().is_cancelled());
        assert!(
            work.is_waiting(),
            "dropping a poll cannot finish actual file publication"
        );
        release.send(()).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(1), work.settled())
            .await
            .unwrap();
        sender.send(TuiControl::ListSessionChoices).unwrap();
        let read = incoming.recv().await.unwrap();
        assert!(!work.is_waiting(), "read navigation does not delay exit");
        drop(read);
        drop(incoming);
        assert!(sender.send(TuiControl::CancelFlow).is_err());
        assert!(!work.is_waiting(), "failed admission releases its lease");
    }

    #[test]
    fn queued_commands_and_replies_retain_their_view_binding() {
        let (host, mut incoming) = mpsc::unbounded_channel();
        let a = ViewBinding {
            view_id: Uuid::new_v4(),
            revision: 1,
            flow: FlowRef {
                session_id: Uuid::new_v4().into(),
                instance_id: atman_runtime::flow_store::FlowInstanceId::now(),
            }
            .into(),
        };
        let b = ViewBinding {
            revision: 2,
            flow: FlowRef {
                instance_id: atman_runtime::flow_store::FlowInstanceId::now(),
                ..a.flow.instance().unwrap().clone()
            }
            .into(),
            ..a.clone()
        };
        let (first, mut first_replies) = ControlSender::for_flow(a.clone(), host.clone());
        let retained = first.clone();
        let first_ticket = first.send_tracked(TuiControl::CancelFlow).unwrap().unwrap();
        let (selected, mut selected_replies) = ControlSender::for_flow(b.clone(), host);
        selected.send(TuiControl::HardStop).unwrap();
        retained.send(TuiControl::CompactNow).unwrap();
        let old = incoming.try_recv().unwrap();
        assert_eq!(old.ticket, first_ticket);
        assert_eq!(old.ticket.binding, a);
        old.replies
            .send(TuiCommand::GoalSaved {
                request_id: 1,
                result: Ok(()),
            })
            .unwrap();
        assert!(selected_replies.try_recv().is_err());
        assert_eq!(first_replies.try_recv().unwrap().ticket, first_ticket);
        let current = incoming.try_recv().unwrap();
        assert_eq!(current.ticket.binding, b);
        let retained = incoming.try_recv().unwrap();
        assert_eq!(retained.ticket.binding, a);
        assert_ne!(retained.ticket.request_id, first_ticket.request_id);
        drop(selected_replies);
        assert!(
            current
                .replies
                .send(TuiCommand::GoalSaved {
                    request_id: 1,
                    result: Ok(())
                })
                .is_err()
        );
        assert!(first_replies.try_recv().is_err());
        drop(incoming);
        let error = selected.send(TuiControl::CancelFlow).unwrap_err();
        assert!(matches!(*error.0, TuiControl::CancelFlow));
    }
}
