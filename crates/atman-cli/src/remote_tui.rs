//! Observe and control an existing owner with the ordinary terminal interface.

use std::{
    collections::{BTreeSet, HashMap},
    sync::{Arc, OnceLock},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use atman_client::{EventSubscription, HttpClient};
use atman_proto::{
    InlineImage, SessionId,
    conversation::{
        ConversationBefore, ConversationCapacityKind, ConversationPage, ReadConversationRequest,
        ReadConversationResponse,
    },
    flows::{
        BootstrapSessionRequest, ControlFlowRequest, CreateSessionRequest, FlowAddress,
        FlowControl, FlowCursor, FlowRequest, InputStatusRequest, ListFlowsRequest,
        ReadFlowEventsRequest, SessionRequest, SubmitFlowRequest, SubmittedUserContent,
    },
    hosts::HostDescription,
    interactions::FlowInteractionReply,
    projects::{
        ProjectDirectoryPage, ProjectDirectoryRows, ProjectDirectoryTarget, ProjectListCursor,
        ProjectSessionKind, ReadProjectDirectoryRequest, ReadProjectDirectoryResponse,
    },
    responses::{ListSessionsRequest, SessionView},
};
use atman_rt::{InstanceActivity, InstanceState, TurnPhase};
use atman_runtime::{flow_store::inbox::DeliveryMode, message::ImageData};
use atman_tui::{
    RemoteConversation, RemoteLive, TuiCommand, TuiControl, TuiHandle, TuiSubmission,
    app::NoteLevel,
    control::{BoundControl, ControlReplies, RemoteHost, ViewAddress, ViewBinding},
    session_switcher::RemoteChoices,
};
use futures::StreamExt;
use tokio::sync::{mpsc, watch};
use uuid::Uuid;

use crate::host_catalog::HostCatalog;

pub(crate) mod activity;
mod approvals;
mod artifact;
pub(crate) mod controls;
mod drafts;
mod fork;
pub(crate) mod history;
mod interactions;
pub(crate) mod links;
pub(crate) mod management;
mod mcp;
mod model;
mod overview;
pub(crate) mod projects;
mod question;
pub(crate) mod sessions;
pub(crate) mod settings;
mod terminals;
pub(crate) mod watchers;
pub(crate) mod workflow;
pub(crate) mod worktrees;

pub(crate) type NativeControls = mpsc::UnboundedSender<BoundControl>;

static HOST_CATALOG_CHANGES: OnceLock<watch::Sender<u64>> = OnceLock::new();

fn host_catalog_sender() -> &'static watch::Sender<u64> {
    HOST_CATALOG_CHANGES.get_or_init(|| watch::channel(0).0)
}

pub(crate) fn notify_host_catalog_changed() {
    host_catalog_sender().send_modify(|revision| *revision = revision.wrapping_add(1));
}

fn subscribe_host_catalog_changes() -> watch::Receiver<u64> {
    host_catalog_sender().subscribe()
}

fn is_permanent_reconnect_error(error: &anyhow::Error) -> bool {
    for cause in error.chain() {
        if let Some(client_error) = cause.downcast_ref::<atman_client::ClientError>()
            && matches!(client_error.http_status(), Some(401 | 403))
        {
            return true;
        }
    }
    let text = format!("{error:#}");
    text.contains("Unknown Host ")
        || text.contains("now serves a different Profile")
        || text.contains("has an invalid operator credential")
        || text.contains("requires ")
        || text.contains("HTTP 401")
        || text.contains("HTTP 403")
        || text.contains("Host key verification failed")
        || text.contains("Permission denied (publickey")
        || text.contains("atman binary not found on remote host")
}

pub(crate) fn local_navigation(command: &TuiControl) -> bool {
    matches!(
        command,
        TuiControl::Projects(_)
            | TuiControl::SubmitControls(_)
            | TuiControl::RetryControls(_)
            | TuiControl::BrowseFlows(atman_tui::flow_hub::HubRequest::SelectedControlResults(_))
            | TuiControl::BrowseFlows(
                atman_tui::flow_hub::HubRequest::ControlBatch { .. }
                    | atman_tui::flow_hub::HubRequest::ControlHistory { .. }
            )
            | TuiControl::NewProjectSession { .. }
            | TuiControl::BrowseProjectFolders { .. }
            | TuiControl::BrowseRemoteProjectFolders { .. }
            | TuiControl::CancelProjectFolderRead { .. }
            | TuiControl::OpenProjectDirectory { .. }
            | TuiControl::OpenRemoteProjectDirectory { .. }
            | TuiControl::ListSessionChoices
            | TuiControl::SaveHostRegistration(_)
            | TuiControl::ReadHostRegistrations
            | TuiControl::SearchSelectedHistory { .. }
            | TuiControl::BrowseFlows(atman_tui::flow_hub::HubRequest::SelectedActivity(_))
            | TuiControl::BrowseFlows(atman_tui::flow_hub::HubRequest::SelectedSessions(_))
            | TuiControl::BrowseFlows(atman_tui::flow_hub::HubRequest::SelectedManagement { .. })
            | TuiControl::LoadSessionDetails { .. }
            | TuiControl::LoadIndexedSessions { .. }
            | TuiControl::OpenSession(_)
            | TuiControl::OpenLegacySession(_)
            | TuiControl::FocusFlow {
                flow: ViewAddress::Instance(_) | ViewAddress::Legacy { .. },
                ..
            }
            | TuiControl::ResolveHandoffConflict {
                flow: ViewAddress::Instance(_),
                ..
            }
    )
}

pub(super) fn navigate_local(native: &NativeControls, request: BoundControl) {
    if let Err(error) = native.send(request) {
        let _ = error.0.replies.send(TuiCommand::Toast {
            message: "Local workspace is unavailable".into(),
            level: NoteLevel::Error,
        });
    }
}

pub(crate) fn discover_projects(updates: mpsc::UnboundedSender<TuiCommand>) {
    tokio::spawn(async move {
        let catalog = match HostCatalog::load() {
            Ok(catalog) => catalog,
            Err(error) => {
                let _ = updates.send(TuiCommand::Toast {
                    message: format!("{error:#}"),
                    level: NoteLevel::Error,
                });
                return;
            }
        };
        let hidden = tokio::task::spawn_blocking(|| {
            atman_tui::states::PersistedUiState::load().hidden_project_hosts
        })
        .await
        .unwrap_or_default();
        if updates
            .send(TuiCommand::ConfiguredHosts(catalog.registrations()))
            .is_err()
        {
            return;
        }
        for (alias, error) in catalog.errors() {
            if updates
                .send(TuiCommand::HostDirectory {
                    alias: alias.clone(),
                    registration: None,
                    result: Err(error.clone()),
                })
                .is_err()
            {
                return;
            }
        }
        let catalog = &catalog;
        let visible_aliases: Vec<String> = catalog
            .aliases()
            .filter(|alias| !hidden.contains(*alias))
            .map(str::to_owned)
            .collect();
        let mut reads = futures::stream::iter(visible_aliases)
            .map(|alias| async move { project_result(catalog, alias).await })
            .buffer_unordered(4);
        loop {
            tokio::select! {
                _ = updates.closed() => return,
                result = reads.next() => {
                    let Some(result) = result else { return; };
                    if updates.send(result).is_err() { return; }
                }
            }
        }
    });
}

pub(crate) async fn retry_project(alias: String) -> TuiCommand {
    match HostCatalog::load() {
        Ok(catalog) if catalog.registration(&alias).is_none() => {
            TuiCommand::ConfiguredHosts(catalog.registrations())
        }
        Ok(catalog) => project_result(&catalog, alias).await,
        Err(error) => TuiCommand::HostDirectory {
            alias,
            registration: None,
            result: Err(format!("{error:#}")),
        },
    }
}

async fn project_result(catalog: &HostCatalog, alias: String) -> TuiCommand {
    let result = async {
        let (rpc, host, _) = connect(catalog, &alias, None).await?;
        let (groups, next, catalog_revision) = first_projects(&rpc).await?;
        Ok::<_, anyhow::Error>(atman_tui::project_hub::RemoteProjects {
            host,
            catalog_revision,
            groups,
            next,
        })
    }
    .await
    .map_err(|error| format!("{error:#}"));
    TuiCommand::HostDirectory {
        registration: catalog.registration(&alias),
        alias,
        result,
    }
}

async fn stream_catalog<T>(
    replies: &ControlReplies,
    pages: impl futures::Stream<Item = T>,
    page: impl Fn(Option<T>) -> atman_tui::flow_hub::FlowHubPage,
) {
    use atman_tui::flow_hub::CatalogBatch;
    tokio::pin!(pages);
    let send = |result| {
        replies.send(TuiCommand::FlowCatalogBatch(CatalogBatch::Page(Box::new(
            page(result),
        ))))
    };
    let mut sent = false;
    loop {
        let next = tokio::select! {
            _ = replies.closed() => return,
            next = pages.next() => next,
        };
        let Some(batch) = next else {
            break;
        };
        if send(Some(batch)).is_err() {
            return;
        }
        sent = true;
    }
    if !sent {
        let _ = send(None);
    }
}

pub(crate) async fn read_selected_catalog(
    request: atman_tui::flow_hub::HubRequest,
    native: Option<(
        &atman_runtime::flow_runtime::catalog::SessionCatalog,
        &std::path::Path,
    )>,
    replies: &ControlReplies,
) {
    use atman_tui::flow_hub::{CatalogBatch, HubRequest};
    let result = async {
        let local = native.map(|(catalog, _)| catalog);
        match request {
            HubRequest::SelectedActivity(request) => {
                activity::read_selected(
                    request,
                    local.context("Local activity directory is unavailable")?,
                    replies,
                )
                .await
            }
            HubRequest::SelectedSessions(request) => {
                let (catalog, root) = native.context("Local Session directory is unavailable")?;
                sessions::read_selected(request, catalog, root, replies).await
            }
            HubRequest::SelectedManagement { hidden } => {
                management::read_selected(hidden, native.is_some(), replies).await
            }
            HubRequest::SelectedHostLinks(request) => {
                links::read_selected(request, local, replies).await
            }
            HubRequest::SelectedWatchCatalog(request) => {
                watchers::read_selected(request, local, replies).await
            }
            HubRequest::SelectedWorktrees(request) => {
                worktrees::read_selected(
                    request,
                    native.map(|(catalog, root)| (catalog, root.to_owned())),
                    replies,
                )
                .await
            }
            _ => anyhow::bail!("Expected a selected Host directory"),
        }
    }
    .await
    .map_err(|error| format!("{error:#}"));
    let _ = replies.send(TuiCommand::FlowCatalogBatch(CatalogBatch::Finished(result)));
}

fn catalog_targets<Cursor: Clone>(
    catalog: &HostCatalog,
    hidden: &BTreeSet<String>,
    after: &[(atman_tui::flow_hub::CatalogHost, Cursor)],
) -> Vec<(String, Option<Uuid>, Option<Cursor>)> {
    use atman_tui::flow_hub::CatalogHost;
    if after.is_empty() {
        return catalog
            .aliases()
            .filter(|alias| !hidden.contains(*alias))
            .map(|alias| (alias.to_owned(), None, None))
            .collect();
    }
    after
        .iter()
        .filter_map(|(source, cursor)| match source {
            CatalogHost::Remote(host) if !hidden.contains(host.alias.as_ref()) => Some((
                host.alias.to_string(),
                Some(host.profile),
                Some(cursor.clone()),
            )),
            _ => None,
        })
        .collect()
}

async fn connect(
    catalog: &HostCatalog,
    alias: &str,
    expected_profile: Option<Uuid>,
) -> Result<(HttpClient, RemoteHost, HostDescription)> {
    let (client, description) = match catalog.connect(alias).await?.rpc.bind_host().await {
        Ok(bound) => bound,
        Err(error)
            if catalog.is_ssh(alias)
                && (matches!(error, atman_client::ClientError::Transport(_))
                    || error.http_status() == Some(401)) =>
        {
            // Cached SSH tunnel may still be alive after a remote daemon crash or token rotation;
            // rebuild it once so auto_start / auto-token can recover cleanly.
            catalog.invalidate_ssh(alias);
            catalog.connect(alias).await?.rpc.bind_host().await?
        }
        Err(error) => return Err(error.into()),
    };
    let profile = client.management_profile().await?;
    let id = profile.profile.profile_id;
    ensure!(
        expected_profile.is_none_or(|expected| id == expected),
        "Host {alias} now serves a different Profile"
    );
    if let Some(error) = profile.unavailable {
        anyhow::bail!("Host {alias}: {error}");
    }
    Ok((
        client,
        RemoteHost {
            alias: alias.into(),
            profile: id,
        },
        description,
    ))
}

pub(crate) fn attach<'a>(
    alias: &'a str,
    requested: Option<Uuid>,
    expected_profile: Option<Uuid>,
    requested_flow: Option<Uuid>,
    native: NativeControls,
) -> futures::future::BoxFuture<'a, Result<TuiHandle>> {
    attach_with_keep(
        alias,
        requested,
        expected_profile,
        requested_flow,
        native,
        None,
    )
}

fn attach_with_keep<'a>(
    alias: &'a str,
    requested: Option<Uuid>,
    expected_profile: Option<Uuid>,
    requested_flow: Option<Uuid>,
    native: NativeControls,
    keep: Option<question::KeepInstall>,
) -> futures::future::BoxFuture<'a, Result<TuiHandle>> {
    Box::pin(async move {
        let (client, host, description) =
            connect(&HostCatalog::load()?, alias, expected_profile).await?;
        let remembered = if requested.is_none() {
            let host = host.clone();
            tokio::task::spawn_blocking(move || {
                atman_tui::states::PersistedUiState::load()
                    .remote_locations
                    .get(host.alias.as_ref())
                    .copied()
                    .filter(|location| {
                        location.profile == host.profile
                            && !location.session.is_nil()
                            && !location.flow.is_nil()
                    })
            })
            .await?
        } else {
            None
        };
        let restored = if let Some(remembered) = remembered {
            client
                .open_session(SessionRequest {
                    session_id: SessionId(remembered.session),
                })
                .await
                .ok()
                .map(|session| (session, remembered.flow))
        } else {
            None
        };
        let (session, remembered_flow) = match restored {
            Some((session, flow)) => (session, Some(flow)),
            None => {
                let session_id = match requested {
                    Some(requested) => SessionId(requested),
                    None => recent_session(&client)
                        .await?
                        .or_else(|| description.sessions.first().cloned())
                        .with_context(|| format!("No Sessions are available on {alias}"))?,
                };
                (
                    client.open_session(SessionRequest { session_id }).await?,
                    None,
                )
            }
        };
        let instance_id = match requested_flow.or(remembered_flow).or(session.default_flow) {
            Some(instance_id) => instance_id,
            None => prepare_session(&client, session.clone()).await?,
        };
        let mut flow = FlowAddress {
            session_id: session.session_id,
            instance_id,
        };
        let (initial, cursor) = match capture(&client, &flow, 0).await {
            Err(_)
                if requested_flow.is_none()
                    && remembered_flow.is_some()
                    && session
                        .default_flow
                        .is_some_and(|fallback| fallback != instance_id) =>
            {
                flow.instance_id = session.default_flow.expect("observed default flow");
                capture(&client, &flow, 0).await?
            }
            captured => captured?,
        };
        let mut binding = ViewBinding {
            view_id: Uuid::now_v7(),
            revision: 1,
            flow: ViewAddress::Remote {
                host: host.clone(),
                flow: atman_runtime::flow_store::FlowRef {
                    session_id: flow.session_id.0.into(),
                    instance_id: atman_rt::FlowInstanceId(flow.instance_id.into()),
                },
            },
        };
        if let Some(retention) = &keep {
            ensure!(
                retention.binding.flow == binding.flow,
                "Retained Question address changed"
            );
            binding = retention.binding.clone();
        }
        let (projection, view) = watch::channel(Arc::new(initial));
        let (live_updates, live) = watch::channel(RemoteLive::default());
        let approval_view = live.clone();
        let (controls, incoming) = mpsc::unbounded_channel();
        let mut handle = TuiHandle::from_remote(
            view.clone(),
            live,
            binding.clone(),
            controls,
            session.title,
            session.project_root,
        )?;
        let (connections, clients) = watch::channel(client);
        let (refresh, mut refresh_requested) = mpsc::channel(1);
        let (inbox_page, mut inbox_requested) = watch::channel(0);
        let wake = Arc::new(tokio::sync::Notify::new());
        tokio::spawn(drafts::observe(
            clients.clone(),
            flow.clone(),
            view.clone(),
            live_updates.clone(),
            wake.clone(),
        ));
        tokio::spawn(workflow::observe(
            clients.clone(),
            view.clone(),
            live_updates.clone(),
            wake.clone(),
        ));
        tokio::spawn(approvals::observe(
            clients.clone(),
            view.clone(),
            live_updates.clone(),
            wake.clone(),
        ));
        tokio::spawn(terminals::observe(
            clients.clone(),
            view.clone(),
            live_updates.clone(),
            wake.clone(),
        ));
        let pending = interactions::Interactions::start(
            &mut handle,
            clients.clone(),
            view,
            live_updates,
            wake,
        );
        let observed_flow = flow.clone();
        tokio::spawn(async move {
            tokio::select! {
                _ = projection.closed() => {},
                _ = observe(host, &connections, &observed_flow, cursor, &projection, &mut refresh_requested, &mut inbox_requested) => {},
            }
        });
        tokio::spawn(control(RemoteControl {
            clients,
            flow,
            binding,
            pending,
            incoming,
            refresh,
            approval_view,
            inbox_page,
            native,
            keep,
        }));
        Ok(handle)
    })
}

async fn recent_session(client: &HttpClient) -> Result<Option<SessionId>> {
    Ok(first_projects(client)
        .await?
        .0
        .into_iter()
        .flat_map(|group| group.preview)
        .filter(|session| session.available && session.kind == ProjectSessionKind::Native)
        .max_by_key(|session| session.updated_at)
        .map(|session| session.id))
}

async fn first_projects(
    client: &HttpClient,
) -> Result<(
    Vec<atman_proto::projects::ProjectDirectoryGroup>,
    Option<ProjectListCursor>,
    String,
)> {
    let (page, _) = project_page(client, ProjectDirectoryTarget::Projects, None).await?;
    let ProjectDirectoryRows::Projects { projects } = page.rows else {
        anyhow::bail!("Host returned a different project directory");
    };
    Ok((projects, page.after, page.catalog_revision))
}

async fn project_page(
    client: &HttpClient,
    target: ProjectDirectoryTarget,
    after: Option<ProjectListCursor>,
) -> Result<(ProjectDirectoryPage, bool)> {
    let mut request = ReadProjectDirectoryRequest {
        target,
        sort: Default::default(),
        search: None,
        limit: Some(50),
        after,
        refresh: false,
    };
    let mut result = client.project_directory(request.clone()).await?;
    let restarted = request.after.is_some() && result == ReadProjectDirectoryResponse::Changed;
    if restarted {
        request.after = None;
        request.refresh = true;
        result = client.project_directory(request).await?;
    }
    match result {
        ReadProjectDirectoryResponse::Ready { page } => Ok((page, restarted)),
        ReadProjectDirectoryResponse::Changed => {
            anyhow::bail!("Host directory changed. Retry loading it.")
        }
        ReadProjectDirectoryResponse::UnknownProject => {
            anyhow::bail!("The project is no longer available. Refresh the Host.")
        }
    }
}

pub(crate) async fn read_project_directory(
    request: atman_tui::project_hub::RemoteDirectoryRequest,
) -> TuiCommand {
    let result = async {
        let (client, _, _) = connect(
            &HostCatalog::load()?,
            &request.host.alias,
            Some(request.host.profile),
        )
        .await?;
        let (page, restarted) =
            project_page(&client, request.target.clone(), request.after.clone()).await?;
        Ok::<_, anyhow::Error>(atman_tui::project_hub::RemoteDirectoryPage { page, restarted })
    }
    .await
    .map_err(|error| format!("{error:#}"));
    TuiCommand::RemoteDirectoryPage { request, result }
}

pub(crate) async fn edit_project(
    change: Box<atman_tui::project_hub::RemoteProjectChange>,
) -> TuiCommand {
    use atman_proto::projects::{
        EditProjectRequest, EditProjectResponse, ProjectDirectoryEdit, SetProjectPinnedRequest,
    };
    use atman_tui::project_hub::RemoteProjectEdit;
    let result = async {
        let (client, _, _) = connect(
            &HostCatalog::load()?,
            &change.host.alias,
            Some(change.host.profile),
        )
        .await?;
        let edit = match change.edit {
            RemoteProjectEdit::Pin(pinned) => {
                let receipt = client
                    .set_project_pinned(&SetProjectPinnedRequest {
                        fingerprint: change.fingerprint.clone(),
                        expected_revision: change.expected_revision.clone(),
                        pinned,
                    })
                    .await?;
                return Ok(EditProjectResponse {
                    revision: receipt.revision,
                    fingerprint: change.fingerprint.clone(),
                    project: Some(receipt.project),
                });
            }
            RemoteProjectEdit::Archive(archived) => ProjectDirectoryEdit::SetArchived { archived },
            RemoteProjectEdit::Delete => ProjectDirectoryEdit::Delete,
        };
        Ok::<_, anyhow::Error>(
            client
                .edit_project(&EditProjectRequest {
                    fingerprint: change.fingerprint.clone(),
                    expected_revision: change.expected_revision.clone(),
                    change: edit,
                })
                .await?,
        )
    }
    .await
    .map_err(|error| format!("{error:#}"));
    TuiCommand::RemoteProjectEdited { change, result }
}

pub(crate) async fn session_choices(
    current: ViewAddress,
    hidden: BTreeSet<String>,
    replies: &ControlReplies,
) {
    let catalog = match HostCatalog::load() {
        Ok(catalog) => catalog,
        Err(error) => {
            let _ = replies.send(TuiCommand::RemoteSessionChoices {
                batch: RemoteChoices::Finished(Err(format!("{error:#}"))),
            });
            return;
        }
    };
    let target = current.session_target();
    let aliases: BTreeSet<_> = catalog
        .aliases()
        .filter(|alias| !hidden.contains(*alias))
        .map(str::to_owned)
        .collect();
    let mut reads = futures::stream::iter(aliases.iter().cloned())
        .map(|alias| {
            let catalog = &catalog;
            let current = &target;
            async move {
                let result = async {
                    let (client, host, _) = connect(catalog, &alias, None).await?;
                    let rows = client
                        .list_sessions(ListSessionsRequest {
                            project_root: None,
                            search: None,
                            limit: Some(128),
                        })
                        .await?;
                    Ok::<_, anyhow::Error>(
                        rows.0
                            .into_iter()
                            .filter_map(|row| {
                                let summary = row.persistent?;
                                let session = row.id.0;
                                let target = atman_tui::project_hub::SessionTarget::Remote {
                                    host: host.clone(),
                                    session,
                                };
                                let expected = summary
                                    .catalog
                                    .filter(|catalog| {
                                        catalog.journal_id == session && catalog.sequence > 0
                                    })
                                    .map(|catalog| {
                                        atman_runtime::event_log::journal::CommitReceipt {
                                            journal_id: catalog.journal_id,
                                            sequence: catalog.sequence,
                                            digest: catalog.digest,
                                        }
                                    });
                                let updated_at = row
                                    .first_ts
                                    .map(|ts| ts.to_rfc3339())
                                    .or_else(|| {
                                        session.get_timestamp().and_then(|ts| {
                                            let (secs, nanos) = ts.to_unix();
                                            chrono::DateTime::from_timestamp(secs as i64, nanos)
                                                .map(|dt| dt.to_rfc3339())
                                        })
                                    })
                                    .unwrap_or_default();
                                Some(atman_tui::SessionPickerRow {
                                    id: format!("{alias}:{}:{session}", host.profile),
                                    is_current: current.as_ref() == Some(&target),
                                    name: (!row.title.is_empty()).then_some(row.title),
                                    project: row.project_root,
                                    message_count: row.event_count.unwrap_or(0),
                                    updated_at,
                                    goal: row.goal,
                                    selection: Some(
                                        atman_tui::session_switcher::SessionSelection {
                                            target,
                                            destination: None,
                                            expected,
                                            unavailable: summary.unavailable,
                                        },
                                    ),
                                })
                            })
                            .collect::<Vec<_>>(),
                    )
                }
                .await
                .map_err(|error| format!("{error:#}"));
                (alias, result)
            }
        })
        .buffer_unordered(4);
    loop {
        let next = tokio::select! {
            _ = replies.closed() => return,
            next = reads.next() => next,
        };
        let Some((alias, result)) = next else { break };
        if replies
            .send(TuiCommand::RemoteSessionChoices {
                batch: RemoteChoices::Host { alias, result },
            })
            .is_err()
        {
            return;
        }
    }
    drop(reads);
    let _ = replies.send(TuiCommand::RemoteSessionChoices {
        batch: RemoteChoices::Finished(Ok(aliases)),
    });
}

async fn capture(
    client: &HttpClient,
    flow: &FlowAddress,
    inbox_offset: usize,
) -> Result<(RemoteConversation, FlowCursor)> {
    let capture_conversation = async {
        tokio::try_join!(
            async { Ok(client.get_flow(FlowRequest { flow: flow.clone() }).await?) },
            conversation_page(client, flow, None, None),
        )
    };
    let (captured, context, overview, inbox) = tokio::join!(
        capture_conversation,
        overview::resources(client, flow),
        client.overview(FlowRequest { flow: flow.clone() }),
        client.inbox(atman_proto::inbox::ReadFlowInboxRequest {
            flow: flow.clone(),
            offset: inbox_offset
        }),
    );
    let (status, page) = captured?;
    // The execution read can lead the conversation read. Only the latter acknowledges rendered history.
    let cursor = page.source.cursor.clone();
    let active = match &status.execution.state {
        InstanceState::Open(InstanceActivity::Active(turn)) => Some(turn),
        InstanceState::Closing { active } => active.as_ref(),
        _ => None,
    };
    let turn_active = active.is_some();
    let waiting_for_reply =
        active.is_some_and(|turn| turn.phase == TurnPhase::Waiting(atman_rt::WaitReason::Reply));
    let completion = status.last_completion.as_ref().and_then(|terminal| {
        use atman_runtime::flow_store::position::FlowPosition;
        let FlowPosition::Durable(position) = &terminal.receipt else {
            return None;
        };
        let receipt = FlowCursor {
            journal_id: position.journal_id,
            sequence: position.sequence,
            digest: position.digest.clone(),
        };
        (receipt.journal_id == cursor.journal_id
            && (receipt.sequence < cursor.sequence || receipt == cursor))
            .then_some((receipt, terminal.completion.outcome))
    });
    let same_head = status.history_head.as_ref() == Some(&page.head);
    let goal = Arc::new(atman_tui::RemoteGoal {
        flow: flow.clone(),
        head: page.head.clone(),
        record: same_head.then_some(status.goal).flatten(),
        editable: same_head && matches!(status.execution.state, InstanceState::Open(_)),
    });
    let overview = overview
        .ok()
        .filter(|overview| overview.cursor == cursor || overview.cursor.sequence < cursor.sequence)
        .map(Arc::new);
    Ok((
        RemoteConversation {
            page,
            generation: client
                .host_generation()
                .context("Host generation is unavailable")?
                .into(),
            state: status.execution.state.clone(),
            pauses: status.execution.pause_count,
            turn_active,
            waiting_for_reply,
            completion,
            goal,
            overview,
            inbox: inbox.ok().map(Arc::new),
            inbox_offset,
            context,
            disconnected: None,
        },
        cursor,
    ))
}

async fn conversation_page(
    client: &HttpClient,
    flow: &FlowAddress,
    before: Option<ConversationBefore>,
    inherited: Option<atman_proto::conversation::ConversationInheritedLogCursor>,
) -> Result<ConversationPage> {
    let mut include_tool_input = client
        .has_feature(
            atman_proto::methods::Method::FlowConversation,
            atman_proto::capabilities::TOOL_INPUT,
        )
        .await
        .unwrap_or(false);
    let mut include_work_fields = true;
    let mut limit = if inherited.is_some() { 1 } else { 32 };
    loop {
        let request = ReadConversationRequest {
            flow: flow.clone(),
            before: before.clone(),
            limit,
            include_source_parts: true,
            include_work_diffs: include_work_fields && inherited.is_none(),
            include_work_logs: include_work_fields,
            inherited_logs_after: if include_work_fields {
                inherited.clone()
            } else {
                None
            },
            include_tool_input,
        };
        match client.conversation(request).await {
            Ok(ReadConversationResponse::Ready { page }) => return Ok(*page),
            Ok(ReadConversationResponse::Capacity {
                kind:
                    ConversationCapacityKind::PageSourceBytes | ConversationCapacityKind::SelectionWork,
                ..
            }) if limit > 1 => limit /= 2,
            Ok(ReadConversationResponse::Capacity {
                kind,
                required_at_least,
                allowed,
                ..
            }) => {
                anyhow::bail!(
                    "Conversation page exceeds Host capacity ({kind:?}, {required_at_least} needed, {allowed} available)"
                );
            }
            // Mixed-version peer hosts behind a newer daemon may reject optional fields
            // advertised by the daemon's own capabilities (e.g. include_tool_input or
            // include_work_diffs/logs). Downgrade gracefully before failing.
            Err(atman_client::ClientError::Rpc(atman_proto::client::RpcDecodeError::Remote(
                ref err,
            ))) if err.code == atman_proto::JsonRpcError::INVALID_PARAMS
                && err.message.contains("unknown field") =>
            {
                if include_tool_input {
                    include_tool_input = false;
                    continue;
                }
                if include_work_fields && inherited.is_none() {
                    include_work_fields = false;
                    continue;
                }
                return Err(anyhow::anyhow!("{err}"));
            }
            Err(error) => return Err(error.into()),
        }
    }
}

async fn observe(
    host: RemoteHost,
    connections: &watch::Sender<HttpClient>,
    flow: &FlowAddress,
    mut cursor: FlowCursor,
    projection: &watch::Sender<Arc<RemoteConversation>>,
    refresh: &mut mpsc::Receiver<()>,
    inbox: &mut watch::Receiver<usize>,
) {
    let mut client = connections.borrow().clone();
    let mut resumed = None;
    let mut offset = 0;
    let mut catalog_changes = subscribe_host_catalog_changes();
    let mut registration = HostCatalog::load()
        .ok()
        .and_then(|catalog| catalog.registration(&host.alias));
    loop {
        let stream = match resumed.take() {
            Some(stream) => Ok(stream),
            None => open_events(&client, flow, &cursor).await,
        };
        let (error, immediate_reconnect) = match stream {
            Ok(mut events) => loop {
                let updated = tokio::select! {
                    update = events.next() => Some(update),
                    Some(()) = refresh.recv() => None,
                    Ok(()) = inbox.changed() => {
                        offset = *inbox.borrow_and_update();
                        None
                    },
                    Ok(()) = catalog_changes.changed() => {
                        let next_registration = HostCatalog::load()
                            .ok()
                            .and_then(|catalog| catalog.registration(&host.alias));
                        if next_registration != registration {
                            registration = next_registration;
                            let reason = if registration.is_none() {
                                format!("Host {} was removed from hosts.toml", host.alias)
                            } else {
                                format!("Host {} configuration changed; reconnecting", host.alias)
                            };
                            break (reason, true);
                        }
                        continue;
                    }
                };
                let from_event = updated.is_some();
                match updated {
                    Some(Some(Ok(batch))) if batch.receipt.sequence <= cursor.sequence => continue,
                    Some(Some(Err(error))) => break (error.to_string(), false),
                    Some(None) => break ("Host ended the update stream".into(), false),
                    None | Some(Some(Ok(_))) => {}
                }
                match capture(&client, flow, offset).await {
                    Ok((view, observed))
                        if observed == cursor || observed.sequence > cursor.sequence =>
                    {
                        offset = view.inbox.as_ref().map_or(offset, |page| page.offset);
                        cursor = observed;
                        projection.send_replace(Arc::new(view));
                    }
                    Err(error) if from_event => break (error.to_string(), false),
                    _ => {}
                }
            },
            Err(error) => (error.to_string(), false),
        };
        projection.send_modify(|view| {
            let view = Arc::make_mut(view);
            view.disconnected = Some(if immediate_reconnect && registration.is_none() {
                error.clone()
            } else {
                format!("Reconnecting · {error}")
            });
            Arc::make_mut(&mut view.goal).editable = false;
        });
        let mut backoff = Duration::from_secs(2);
        let mut attempt_now = immediate_reconnect;
        let mut paused_on_permanent = immediate_reconnect && registration.is_none();
        loop {
            if paused_on_permanent {
                tokio::select! {
                    Some(()) = refresh.recv() => {
                        paused_on_permanent = false;
                        backoff = Duration::from_secs(2);
                    }
                    Ok(()) = catalog_changes.changed() => {
                        paused_on_permanent = false;
                        backoff = Duration::from_secs(2);
                    }
                    else => return,
                }
            } else if !attempt_now {
                tokio::select! {
                    _ = tokio::time::sleep(backoff) => {}
                    Some(()) = refresh.recv() => {
                        backoff = Duration::from_secs(2);
                    }
                    Ok(()) = catalog_changes.changed() => {
                        backoff = Duration::from_secs(2);
                    }
                }
            }
            attempt_now = false;
            registration = HostCatalog::load()
                .ok()
                .and_then(|catalog| catalog.registration(&host.alias));
            let result = async {
                let catalog = HostCatalog::load()?;
                catalog.invalidate_ssh(&host.alias);
                let (candidate, _, _) = connect(&catalog, &host.alias, Some(host.profile)).await?;
                candidate
                    .open_session(SessionRequest {
                        session_id: flow.session_id.clone(),
                    })
                    .await?;
                // A new generation must prove it can resume the original journal and digest before receiving commands.
                let events = open_events(&candidate, flow, &cursor).await?;
                let (view, observed) = capture(&candidate, flow, offset).await?;
                ensure!(
                    observed == cursor || observed.sequence > cursor.sequence,
                    "Host {} returned an earlier or conflicting conversation",
                    host.alias
                );
                ensure!(
                    observed.sequence >= cursor.sequence,
                    "Host conversation moved behind the last observed receipt"
                );
                Ok::<_, anyhow::Error>((candidate, events, view, observed))
            }
            .await;
            match result {
                Ok((candidate, events, view, observed)) => {
                    client = candidate;
                    connections.send_replace(client.clone());
                    resumed = Some(events);
                    cursor = observed;
                    offset = view.inbox.as_ref().map_or(offset, |page| page.offset);
                    projection.send_replace(Arc::new(view));
                    break;
                }
                Err(error) => {
                    let permanent = is_permanent_reconnect_error(&error);
                    let message = if permanent {
                        paused_on_permanent = true;
                        format!("{error:#} (retry paused — fix host config or refresh)")
                    } else {
                        backoff = (backoff * 2).min(Duration::from_secs(15));
                        format!("Reconnecting · {error:#}")
                    };
                    projection.send_modify(|view| {
                        Arc::make_mut(view).disconnected = Some(message);
                    });
                }
            }
        }
    }
}

async fn open_events(
    client: &HttpClient,
    flow: &FlowAddress,
    cursor: &FlowCursor,
) -> atman_client::Result<EventSubscription> {
    client
        .subscribe_events(ReadFlowEventsRequest {
            flow: flow.clone(),
            after: Some(cursor.clone()),
            limit: 32,
        })
        .await
}

struct RemoteControl {
    clients: watch::Receiver<HttpClient>,
    flow: FlowAddress,
    binding: ViewBinding,
    pending: interactions::Interactions,
    incoming: mpsc::UnboundedReceiver<BoundControl>,
    refresh: mpsc::Sender<()>,
    approval_view: watch::Receiver<RemoteLive>,
    inbox_page: watch::Sender<usize>,
    native: NativeControls,
    keep: Option<question::KeepInstall>,
}

async fn control(
    RemoteControl {
        clients,
        flow,
        binding,
        pending,
        mut incoming,
        refresh,
        approval_view,
        inbox_page,
        native,
        mut keep,
    }: RemoteControl,
) {
    let mut resize_channels: HashMap<String, watch::Sender<(u16, u16)>> = HashMap::new();
    let preview_tokens: PreviewTokenCache = Arc::new(tokio::sync::Mutex::new(HashMap::new()));
    while let Some(request) = incoming.recv().await {
        if request.ticket.binding != binding {
            continue;
        }
        if local_navigation(&request.command) {
            navigate_local(&native, request);
            continue;
        }
        match request.command {
            TuiControl::TermResize { handle, rows, cols } => {
                if let Some(tx) = resize_channels.get(&handle) {
                    let _ = tx.send((rows, cols));
                } else {
                    let (tx, mut rx) = watch::channel((rows, cols));
                    resize_channels.insert(handle.clone(), tx);
                    let clients = clients.clone();
                    let flow = flow.clone();
                    tokio::spawn(async move {
                        loop {
                            let (rows, cols) = *rx.borrow_and_update();
                            let client = clients.borrow().clone();
                            let _ = terminals::resize(&client, &flow, &handle, rows, cols).await;
                            if rx.changed().await.is_err() {
                                break;
                            }
                        }
                    });
                }
            }
            TuiControl::Question(atman_tui::quick_ask::Command::Installed {
                kind: atman_tui::quick_ask::HandoffKind::Keep,
                request_id,
            })
            | TuiControl::Question(atman_tui::quick_ask::Command::Retry(
                atman_tui::quick_ask::Retry::Handoff {
                    kind: atman_tui::quick_ask::HandoffKind::Keep,
                    request_id,
                },
            )) => {
                if keep
                    .as_ref()
                    .is_some_and(|retention| retention.request == request_id)
                {
                    let Some(replies) = request.replies.begin_publication() else {
                        continue;
                    };
                    let client = clients.borrow().clone();
                    let retention = keep.take().expect("checked above");
                    tokio::spawn(async move {
                        if let Err(error) = retention.confirm(&client).await {
                            retention.retry();
                            let _ = replies.send(TuiCommand::Toast {
                                message: format!(
                                    "Question is saved; Host confirmation can be retried. {error:#}"
                                ),
                                level: NoteLevel::Warn,
                            });
                        }
                    });
                }
            }
            TuiControl::Question(atman_tui::quick_ask::Command::Open(ask)) => {
                let ViewAddress::Remote { host, .. } = &binding.flow else {
                    continue;
                };
                let result = question::open(host, clients.clone(), &flow, ask, native.clone());
                let command = match result {
                    Ok(attachment) => TuiCommand::QuestionOpened {
                        request_id: request.ticket.request_id,
                        attachment: Box::new(attachment),
                    },
                    Err(error) => TuiCommand::QuestionOpenFailed {
                        request_id: request.ticket.request_id,
                        error: error.to_string(),
                    },
                };
                let _ = request.replies.send(command);
            }
            TuiControl::EditRemoteComposer(edit) if edit.flow == flow => {
                let Some(replies) = request.replies.begin_publication() else {
                    continue;
                };
                let (client, refresh) = (clients.borrow().clone(), refresh.clone());
                let target = flow.clone();
                tokio::spawn(async move {
                    let result = model::edit(&client, edit).await;
                    if result.is_ok()
                        && let Ok(snapshot) = client
                            .composer(atman_proto::composer::FlowComposerRequest {
                                flow: target,
                                model: None,
                                reasoning: None,
                                catalog_query: Some(String::new()),
                            })
                            .await
                    {
                        let _ =
                            replies.send(TuiCommand::RemoteComposerSnapshot(Arc::new(snapshot)));
                    }
                    let _ = refresh.try_send(());
                    let _ = replies.send(TuiCommand::InputPreferenceResult(
                        result.map_err(|error| error.to_string()),
                    ));
                });
            }
            TuiControl::SearchRemoteModels { query, cancel } => {
                let client = clients.borrow().clone();
                let flow = flow.clone();
                tokio::spawn(model::publish_search(request.replies, cancel, async move {
                    model::matches(&client, flow, query).await
                }));
            }
            TuiControl::ReadRemoteToolOutput(read) if read.target.source.flow() == &flow => {
                let client = clients.borrow().clone();
                tokio::spawn(artifact::read(client, read));
            }
            TuiControl::ReadEarlierConversation(before) if before.source.flow == flow => {
                let client = clients.borrow().clone();
                let flow = flow.clone();
                tokio::spawn(async move {
                    let result = conversation_page(&client, &flow, Some(before), None)
                        .await
                        .map_err(|error| error.to_string());
                    let _ = request
                        .replies
                        .send(TuiCommand::EarlierConversation(result));
                });
            }
            TuiControl::ReadInheritedLogs(cursor)
                if cursor.activation.journal_id == flow.instance_id =>
            {
                let client = clients.borrow().clone();
                let flow = flow.clone();
                tokio::spawn(async move {
                    let result = conversation_page(&client, &flow, None, Some(cursor))
                        .await
                        .map_err(|error| error.to_string());
                    let _ = request.replies.send(TuiCommand::InheritedLogs(result));
                });
            }
            TuiControl::CompleteRemotePaths { prefix, reply } => {
                let client = clients.borrow().clone();
                tokio::spawn(projects::complete_paths(
                    client,
                    flow.clone(),
                    prefix,
                    reply,
                ));
            }
            TuiControl::ReadRemoteKnowledge(read) if read.flow == flow => {
                let client = clients.borrow().clone();
                tokio::spawn(async move {
                    let result = client
                        .knowledge(&read)
                        .await
                        .map_err(|error| error.to_string());
                    let _ = request
                        .replies
                        .send(TuiCommand::RemoteKnowledgePage(result));
                });
            }
            TuiControl::EditRemoteKnowledge(edit) if edit.flow == flow => {
                let client = clients.borrow().clone();
                tokio::spawn(async move {
                    let Some(replies) = request.replies.begin_publication() else {
                        return;
                    };
                    let result = client
                        .edit_knowledge(&edit)
                        .await
                        .map(|_| ())
                        .map_err(|error| error.to_string());
                    let _ = replies.send(TuiCommand::RemoteKnowledgeEdited(result));
                });
            }
            TuiControl::OrganizeRemoteKnowledge(review) if review.flow == flow => {
                use atman_proto::knowledge::KnowledgeOrganizationAction;
                let client = clients.borrow().clone();
                tokio::spawn(async move {
                    let replies = if matches!(review.action, KnowledgeOrganizationAction::Inspect) {
                        request.replies
                    } else {
                        let Some(replies) = request.replies.begin_publication() else {
                            return;
                        };
                        replies
                    };
                    let result = client
                        .organize_knowledge(&review)
                        .await
                        .map_err(|error| error.to_string());
                    let _ = replies.send(TuiCommand::RemoteKnowledgeReview(result));
                });
            }
            TuiControl::RemoteMcp(command) => {
                let replies = request.replies;
                let (client, flow, refresh) =
                    (clients.borrow().clone(), flow.clone(), refresh.clone());
                tokio::spawn(async move {
                    let reloading =
                        matches!(command, atman_tui::mcp_manager::remote::Command::Reload);
                    let replies = if reloading {
                        let Some(replies) = replies.begin_publication() else {
                            return;
                        };
                        replies
                    } else {
                        replies
                    };
                    let result = mcp::run(&client, &flow, command)
                        .await
                        .map_err(|error| format!("{error:#}"));
                    if reloading && result.is_ok() {
                        let _ = refresh.try_send(());
                    }
                    let _ = replies.send(TuiCommand::RemoteMcpResult(result));
                });
            }
            TuiControl::SearchHistory {
                request: search,
                cancellation,
            } => {
                let (client, flow) = (clients.borrow().clone(), flow.clone());
                tokio::spawn(async move {
                    use atman_proto::history::{SearchHistoryRequest, SearchHistoryScope};
                    use atman_runtime::history_search::SearchScope;
                    let search = SearchHistoryRequest {
                        flow,
                        query: search.query,
                        scope: match search.scope {
                            SearchScope::Session => SearchHistoryScope::Session,
                            SearchScope::Project => SearchHistoryScope::Project,
                            SearchScope::Catalog => return,
                        },
                    };
                    let result = tokio::select! {
                        _ = cancellation.cancelled() => return,
                        result = client.search_history(&search) => result.map_err(|error| error.to_string()),
                    };
                    let _ = request
                        .replies
                        .send(TuiCommand::RemoteHistorySearchResults { result });
                });
            }
            TuiControl::ConversationHistory(command) => {
                use atman_tui::conversation_history::Command;
                let replies = if matches!(
                    command,
                    Command::ForkCreate(_) | Command::RemoteConfirm(_) | Command::Abort(_)
                ) {
                    let Some(replies) = request.replies.begin_publication() else {
                        continue;
                    };
                    replies
                } else {
                    request.replies
                };
                let (client, flow) = (clients.borrow().clone(), flow.clone());
                let catalog_refresh = replies.observation();
                let ViewAddress::Remote { host, .. } = &binding.flow else {
                    continue;
                };
                let alias = host.alias.to_string();
                tokio::spawn(async move {
                    let result = match command {
                        Command::ForkReview(_)
                        | Command::ForkCreate(_)
                        | Command::ForkStatus(_) => {
                            fork::dispatch(&client, &flow, command, &request.ticket).await
                        }
                        _ => history::dispatch(&client, &flow, command, &replies).await,
                    }
                    .map_err(|error| format!("{error:#}"));
                    let created = matches!(&result, Ok(atman_tui::conversation_history::Response::ForkStatus(
                        status
                    )) if matches!(status.progress, atman_proto::history::ForkProgress::Ready { .. }));
                    let _ = replies.send(TuiCommand::ConversationHistory {
                        result,
                        finished: true,
                    });
                    drop(replies);
                    if created {
                        let _ = catalog_refresh.send(retry_project(alias).await);
                    }
                });
            }
            TuiControl::EditRemoteGoal { request_id, edit } => {
                let Some(replies) = request.replies.begin_publication() else {
                    continue;
                };
                let client = clients.borrow().clone();
                let flow = flow.clone();
                let refresh = refresh.clone();
                tokio::spawn(async move {
                    let result = async {
                        ensure!(edit.flow == flow, "Goal belongs to another Flow");
                        if let Err(error) = client.edit_goal(&edit).await {
                            let status = client
                                .goal_panel(atman_proto::overview::FlowGoalPanelRequest {
                                    flow: edit.flow,
                                    request_id: Some(edit.request_id),
                                })
                                .await;
                            if !status
                                .is_ok_and(|view| view.committed_request == Some(edit.request_id))
                            {
                                return Err(error.into());
                            }
                        }
                        Ok::<_, anyhow::Error>(())
                    }
                    .await
                    .map_err(|error| format!("{error:#}"));
                    let _ = refresh.try_send(());
                    if let Some(request_id) = request_id {
                        let _ = replies.send(TuiCommand::GoalSaved { request_id, result });
                    } else if let Err(message) = result {
                        let _ = replies.send(TuiCommand::Toast {
                            message,
                            level: NoteLevel::Warn,
                        });
                    }
                });
            }
            TuiControl::ReadRemoteInbox { offset } => {
                inbox_page.send_replace(offset);
            }
            TuiControl::EditRemoteInbox(edit) => {
                let Some(replies) = request.replies.begin_publication() else {
                    continue;
                };
                let request_id = edit.request_id;
                let client = clients.borrow().clone();
                let flow = flow.clone();
                let refresh = refresh.clone();
                tokio::spawn(async move {
                    let result = if edit.flow == flow {
                        client
                            .edit_inbox(*edit)
                            .await
                            .map(|edited| {
                                atman_runtime::event_log::journal::CommitReceipt {
                                    journal_id: edited.receipt.journal_id,
                                    sequence: edited.receipt.sequence,
                                    digest: edited.receipt.digest,
                                }
                                .into()
                            })
                            .map_err(|error| error.to_string())
                    } else {
                        Err("Input belongs to another Flow".into())
                    };
                    let _ = refresh.try_send(());
                    let _ = replies.send(TuiCommand::InboxEdited { request_id, result });
                });
            }
            TuiControl::ResolvePermission(decision) => {
                let Some(replies) = request.replies.begin_publication() else {
                    continue;
                };
                let client = clients.borrow().clone();
                let queue = approval_view.borrow().approvals.clone();
                let flow = flow.clone();
                let ticket = request.ticket;
                let refresh = refresh.clone();
                tokio::spawn(async move {
                    let result = approvals::apply(&client, &flow, &ticket, &decision, queue).await;
                    let id = decision.id;
                    let _ = replies.send(match result {
                        Ok(decisions) => TuiCommand::RemoteApprovalApplied { id, decisions },
                        Err(error) => TuiCommand::PermissionDecisionResult {
                            id,
                            result: Err(format!("{error:#}")),
                        },
                    });
                    let _ = refresh.try_send(());
                });
            }
            TuiControl::CancelFlow | TuiControl::HardStop => {
                let Some(replies) = request.replies.begin_publication() else {
                    continue;
                };
                let client = clients.borrow().clone();
                let flow = flow.clone();
                let request_id = request.ticket.request_id;
                tokio::spawn(async move {
                    if let Err(error) = cancel(&client, &flow, request_id).await {
                        let _ = replies.send(TuiCommand::Toast {
                            message: format!("{error:#}"),
                            level: NoteLevel::Error,
                        });
                    }
                });
            }
            TuiControl::FormSubmit {
                request_id,
                form_id,
                submission,
            } => {
                let Some(replies) = request.replies.begin_publication() else {
                    continue;
                };
                let client = clients.borrow().clone();
                let flow = flow.clone();
                let pending = pending.clone();
                let ticket_id = request.ticket.request_id;
                tokio::spawn(async move {
                    let result = pending
                        .reply(
                            &client,
                            &flow,
                            ticket_id,
                            &form_id,
                            interactions::form_reply(submission),
                        )
                        .await;
                    let _ = replies.send(TuiCommand::FormSubmissionResult {
                        request_id,
                        form_id,
                        result: result.map_err(|error| format!("{error:#}")),
                    });
                });
            }
            TuiControl::CompactReviewAccept { ref review_id, .. }
            | TuiControl::CompactReviewReject { ref review_id } => {
                let Some(replies) = request.replies.begin_publication() else {
                    continue;
                };
                let review_id = review_id.clone();
                let reply = match request.command {
                    TuiControl::CompactReviewAccept {
                        edited: Some(summary),
                        ..
                    } => FlowInteractionReply::EditSummary { summary },
                    TuiControl::CompactReviewAccept { .. } => FlowInteractionReply::AcceptSummary,
                    _ => FlowInteractionReply::RejectSummary,
                };
                let client = clients.borrow().clone();
                let flow = flow.clone();
                let pending = pending.clone();
                let ticket_id = request.ticket.request_id;
                tokio::spawn(async move {
                    if let Err(error) = pending
                        .reply(&client, &flow, ticket_id, &review_id, reply)
                        .await
                    {
                        let _ = replies.send(TuiCommand::Toast {
                            message: format!("{error:#}"),
                            level: NoteLevel::Error,
                        });
                    }
                });
            }
            TuiControl::RetryHostDirectory(alias) => {
                tokio::spawn(async move {
                    let _ = request.replies.send(retry_project(alias).await);
                });
            }
            TuiControl::ReadRemoteDirectory(read) => {
                tokio::spawn(async move {
                    let _ = request.replies.send(read_project_directory(read).await);
                });
            }
            TuiControl::EditRemoteProject(change) => {
                let Some(replies) = request.replies.begin_publication() else {
                    continue;
                };
                tokio::spawn(async move {
                    let _ = replies.send(edit_project(change).await);
                });
            }
            TuiControl::ListRemoteSessionChoices { hidden } => {
                let current = binding.flow.clone();
                tokio::spawn(async move {
                    session_choices(current, hidden, &request.replies).await;
                });
            }
            TuiControl::OpenRemoteSession {
                host,
                session,
                placement,
            } => {
                navigate(
                    request.replies,
                    host,
                    session,
                    None,
                    placement,
                    native.clone(),
                );
            }
            TuiControl::RenameSessionChoice(_) | TuiControl::AutoNameSessionChoice(_) => {
                let Some(replies) = request.replies.begin_publication() else {
                    continue;
                };
                let (selection, naming) = match request.command {
                    TuiControl::RenameSessionChoice(change) => {
                        (change.selection, SessionNaming::Manual(change.title))
                    }
                    TuiControl::AutoNameSessionChoice(selection) => {
                        (*selection, SessionNaming::Auto)
                    }
                    _ => unreachable!(),
                };
                tokio::spawn(async move {
                    let result = name_session(selection, naming)
                        .await
                        .map_err(|error| format!("{error:#}"));
                    let _ = replies.send(TuiCommand::SessionChoiceRenamed { result });
                });
            }
            TuiControl::CreateRemoteSession {
                host,
                project_root,
                session,
            } => {
                let Some(replies) = request.replies.begin_publication() else {
                    continue;
                };
                let native = native.clone();
                tokio::spawn(async move {
                    let command = create_session(host, project_root, session, native)
                        .await
                        .unwrap_or_else(|error| TuiCommand::NewSessionFailed {
                            request: request.ticket.request_id,
                            error: format!("{error:#}"),
                        });
                    let _ = replies.send(command);
                });
            }
            TuiControl::OpenManagement | TuiControl::OpenRemoteManagement(_) => {
                let host = match request.command {
                    TuiControl::OpenRemoteManagement(host) => host,
                    _ => match &binding.flow {
                        ViewAddress::Remote { host, .. } => host.clone(),
                        _ => continue,
                    },
                };
                let Some(replies) = request.replies.begin_publication() else {
                    continue;
                };
                let native = native.clone();
                tokio::spawn(async move {
                    let command = open_management(host, native).await.unwrap_or_else(|error| {
                        TuiCommand::Toast {
                            message: format!("{error:#}"),
                            level: NoteLevel::Error,
                        }
                    });
                    let _ = replies.send(command);
                });
            }
            TuiControl::UpdateRemoteManagement(change) => {
                let Some(replies) = request.replies.begin_publication() else {
                    continue;
                };
                tokio::spawn(async move {
                    let result = management::update(*change)
                        .await
                        .map_err(|error| format!("{error:#}"));
                    let _ = replies.send(TuiCommand::FlowCatalog { result });
                });
            }
            TuiControl::NewSession => {
                let ViewAddress::Remote { host, .. } = &binding.flow else {
                    continue;
                };
                let Some(replies) = request.replies.begin_publication() else {
                    continue;
                };
                let (client, host, source) = (
                    clients.borrow().clone(),
                    host.clone(),
                    flow.session_id.clone(),
                );
                let native = native.clone();
                tokio::spawn(async move {
                    let result = async {
                        let origin = client
                            .open_session(SessionRequest { session_id: source })
                            .await?;
                        create_session(host, origin.project_root, request.ticket.request_id, native)
                            .await
                    }
                    .await;
                    let _ = replies.send(result.unwrap_or_else(|error| TuiCommand::Toast {
                        message: format!("{error:#}"),
                        level: NoteLevel::Error,
                    }));
                });
            }
            TuiControl::FocusFlow {
                flow: ViewAddress::Remote { host, flow },
                placement,
                reuse,
            } if reuse.is_none() => {
                navigate(
                    request.replies,
                    host,
                    flow.session_id.0,
                    Some(flow.instance_id.0.0),
                    placement,
                    native.clone(),
                );
            }
            TuiControl::FocusFlow {
                flow: target,
                placement,
                reuse: Some(reuse),
            } if reuse.flow == target => {
                let _ = request.replies.send(TuiCommand::FocusFlow {
                    flow: target,
                    placement,
                    attachment: None,
                });
            }
            TuiControl::Submit(submission) => {
                let Some(replies) = request.replies.begin_publication() else {
                    continue;
                };
                let client = clients.borrow().clone();
                let flow = flow.clone();
                let ticket = request.ticket;
                tokio::spawn(async move {
                    let result = submit(&client, &flow, &ticket, submission).await;
                    let _ = replies.send(TuiCommand::SubmissionResult {
                        result: result.map_err(|error| format!("{error:#}")),
                    });
                });
            }
            TuiControl::PreviewInteract(interaction) => {
                let Some(replies) = request.replies.begin_publication() else {
                    continue;
                };
                let client = clients.borrow().clone();
                let flow = flow.clone();
                let ticket = request.ticket;
                let preview_tokens = preview_tokens.clone();
                let refresh = refresh.clone();
                tokio::spawn(async move {
                    let result =
                        preview_interact(&client, &flow, &ticket, *interaction, &preview_tokens)
                            .await;
                    if result.is_ok() {
                        let _ = refresh.try_send(());
                    }
                    let _ = replies.send(TuiCommand::SubmissionResult {
                        result: result.map_err(|error| format!("{error:#}")),
                    });
                });
            }
            TuiControl::SwitchRemoteModel {
                request_id,
                model,
                expected_model,
                expected_revision,
            } => {
                let Some(replies) = request.replies.begin_publication() else {
                    continue;
                };
                let client = clients.borrow().clone();
                let flow = flow.clone();
                let ticket_id = request.ticket.request_id;
                let refresh = refresh.clone();
                tokio::spawn(async move {
                    let result = model::switch(
                        &client,
                        &flow,
                        ticket_id,
                        &model,
                        &expected_model,
                        expected_revision,
                    )
                    .await
                    .map_err(|error| format!("{error:#}"));
                    let _ = refresh.try_send(());
                    let _ = replies.send(TuiCommand::ModelSwitchResult {
                        request_id,
                        model,
                        result,
                    });
                });
            }
            TuiControl::BrowseFlows(atman_tui::flow_hub::HubRequest::RemoteFlowWorkspace {
                host,
                owner,
            }) => {
                tokio::spawn(async move {
                    let result = read_workspace(host, owner)
                        .await
                        .map(|page| Box::new(atman_tui::flow_hub::FlowHubPage::FlowWorkspace(page)))
                        .map_err(|error| format!("{error:#}"));
                    let _ = request.replies.send(TuiCommand::FlowCatalog { result });
                });
            }
            TuiControl::BrowseFlows(atman_tui::flow_hub::HubRequest::RemoteWorktrees(read)) => {
                tokio::spawn(async move {
                    let result = worktrees::browse(read)
                        .await
                        .map_err(|error| format!("{error:#}"));
                    let _ = request.replies.send(TuiCommand::FlowCatalog { result });
                });
            }
            TuiControl::BrowseFlows(atman_tui::flow_hub::HubRequest::RemoteSessions {
                host,
                before,
            }) => {
                tokio::spawn(async move {
                    let result = sessions::read(host, before)
                        .await
                        .map_err(|error| format!("{error:#}"));
                    let _ = request.replies.send(TuiCommand::FlowCatalog { result });
                });
            }
            TuiControl::BrowseFlows(atman_tui::flow_hub::HubRequest::RemoteManagement {
                host,
                grant,
            }) => {
                tokio::spawn(async move {
                    let result = management::read(host, grant)
                        .await
                        .map_err(|error| format!("{error:#}"));
                    let _ = request.replies.send(TuiCommand::FlowCatalog { result });
                });
            }
            TuiControl::BrowseFlows(
                read @ (atman_tui::flow_hub::HubRequest::Workspaces { .. }
                | atman_tui::flow_hub::HubRequest::Workspace { .. }
                | atman_tui::flow_hub::HubRequest::WorkspaceRecord { .. }),
            ) => {
                tokio::spawn(async move {
                    let result = worktrees::browse_local(read)
                        .await
                        .map_err(|error| format!("{error:#}"));
                    let _ = request.replies.send(TuiCommand::FlowCatalog { result });
                });
            }
            TuiControl::SetWorkspaceRetention(_) | TuiControl::ReleaseWorkspace(_) => {
                let Some(replies) = request.replies.begin_publication() else {
                    continue;
                };
                tokio::spawn(async move {
                    use crate::peer_repl::workspaces;
                    let result = async {
                        let (location, id) = match request.command {
                            TuiControl::SetWorkspaceRetention(change) => {
                                let target = (change.location.clone(), change.expected.id.clone());
                                workspaces::retain(*change).await?;
                                target
                            }
                            TuiControl::ReleaseWorkspace(change) => {
                                let target = (change.location.clone(), change.expected.id.clone());
                                workspaces::release(*change).await?;
                                target
                            }
                            _ => unreachable!(),
                        };
                        worktrees::browse_local(atman_tui::flow_hub::HubRequest::WorkspaceRecord {
                            location,
                            id,
                        })
                        .await
                        .context("Worktree changed. Refresh to see its current state.")
                    }
                    .await
                    .map_err(|error| format!("{error:#}"));
                    let _ = replies.send(TuiCommand::FlowCatalog { result });
                });
            }
            TuiControl::ChangeRemoteWorktree(change) => {
                let Some(replies) = request.replies.begin_publication() else {
                    continue;
                };
                tokio::spawn(async move {
                    let result = worktrees::change(*change)
                        .await
                        .map_err(|error| format!("{error:#}"));
                    let _ = replies.send(TuiCommand::FlowCatalog { result });
                });
            }
            TuiControl::BrowseFlows(atman_tui::flow_hub::HubRequest::RemoteFlows {
                host,
                session,
                before,
            }) => {
                tokio::spawn(async move {
                    let result = read_flows(host, session, before)
                        .await
                        .map_err(|error| format!("{error:#}"));
                    let _ = request.replies.send(TuiCommand::FlowCatalog { result });
                });
            }
            TuiControl::BrowseFlows(atman_tui::flow_hub::HubRequest::RemoteProject(read)) => {
                tokio::spawn(async move {
                    let result = projects::read(read)
                        .await
                        .map_err(|error| format!("{error:#}"));
                    let _ = request.replies.send(TuiCommand::FlowCatalog { result });
                });
            }
            TuiControl::BrowseFlows(atman_tui::flow_hub::HubRequest::RemoteWorkflowOutline(
                read,
            )) => {
                tokio::spawn(async move {
                    let result = workflow::outline(*read)
                        .await
                        .map_err(|error| format!("{error:#}"));
                    let _ = request.replies.send(TuiCommand::FlowCatalog { result });
                });
            }
            TuiControl::OpenRemoteProject(open) => {
                let Some(replies) = request.replies.begin_publication() else {
                    continue;
                };
                let native = native.clone();
                tokio::spawn(async move {
                    let command = projects::open(*open, native).await.unwrap_or_else(|error| {
                        TuiCommand::Toast {
                            message: format!("{error:#}"),
                            level: NoteLevel::Error,
                        }
                    });
                    let _ = replies.send(command);
                });
            }
            TuiControl::BrowseFlows(atman_tui::flow_hub::HubRequest::RemoteSessionProject {
                host,
                session,
            }) => {
                tokio::spawn(async move {
                    let result = sessions::read_project(host, session)
                        .await
                        .map_err(|error| format!("{error:#}"));
                    let _ = request.replies.send(TuiCommand::FlowCatalog { result });
                });
            }
            TuiControl::ChangeSessionProject(change) if change.host.is_some() => {
                let Some(replies) = request.replies.begin_publication() else {
                    continue;
                };
                tokio::spawn(async move {
                    let result = sessions::move_project(*change, &replies)
                        .await
                        .map_err(|error| format!("{error:#}"));
                    let _ = replies.send(TuiCommand::FlowCatalog { result });
                });
            }
            TuiControl::BrowseFlows(atman_tui::flow_hub::HubRequest::SessionRemoval {
                session: atman_tui::project_hub::SessionTarget::Remote { host, session },
            }) => {
                tokio::spawn(async move {
                    let result = sessions::removal(host, session)
                        .await
                        .map_err(|error| format!("{error:#}"));
                    let _ = request.replies.send(TuiCommand::FlowCatalog { result });
                });
            }
            TuiControl::RemoveSession(remove)
                if matches!(
                    &*remove,
                    atman_tui::flow_hub::SessionRemovalRequest::Remote { .. }
                ) =>
            {
                let Some(replies) = request.replies.begin_publication() else {
                    continue;
                };
                let current = binding.flow.session_target();
                tokio::spawn(async move {
                    let result = sessions::remove(*remove, current, &replies)
                        .await
                        .map_err(|error| format!("{error:#}"));
                    let _ = replies.send(TuiCommand::FlowCatalog { result });
                });
            }
            TuiControl::BrowseFlows(atman_tui::flow_hub::HubRequest::Flows { session, before }) => {
                tokio::spawn(async move {
                    let result = async {
                        let catalog = atman_runtime::flow_runtime::catalog::SessionCatalog::new(
                            None,
                            Some(atman_runtime::storage::data_dir()?),
                        );
                        crate::peer_repl::directory::flows(&catalog, session, before).await
                    }
                    .await
                    .map_err(|error| format!("{error:#}"));
                    let _ = request.replies.send(TuiCommand::FlowCatalog { result });
                });
            }
            TuiControl::BrowseFlows(atman_tui::flow_hub::HubRequest::RemoteFlowDetails {
                source,
                owner,
            }) => {
                tokio::spawn(async move {
                    let result = read_flow_details(source, owner)
                        .await
                        .map_err(|error| format!("{error:#}"));
                    let _ = request.replies.send(TuiCommand::FlowCatalog { result });
                });
            }
            TuiControl::BrowseFlows(atman_tui::flow_hub::HubRequest::RemoteLinks {
                source,
                focus,
                range,
            }) => {
                tokio::spawn(async move {
                    let result = links::read(source, focus, range)
                        .await
                        .map_err(|error| format!("{error:#}"));
                    let _ = request.replies.send(TuiCommand::FlowCatalog { result });
                });
            }
            TuiControl::BrowseFlows(atman_tui::flow_hub::HubRequest::Watchers { owner }) => {
                tokio::spawn(async move {
                    let result = async {
                        let catalog = atman_runtime::flow_runtime::catalog::SessionCatalog::new(
                            None,
                            Some(atman_runtime::storage::data_dir()?),
                        );
                        watchers::read_local(&catalog, owner).await
                    }
                    .await
                    .map_err(|error| format!("{error:#}"));
                    let _ = request.replies.send(TuiCommand::FlowCatalog { result });
                });
            }
            TuiControl::BrowseFlows(
                read @ (atman_tui::flow_hub::HubRequest::RemoteWatchers { .. }
                | atman_tui::flow_hub::HubRequest::RemoteWatchCatalog { .. }
                | atman_tui::flow_hub::HubRequest::RemoteProcessSources { .. }),
            ) => {
                tokio::spawn(async move {
                    let result = watchers::browse(read)
                        .await
                        .map_err(|error| format!("{error:#}"));
                    let _ = request.replies.send(TuiCommand::FlowCatalog { result });
                });
            }
            TuiControl::CancelRemoteWatcher { owner, id } => {
                let Some(replies) = request.replies.begin_publication() else {
                    continue;
                };
                tokio::spawn(async move {
                    let result = watchers::cancel(owner, id)
                        .await
                        .map_err(|error| format!("{error:#}"));
                    let _ = replies.send(TuiCommand::FlowCatalog { result });
                });
            }
            TuiControl::RevokeRemoteSessionAccess {
                source,
                grant_id,
                focus,
                range,
            } => {
                let Some(replies) = request.replies.begin_publication() else {
                    continue;
                };
                tokio::spawn(async move {
                    let result = links::revoke(source, grant_id, focus, range)
                        .await
                        .map_err(|error| format!("{error:#}"));
                    let _ = replies.send(TuiCommand::FlowCatalog { result });
                });
            }
            TuiControl::SaveRemoteWatcher {
                owner,
                request: save,
            } => {
                let Some(replies) = request.replies.begin_publication() else {
                    continue;
                };
                tokio::spawn(async move {
                    let result = watchers::save(owner, *save)
                        .await
                        .map_err(|error| format!("{error:#}"));
                    let _ = replies.send(TuiCommand::FlowCatalog { result });
                });
            }
            TuiControl::SelectDefaultFlow(change) if change.remote.is_some() => {
                let Some(replies) = request.replies.begin_publication() else {
                    continue;
                };
                tokio::spawn(async move {
                    let result = edit_flow_catalog(*change, None)
                        .await
                        .map_err(|error| format!("{error:#}"));
                    let _ = replies.send(TuiCommand::FlowCatalog { result });
                });
            }
            TuiControl::CreateRemoteFlow {
                host,
                session,
                expected,
            } => {
                let Some(replies) = request.replies.begin_publication() else {
                    continue;
                };
                let request_id = request.ticket.request_id;
                tokio::spawn(async move {
                    let result = create_flow(host, session, expected, request_id)
                        .await
                        .map_err(|error| format!("{error:#}"));
                    let _ = replies.send(TuiCommand::FlowCatalog { result });
                });
            }
            TuiControl::ArchiveFlow(change) if change.selection.remote.is_some() => {
                let Some(replies) = request.replies.begin_publication() else {
                    continue;
                };
                tokio::spawn(async move {
                    let result = edit_flow_catalog(change.selection, Some(change.archived))
                        .await
                        .map_err(|error| format!("{error:#}"));
                    let _ = replies.send(TuiCommand::FlowCatalog { result });
                });
            }
            TuiControl::BrowseFlows(atman_tui::flow_hub::HubRequest::RemoteInbox {
                host,
                flow,
                side,
                before,
            }) => {
                tokio::spawn(async move {
                    let result = read_inbox_history(host, flow, side, before)
                        .await
                        .map_err(|error| format!("{error:#}"));
                    let _ = request.replies.send(TuiCommand::FlowCatalog { result });
                });
            }
            TuiControl::BrowseFlows(
                read @ (atman_tui::flow_hub::HubRequest::SettingsHosts
                | atman_tui::flow_hub::HubRequest::SettingsHost(_)
                | atman_tui::flow_hub::HubRequest::SettingsCatalog { .. }),
            ) => {
                tokio::spawn(async move {
                    let result = settings::browse(read)
                        .await
                        .map_err(|error| format!("{error:#}"));
                    let _ = request.replies.send(TuiCommand::FlowCatalog { result });
                });
            }
            TuiControl::BrowseFlows(read) if read.streams_hosts() => {
                tokio::spawn(async move {
                    read_selected_catalog(read, None, &request.replies).await;
                });
            }
            TuiControl::BrowseFlows(_) => {
                let _ = request.replies.send(TuiCommand::FlowCatalog {
                    result: Err("This directory is unavailable on the connected Host".into()),
                });
            }
            TuiControl::SaveHostDefinition(save) => {
                let Some(replies) = request.replies.begin_publication() else {
                    continue;
                };
                let refresh = refresh.clone();
                tokio::spawn(async move {
                    let result = settings::save_definition(*save)
                        .await
                        .map_err(|error| format!("{error:#}"));
                    let _ = refresh.try_send(());
                    let _ = replies.send(TuiCommand::FlowCatalog { result });
                });
            }
            TuiControl::SaveHostMcp(save) => {
                let Some(replies) = request.replies.begin_publication() else {
                    continue;
                };
                let refresh = refresh.clone();
                tokio::spawn(async move {
                    let result = settings::save_mcp(*save)
                        .await
                        .map_err(|error| format!("{error:#}"));
                    let _ = refresh.try_send(());
                    let _ = replies.send(TuiCommand::FlowCatalog { result });
                });
            }
            TuiControl::SaveHostMedia(save) => {
                let Some(replies) = request.replies.begin_publication() else {
                    continue;
                };
                let refresh = refresh.clone();
                tokio::spawn(async move {
                    let result = settings::save_media(*save)
                        .await
                        .map_err(|error| format!("{error:#}"));
                    let _ = refresh.try_send(());
                    let _ = replies.send(TuiCommand::FlowCatalog { result });
                });
            }
            TuiControl::SaveHostProvider(save) => {
                let Some(replies) = request.replies.begin_publication() else {
                    continue;
                };
                let refresh = refresh.clone();
                tokio::spawn(async move {
                    let result = settings::save_provider(*save)
                        .await
                        .map_err(|error| format!("{error:#}"));
                    let _ = refresh.try_send(());
                    let _ = replies.send(TuiCommand::FlowCatalog { result });
                });
            }
            TuiControl::SaveHostAccount(save) => {
                let Some(replies) = request.replies.begin_publication() else {
                    continue;
                };
                let refresh = refresh.clone();
                tokio::spawn(async move {
                    let result = settings::save_account(*save)
                        .await
                        .map_err(|error| format!("{error:#}"));
                    let _ = refresh.try_send(());
                    let _ = replies.send(TuiCommand::FlowCatalog { result });
                });
            }
            TuiControl::StartHostLogin(login) => {
                let refresh = refresh.clone();
                tokio::spawn(async move {
                    let result = settings::start_login(
                        *login,
                        request.ticket.request_id,
                        request.replies.clone(),
                    )
                    .await
                    .map_err(|error| format!("{error:#}"));
                    if result.is_ok() {
                        let _ = refresh.try_send(());
                    }
                    let _ = request.replies.send(TuiCommand::FlowCatalog { result });
                });
            }
            TuiControl::AutoNameSession => {
                let Some(replies) = request.replies.begin_publication() else {
                    continue;
                };
                let ViewAddress::Remote { host, .. } = &binding.flow else {
                    continue;
                };
                let host = host.clone();
                let client = clients.borrow().clone();
                let flow = flow.clone();
                tokio::spawn(async move {
                    let result = async {
                        let opened = client
                            .open_session(SessionRequest {
                                session_id: flow.session_id.clone(),
                            })
                            .await?;
                        let view = client
                            .auto_name_session(atman_proto::projects::NameSessionRequest {
                                flow: flow.clone(),
                                expected_catalog: opened.catalog,
                            })
                            .await?;
                        let selection = atman_tui::session_switcher::SessionSelection {
                            target: atman_tui::project_hub::SessionTarget::Remote {
                                host,
                                session: flow.session_id.0,
                            },
                            destination: None,
                            expected: Some(atman_runtime::event_log::journal::CommitReceipt {
                                journal_id: view.catalog.journal_id,
                                sequence: view.catalog.sequence,
                                digest: view.catalog.digest,
                            }),
                            unavailable: None,
                        };
                        Ok::<_, anyhow::Error>(atman_tui::session_switcher::RenameChoice {
                            selection,
                            title: view.title,
                        })
                    }
                    .await
                    .map_err(|error| format!("{error:#}"));
                    if let Err(message) = &result {
                        let _ = replies.send(TuiCommand::Toast {
                            message: format!("Auto-name failed: {message}"),
                            level: NoteLevel::Warn,
                        });
                    }
                    let _ = replies.send(TuiCommand::SessionChoiceRenamed { result });
                });
            }
            TuiControl::RequestPromptSuggestion {
                freshness,
                cancellation,
            } => {
                let client = clients.borrow().clone();
                let flow = flow.clone();
                let replies = request.replies;
                tokio::spawn(async move {
                    let suggestion = match &freshness {
                        atman_runtime::prompt_suggestion::FreshnessKey::Durable(head) => {
                            let req = atman_proto::composer::FlowPromptSuggestionRequest {
                                flow,
                                head: atman_proto::history::HistoryHead {
                                    branch: *head.branch.as_uuid(),
                                    version: head.version.get(),
                                },
                            };
                            tokio::select! {
                                biased;
                                _ = cancellation.cancelled() => return,
                                result = client.flow_prompt_suggestion(req) => {
                                    result.ok().and_then(|resp| resp.suggestion)
                                }
                            }
                        }
                        atman_runtime::prompt_suggestion::FreshnessKey::Transient(_) => None,
                    };
                    let _ = replies.send(TuiCommand::PromptSuggestion {
                        freshness,
                        suggestion,
                    });
                });
            }
            TuiControl::ReadRemoteSettings { host, request_id } => {
                settings::spawn_read_snapshot(host, request_id, request.replies);
            }
            TuiControl::MutateRemoteHost {
                host,
                scope,
                revision,
                account_revision,
                mutation,
            } => {
                settings::spawn_mutate_remote_host(
                    host,
                    scope,
                    revision,
                    account_revision,
                    mutation,
                    request.replies,
                );
            }
            TuiControl::MutateModel(mutation) => {
                settings::spawn_mutate_local_model(mutation, request.replies);
            }
            TuiControl::MutateProvider(mutation) => {
                settings::spawn_mutate_local_provider(mutation, request.replies);
            }
            TuiControl::MutateSettings(mutation) => {
                if let atman_tui::settings::SettingsMutation::PromptSuggestion { enabled } =
                    mutation.action
                {
                    mutate_remote_prompt_suggestion(
                        clients.borrow().clone(),
                        mutation,
                        enabled,
                        Some(refresh.clone()),
                        request.replies,
                    );
                } else {
                    mutate_local_settings(mutation, request.replies);
                }
            }
            _ => {
                let _ = request.replies.send(TuiCommand::Toast {
                    message: "This action is unavailable on the connected Host".into(),
                    level: NoteLevel::Warn,
                });
            }
        }
    }
}

pub(super) fn mutate_remote_prompt_suggestion(
    client: HttpClient,
    mutation: atman_tui::settings::SettingsMutationRequest,
    enabled: bool,
    refresh: Option<mpsc::Sender<()>>,
    replies: ControlReplies,
) {
    let Some(replies) = replies.begin_publication() else {
        return;
    };
    tokio::spawn(async move {
        let result = match client
            .has_method(atman_proto::methods::Method::SettingsPromptSuggestionSet)
            .await
        {
            Ok(true) => client
                .set_prompt_suggestion_setting(enabled)
                .await
                .map(|setting| {
                    if let Some(refresh) = &refresh {
                        let _ = refresh.try_send(());
                    }
                    if setting.enabled {
                        "Prompt suggestions enabled on remote Host".into()
                    } else {
                        "Prompt suggestions disabled on remote Host".into()
                    }
                })
                .map_err(|error| format!("{error:#}")),
            Ok(false) => Err(
                "Connected remote Host does not support settings.prompt_suggestion.set; upgrade the remote daemon to change this setting"
                    .into(),
            ),
            Err(error) => Err(format!("{error:#}")),
        };
        let _ = replies.send(TuiCommand::SettingsMutationResult {
            request: mutation,
            result,
        });
    });
}

pub(crate) fn mutate_local_settings(
    mutation: atman_tui::settings::SettingsMutationRequest,
    replies: ControlReplies,
) {
    let Some(replies) = replies.begin_publication() else {
        return;
    };
    if matches!(
        mutation.action,
        atman_tui::settings::SettingsMutation::MathRendering { .. }
            | atman_tui::settings::SettingsMutation::GitCoAuthor { .. }
            | atman_tui::settings::SettingsMutation::PromptSuggestion { .. }
            | atman_tui::settings::SettingsMutation::CreateAlias { .. }
            | atman_tui::settings::SettingsMutation::UpdateAlias { .. }
            | atman_tui::settings::SettingsMutation::RemoveAlias { .. }
            | atman_tui::settings::SettingsMutation::DefaultModel { .. }
    ) {
        tokio::spawn(async move {
            let action = mutation.action.clone();
            let result = tokio::task::spawn_blocking(move || {
                let config = atman_runtime::config_hub::ConfigHub::global()?;
                crate::tui_panels::mutate_settings(&config, None, &action)
            })
            .await
            .map_err(|error| error.to_string())
            .and_then(|res| res.map_err(|error| error.to_string()));
            let _ = replies.send(TuiCommand::SettingsMutationResult {
                request: mutation,
                result,
            });
        });
    } else {
        let _ = replies.send(TuiCommand::SettingsMutationResult {
            request: mutation,
            result: Err("This setting is unavailable on the connected Host".into()),
        });
    }
}

pub(crate) async fn read_inbox_history(
    host: RemoteHost,
    flow: FlowAddress,
    side: atman_proto::inbox::InboxHistoryDirection,
    before: Option<atman_proto::inbox::InboxHistoryPosition>,
) -> Result<Box<atman_tui::flow_hub::FlowHubPage>> {
    let (client, host, _) = connect(&HostCatalog::load()?, &host.alias, Some(host.profile)).await?;
    let page = client
        .inbox_history(atman_proto::inbox::ReadInboxHistory {
            flow,
            side,
            before,
            limit: 24,
        })
        .await?;
    Ok(Box::new(atman_tui::flow_hub::FlowHubPage::RemoteInbox {
        host,
        page,
    }))
}

pub(crate) async fn read_workspace(
    host: RemoteHost,
    owner: atman_runtime::flow_store::FlowRef,
) -> Result<atman_tui::flow_hub::FlowWorkspacePage> {
    let (client, host, _) = connect(&HostCatalog::load()?, &host.alias, Some(host.profile)).await?;
    let details = client
        .workspace(FlowRequest {
            flow: FlowAddress {
                session_id: SessionId(owner.session_id.0),
                instance_id: owner.instance_id.0.0,
            },
        })
        .await?;
    Ok(atman_tui::flow_hub::FlowWorkspacePage {
        owner,
        request: None,
        remote: Some((host, details)),
    })
}

pub(crate) async fn read_flows(
    host: RemoteHost,
    session: Uuid,
    before: Option<Uuid>,
) -> Result<Box<atman_tui::flow_hub::FlowHubPage>> {
    let (client, host, _) = connect(&HostCatalog::load()?, &host.alias, Some(host.profile)).await?;
    flow_page(&client, host, session, before).await
}

async fn flow_page(
    client: &HttpClient,
    host: RemoteHost,
    session: Uuid,
    before: Option<Uuid>,
) -> Result<Box<atman_tui::flow_hub::FlowHubPage>> {
    let page = client
        .list_flows(ListFlowsRequest {
            session_id: SessionId(session),
            before,
            limit: 20,
        })
        .await?;
    let relations = match page
        .instances
        .iter()
        .find(|entry| !entry.historical && entry.unavailable.is_none())
    {
        Some(entry) => client
            .links(atman_proto::directories::ReadLinks {
                flow: entry.flow.clone(),
                global: false,
                before: None,
            })
            .await
            .map(|page| page.links.into_iter().map(links::project).collect())
            .map_err(|error| error.to_string()),
        None => Ok(Vec::new()),
    };
    let title = format!("{} · Session {session}", host.alias);
    Ok(Box::new(atman_tui::flow_hub::FlowHubPage::RemoteFlows {
        host,
        session,
        before,
        title,
        page,
        relations,
    }))
}

pub(crate) async fn create_flow(
    host: RemoteHost,
    session: Uuid,
    expected_catalog: FlowCursor,
    flow_id: Uuid,
) -> Result<Box<atman_tui::flow_hub::FlowHubPage>> {
    let (client, host, _) = connect(&HostCatalog::load()?, &host.alias, Some(host.profile)).await?;
    let request = atman_proto::flows::NewSessionFlowRequest {
        session_id: SessionId(session),
        flow_id,
        expected_catalog,
    };
    match client.new_session_flow(&request).await {
        Err(atman_client::ClientError::Transport(_)) => {
            client.new_session_flow(&request).await.with_context(|| {
                format!("Creation result for Flow {flow_id} is unknown. Refresh the Flow list.")
            })?;
        }
        result => {
            result?;
        }
    }
    flow_page(&client, host, session, None)
        .await
        .with_context(|| format!("Flow {flow_id} created. Refresh the Flow list to open it."))
}

pub(crate) async fn read_flow_details(
    source: atman_tui::flow_hub::RemoteFlowDetailsSource,
    owner: atman_runtime::flow_store::FlowRef,
) -> Result<Box<atman_tui::flow_hub::FlowHubPage>> {
    let (client, _, _) = connect(
        &HostCatalog::load()?,
        &source.host.alias,
        Some(source.host.profile),
    )
    .await?;
    flow_details(&client, source, owner).await
}

async fn flow_details(
    client: &HttpClient,
    source: atman_tui::flow_hub::RemoteFlowDetailsSource,
    owner: atman_runtime::flow_store::FlowRef,
) -> Result<Box<atman_tui::flow_hub::FlowHubPage>> {
    use atman_tui::flow_hub::{
        FlowCatalogSelection, FlowDetailsPage, FlowHubPage, FlowRecordedState,
    };
    let page = client
        .list_flows(ListFlowsRequest {
            session_id: SessionId(owner.session_id.0),
            before: source.before,
            limit: 20,
        })
        .await?;
    let instance = owner.instance_id.0.0;
    let row = page
        .instances
        .into_iter()
        .find(|row| row.flow.instance_id == instance && !row.historical)
        .context("Flow moved outside this catalog page. Refresh the Flow list.")?;
    let phase = row.map.context("Recorded Flow state is unavailable")?.phase;
    Ok(Box::new(FlowHubPage::FlowDetails(Box::new(
        FlowDetailsPage {
            title: row.entry.unwrap_or_else(|| "Flow".into()),
            selection: FlowCatalogSelection {
                flow: owner,
                expected: atman_runtime::event_log::journal::CommitReceipt {
                    journal_id: page.catalog.journal_id,
                    sequence: page.catalog.sequence,
                    digest: page.catalog.digest,
                },
                remote: Some(source),
            },
            recorded_state: FlowRecordedState::Remote(phase),
            is_default: page.default_flow == Some(instance),
            archived: row.archived,
        },
    ))))
}

pub(crate) async fn edit_flow_catalog(
    change: atman_tui::flow_hub::FlowCatalogSelection,
    archived: Option<bool>,
) -> Result<Box<atman_tui::flow_hub::FlowHubPage>> {
    use atman_proto::projects::{EditSessionRequest, EditSessionResponse, SessionDirectoryChange};
    let source = change
        .remote
        .context("Remote catalog action requires a Host")?;
    let (client, _, _) = connect(
        &HostCatalog::load()?,
        &source.host.alias,
        Some(source.host.profile),
    )
    .await?;
    let instance_id = change.flow.instance_id.0.0;
    let response = client
        .edit_session(EditSessionRequest {
            session_id: SessionId(change.flow.session_id.0),
            expected_catalog: FlowCursor {
                journal_id: change.expected.journal_id,
                sequence: change.expected.sequence,
                digest: change.expected.digest,
            },
            change: match archived {
                Some(archived) => SessionDirectoryChange::SetFlowArchived {
                    instance_id,
                    archived,
                },
                None => SessionDirectoryChange::SetDefaultFlow { instance_id },
            },
        })
        .await?;
    ensure!(
        matches!(response, EditSessionResponse::Updated { .. }),
        "Host returned an unrelated catalog result"
    );
    flow_details(&client, source, change.flow)
        .await
        .context("Flow change saved. Refresh the Flow list to read current details.")
}

fn navigate(
    replies: atman_tui::control::ControlReplies,
    host: RemoteHost,
    session: Uuid,
    instance: Option<Uuid>,
    placement: atman_tui::control::FlowPlacement,
    native: NativeControls,
) {
    tokio::spawn(async move {
        let result = open_flow(host, session, instance, placement, native).await;
        let _ = replies.send(result.unwrap_or_else(|error| TuiCommand::Toast {
            message: format!("{error:#}"),
            level: NoteLevel::Error,
        }));
    });
}

pub(crate) async fn open_session(
    host: RemoteHost,
    session: Uuid,
    placement: atman_tui::control::FlowPlacement,
    native: NativeControls,
) -> Result<TuiCommand> {
    open_flow(host, session, None, placement, native).await
}

pub(crate) enum SessionNaming {
    Manual(Option<String>),
    Auto,
}

pub(crate) async fn name_session(
    mut selection: atman_tui::session_switcher::SessionSelection,
    naming: SessionNaming,
) -> Result<atman_tui::session_switcher::RenameChoice> {
    use atman_proto::projects::{
        EditSessionRequest, EditSessionResponse, NameSessionRequest, SessionDirectoryChange,
    };
    use atman_tui::project_hub::SessionTarget;
    let SessionTarget::Remote { host, session } = &selection.target else {
        anyhow::bail!("A remote Session is required");
    };
    let receipt = selection
        .expected
        .as_ref()
        .context("The Host did not return a Session catalog receipt")?;
    if let Some(error) = &selection.unavailable {
        anyhow::bail!("{error}");
    }
    let expected_catalog = FlowCursor {
        journal_id: receipt.journal_id,
        sequence: receipt.sequence,
        digest: receipt.digest.clone(),
    };
    let (client, _, _) = connect(&HostCatalog::load()?, &host.alias, Some(host.profile)).await?;
    let session_id = SessionId(*session);
    let opened = client
        .open_session(SessionRequest {
            session_id: session_id.clone(),
        })
        .await?;
    ensure!(
        opened.catalog == expected_catalog,
        "Session catalog changed. Reopen the picker to review the current name."
    );
    let view = match naming {
        SessionNaming::Manual(title) => match client
            .edit_session(EditSessionRequest {
                session_id,
                expected_catalog,
                change: SessionDirectoryChange::Rename { title },
            })
            .await?
        {
            EditSessionResponse::Updated { view } => view,
            _ => anyhow::bail!("Host returned an unrelated Session edit"),
        },
        SessionNaming::Auto => {
            let instance_id = opened
                .default_flow
                .context("Session has no default Flow for automatic naming")?;
            client
                .auto_name_session(NameSessionRequest {
                    flow: FlowAddress {
                        session_id,
                        instance_id,
                    },
                    expected_catalog,
                })
                .await?
        }
    };
    selection.expected = Some(atman_runtime::event_log::journal::CommitReceipt {
        journal_id: view.catalog.journal_id,
        sequence: view.catalog.sequence,
        digest: view.catalog.digest,
    });
    Ok(atman_tui::session_switcher::RenameChoice {
        selection,
        title: view.title,
    })
}

pub(crate) async fn create_session(
    host: RemoteHost,
    project_root: Option<String>,
    session: Uuid,
    native: NativeControls,
) -> Result<TuiCommand> {
    let (client, host, _) = connect(&HostCatalog::load()?, &host.alias, Some(host.profile)).await?;
    let created = client
        .create_session(CreateSessionRequest {
            session_id: SessionId(session),
            title: "New session".into(),
            project_root,
        })
        .await
        .with_context(|| format!("Create Session {session} on {}", host.alias))?;
    let instance = prepare_session(&client, created)
        .await
        .with_context(|| format!("Prepare Session {session} on {}", host.alias))?;
    attach_created_session(host, session, instance, native).await
}

async fn attach_created_session(
    host: RemoteHost,
    session: Uuid,
    instance: Uuid,
    native: NativeControls,
) -> Result<TuiCommand> {
    let attachment = attach(
        &host.alias,
        Some(session),
        Some(host.profile),
        Some(instance),
        native,
    )
    .await
    .with_context(|| format!("Open newly created Session {session} on {}", host.alias))?;
    let flow = attachment
        .control_tx
        .as_ref()
        .and_then(|sender| sender.binding())
        .context("Remote view has no control binding")?
        .flow
        .clone();
    Ok(TuiCommand::SessionCreated {
        flow,
        attachment: Box::new(attachment),
    })
}

async fn prepare_session(client: &HttpClient, mut session: SessionView) -> Result<Uuid> {
    for attempt in 0..4u8 {
        if let Some(instance) = session.default_flow {
            return Ok(instance);
        }
        match client
            .bootstrap_session(BootstrapSessionRequest {
                session_id: session.session_id.clone(),
                expected_catalog: session.catalog.clone(),
            })
            .await
        {
            Ok(launched) => return Ok(launched.flow.instance_id),
            // A remote daemon that forwarded `session.create` to a peer TUI host may miss
            // `session.bootstrap` before the peer flushes its host directory record. Calling
            // `session.open` forces live peer lookup and refreshes ownership before retrying.
            Err(atman_client::ClientError::Rpc(atman_proto::client::RpcDecodeError::Remote(
                ref err,
            ))) if attempt < 3
                && err
                    .message
                    .contains("open the persistent session before accessing its flows") =>
            {
                tokio::time::sleep(Duration::from_millis(100 * u64::from(attempt + 1))).await;
                session = client
                    .open_session(SessionRequest {
                        session_id: session.session_id.clone(),
                    })
                    .await?;
            }
            Err(error) => return Err(error.into()),
        }
    }
    anyhow::bail!(
        "Session {} could not be bootstrapped on Host",
        session.session_id.0
    )
}

pub(crate) async fn open_management(
    host: RemoteHost,
    native: NativeControls,
) -> Result<TuiCommand> {
    let (client, host, _) = connect(&HostCatalog::load()?, &host.alias, Some(host.profile)).await?;
    let opened = client.open_management().await?;
    ensure!(
        opened.profile.profile_id == host.profile,
        "Management returned another Profile"
    );
    if let Some(error) = opened.unavailable {
        anyhow::bail!("{}: {error}", host.alias);
    }
    let session = opened.session.session_id.0;
    let instance = prepare_session(&client, opened.session).await?;
    open_flow(
        host,
        session,
        Some(instance),
        atman_tui::control::FlowPlacement::Main,
        native,
    )
    .await
}

pub(crate) async fn open_flow(
    host: RemoteHost,
    session: Uuid,
    instance: Option<Uuid>,
    placement: atman_tui::control::FlowPlacement,
    native: NativeControls,
) -> Result<TuiCommand> {
    let attachment = attach(
        &host.alias,
        Some(session),
        Some(host.profile),
        instance,
        native,
    )
    .await?;
    let flow = attachment
        .control_tx
        .as_ref()
        .and_then(|sender| sender.binding())
        .context("Remote view has no control binding")?
        .flow
        .clone();
    Ok(TuiCommand::FocusFlow {
        flow,
        placement,
        attachment: Some(Box::new(attachment)),
    })
}

type PreviewTokenCache = Arc<tokio::sync::Mutex<HashMap<(String, String, String, String), String>>>;

async fn fetch_preview_token(
    client: &HttpClient,
    flow: &FlowAddress,
    project_id: &str,
    topic_id: &str,
    block_id: &str,
    cache_key: &(String, String, String, String),
    tokens: &PreviewTokenCache,
) -> Result<String> {
    let response = client
        .preview_block(atman_proto::preview_artifact::ReadFlowPreviewBlock {
            flow: flow.clone(),
            project_id: project_id.to_owned(),
            topic_id: topic_id.to_owned(),
            block_id: block_id.to_owned(),
        })
        .await?;
    let token = response
        .interaction_token
        .context("Preview block does not expose interactive controls")?;
    let mut guard = tokens.lock().await;
    if guard.len() >= 256 {
        guard.clear();
    }
    guard.insert(cache_key.clone(), token.clone());
    Ok(token)
}

fn is_preview_token_error(error: &atman_client::ClientError) -> bool {
    if !matches!(error, atman_client::ClientError::Rpc(_)) {
        return false;
    }
    let message = error.to_string().to_ascii_lowercase();
    message.contains("capability token") || message.contains("interaction_token")
}

async fn preview_interact(
    client: &HttpClient,
    flow: &FlowAddress,
    ticket: &atman_tui::control::ControlTicket,
    interaction: atman_tui::TuiPreviewInteraction,
    tokens: &PreviewTokenCache,
) -> Result<()> {
    let store_ids = interaction
        .project_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .zip(
            interaction
                .block_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty()),
        );
    let supports_preview_rpc = if store_ids.is_some() {
        client
            .has_method(atman_proto::methods::Method::FlowPreviewBlock)
            .await?
            && client
                .has_method(atman_proto::methods::Method::FlowPreviewInteract)
                .await?
    } else {
        false
    };

    if !supports_preview_rpc {
        return submit(client, flow, ticket, interaction.to_legacy_submission()).await;
    }

    let (project_id, block_id) = store_ids.expect("checked above");
    let generation = client.host_generation().unwrap_or_default().to_owned();
    let cache_key = (
        generation,
        project_id.to_owned(),
        interaction.topic_id.clone(),
        block_id.to_owned(),
    );
    let cached = { tokens.lock().await.get(&cache_key).cloned() };
    let used_cached = cached.is_some();
    let token = match cached {
        Some(token) => token,
        None => {
            fetch_preview_token(
                client,
                flow,
                project_id,
                &interaction.topic_id,
                block_id,
                &cache_key,
                tokens,
            )
            .await?
        }
    };

    let make_request =
        |interaction_token: String| atman_proto::preview_artifact::InteractFlowPreviewBlock {
            flow: flow.clone(),
            project_id: project_id.to_owned(),
            topic_id: interaction.topic_id.clone(),
            block_id: block_id.to_owned(),
            interaction_token,
            request_id: ticket.request_id,
            action: interaction.action.clone(),
            payload: interaction.payload.clone(),
        };

    let result = client.preview_interact(make_request(token)).await;
    let final_result = match result {
        Ok(resp) => Ok(resp),
        Err(error) if used_cached && is_preview_token_error(&error) => {
            tokens.lock().await.remove(&cache_key);
            let fresh = fetch_preview_token(
                client,
                flow,
                project_id,
                &interaction.topic_id,
                block_id,
                &cache_key,
                tokens,
            )
            .await?;
            client.preview_interact(make_request(fresh)).await
        }
        Err(error) => Err(error),
    };

    match final_result {
        Ok(_) => Ok(()),
        Err(error) if error.is_unknown_outcome() => {
            let derived = atman_runtime::preview_store::derive_preview_interaction_request_id(
                flow.session_id.0,
                flow.instance_id,
                block_id,
                ticket.request_id,
            );
            let observed = client
                .input_status(InputStatusRequest {
                    flow: flow.clone(),
                    request_id: derived,
                })
                .await;
            if observed.is_ok_and(|result| result.observation.is_some()) {
                return Ok(());
            }
            Err(error).context("Could not confirm preview interaction")
        }
        Err(error) => Err(error.into()),
    }
}

async fn submit(
    client: &HttpClient,
    flow: &FlowAddress,
    ticket: &atman_tui::control::ControlTicket,
    submission: TuiSubmission,
) -> Result<()> {
    if submission.control_command() == Some(":cancel") {
        return cancel(client, flow, ticket.request_id).await;
    }
    ensure!(
        submission.control_command().is_none(),
        "This command is unavailable on the connected Host"
    );
    let expected_head = ticket
        .history_head
        .as_ref()
        .map(|head| atman_proto::history::HistoryHead {
            branch: *head.branch.as_uuid(),
            version: head.version.get(),
        })
        .context("Wait for the remote conversation to load before sending")?;
    let (delivery, body) = match submission.intervention() {
        Some((delivery, body)) => (delivery, Some(body.to_owned())),
        None => (DeliveryMode::NextTurn, None),
    };
    let invocation = if delivery == DeliveryMode::NextTurn {
        submission
            .reasoning
            .iter()
            .map(|reasoning| ("effort".into(), reasoning.to_string().into()))
            .collect()
    } else {
        Default::default()
    };
    let request = SubmitFlowRequest {
        flow: flow.clone(),
        request_id: ticket.request_id,
        expected_head: Some(expected_head),
        user: submission_content(submission, body)?,
        invocation,
    };
    match client.submit_with_delivery(request, delivery).await {
        Ok(_) => Ok(()),
        Err(error) if error.is_unknown_outcome() => {
            let observed = client
                .input_status(InputStatusRequest {
                    flow: flow.clone(),
                    request_id: ticket.request_id,
                })
                .await;
            if observed.is_ok_and(|result| result.observation.is_some()) {
                return Ok(());
            }
            Err(error).context("Could not confirm submission")
        }
        Err(error) => Err(error.into()),
    }
}

fn submission_content(
    submission: TuiSubmission,
    body: Option<String>,
) -> Result<SubmittedUserContent> {
    let (text, quote, mut image_offsets) = match submission.presentation {
        Some(presentation) => (
            presentation.prompt,
            presentation.quote.map(|quote| quote.text),
            presentation.image_offsets,
        ),
        None => (submission.text, None, Vec::new()),
    };
    let text = if let Some(body) = body {
        if let Some(prefix) = text.strip_suffix(&body) {
            for offset in &mut image_offsets {
                *offset = offset.and_then(|offset| offset.checked_sub(prefix.len()));
            }
        } else {
            image_offsets.clear();
        }
        body
    } else {
        text
    };
    let images = submission
        .images
        .into_iter()
        .map(|image| match image.data {
            ImageData::Base64 { data } => Ok(InlineImage {
                data_base64: data,
                name: None,
            }),
            _ => Err(anyhow::anyhow!(
                "Attach a local image before sending it to a Host"
            )),
        })
        .collect::<Result<_>>()?;
    Ok(SubmittedUserContent {
        text,
        quote,
        images,
        image_offsets,
    })
}

async fn cancel(client: &HttpClient, flow: &FlowAddress, request_id: Uuid) -> Result<()> {
    let state = client.get_flow(FlowRequest { flow: flow.clone() }).await?;
    client
        .control(ControlFlowRequest {
            flow: flow.clone(),
            request_id,
            expected_revision: state.execution.revision,
            action: FlowControl::CancelTurn,
            pause_key: None,
        })
        .await?;
    Ok(())
}

#[cfg(test)]
mod preview_interact_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use atman_proto::{
        JsonRpcError, JsonRpcRequest, JsonRpcResponse,
        capabilities::{CapabilitiesResponse, PROTOCOL_REVISION, SCHEMA_REVISION},
        methods::Method,
        preview_artifact::{
            FlowPreviewBlockResponse, FlowPreviewInteractResponse, PreviewBlockDto,
        },
        responses::SubmitFlowResponse,
    };
    use atman_runtime::{
        flow_store::{FlowRef, branches::HistoryHead, source_capture::ConversationBranchId},
        preview_store::PreviewInteractionDelivery,
    };
    use axum::{Json, Router, routing::post};
    use serde_json::json;

    #[derive(Default)]
    struct MockState {
        preview_block_calls: AtomicUsize,
        preview_interact_calls: AtomicUsize,
        submit_calls: AtomicUsize,
        prompt_suggestion_set_calls: AtomicUsize,
        expire_first_token: std::sync::atomic::AtomicBool,
        reject_token_field: std::sync::atomic::AtomicBool,
        advertise_preview: bool,
        advertise_prompt_suggestion_set: bool,
        last_submit_text: tokio::sync::Mutex<Option<String>>,
        last_interact_req_id: tokio::sync::Mutex<Option<Uuid>>,
        last_prompt_suggestion_enabled: tokio::sync::Mutex<Option<bool>>,
    }

    async fn spawn_mock_rpc(state: Arc<MockState>) -> (String, tokio::task::JoinHandle<()>) {
        let app = Router::new().route(
            "/rpc",
            post(
                move |Json(req): Json<JsonRpcRequest>| {
                    let state = state.clone();
                    async move {
                        let resp = match req.method.as_str() {
                            "capabilities" => {
                                let mut methods = std::collections::BTreeMap::new();
                                methods.insert(
                                    Method::FlowSubmit.name().to_owned(),
                                    Method::FlowSubmit.capability(),
                                );
                                methods.insert(
                                    Method::FlowNudge.name().to_owned(),
                                    Method::FlowNudge.capability(),
                                );
                                if state.advertise_preview {
                                    methods.insert(
                                        Method::FlowPreviewBlock.name().to_owned(),
                                        Method::FlowPreviewBlock.capability(),
                                    );
                                    methods.insert(
                                        Method::FlowPreviewInteract.name().to_owned(),
                                        Method::FlowPreviewInteract.capability(),
                                    );
                                }
                                if state.advertise_prompt_suggestion_set {
                                    methods.insert(
                                        Method::SettingsPromptSuggestionSet.name().to_owned(),
                                        Method::SettingsPromptSuggestionSet.capability(),
                                    );
                                }
                                JsonRpcResponse::ok(
                                    req.id,
                                    serde_json::to_value(CapabilitiesResponse {
                                        protocol_revision: PROTOCOL_REVISION,
                                        schema_revision: SCHEMA_REVISION,
                                        host_generation: "gen-mock".into(),
                                        methods,
                                    })
                                    .unwrap(),
                                )
                            }
                            "flow.preview_block" => {
                                let n = state.preview_block_calls.fetch_add(1, Ordering::SeqCst) + 1;
                                let parsed: atman_proto::preview_artifact::ReadFlowPreviewBlock =
                                    serde_json::from_value(req.params.unwrap()).unwrap();
                                JsonRpcResponse::ok(
                                    req.id,
                                    serde_json::to_value(FlowPreviewBlockResponse {
                                        flow: parsed.flow,
                                        project_id: parsed.project_id,
                                        project_name: "demo".into(),
                                        topic_id: parsed.topic_id,
                                        topic_title: "Demo".into(),
                                        block: PreviewBlockDto {
                                            id: parsed.block_id,
                                            created_at: "2026-12-18T00:00:00Z".into(),
                                            kind: "markdown".into(),
                                            payload: json!({}),
                                        },
                                        interaction_token: Some(format!("tok-{n}")),
                                    })
                                    .unwrap(),
                                )
                            }
                            "flow.preview_interact" => {
                                state.preview_interact_calls.fetch_add(1, Ordering::SeqCst);
                                let parsed: atman_proto::preview_artifact::InteractFlowPreviewBlock =
                                    serde_json::from_value(req.params.unwrap()).unwrap();
                                if state.reject_token_field.load(Ordering::SeqCst) {
                                    JsonRpcResponse::err(
                                        req.id,
                                        JsonRpcError::invalid_params("Field 'token' is required"),
                                    )
                                } else if state.expire_first_token.load(Ordering::SeqCst)
                                    && parsed.interaction_token == "tok-1"
                                {
                                    JsonRpcResponse::err(
                                        req.id,
                                        JsonRpcError::application(
                                            "Preview capability token expired; reload the preview block",
                                        ),
                                    )
                                } else {
                                    *state.last_interact_req_id.lock().await =
                                        Some(parsed.request_id);
                                    JsonRpcResponse::ok(
                                        req.id,
                                        serde_json::to_value(FlowPreviewInteractResponse {
                                            flow: parsed.flow,
                                            request_id: parsed.request_id,
                                            accepted: true,
                                            delivery: "next_turn".into(),
                                            message_id: Uuid::now_v7(),
                                        })
                                        .unwrap(),
                                    )
                                }
                            }
                            "flow.submit" | "flow.nudge" => {
                                state.submit_calls.fetch_add(1, Ordering::SeqCst);
                                let parsed: SubmitFlowRequest =
                                    serde_json::from_value(req.params.unwrap()).unwrap();
                                *state.last_submit_text.lock().await = Some(parsed.user.text);
                                JsonRpcResponse::ok(
                                    req.id,
                                    serde_json::to_value(SubmitFlowResponse {
                                        flow: parsed.flow.clone(),
                                        request_id: parsed.request_id,
                                        acceptance: atman_proto::responses::FlowAcceptance {
                                            message_id: Uuid::now_v7(),
                                            receipt: FlowCursor {
                                                journal_id: parsed.flow.instance_id,
                                                sequence: 1,
                                                digest: "0".repeat(64),
                                            },
                                            disposition: atman_proto::responses::InputDisposition::Pending,
                                        },
                                    })
                                    .unwrap(),
                                )
                            }
                            "settings.prompt_suggestion.set" => {
                                state
                                    .prompt_suggestion_set_calls
                                    .fetch_add(1, Ordering::SeqCst);
                                let parsed: atman_proto::settings::PromptSuggestionSetting =
                                    serde_json::from_value(req.params.unwrap()).unwrap();
                                *state.last_prompt_suggestion_enabled.lock().await =
                                    Some(parsed.enabled);
                                JsonRpcResponse::ok(
                                    req.id,
                                    serde_json::to_value(parsed).unwrap(),
                                )
                            }
                            other => JsonRpcResponse::err(
                                req.id,
                                JsonRpcError::method_not_found(other),
                            ),
                        };
                        Json(resp)
                    }
                },
            ),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://{addr}"), task)
    }

    fn test_ticket(flow: &FlowAddress) -> atman_tui::control::ControlTicket {
        let flow_ref = FlowRef {
            session_id: flow.session_id.0.into(),
            instance_id: atman_rt::FlowInstanceId(flow.instance_id.into()),
        };
        atman_tui::control::ControlTicket {
            binding: ViewBinding {
                view_id: Uuid::now_v7(),
                revision: 1,
                flow: flow_ref.into(),
            },
            request_id: Uuid::now_v7(),
            history_head: Some(HistoryHead {
                branch: ConversationBranchId::random(),
                version: 1.into(),
            }),
        }
    }

    #[tokio::test]
    async fn remote_preview_interact_uses_rpc_caches_token_refreshes_on_expiry_and_falls_back() {
        let flow = FlowAddress {
            session_id: SessionId(Uuid::now_v7()),
            instance_id: Uuid::now_v7(),
        };

        // 1. Modern daemon: fetches token, reuses cache, refreshes once on expiry, and falls back when IDs are absent.
        let modern_state = Arc::new(MockState {
            advertise_preview: true,
            ..Default::default()
        });
        let (endpoint, server) = spawn_mock_rpc(modern_state.clone()).await;
        let client = HttpClient::new(&endpoint, "tok").unwrap();
        let tokens: PreviewTokenCache = Arc::new(tokio::sync::Mutex::new(HashMap::new()));

        let interaction = atman_tui::TuiPreviewInteraction {
            project_id: Some("proj_1".into()),
            topic_id: "demo".into(),
            block_id: Some("blk_1".into()),
            title: "Demo".into(),
            action: "ping".into(),
            delivery: PreviewInteractionDelivery::NextTurn,
            payload: json!({ "v": 1 }),
        };

        let t1 = test_ticket(&flow);
        preview_interact(&client, &flow, &t1, interaction.clone(), &tokens)
            .await
            .unwrap();
        assert_eq!(modern_state.preview_block_calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            modern_state.preview_interact_calls.load(Ordering::SeqCst),
            1
        );
        assert_eq!(
            *modern_state.last_interact_req_id.lock().await,
            Some(t1.request_id)
        );

        // Second call reuses cached token without hitting preview_block again.
        let t2 = test_ticket(&flow);
        preview_interact(&client, &flow, &t2, interaction.clone(), &tokens)
            .await
            .unwrap();
        assert_eq!(modern_state.preview_block_calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            modern_state.preview_interact_calls.load(Ordering::SeqCst),
            2
        );

        // Expire tok-1: cached call fails once with token error, refreshes to tok-2, and retries with same request_id.
        modern_state
            .expire_first_token
            .store(true, Ordering::SeqCst);
        let t3 = test_ticket(&flow);
        preview_interact(&client, &flow, &t3, interaction.clone(), &tokens)
            .await
            .unwrap();
        assert_eq!(modern_state.preview_block_calls.load(Ordering::SeqCst), 2);
        assert_eq!(
            modern_state.preview_interact_calls.load(Ordering::SeqCst),
            4
        );
        assert_eq!(
            *modern_state.last_interact_req_id.lock().await,
            Some(t3.request_id)
        );

        // Field validation error mentioning "token" must NOT trigger capability token refresh/retry.
        modern_state
            .reject_token_field
            .store(true, Ordering::SeqCst);
        let t3b = test_ticket(&flow);
        let err = preview_interact(&client, &flow, &t3b, interaction.clone(), &tokens)
            .await
            .expect_err("field validation error must fail without retry");
        assert!(err.to_string().contains("Field 'token' is required"));
        assert_eq!(modern_state.preview_block_calls.load(Ordering::SeqCst), 2);
        assert_eq!(
            modern_state.preview_interact_calls.load(Ordering::SeqCst),
            5
        );
        modern_state
            .reject_token_field
            .store(false, Ordering::SeqCst);

        // Missing block_id gracefully falls back to legacy submit.
        let mut no_ids = interaction.clone();
        no_ids.block_id = None;
        let t4 = test_ticket(&flow);
        preview_interact(&client, &flow, &t4, no_ids, &tokens)
            .await
            .unwrap();
        assert_eq!(modern_state.submit_calls.load(Ordering::SeqCst), 1);
        server.abort();

        // 2. Older daemon without flow.preview_interact falls back to legacy submit.
        let legacy_state = Arc::new(MockState {
            advertise_preview: false,
            ..Default::default()
        });
        let (legacy_endpoint, legacy_server) = spawn_mock_rpc(legacy_state.clone()).await;
        let legacy_client = HttpClient::new(&legacy_endpoint, "tok").unwrap();
        let legacy_tokens: PreviewTokenCache = Arc::new(tokio::sync::Mutex::new(HashMap::new()));
        let t5 = test_ticket(&flow);
        preview_interact(&legacy_client, &flow, &t5, interaction, &legacy_tokens)
            .await
            .unwrap();
        assert_eq!(legacy_state.preview_block_calls.load(Ordering::SeqCst), 0);
        assert_eq!(
            legacy_state.preview_interact_calls.load(Ordering::SeqCst),
            0
        );
        assert_eq!(legacy_state.submit_calls.load(Ordering::SeqCst), 1);
        let text = legacy_state.last_submit_text.lock().await.clone().unwrap();
        assert!(text.contains("\"type\":\"preview_interaction\""));
        assert!(text.contains("\"action\":\"ping\""));
        legacy_server.abort();
    }

    #[tokio::test]
    async fn remote_prompt_suggestion_setting_calls_rpc_and_reports_unsupported_hosts() {
        let flow = FlowRef {
            session_id: Uuid::now_v7().into(),
            instance_id: atman_runtime::flow_store::FlowInstanceId::now(),
        };
        let binding = atman_tui::control::ViewBinding {
            view_id: Uuid::now_v7(),
            revision: 1,
            flow: flow.into(),
        };
        let (host, mut incoming) = mpsc::unbounded_channel();
        let (sender, mut receipts) = atman_tui::control::ControlSender::for_flow(binding, host);

        let modern_state = Arc::new(MockState {
            advertise_prompt_suggestion_set: true,
            ..Default::default()
        });
        let (endpoint, server) = spawn_mock_rpc(modern_state.clone()).await;
        let client = HttpClient::new(&endpoint, "tok").unwrap();

        let req = atman_tui::settings::SettingsMutationRequest {
            id: Uuid::now_v7(),
            action: atman_tui::settings::SettingsMutation::PromptSuggestion { enabled: false },
        };
        sender
            .send_tracked(TuiControl::MutateSettings(req.clone()))
            .unwrap();
        let bound = incoming.try_recv().unwrap();
        let (refresh_tx, mut refresh_rx) = mpsc::channel(1);
        mutate_remote_prompt_suggestion(
            client,
            req.clone(),
            false,
            Some(refresh_tx),
            bound.replies,
        );
        let reply = receipts.recv().await.unwrap();
        let TuiCommand::SettingsMutationResult { request, result } = reply.command else {
            panic!("expected SettingsMutationResult");
        };
        assert_eq!(request.id, req.id);
        assert!(result.is_ok(), "{result:?}");
        assert!(refresh_rx.try_recv().is_ok());
        assert_eq!(
            modern_state
                .prompt_suggestion_set_calls
                .load(Ordering::SeqCst),
            1
        );
        assert_eq!(
            *modern_state.last_prompt_suggestion_enabled.lock().await,
            Some(false)
        );
        server.abort();

        let legacy_state = Arc::new(MockState {
            advertise_prompt_suggestion_set: false,
            ..Default::default()
        });
        let (legacy_endpoint, legacy_server) = spawn_mock_rpc(legacy_state.clone()).await;
        let legacy_client = HttpClient::new(&legacy_endpoint, "tok").unwrap();
        let legacy_req = atman_tui::settings::SettingsMutationRequest {
            id: Uuid::now_v7(),
            action: atman_tui::settings::SettingsMutation::PromptSuggestion { enabled: true },
        };
        sender
            .send_tracked(TuiControl::MutateSettings(legacy_req.clone()))
            .unwrap();
        let legacy_bound = incoming.try_recv().unwrap();
        mutate_remote_prompt_suggestion(
            legacy_client,
            legacy_req.clone(),
            true,
            None,
            legacy_bound.replies,
        );
        let legacy_reply = receipts.recv().await.unwrap();
        let TuiCommand::SettingsMutationResult { request, result } = legacy_reply.command else {
            panic!("expected SettingsMutationResult");
        };
        assert_eq!(request.id, legacy_req.id);
        let err = result.expect_err("legacy host without method should report clear error");
        assert!(err.contains("settings.prompt_suggestion.set"), "{err}");
        assert_eq!(
            legacy_state
                .prompt_suggestion_set_calls
                .load(Ordering::SeqCst),
            0
        );
        legacy_server.abort();
    }
}
