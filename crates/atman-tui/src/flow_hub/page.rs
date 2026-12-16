use atman_runtime::event_log::legacy::LegacyFlowKey;
use atman_runtime::flow_runtime::{
    access::InstancePage,
    catalog::{CatalogStatus, SessionSummary},
};
use atman_runtime::flow_store::{
    FlowInstanceId,
    access::AccessTarget,
    relation::{FlowRelation, RelationKind},
};
use uuid::Uuid;

use super::{Action, execution_label};
use crate::project_hub::SessionTarget;

/// Host-supplied directory rows retain their storage origin independently of display text.
pub struct SessionDirectory {
    pub sessions: Vec<SessionRow>,
    pub next: Option<SessionTarget>,
    pub total: usize,
}

pub struct SessionRow {
    pub target: SessionTarget,
    pub title: String,
    pub detail: String,
    pub cleanup_pending: bool,
}

impl From<SessionSummary> for SessionRow {
    fn from(row: SessionSummary) -> Self {
        let status = match row.status {
            CatalogStatus::Running => "Running",
            CatalogStatus::Idle => "Idle",
            CatalogStatus::Closed => "Closed",
            CatalogStatus::Detached => "Detached",
            CatalogStatus::Unavailable => "Unavailable",
        };
        Self {
            cleanup_pending: false,
            target: SessionTarget::Persistent(row.session_id),
            title: row.title.unwrap_or_else(|| "Unavailable session".into()),
            detail: row.unavailable.unwrap_or_else(|| {
                format!(
                    "{} · {status} · {} flows · {}",
                    row.session_id,
                    row.flow_count
                        .map_or_else(|| "?".into(), |count| count.to_string()),
                    row.project_root
                        .as_ref()
                        .map_or_else(|| "No project".into(), |path| path.display().to_string())
                )
            }),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RelationRange {
    Session,
    Catalog { before: Option<Uuid> },
}

impl RelationRange {
    pub(super) fn first(&self) -> Self {
        match self {
            Self::Session => Self::Session,
            Self::Catalog { .. } => Self::Catalog { before: None },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteLinksSource {
    pub host: crate::control::RemoteHost,
    pub flow: atman_proto::flows::FlowAddress,
}

pub struct RelationProgress {
    pub scanned: usize,
    pub total: usize,
    pub next: Option<Uuid>,
    pub errors: Vec<(Uuid, String)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HubRequest {
    SettingsHosts,
    SettingsHost(super::SettingsHost),
    SettingsCatalog {
        host: super::SettingsHost,
        request: atman_proto::hosts::ReadHostSettingsRequest,
    },
    IndexedHistory {
        source: atman_runtime::history_index::IndexedSource,
    },
    SessionProject {
        session: Uuid,
    },
    RemoteSessionProject {
        host: crate::control::RemoteHost,
        session: Uuid,
    },
    FlowDetails {
        owner: atman_runtime::flow_store::FlowRef,
    },
    RemoteFlowDetails {
        source: super::RemoteFlowDetailsSource,
        owner: atman_runtime::flow_store::FlowRef,
    },
    SessionRemoval {
        session: SessionTarget,
    },
    ContinuationRemoval {
        owner: atman_runtime::flow_store::FlowRef,
    },
    ControlHistory {
        before: Option<Uuid>,
    },
    ControlBatch {
        request_id: Uuid,
    },
    SelectedControlResults(Box<super::OperatorControls>),
    RemoteProject(super::RemoteProjectRequest),
    RemoteWorkflowOutline(Box<super::RemoteWorkflowRequest>),
    Management {
        grant: Option<Uuid>,
    },
    SelectedManagement {
        hidden: std::collections::BTreeSet<String>,
    },
    RemoteManagement {
        host: crate::control::RemoteHost,
        grant: Option<Uuid>,
    },
    Overview {
        after: Option<atman_runtime::flow_runtime::catalog::FlowCatalogCursor>,
    },
    SessionOverview {
        session: Uuid,
        after: Option<atman_runtime::flow_runtime::catalog::FlowCatalogCursor>,
    },
    FlowWorkspace {
        owner: atman_runtime::flow_store::FlowRef,
    },
    RemoteFlowWorkspace {
        host: crate::control::RemoteHost,
        owner: atman_runtime::flow_store::FlowRef,
    },
    RemoteFlows {
        host: crate::control::RemoteHost,
        session: Uuid,
        before: Option<Uuid>,
    },
    Workspaces {
        after: Option<super::WorkspaceCursor>,
    },
    SelectedWorktrees(super::SelectedWorktreeRequest),
    SelectedSessions(super::SelectedSessionsRequest),
    SelectedActivity(super::ActivityRequest),
    RemoteSessions {
        host: crate::control::RemoteHost,
        before: Option<atman_proto::SessionId>,
    },
    RemoteWorktrees(super::RemoteWorktreesRequest),
    Workspace {
        location: super::WorkspaceLocation,
    },
    WorkspaceRecord {
        location: super::WorkspaceLocation,
        id: String,
    },
    Inbox {
        owner: atman_runtime::flow_store::FlowRef,
        side: atman_runtime::flow_store::inbox_view::InboxSide,
        before: Option<atman_runtime::flow_store::inbox_view::InboxHistoryCursor>,
    },
    RemoteInbox {
        host: crate::control::RemoteHost,
        flow: atman_proto::flows::FlowAddress,
        side: atman_proto::inbox::InboxHistoryDirection,
        before: Option<atman_proto::inbox::InboxHistoryPosition>,
    },
    WatchCatalog {
        owner: atman_runtime::flow_store::FlowRef,
        after: Option<atman_runtime::flow_runtime::catalog::FlowCatalogCursor>,
    },
    ProcessSources {
        owner: atman_runtime::flow_store::FlowRef,
    },
    RemoteProcessSources {
        owner: super::RemoteWatchOwner,
    },
    Watchers {
        owner: atman_runtime::flow_store::FlowRef,
    },
    RemoteWatchers {
        owner: super::RemoteWatchOwner,
        before: Option<Uuid>,
    },
    RemoteWatchCatalog {
        owner: super::RemoteWatchOwner,
        after: Option<atman_proto::directories::WatchDirectoryPosition>,
    },
    SelectedWatchCatalog(super::SelectedWatchRequest),
    Sessions {
        before: Option<SessionTarget>,
    },
    Flows {
        session: Uuid,
        before: Option<FlowInstanceId>,
    },
    LegacyFlows {
        session: Uuid,
        after: Option<LegacyFlowKey>,
    },
    Relations {
        session: Uuid,
        focus: Option<atman_runtime::flow_store::FlowRef>,
        range: RelationRange,
    },
    RemoteLinks {
        source: RemoteLinksSource,
        focus: Option<atman_runtime::flow_store::FlowRef>,
        range: RelationRange,
    },
    SelectedHostLinks(super::SelectedLinksRequest),
}

impl HubRequest {
    pub fn streams_hosts(&self) -> bool {
        matches!(
            self,
            Self::SelectedActivity(_)
                | Self::SelectedSessions(_)
                | Self::SelectedManagement { .. }
                | Self::SelectedHostLinks(_)
                | Self::SelectedWatchCatalog(_)
                | Self::SelectedWorktrees(_)
        )
    }

    pub(super) fn first(&self) -> Self {
        match self {
            Self::SettingsHosts | Self::SettingsHost(_) => self.clone(),
            Self::SelectedHostLinks(request) => {
                Self::SelectedHostLinks(super::SelectedLinksRequest {
                    hidden: request.hidden.clone(),
                    after: Vec::new(),
                })
            }
            Self::SettingsCatalog { host, request } => Self::SettingsCatalog {
                host: host.clone(),
                request: atman_proto::hosts::ReadHostSettingsRequest {
                    offset: 0,
                    ..request.clone()
                },
            },
            Self::IndexedHistory { .. } => self.clone(),
            Self::SessionProject { .. } | Self::RemoteSessionProject { .. } => self.clone(),
            Self::FlowDetails { .. }
            | Self::RemoteFlowDetails { .. }
            | Self::SessionRemoval { .. }
            | Self::ContinuationRemoval { .. } => self.clone(),
            Self::ControlBatch { .. } | Self::SelectedControlResults(_) => self.clone(),
            Self::RemoteProject(request) => Self::RemoteProject(request.first()),
            Self::RemoteWorkflowOutline(request) => {
                Self::RemoteWorkflowOutline(Box::new(request.first()))
            }
            Self::ControlHistory { .. } => Self::ControlHistory { before: None },
            Self::Management { .. }
            | Self::SelectedManagement { .. }
            | Self::RemoteManagement { .. } => self.clone(),
            Self::Overview { .. } => Self::Overview { after: None },
            Self::SessionOverview { session, .. } => Self::SessionOverview {
                session: *session,
                after: None,
            },
            Self::RemoteFlows { host, session, .. } => Self::RemoteFlows {
                host: host.clone(),
                session: *session,
                before: None,
            },
            Self::Workspaces { .. } => Self::Workspaces { after: None },
            Self::RemoteWorktrees(request) => Self::RemoteWorktrees(request.first()),
            Self::SelectedWorktrees(request) => Self::SelectedWorktrees(request.first()),
            Self::SelectedSessions(request) => Self::SelectedSessions(request.first()),
            Self::SelectedActivity(request) => Self::SelectedActivity(request.first()),
            Self::RemoteSessions { host, .. } => Self::RemoteSessions {
                host: host.clone(),
                before: None,
            },
            Self::Workspace { .. }
            | Self::WorkspaceRecord { .. }
            | Self::FlowWorkspace { .. }
            | Self::RemoteFlowWorkspace { .. } => self.clone(),
            Self::Inbox { owner, side, .. } => Self::Inbox {
                owner: owner.clone(),
                side: *side,
                before: None,
            },
            Self::RemoteInbox {
                host, flow, side, ..
            } => Self::RemoteInbox {
                host: host.clone(),
                flow: flow.clone(),
                side: *side,
                before: None,
            },
            Self::WatchCatalog { owner, .. } => Self::WatchCatalog {
                owner: owner.clone(),
                after: None,
            },
            Self::Watchers { .. }
            | Self::ProcessSources { .. }
            | Self::RemoteProcessSources { .. } => self.clone(),
            Self::RemoteWatchers { owner, .. } => Self::RemoteWatchers {
                owner: owner.clone(),
                before: None,
            },
            Self::RemoteWatchCatalog { owner, .. } => Self::RemoteWatchCatalog {
                owner: owner.clone(),
                after: None,
            },
            Self::SelectedWatchCatalog(request) => Self::SelectedWatchCatalog(request.first()),
            Self::Sessions { .. } => Self::Sessions { before: None },
            Self::Flows { session, .. } => Self::Flows {
                session: *session,
                before: None,
            },
            Self::LegacyFlows { session, .. } => Self::LegacyFlows {
                session: *session,
                after: None,
            },
            Self::Relations {
                session,
                focus,
                range,
            } => Self::Relations {
                session: *session,
                focus: focus.clone(),
                range: match range {
                    RelationRange::Session => RelationRange::Session,
                    RelationRange::Catalog { .. } => RelationRange::Catalog { before: None },
                },
            },
            Self::RemoteLinks {
                source,
                focus,
                range,
            } => Self::RemoteLinks {
                source: source.clone(),
                focus: focus.clone(),
                range: match range {
                    RelationRange::Session => RelationRange::Session,
                    RelationRange::Catalog { .. } => RelationRange::Catalog { before: None },
                },
            },
        }
    }
}

pub(super) fn session_row(row: &SessionRow) -> Row {
    let request = match &row.target {
        target if row.cleanup_pending => Some(HubRequest::SessionRemoval {
            session: target.clone(),
        }),
        SessionTarget::Persistent(session) => Some(HubRequest::Flows {
            session: *session,
            before: None,
        }),
        SessionTarget::Indexed(source) => Some(HubRequest::IndexedHistory {
            source: source.clone(),
        }),
        SessionTarget::Legacy(id) => {
            Uuid::parse_str(id)
                .ok()
                .map(|session| HubRequest::LegacyFlows {
                    session,
                    after: None,
                })
        }
        SessionTarget::Remote { host, session } => Some(HubRequest::RemoteFlows {
            host: host.clone(),
            session: *session,
            before: None,
        }),
    };
    Row {
        key: RowKey::Session(row.target.clone()),
        title: row.title.clone(),
        detail: row.detail.clone(),
        action: request.map_or(Action::None, Action::Load),
    }
}

fn indexed_rows(page: &atman_runtime::history_index::IndexReview) -> Vec<Row> {
    vec![
        Row {
            key: RowKey::RemovalField("source"),
            title: format!("Indexed session {}", page.source.session),
            detail: page.source.index.display().to_string(),
            action: Action::None,
        },
        Row {
            key: RowKey::RemovalField("coverage"),
            title: format!("{} records · {} missing sequence positions", page.records, page.gaps),
            detail: format!("The original session log is missing. Completeness cannot be established. {} image references and {} full tool outputs are unavailable; indexed text and inline images remain.", page.missing_images, page.missing_outputs),
            action: Action::None,
        },
        Row {
            key: RowKey::RemovalField("preview"),
            title: "Recent indexed text".into(),
            detail: page.preview.join("\n"),
            action: Action::None,
        },
        Row {
            key: RowKey::RemovalField("recover"),
            title: "Recover transcript · Enter".into(),
            detail: "Create an independent read-only history copy. The source index stays unchanged. Missing assets are marked; sending a message from the recovered history starts a new conversation without old tasks or Goals.".into(),
            action: Action::RecoverIndexedHistory(Box::new(page.clone())),
        },
        Row {
            key: RowKey::RemovalField("back"),
            title: "Back · Esc".into(),
            detail: "Return without recovering history".into(),
            action: Action::Return,
        },
    ]
}

pub enum FlowHubPage {
    Settings(super::SettingsPage),
    IndexedHistory(Box<atman_runtime::history_index::IndexReview>),
    SessionProject(Box<super::SessionProjectPage>),
    FlowDetails(Box<super::FlowDetailsPage>),
    SessionRemoval(Box<super::SessionRemovalPage>),
    ControlHistory(atman_runtime::flow_store::profile::ControlBatchPage),
    ControlBatch(Box<super::ControlBatchPage>),
    SelectedControlResults(Box<super::SelectedControlResults>),
    RemoteProject(super::RemoteProjectPage),
    RemoteWorkflowOutline(Box<super::RemoteWorkflowOutline>),
    Management(Box<super::ManagementPage>),
    SelectedManagement(super::SelectedManagementPage),
    RemoteManagement(Box<super::RemoteManagementPage>),
    Overview(super::OverviewDirectory),
    FlowWorkspace(super::FlowWorkspacePage),
    Workspaces(super::WorkspaceDirectory),
    SelectedWorktrees(super::SelectedWorktreesPage),
    RemoteWorktrees(super::RemoteWorktreesPage),
    Workspace(atman_runtime::git_workspace::WorkspaceSnapshot),
    WorkspaceRecord(Box<super::WorkspaceRecordPage>),
    Inbox(atman_runtime::flow_store::inbox_view::InboxHistoryPage),
    RemoteInbox {
        host: crate::control::RemoteHost,
        page: atman_proto::inbox::InboxHistoryView,
    },
    ProcessSources {
        owner: atman_runtime::flow_store::FlowRef,
        sources: Vec<atman_runtime::flow_runtime::ProcessWatchSource>,
    },
    RemoteProcessSources {
        owner: super::RemoteWatchOwner,
        sources: Vec<atman_proto::directories::WatcherProcessChoice>,
    },
    Watchers(super::WatchDirectory),
    Sessions(SessionDirectory),
    SelectedSessions(super::SelectedSessionsPage),
    SelectedActivity(super::ActivityPage),
    RemoteSessions {
        host: crate::control::RemoteHost,
        title: String,
        directory: SessionDirectory,
    },
    Flows {
        session: Uuid,
        title: String,
        default_flow: Option<FlowInstanceId>,
        page: InstancePage,
        relations: Result<Vec<FlowRelation>, String>,
    },
    RemoteFlows {
        host: crate::control::RemoteHost,
        session: Uuid,
        before: Option<Uuid>,
        title: String,
        page: atman_proto::responses::FlowListPage,
        relations: Result<Vec<FlowRelation>, String>,
    },
    LegacyFlows {
        session: Uuid,
        title: String,
        flows: Vec<LegacyFlowKey>,
        next: Option<LegacyFlowKey>,
        total: usize,
    },
    Relations {
        session: Uuid,
        remote: Option<RemoteLinksSource>,
        title: String,
        focus: Option<atman_runtime::flow_store::FlowRef>,
        relations: Vec<FlowRelation>,
        access_grants: Vec<atman_proto::access::SessionAccessGrantView>,
        range: RelationRange,
        progress: Option<RelationProgress>,
    },
    SelectedHostLinks(super::SelectedLinksPage),
}

pub(super) fn remote_execution_label(
    phase: &atman_proto::execution::FlowExecutionPhase,
) -> &'static str {
    use atman_proto::execution::FlowExecutionPhase as Phase;
    match phase {
        Phase::Prepared => "Prepared",
        Phase::Idle => "Idle",
        Phase::Running => "Running",
        Phase::Waiting => "Waiting",
        Phase::Finishing => "Finishing",
        Phase::Cancelling => "Cancelling",
        Phase::DetachedActive => "Detached",
        Phase::Interrupted => "Interrupted",
        Phase::Closing => "Closing",
        Phase::Closed => "Closed",
    }
}

impl FlowHubPage {
    pub(super) fn is_control_results(&self) -> bool {
        matches!(
            self,
            Self::ControlBatch(_) | Self::SelectedControlResults(_)
        )
    }

    pub(super) fn merge_catalog_batch(
        &mut self,
        previous: Option<&mut Self>,
    ) -> Result<(), String> {
        match (self, previous) {
            (Self::SelectedActivity(page), Some(Self::SelectedActivity(previous))) => {
                page.merge(previous, true)
            }
            (Self::SelectedSessions(page), Some(Self::SelectedSessions(previous))) => {
                page.merge(previous, true)
            }
            (Self::SelectedHostLinks(page), Some(Self::SelectedHostLinks(previous))) => {
                page.merge(previous, true)
            }
            (Self::Watchers(page), Some(Self::Watchers(previous))) => {
                page.merge_catalog_batch(previous)
            }
            (Self::SelectedWorktrees(page), Some(Self::SelectedWorktrees(previous))) => {
                page.merge(previous, true)
            }
            (Self::SelectedManagement(page), Some(Self::SelectedManagement(previous)))
                if page.hidden == previous.hidden =>
            {
                page.local |= previous.local;
                page.hosts.append(&mut previous.hosts);
                page.hosts
                    .sort_by(|(left, _), (right, _)| left.alias.cmp(&right.alias));
                page.failures.append(&mut previous.failures);
                Ok(())
            }
            _ => Err("Directory changed while Hosts were loading".into()),
        }
    }

    pub(super) fn relation_request(
        &self,
        range: RelationRange,
        focus: Option<atman_runtime::flow_store::FlowRef>,
    ) -> Option<HubRequest> {
        let Self::Relations {
            session, remote, ..
        } = self
        else {
            return None;
        };
        Some(match remote {
            Some(source) => HubRequest::RemoteLinks {
                source: source.clone(),
                focus,
                range,
            },
            None => HubRequest::Relations {
                session: *session,
                focus,
                range,
            },
        })
    }
    /// Resolve session navigation without exposing a flow directory.
    pub(crate) fn session_destination(&self) -> Option<Result<crate::control::ViewAddress, &str>> {
        use crate::control::ViewAddress;
        use atman_runtime::flow_store::FlowRef;
        match self {
            Self::Flows {
                session,
                default_flow,
                ..
            } => Some(
                default_flow
                    .as_ref()
                    .map(|id| {
                        ViewAddress::Instance(FlowRef {
                            session_id: (*session).into(),
                            instance_id: id.clone(),
                        })
                    })
                    .ok_or("This session has no default conversation"),
            ),
            Self::LegacyFlows { session, flows, .. } => Some(
                flows
                    .iter()
                    .find(|key| matches!(key, LegacyFlowKey::Default))
                    .cloned()
                    .map(|owner| ViewAddress::Legacy {
                        session: *session,
                        owner,
                    })
                    .ok_or("This session has no default conversation history"),
            ),
            _ => None,
        }
    }
}

#[derive(Clone)]
pub(super) struct Row {
    pub key: RowKey,
    pub title: String,
    pub detail: String,
    pub action: Action,
}

impl Row {
    pub fn has_text_details(&self) -> bool {
        matches!(
            self.key,
            RowKey::WorkspaceField(_)
                | RowKey::WorkspaceError(_)
                | RowKey::ManagementField(_)
                | RowKey::ControlField(_)
                | RowKey::RemovalField(_)
                | RowKey::FlowField(_)
        ) && matches!(self.action, Action::None)
    }
}

#[derive(Clone, Copy, Default)]
pub(super) enum Endpoint {
    #[default]
    Neighbor,
    Source,
    Target,
}

impl Endpoint {
    pub fn next(self) -> Self {
        match self {
            Self::Neighbor => Self::Source,
            Self::Source => Self::Target,
            Self::Target => Self::Neighbor,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Neighbor => "\nNeighbor Tab",
            Self::Source => "\nSource Tab",
            Self::Target => "\nTarget Tab",
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(super) enum RowKey {
    Setting(String),
    FlowField(&'static str),
    RemovalField(&'static str),
    ControlField(String),
    ManagementField(&'static str),
    ManagementGrant(Uuid),
    AccessGrant(Uuid),
    RemoteManagementHost(crate::control::RemoteHost),
    Overview,
    OverviewFailure(Uuid),
    WorkspaceLocation(super::WorkspaceLocation),
    RemoteWorktreeLocation {
        scope: super::RemoteWorktreeScope,
        source: atman_proto::worktrees::WorktreeSource,
    },
    RemoteWorktreeRecord {
        scope: super::RemoteWorktreeScope,
        source: atman_proto::worktrees::WorktreeSource,
        id: String,
    },
    Workspace {
        location: super::WorkspaceLocation,
        id: String,
    },
    WorkspaceField(&'static str),
    RemoteFolder(String),
    WorkspaceError(String),
    Delivery {
        owner: atman_runtime::flow_store::FlowRef,
        side: atman_runtime::flow_store::inbox_view::InboxSide,
        id: Uuid,
    },
    RemoteDelivery {
        host: crate::control::RemoteHost,
        flow: atman_proto::flows::FlowAddress,
        side: atman_proto::inbox::InboxHistoryDirection,
        id: Uuid,
    },
    WatchFailure {
        session: Uuid,
        flow: Option<FlowInstanceId>,
    },
    Process(atman_runtime::flow_store::process_watch::ProcessSource),
    RemoteWatchProcess {
        owner: super::RemoteWatchOwner,
        source: atman_runtime::flow_store::process_watch::ProcessSource,
    },
    Watcher {
        owner: atman_runtime::flow_store::FlowRef,
        id: Uuid,
    },
    RemoteWatcher {
        owner: super::RemoteWatchOwner,
        id: Uuid,
    },
    RemoteWatchOwner(super::RemoteWatchOwner),
    RemoteWatchFailure {
        host: crate::control::RemoteHost,
        reason: String,
    },
    WatchCatalogOwner(crate::control::ViewAddress),
    WatchCatalogFailure(String, String),
    Session(SessionTarget),
    SessionHostFailure(String),
    Flow(crate::control::ViewAddress),
    Relation {
        id: Uuid,
        host: Option<crate::control::RemoteHost>,
        source: atman_runtime::flow_store::FlowRef,
        target: AccessTarget,
        kind: RelationKind,
    },
    LinkHostFailure(String),
}

impl FlowHubPage {
    pub(super) fn control_state(
        &self,
        address: &atman_runtime::flow_store::FlowRef,
    ) -> Option<atman_rt::FlowInstance<atman_runtime::event::AtmanUuid>> {
        match self {
            Self::Flows { page, .. } => page
                .instances
                .iter()
                .find(|row| &row.address == address)?
                .state
                .clone(),
            Self::Overview(directory) => directory.page.entries.iter().find_map(|entry| {
                let atman_runtime::flow_runtime::catalog::FlowCatalogEntry::Flow {
                    owner,
                    snapshot: Ok(snapshot),
                    ..
                } = entry
                else {
                    return None;
                };
                if owner != address {
                    return None;
                }
                Some(match &snapshot.execution {
                    atman_runtime::flow_runtime::catalog::OverviewExecution::Loaded { state } => {
                        state.clone()
                    }
                    atman_runtime::flow_runtime::catalog::OverviewExecution::Detached => {
                        snapshot.recorded_state.clone()
                    }
                    atman_runtime::flow_runtime::catalog::OverviewExecution::Unavailable {
                        ..
                    } => return None,
                })
            }),
            _ => None,
        }
    }
    pub(super) fn nodes(&self) -> bool {
        matches!(
            self,
            Self::Flows { .. } | Self::RemoteFlows { .. } | Self::Overview(_)
        )
    }

    pub(super) fn links(&self) -> Result<&[FlowRelation], &str> {
        match self {
            Self::Flows { relations, .. } | Self::RemoteFlows { relations, .. } => {
                relations.as_deref().map_err(String::as_str)
            }
            Self::Overview(directory) => Ok(&directory.relations),
            _ => Ok(&[]),
        }
    }

    /// Append only the next requested catalog batch; refresh replaces the snapshot.
    pub(super) fn append_catalog(&mut self, previous: Option<&mut Self>) -> Result<(), String> {
        if let Self::RemoteWorktrees(page) = self {
            return page.append(match previous {
                Some(Self::RemoteWorktrees(previous)) => Some(previous),
                _ => None,
            });
        }
        if let Self::SelectedHostLinks(page) = self {
            return page.append(match previous {
                Some(Self::SelectedHostLinks(previous)) => Some(previous),
                _ => None,
            });
        }
        if let Self::Overview(directory) = self {
            return directory.append(match previous {
                Some(Self::Overview(old)) => Some(old),
                _ => None,
            });
        }
        if let Self::Workspaces(directory) = self {
            return directory.append(match previous {
                Some(Self::Workspaces(old)) => Some(old),
                _ => None,
            });
        }
        if let Self::SelectedWorktrees(directory) = self {
            return directory.append(match previous {
                Some(Self::SelectedWorktrees(old)) => Some(old),
                _ => None,
            });
        }
        if let Self::SelectedSessions(directory) = self {
            return directory.append(match previous {
                Some(Self::SelectedSessions(old)) => Some(old),
                _ => None,
            });
        }
        if let Self::SelectedActivity(directory) = self {
            return directory.append(match previous {
                Some(Self::SelectedActivity(old)) => Some(old),
                _ => None,
            });
        }
        if let Self::Watchers(directory) = self {
            return directory.append(match previous {
                Some(Self::Watchers(old)) => Some(old),
                _ => None,
            });
        }
        let Self::Relations {
            range: RelationRange::Catalog {
                before: Some(before),
            },
            session,
            remote,
            focus,
            relations,
            progress: Some(progress),
            ..
        } = self
        else {
            return Ok(());
        };
        let Some(Self::Relations {
            session: old_session,
            remote: old_remote,
            focus: old_focus,
            relations: old_relations,
            progress: Some(old_progress),
            ..
        }) = previous
        else {
            return Err("Global relation snapshot changed; refresh to restart".into());
        };
        if session != old_session
            || remote != old_remote
            || focus != old_focus
            || old_progress.next != Some(*before)
        {
            return Err("Global relation cursor changed; refresh to restart".into());
        }
        let batch = std::mem::replace(relations, std::mem::take(old_relations));
        relations.extend(batch);
        progress.scanned += old_progress.scanned;
        let errors = std::mem::replace(
            &mut progress.errors,
            std::mem::take(&mut old_progress.errors),
        );
        progress.errors.extend(errors);
        Ok(())
    }

    pub fn title(&self) -> &str {
        match self {
            Self::SelectedHostLinks(_) => "Links / Selected Hosts",
            Self::Settings(page) => page.title(),
            Self::IndexedHistory(_) => "Indexed history / Recover",
            Self::SessionProject(_) => "Session / Project",
            Self::FlowDetails(_) => "Flow details",
            Self::SessionRemoval(_) => "Sessions / Delete",
            Self::ControlBatch(_) | Self::SelectedControlResults(_) => "Control results",
            Self::RemoteProject(page) => page.title(),
            Self::RemoteWorkflowOutline(page) => &page.title,
            Self::ControlHistory(_) => "Control history",
            Self::SelectedManagement(_) => "Management / Selected Hosts",
            Self::RemoteManagement(page) => &page.title,
            Self::Management(page) => {
                if page.grant.is_some() {
                    "Management grant"
                } else {
                    "Management"
                }
            }
            Self::Overview(directory) => directory.title(),
            Self::FlowWorkspace(_) => "Flow workspace",
            Self::Workspaces(_) => "Worktrees",
            Self::SelectedWorktrees(_) => "Worktrees / Selected Hosts",
            Self::RemoteWorktrees(page) => &page.title,
            Self::Workspace(snapshot) => snapshot
                .repository_root
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("Project worktrees"),
            Self::WorkspaceRecord(page) => &page.workspace.record.id,
            Self::Inbox(page) => match page.side {
                atman_runtime::flow_store::inbox_view::InboxSide::Received => "Inbox / Received",
                atman_runtime::flow_store::inbox_view::InboxSide::Sent => "Inbox / Sent",
            },
            Self::RemoteInbox { page, .. } => match page.side {
                atman_proto::inbox::InboxHistoryDirection::Received => "Inbox / Received",
                atman_proto::inbox::InboxHistoryDirection::Sent => "Inbox / Sent",
            },
            Self::ProcessSources { .. } | Self::RemoteProcessSources { .. } => "Processes",
            Self::Watchers(directory) => &directory.title,
            Self::Sessions(_) => "Sessions",
            Self::SelectedSessions(_) => "Sessions / Selected Hosts",
            Self::SelectedActivity(_) => "Activity / Selected Hosts",
            Self::RemoteSessions { title, .. } => title,
            Self::Flows { title, .. }
            | Self::RemoteFlows { title, .. }
            | Self::LegacyFlows { title, .. }
            | Self::Relations { title, .. } => title,
        }
    }
    pub fn unit(&self) -> &str {
        match self {
            Self::Settings(_) => "entries",
            Self::IndexedHistory(_) => "items",
            Self::SessionProject(_) => "project",
            Self::FlowDetails(_) | Self::SessionRemoval(_) => "items",
            Self::ControlBatch(_) | Self::SelectedControlResults(_) => "results",
            Self::RemoteProject(_) => "folders",
            Self::RemoteWorkflowOutline(_) => "nodes",
            Self::ControlHistory(_) => "batches",
            Self::Management(_) | Self::RemoteManagement(_) => "details",
            Self::SelectedManagement(_) => "Hosts",
            Self::Overview(_) | Self::SelectedActivity(_) => "flows",
            Self::FlowWorkspace(_) => "details",
            Self::Workspaces(_) | Self::SelectedWorktrees(_) => "sources",
            Self::RemoteWorktrees(_) => "worktrees",
            Self::Workspace(_) => "worktrees",
            Self::WorkspaceRecord(_) => "details",
            Self::Inbox(_) | Self::RemoteInbox { .. } => "deliveries",
            Self::ProcessSources { .. } | Self::RemoteProcessSources { .. } => "processes",
            Self::Watchers(_) => "subscriptions",
            Self::Sessions(_) | Self::SelectedSessions(_) | Self::RemoteSessions { .. } => {
                "sessions"
            }
            Self::Flows { .. } | Self::RemoteFlows { .. } | Self::LegacyFlows { .. } => "flows",
            Self::Relations { .. } | Self::SelectedHostLinks(_) => "relations",
        }
    }
    pub fn first(&self) -> HubRequest {
        match self {
            Self::SelectedHostLinks(page) => page.first(),
            Self::Settings(page) => page.first(),
            Self::IndexedHistory(page) => HubRequest::IndexedHistory {
                source: page.source.clone(),
            },
            Self::SessionProject(page) => match &page.host {
                Some(host) => HubRequest::RemoteSessionProject {
                    host: host.clone(),
                    session: page.session(),
                },
                None => HubRequest::SessionProject {
                    session: page.session(),
                },
            },
            Self::FlowDetails(page) => match &page.selection.remote {
                Some(source) => HubRequest::RemoteFlowDetails {
                    source: source.clone(),
                    owner: page.selection.flow.clone(),
                },
                None => HubRequest::FlowDetails {
                    owner: page.selection.flow.clone(),
                },
            },
            Self::SessionRemoval(page) => page.continuation.as_ref().map_or_else(
                || HubRequest::SessionRemoval {
                    session: page.request.target(),
                },
                |owner| HubRequest::ContinuationRemoval {
                    owner: owner.clone(),
                },
            ),
            Self::ControlBatch(page) => HubRequest::ControlBatch {
                request_id: page.record.id,
            },
            Self::SelectedControlResults(page) => {
                HubRequest::SelectedControlResults(Box::new(page.request.clone()))
            }
            Self::ControlHistory(_) => HubRequest::ControlHistory { before: None },
            Self::RemoteProject(page) => page.first(),
            Self::RemoteWorkflowOutline(page) => page.first(),
            Self::Management(page) => HubRequest::Management { grant: page.grant },
            Self::SelectedManagement(page) => page.first(),
            Self::RemoteManagement(page) => page.first(),
            Self::Overview(directory) => directory.request(None),
            Self::FlowWorkspace(page) => page.request(),
            Self::Workspaces(_) => HubRequest::Workspaces { after: None },
            Self::SelectedWorktrees(directory) => directory.first(),
            Self::RemoteWorktrees(page) => page.first(),
            Self::Workspace(snapshot) => HubRequest::Workspace {
                location: super::workspaces::location(snapshot),
            },
            Self::WorkspaceRecord(page) => HubRequest::WorkspaceRecord {
                location: page.location.clone(),
                id: page.workspace.record.id.clone(),
            },
            Self::Inbox(page) => HubRequest::Inbox {
                owner: page.owner.clone(),
                side: page.side,
                before: None,
            },
            Self::RemoteInbox { host, page } => HubRequest::RemoteInbox {
                host: host.clone(),
                flow: page.flow.clone(),
                side: page.side,
                before: None,
            },
            Self::ProcessSources { owner, .. } => HubRequest::ProcessSources {
                owner: owner.clone(),
            },
            Self::RemoteProcessSources { owner, .. } => HubRequest::RemoteProcessSources {
                owner: owner.clone(),
            },
            Self::Watchers(directory) => directory.first(),
            Self::Sessions(_) => HubRequest::Sessions { before: None },
            Self::SelectedSessions(directory) => directory.first(),
            Self::SelectedActivity(directory) => directory.first(),
            Self::RemoteSessions { host, .. } => HubRequest::RemoteSessions {
                host: host.clone(),
                before: None,
            },
            Self::Flows { session, .. } => HubRequest::Flows {
                session: *session,
                before: None,
            },
            Self::RemoteFlows { host, session, .. } => HubRequest::RemoteFlows {
                host: host.clone(),
                session: *session,
                before: None,
            },
            Self::LegacyFlows { session, .. } => HubRequest::LegacyFlows {
                session: *session,
                after: None,
            },
            Self::Relations { range, focus, .. } => self
                .relation_request(range.first(), focus.clone())
                .expect("relations page"),
        }
    }
    pub fn next(&self) -> Option<HubRequest> {
        match self {
            Self::SelectedHostLinks(page) => page.next(),
            Self::Settings(page) => page.next(),
            Self::IndexedHistory(_) => None,
            Self::SessionProject(_) => None,
            Self::FlowDetails(_) | Self::SessionRemoval(_) => None,
            Self::ControlBatch(_) | Self::SelectedControlResults(_) => None,
            Self::RemoteProject(page) => page.next(),
            Self::RemoteWorkflowOutline(page) => page.next(),
            Self::ControlHistory(page) => page.next.map(|before| HubRequest::ControlHistory {
                before: Some(before),
            }),
            Self::Management(_) | Self::SelectedManagement(_) | Self::RemoteManagement(_) => None,
            Self::Overview(directory) => directory.next(),
            Self::FlowWorkspace(_) => None,
            Self::Workspaces(directory) => directory
                .next
                .clone()
                .map(|after| HubRequest::Workspaces { after: Some(after) }),
            Self::RemoteWorktrees(page) => page.next(),
            Self::SelectedWorktrees(directory) => directory.next(),
            Self::SelectedSessions(directory) => directory.next(),
            Self::SelectedActivity(directory) => directory.next(),
            Self::RemoteSessions {
                host, directory, ..
            } => match directory.next.as_ref()? {
                SessionTarget::Remote {
                    host: expected,
                    session,
                } if expected == host => Some(HubRequest::RemoteSessions {
                    host: host.clone(),
                    before: Some(atman_proto::SessionId(*session)),
                }),
                _ => None,
            },
            Self::Workspace(_) | Self::WorkspaceRecord(_) => None,
            Self::Inbox(page) => page.next.clone().map(|before| HubRequest::Inbox {
                owner: page.owner.clone(),
                side: page.side,
                before: Some(before),
            }),
            Self::RemoteInbox { host, page } => {
                page.next.clone().map(|before| HubRequest::RemoteInbox {
                    host: host.clone(),
                    flow: page.flow.clone(),
                    side: page.side,
                    before: Some(before),
                })
            }
            Self::Watchers(directory) => directory.next(),
            Self::ProcessSources { .. } | Self::RemoteProcessSources { .. } => None,
            Self::Sessions(page) => page.next.clone().map(|before| HubRequest::Sessions {
                before: Some(before),
            }),
            Self::Flows { session, page, .. } => {
                page.next.clone().map(|before| HubRequest::Flows {
                    session: *session,
                    before: Some(before),
                })
            }
            Self::RemoteFlows {
                host,
                session,
                page,
                ..
            } => page.next.map(|before| HubRequest::RemoteFlows {
                host: host.clone(),
                session: *session,
                before: Some(before),
            }),
            Self::LegacyFlows { session, next, .. } => {
                next.clone().map(|after| HubRequest::LegacyFlows {
                    session: *session,
                    after: Some(after),
                })
            }
            Self::Relations {
                progress, focus, ..
            } => progress
                .as_ref()
                .and_then(|page| page.next)
                .and_then(|before| {
                    self.relation_request(
                        RelationRange::Catalog {
                            before: Some(before),
                        },
                        focus.clone(),
                    )
                }),
        }
    }
    pub fn total(&self) -> usize {
        match self {
            Self::SelectedHostLinks(page) => page.total(),
            Self::Settings(page) => page.total(),
            Self::IndexedHistory(page) => indexed_rows(page).len(),
            Self::SessionProject(_) => 1,
            Self::FlowDetails(page) => page.rows().len(),
            Self::SessionRemoval(page) => page.rows().len(),
            Self::ControlBatch(page) => page.rows().len(),
            Self::SelectedControlResults(page) => page.rows().len(),
            Self::RemoteProject(page) => page.total(),
            Self::RemoteWorkflowOutline(page) => page.total,
            Self::ControlHistory(page) => page.total,
            Self::Management(page) => page.total(),
            Self::SelectedManagement(page) => page.total(),
            Self::RemoteManagement(page) => page.rows().len(),
            Self::Overview(directory) => directory.page.entries.len(),
            Self::FlowWorkspace(page) => page.rows().len(),
            Self::Workspaces(directory) => directory.rows().len(),
            Self::SelectedWorktrees(directory) => directory.total(),
            Self::RemoteWorktrees(page) => page.total(),
            Self::Workspace(snapshot) => snapshot.workspaces.len(),
            Self::WorkspaceRecord(page) => page.rows().len(),
            Self::Inbox(page) => page.total,
            Self::RemoteInbox { page, .. } => page.total,
            Self::ProcessSources { sources, .. } => sources.len(),
            Self::RemoteProcessSources { sources, .. } => sources.len(),
            Self::Watchers(directory) => directory.total(),
            Self::Sessions(page) => page.total,
            Self::SelectedSessions(directory) => directory.total(),
            Self::SelectedActivity(directory) => directory.total(),
            Self::RemoteSessions { directory, .. } => directory.total,
            Self::Flows { page, .. } => page.total,
            Self::RemoteFlows { page, .. } => page.total,
            Self::LegacyFlows { total, .. } => *total,
            Self::Relations {
                relations,
                access_grants,
                ..
            } => relations.len() + access_grants.len(),
        }
    }
    pub(super) fn rows(
        &self,
        focused: Option<&crate::control::ViewAddress>,
        endpoint: Endpoint,
    ) -> Vec<Row> {
        match self {
            Self::Settings(page) => page.rows(),
            Self::SelectedHostLinks(page) => page.rows(endpoint),
            Self::IndexedHistory(page) => indexed_rows(page),
            Self::SessionProject(_) => vec![],
            Self::FlowDetails(page) => page.rows(),
            Self::SessionRemoval(page) => page.rows(),
            Self::ControlBatch(page) => page.rows(),
            Self::SelectedControlResults(page) => page.rows(),
            Self::RemoteProject(page) => page.rows(),
            Self::RemoteWorkflowOutline(page) => page.rows(),
            Self::ControlHistory(page) => super::controls::history_rows(page),
            Self::Management(page) => page.rows(),
            Self::SelectedManagement(page) => page.rows(),
            Self::RemoteManagement(page) => page.rows(),
            Self::Overview(directory) => directory.rows(),
            Self::FlowWorkspace(page) => page.rows(),
            Self::Workspaces(directory) => directory.rows(),
            Self::SelectedWorktrees(directory) => directory.rows(),
            Self::RemoteWorktrees(page) => page.rows(),
            Self::RemoteFlows {
                host,
                session,
                page,
                ..
            } => page
                .instances
                .iter()
                .map(|row| {
                    let address = crate::control::ViewAddress::Remote {
                        host: host.clone(),
                        flow: atman_runtime::flow_store::FlowRef {
                            session_id: row.flow.session_id.0.into(),
                            instance_id: atman_rt::FlowInstanceId(row.flow.instance_id.into()),
                        },
                    };
                    let default = if page.default_flow == Some(row.flow.instance_id) {
                        " · default"
                    } else {
                        ""
                    };
                    let focus = if focused == Some(&address) {
                        " · focused"
                    } else {
                        ""
                    };
                    let status = match (row.archived, row.map.as_ref(), row.loaded) {
                        (true, _, _) => "Archived",
                        (_, Some(node), _) if node.paused => "Paused",
                        (_, Some(node), _) => remote_execution_label(&node.phase),
                        (_, None, true) => "Open",
                        _ => "Detached",
                    };
                    Row {
                        key: RowKey::Flow(address.clone()),
                        title: format!(
                            "{}{default}{focus}",
                            row.entry.as_deref().unwrap_or("Flow")
                        ),
                        detail: row
                            .unavailable
                            .clone()
                            .unwrap_or_else(|| format!("{} · {status}", row.flow.instance_id)),
                        action: if row.unavailable.is_some() || row.historical {
                            Action::None
                        } else {
                            Action::Focus(address)
                        },
                    }
                })
                .chain(page.default_flow.map(|_| Row {
                    key: RowKey::FlowField("new"),
                    title: "New flow".into(),
                    detail: format!("Create a fresh conversation on {}", host.alias),
                    action: Action::CreateRemoteFlow {
                        host: host.clone(),
                        session: *session,
                        expected: page.catalog.clone(),
                    },
                }))
                .collect(),
            Self::Workspace(snapshot) => super::workspaces::resource_rows(snapshot),
            Self::WorkspaceRecord(page) => page.rows(),
            Self::Inbox(page) => super::inbox::rows(page),
            Self::RemoteInbox { host, page } => super::inbox::remote_rows(host, page),
            Self::ProcessSources { sources, .. } => sources
                .iter()
                .map(|source| Row {
                    key: RowKey::Process(source.source.clone()),
                    title: source.label.clone(),
                    detail: format!("{} · {:?}", source.source.handle(), source.status),
                    action: Action::None,
                })
                .collect(),
            Self::RemoteProcessSources { owner, sources } => sources
                .iter()
                .map(|choice| Row {
                    key: RowKey::RemoteWatchProcess {
                        owner: owner.clone(),
                        source: super::watch::process_source(choice.source.clone()),
                    },
                    title: choice.label.clone(),
                    detail: format!("{} · {}", owner.host.alias, choice.source.handle),
                    action: Action::None,
                })
                .collect(),
            Self::Watchers(directory) => directory.rows(),
            Self::LegacyFlows { session, flows, .. } => flows
                .iter()
                .map(|owner| {
                    let address = crate::control::ViewAddress::Legacy {
                        session: *session,
                        owner: owner.clone(),
                    };
                    Row {
                        key: RowKey::Flow(address.clone()),
                        title: format!(
                            "{}{}",
                            address.label(),
                            if focused == Some(&address) {
                                " · focused"
                            } else {
                                ""
                            }
                        ),
                        detail: "Original history · read-only snapshot".into(),
                        action: Action::Focus(address),
                    }
                })
                .collect(),
            Self::Sessions(page) => page
                .sessions
                .iter()
                .map(session_row)
                .chain(std::iter::once(Row {
                    key: RowKey::Overview,
                    title: "All flows".into(),
                    detail: "Across sessions · Ctrl+B".into(),
                    action: Action::Load(HubRequest::Overview { after: None }),
                }))
                .chain(std::iter::once(Row {
                    key: RowKey::ManagementField("Directory"),
                    title: "Management".into(),
                    detail: "Session binding and explicit flow permissions".into(),
                    action: Action::Load(HubRequest::Management { grant: None }),
                }))
                .collect(),
            Self::SelectedSessions(directory) => directory.rows(),
            Self::SelectedActivity(directory) => directory.rows(focused),
            Self::RemoteSessions {
                host, directory, ..
            } => directory
                .sessions
                .iter()
                .map(session_row)
                .chain(std::iter::once(Row {
                    key: RowKey::ManagementField("Management"),
                    title: "Management".into(),
                    detail: format!("Grants and bindings on @{}", host.alias),
                    action: Action::Load(HubRequest::RemoteManagement {
                        host: host.clone(),
                        grant: None,
                    }),
                }))
                .collect(),
            Self::Flows {
                default_flow, page, ..
            } => page
                .instances
                .iter()
                .map(|row| {
                    let marker =
                        if Some(&row.address) == focused.and_then(|address| address.instance()) {
                            " · focused"
                        } else if default_flow.as_ref() == Some(&row.address.instance_id) {
                            " · default"
                        } else {
                            ""
                        };
                    let status = row.state.as_ref().map_or("Unavailable", |state| {
                        if row.loaded {
                            execution_label(state.state())
                        } else {
                            "Detached"
                        }
                    });
                    let paused = row
                        .state
                        .as_ref()
                        .is_some_and(|state| !state.pauses().is_empty());
                    Row {
                        key: RowKey::Flow(row.address.clone().into()),
                        title: format!(
                            "{}{marker}{}",
                            row.entry.as_deref().unwrap_or("Unavailable flow"),
                            if row.archived { " · Archived" } else { "" },
                        ),
                        detail: row.unavailable.clone().unwrap_or_else(|| {
                            format!(
                                "{} · {status}{}\n{}",
                                row.address.instance_id,
                                if paused { " · execution paused" } else { "" },
                                activity_label(row.activity.as_ref()),
                            )
                        }),
                        action: Action::Focus(row.address.clone().into()),
                    }
                })
                .collect(),
            Self::Relations {
                session,
                relations,
                access_grants,
                focus,
                range,
                progress,
                remote,
                ..
            } => access_grants
                .iter()
                .map(|grant| {
                    let badge = if grant.cross_project {
                        "[Cross Project]"
                    } else {
                        "[Same Project]"
                    };
                    let target = match &grant.target {
                        atman_proto::access::SessionAccessTarget::AllSessions => {
                            "All sessions on host".to_string()
                        }
                        atman_proto::access::SessionAccessTarget::RemoteHost { host } => {
                            format!("Remote host {host}")
                        }
                        atman_proto::access::SessionAccessTarget::Session { session_id } => grant
                            .target_session_title
                            .as_deref()
                            .map(|title| format!("{title} ({session_id})"))
                            .unwrap_or_else(|| session_id.to_string()),
                        atman_proto::access::SessionAccessTarget::Flow { flow } => grant
                            .target_session_title
                            .as_deref()
                            .map(|title| format!("{title} ({})", flow.session_id.0))
                            .unwrap_or_else(|| {
                                format!("{}/{}", flow.session_id.0, flow.instance_id)
                            }),
                    };
                    let actions = grant
                        .actions
                        .iter()
                        .map(|action| format!("{action:?}"))
                        .collect::<Vec<_>>()
                        .join(", ");
                    let mut detail_parts = vec![actions];
                    if let Some(root) = grant.target_project_root.as_deref() {
                        detail_parts.push(root.to_string());
                    }
                    detail_parts.push("[Enter] Revoke grant".to_string());
                    let action = match remote {
                        Some(source) => Action::RevokeRemoteSessionAccess {
                            source: source.clone(),
                            grant_id: grant.grant_id,
                            focus: focus.clone(),
                            range: range.clone(),
                        },
                        None => Action::RevokeSessionAccess {
                            session: *session,
                            grant_id: grant.grant_id,
                            focus: focus.clone(),
                            range: range.clone(),
                        },
                    };
                    Row {
                        key: RowKey::AccessGrant(grant.grant_id),
                        title: format!("{badge} Grant → {target}"),
                        detail: detail_parts.join(" · "),
                        action,
                    }
                })
                .chain(
                    relations
                        .iter()
                        .filter(|relation| {
                            focus.as_ref().is_none_or(|flow| incident(relation, flow))
                        })
                        .map(|relation| {
                            relation_row(
                                relation,
                                focus.as_ref(),
                                endpoint,
                                remote.as_ref().map(|source| &source.host),
                            )
                        }),
                )
                .chain(progress.iter().flat_map(|progress| {
                    relation_errors(progress, remote.as_ref().map(|source| &source.host))
                }))
                .collect(),
        }
    }
}

pub(super) fn activity_label(
    activity: Option<&atman_runtime::flow_store::activity::RecordedActivity>,
) -> String {
    activity.map_or_else(
        || "Last activity: no timestamp".into(),
        |activity| {
            format!(
                "Last {}",
                activity
                    .at
                    .with_timezone(&chrono::Local)
                    .format("%Y-%m-%d %H:%M %:z")
            )
        },
    )
}

pub(super) fn short_flow(flow: &atman_runtime::flow_store::FlowRef) -> String {
    format!(
        "{}/{}",
        &flow.session_id.to_string()[28..],
        &flow.instance_id.to_string()[28..]
    )
}

pub(super) fn relation_row(
    relation: &FlowRelation,
    focus: Option<&atman_runtime::flow_store::FlowRef>,
    endpoint: Endpoint,
    host: Option<&crate::control::RemoteHost>,
) -> Row {
    let kind = match relation.kind {
        RelationKind::Created => "Created",
        RelationKind::Read => "Read",
        RelationKind::Watch => "Watch",
        RelationKind::Interject => "Interject",
    };
    let source = format!(
        "{}/{}",
        relation.source.session_id, relation.source.instance_id
    );
    let (target, action) = match &relation.target {
        AccessTarget::Flow(flow) => (
            format!("{}/{}", flow.session_id, flow.instance_id),
            Action::Focus(link_address(flow, host)),
        ),
        AccessTarget::Session(session) => (
            format!("session {session}"),
            Action::Load(link_session(*session, host)),
        ),
        AccessTarget::AllSessions => (
            "all sessions".into(),
            host.map_or(Action::Load(HubRequest::Sessions { before: None }), |_| {
                Action::None
            }),
        ),
        AccessTarget::RemoteHost(remote_alias) => (
            format!("remote host {remote_alias}"),
            Action::None,
        ),
    };
    let open_source = matches!(endpoint, Endpoint::Source)
        || matches!(endpoint, Endpoint::Neighbor)
            && focus.is_some_and(|flow| &relation.source != flow);
    let action = if open_source {
        Action::Focus(link_address(&relation.source, host))
    } else {
        action
    };
    let label = if open_source {
        short_flow(&relation.source)
    } else {
        match &relation.target {
            AccessTarget::Flow(flow) => short_flow(flow),
            AccessTarget::Session(session) => {
                format!("session {}", &session.to_string()[28..])
            }
            AccessTarget::AllSessions => "all sessions".into(),
            AccessTarget::RemoteHost(remote_alias) => format!("host {remote_alias}"),
        }
    };
    Row {
        key: RowKey::Relation {
            id: relation.id,
            host: host.cloned(),
            source: relation.source.clone(),
            target: relation.target.clone(),
            kind: relation.kind,
        },
        title: format!("{kind} {} {}", if open_source { "←" } else { "→" }, label),
        detail: format!(
            "{}{source} → {target} · {} · relation {}",
            host.map_or(String::new(), |source| format!("{} · ", source.alias)),
            if relation.active {
                "active"
            } else {
                "inactive"
            },
            relation.id
        ),
        action,
    }
}

pub(super) fn relation_errors<'a>(
    progress: &'a RelationProgress,
    host: Option<&'a crate::control::RemoteHost>,
) -> impl Iterator<Item = Row> + 'a {
    progress.errors.iter().map(move |(session, error)| Row {
        key: RowKey::Session(host.map_or(SessionTarget::Persistent(*session), |host| {
            SessionTarget::Remote {
                host: host.clone(),
                session: *session,
            }
        })),
        title: format!("Unavailable Session {}", &session.to_string()[28..]),
        detail: host.map_or_else(|| error.clone(), |host| format!("{} · {error}", host.alias)),
        action: Action::Load(link_session(*session, host)),
    })
}

fn link_address(
    flow: &atman_runtime::flow_store::FlowRef,
    remote: Option<&crate::control::RemoteHost>,
) -> crate::control::ViewAddress {
    match remote {
        Some(source) => crate::control::ViewAddress::Remote {
            host: source.clone(),
            flow: flow.clone(),
        },
        None => flow.clone().into(),
    }
}

fn link_session(session: Uuid, remote: Option<&crate::control::RemoteHost>) -> HubRequest {
    match remote {
        Some(source) => HubRequest::RemoteFlows {
            host: source.clone(),
            session,
            before: None,
        },
        None => HubRequest::Flows {
            session,
            before: None,
        },
    }
}

/// Broad grants stay broad; the directory does not synthesize per-flow edges.
pub(super) fn incident(relation: &FlowRelation, flow: &atman_runtime::flow_store::FlowRef) -> bool {
    &relation.source == flow
        || match &relation.target {
            AccessTarget::Flow(target) => target == flow,
            AccessTarget::Session(session) => *session == flow.session_id.0,
            AccessTarget::AllSessions => true,
            AccessTarget::RemoteHost(_) => false,
        }
}

#[cfg(test)]
mod tests {
    #[test]
    fn indexed_history_review_requires_explicit_action_and_tracks_keyboard_mouse() {
        use crate::control::{ControlTicket, ViewAddress, ViewBinding};
        use crate::flow_hub::FlowHub;
        use crate::keys::KeyAction;
        use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
        let source = atman_runtime::history_index::IndexedSource {
            index: "/history/index.db".into(),
            session: Uuid::now_v7(),
        };
        let ticket = ControlTicket {
            history_head: None,
            binding: ViewBinding {
                view_id: Uuid::now_v7(),
                revision: 1,
                flow: ViewAddress::Legacy {
                    session: Uuid::now_v7(),
                    owner: LegacyFlowKey::Default,
                },
            },
            request_id: Uuid::now_v7(),
        };
        let mut hub = FlowHub {
            pending: Some(ticket.clone()),
            ..Default::default()
        };
        hub.receive(
            Some(&ticket),
            Ok(Box::new(FlowHubPage::IndexedHistory(Box::new(
                atman_runtime::history_index::IndexReview {
                    source: source.clone(),
                    records: 42,
                    gaps: 1,
                    missing_images: 2,
                    missing_outputs: 1,
                    digest: "digest".into(),
                    preview: vec!["retained text".into()],
                },
            )))),
        );
        assert!(hub.visible());
        assert!(matches!(hub.key(KeyAction::Submit), Action::None));
        hub.key(KeyAction::Escape);
        for _ in 0..3 {
            hub.key(KeyAction::HistoryDown);
        }
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 45)).unwrap();
        terminal
            .draw(|frame| hub.render(frame, &ticket.binding.flow))
            .unwrap();
        assert!(matches!(hub.float(), Action::None));
        assert!(
            matches!(hub.key(KeyAction::Submit), Action::RecoverIndexedHistory(review) if review.source == source)
        );
        let (hit, _) = hub
            .hits
            .iter()
            .find(|(_, index)| matches!(hub.rows[*index].action, Action::RecoverIndexedHistory(_)))
            .unwrap();
        assert!(hit.height >= 3);
        assert!(
            matches!(hub.mouse(MouseEvent { kind: MouseEventKind::Down(MouseButton::Left), column: hit.x + 1, row: hit.y + 1, modifiers: KeyModifiers::NONE }), Action::RecoverIndexedHistory(review) if review.source == source)
        );
        hub.pending = Some(ticket);
        assert!(matches!(hub.key(KeyAction::Submit), Action::None));
    }
    use super::*;
    use atman_runtime::flow_store::FlowRef;

    #[test]
    fn session_navigation_uses_declared_default_independently_of_catalog_page() {
        let session = Uuid::now_v7();
        let default_flow = FlowInstanceId::now();
        let mut page = FlowHubPage::Flows {
            session,
            title: "Example".into(),
            default_flow: Some(default_flow.clone()),
            page: InstancePage {
                default_flow: None,
                instances: vec![],
                next: None,
                total: 0,
                catalog: atman_runtime::event_log::journal::CommitReceipt {
                    journal_id: Uuid::now_v7(),
                    sequence: 1,
                    digest: "test".into(),
                },
            },
            relations: Ok(vec![]),
        };
        let address = FlowRef {
            session_id: session.into(),
            instance_id: default_flow,
        };
        assert_eq!(page.session_destination(), Some(Ok(address.into())));
        if let FlowHubPage::Flows { default_flow, .. } = &mut page {
            *default_flow = None;
        }
        assert!(matches!(page.session_destination(), Some(Err(_))));
        let mut page = FlowHubPage::LegacyFlows {
            session,
            title: "History".into(),
            flows: vec![LegacyFlowKey::Unassigned],
            next: None,
            total: 1,
        };
        assert!(matches!(page.session_destination(), Some(Err(_))));
        if let FlowHubPage::LegacyFlows { flows, .. } = &mut page {
            flows.push(LegacyFlowKey::Default);
        }
        assert_eq!(
            page.session_destination(),
            Some(Ok(crate::control::ViewAddress::Legacy {
                session,
                owner: LegacyFlowKey::Default
            }))
        );
    }

    #[test]
    fn relation_endpoints_keep_identity_direction_and_broad_targets() {
        let observer = FlowRef {
            session_id: Uuid::now_v7().into(),
            instance_id: FlowInstanceId::now(),
        };
        let observed = FlowRef {
            session_id: Uuid::now_v7().into(),
            instance_id: FlowInstanceId::now(),
        };
        let relations = vec![
            FlowRelation {
                source: observer.clone(),
                target: AccessTarget::Flow(observed.clone()),
                kind: RelationKind::Watch,
                id: Uuid::now_v7(),
                active: false,
            },
            FlowRelation {
                source: observer.clone(),
                target: AccessTarget::AllSessions,
                kind: RelationKind::Read,
                id: Uuid::now_v7(),
                active: true,
            },
            FlowRelation {
                source: observer.clone(),
                target: AccessTarget::Session(observed.session_id.0),
                kind: RelationKind::Interject,
                id: Uuid::now_v7(),
                active: true,
            },
        ];
        let page = FlowHubPage::Relations {
            remote: None,
            session: observer.session_id.0,
            title: "Scope".into(),
            focus: Some(observed.clone()),
            range: RelationRange::Session,
            progress: None,
            relations,
            access_grants: Vec::new(),
        };
        let neighbors = page.rows(None, Endpoint::Neighbor);
        assert_eq!(neighbors.len(), 3);
        assert!(neighbors.iter().all(|row| matches!(&row.action, Action::Focus(address) if address.instance() == Some(&observer))));
        assert!(neighbors.iter().all(|row| row.title.contains('←')));
        assert!(neighbors[0].detail.contains("inactive"));
        let sources = page.rows(None, Endpoint::Source);
        let targets = page.rows(None, Endpoint::Target);
        assert!(
            neighbors
                .iter()
                .zip(&targets)
                .zip(&sources)
                .all(|((left, right), source)| left.key == right.key && left.key == source.key)
        );
        assert!(
            matches!(&targets[0].action, Action::Focus(address) if address.instance() == Some(&observed))
        );
        assert!(matches!(
            &targets[1].action,
            Action::Load(HubRequest::Sessions { before: None })
        ));
        assert!(
            matches!(&targets[2].action, Action::Load(HubRequest::Flows { session, before: None }) if *session == observed.session_id.0)
        );
    }
}
