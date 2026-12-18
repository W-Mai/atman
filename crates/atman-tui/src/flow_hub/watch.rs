//! Watcher directory details use the same flow addresses and navigation actions.

use atman_proto::{
    directories::{
        FlowWatchersPage, WatchDirectoryPage, WatchDirectoryPosition, WatchEventRule, WatcherRow,
        WatcherSource, WatcherStatus,
    },
    flows::FlowAddress,
};
use atman_runtime::{
    flow_runtime::catalog::{
        FlowCatalogCursor, WatchCatalogEntry, WatchCatalogPage, WatchCatalogSnapshot,
    },
    flow_store::{
        FlowRef,
        watch_view::{WatchRecord, WatchRegistration},
    },
};
use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    Frame,
    layout::{Alignment, Rect},
    style::Style,
    widgets::Paragraph,
};
use uuid::Uuid;

use super::{
    Action, SelectedWatchPage, SelectedWatchRequest, WatchOrigin,
    page::{Row, RowKey},
};
use crate::{
    control::{RemoteHost, ViewAddress},
    keys::KeyAction,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteWatchOwner {
    pub host: RemoteHost,
    pub flow: FlowAddress,
}

impl RemoteWatchOwner {
    pub(super) fn flow_ref(&self) -> FlowRef {
        FlowRef {
            session_id: self.flow.session_id.0.into(),
            instance_id: atman_rt::FlowInstanceId(self.flow.instance_id.into()),
        }
    }

    fn address(&self) -> ViewAddress {
        ViewAddress::Remote {
            host: self.host.clone(),
            flow: self.flow_ref(),
        }
    }

    pub(super) fn request(&self) -> super::HubRequest {
        super::HubRequest::RemoteWatchers {
            owner: self.clone(),
            before: None,
        }
    }
}

pub(super) fn process_source(
    value: atman_proto::directories::WatcherProcess,
) -> atman_runtime::flow_store::process_watch::ProcessSource {
    use atman_proto::directories::WatcherProcessKind;
    use atman_runtime::flow_store::process_watch::ProcessSource;
    match value.kind {
        WatcherProcessKind::Bash => ProcessSource::Bash {
            handle: value.handle,
            incarnation: value.incarnation,
        },
        WatcherProcessKind::Terminal => ProcessSource::Terminal {
            handle: value.handle,
            incarnation: value.incarnation,
        },
    }
}

pub struct WatchDirectory {
    pub owner: FlowRef,
    pub title: String,
    scope: Scope,
}

enum Scope {
    Flow(WatchCatalogSnapshot),
    Catalog {
        after: Option<FlowCatalogCursor>,
        page: WatchCatalogPage,
    },
    RemoteFlow {
        owner: RemoteWatchOwner,
        before: Option<Uuid>,
        page: FlowWatchersPage,
    },
    RemoteCatalog {
        owner: RemoteWatchOwner,
        after: Option<WatchDirectoryPosition>,
        page: WatchDirectoryPage,
    },
    Selected(SelectedWatchPage),
}

impl WatchDirectory {
    pub fn flow(owner: FlowRef, snapshot: WatchCatalogSnapshot) -> Self {
        Self {
            owner,
            title: format!("WatchHub / {}", snapshot.title),
            scope: Scope::Flow(snapshot),
        }
    }

    pub fn catalog(
        owner: FlowRef,
        after: Option<FlowCatalogCursor>,
        page: WatchCatalogPage,
    ) -> Self {
        Self {
            owner,
            title: "WatchHub / All sessions".into(),
            scope: Scope::Catalog { after, page },
        }
    }

    pub(super) fn global(&self) -> bool {
        matches!(
            self.scope,
            Scope::Catalog { .. } | Scope::RemoteCatalog { .. } | Scope::Selected(_)
        )
    }

    pub fn selected(page: SelectedWatchPage) -> Self {
        Self {
            owner: page.request.origin.flow(),
            title: "WatchHub / Selected Hosts".into(),
            scope: Scope::Selected(page),
        }
    }

    pub(super) fn is_selected_catalog(&self) -> bool {
        matches!(self.scope, Scope::Selected(_))
    }

    pub fn remote_flow(
        owner: RemoteWatchOwner,
        before: Option<Uuid>,
        page: FlowWatchersPage,
    ) -> Self {
        Self {
            owner: owner.flow_ref(),
            title: format!("WatchHub / {} / {}", owner.host.alias, page.title),
            scope: Scope::RemoteFlow {
                owner,
                before,
                page,
            },
        }
    }

    pub fn remote_catalog(
        owner: RemoteWatchOwner,
        after: Option<WatchDirectoryPosition>,
        page: WatchDirectoryPage,
    ) -> Self {
        Self {
            owner: owner.flow_ref(),
            title: format!("WatchHub / {} / All sessions", owner.host.alias),
            scope: Scope::RemoteCatalog { owner, after, page },
        }
    }

    pub(super) fn remote(&self) -> Option<&RemoteWatchOwner> {
        match &self.scope {
            Scope::RemoteFlow { owner, .. } | Scope::RemoteCatalog { owner, .. } => Some(owner),
            _ => None,
        }
    }

    pub(super) fn toggle_scope(
        &self,
        hidden: Option<&std::collections::BTreeSet<String>>,
    ) -> super::HubRequest {
        if let Some(hidden) = hidden
            && !self.global()
        {
            let origin = self.remote().map_or_else(
                || WatchOrigin::Local(self.owner.clone()),
                |owner| WatchOrigin::Remote(owner.clone()),
            );
            return super::HubRequest::SelectedWatchCatalog(SelectedWatchRequest {
                origin,
                hidden: hidden.clone(),
                after: Vec::new(),
            });
        }
        match &self.scope {
            Scope::Selected(page) => page.request.origin.request(),
            Scope::RemoteFlow { owner, .. } => super::HubRequest::RemoteWatchCatalog {
                owner: owner.clone(),
                after: None,
            },
            Scope::RemoteCatalog { owner, .. } => owner.request(),
            Scope::Flow(_) => super::HubRequest::WatchCatalog {
                owner: self.owner.clone(),
                after: None,
            },
            Scope::Catalog { .. } => super::HubRequest::Watchers {
                owner: self.owner.clone(),
            },
        }
    }

    pub(super) fn first(&self) -> super::HubRequest {
        match &self.scope {
            Scope::Selected(page) => return page.first(),
            Scope::RemoteFlow { owner, .. } => return owner.request(),
            Scope::RemoteCatalog { owner, .. } => {
                return super::HubRequest::RemoteWatchCatalog {
                    owner: owner.clone(),
                    after: None,
                };
            }
            _ => {}
        }
        if self.global() {
            super::HubRequest::WatchCatalog {
                owner: self.owner.clone(),
                after: None,
            }
        } else {
            super::HubRequest::Watchers {
                owner: self.owner.clone(),
            }
        }
    }

    pub(super) fn next(&self) -> Option<super::HubRequest> {
        match &self.scope {
            Scope::Selected(page) => page.next(),
            Scope::Catalog { page, .. } => {
                page.next
                    .clone()
                    .map(|after| super::HubRequest::WatchCatalog {
                        owner: self.owner.clone(),
                        after: Some(after),
                    })
            }
            Scope::Flow(_) => None,
            Scope::RemoteFlow { owner, page, .. } => {
                page.next.map(|before| super::HubRequest::RemoteWatchers {
                    owner: owner.clone(),
                    before: Some(before),
                })
            }
            Scope::RemoteCatalog { owner, page, .. } => {
                page.next
                    .clone()
                    .map(|after| super::HubRequest::RemoteWatchCatalog {
                        owner: owner.clone(),
                        after: Some(after),
                    })
            }
        }
    }

    pub(super) fn merge_catalog_batch(&mut self, previous: &mut Self) -> Result<(), String> {
        match (&mut self.scope, &mut previous.scope) {
            (Scope::Selected(page), Scope::Selected(previous)) => page.merge(previous, true),
            _ => Err("Watch directory changed while Hosts were loading".into()),
        }
    }

    pub(super) fn append(&mut self, previous: Option<&mut Self>) -> Result<(), String> {
        if let Scope::Selected(page) = &mut self.scope {
            return page.append(previous.and_then(|previous| match &mut previous.scope {
                Scope::Selected(previous) => Some(previous),
                _ => None,
            }));
        }
        if let Scope::RemoteFlow {
            owner,
            before: Some(before),
            page,
        } = &mut self.scope
        {
            let Some(Self {
                scope:
                    Scope::RemoteFlow {
                        owner: old_owner,
                        page: old,
                        ..
                    },
                ..
            }) = previous
            else {
                return Err("Watcher page changed; refresh to restart".into());
            };
            if owner != old_owner || old.next != Some(*before) {
                return Err("Watcher page cursor changed; refresh to restart".into());
            }
            let batch = std::mem::replace(&mut page.records, std::mem::take(&mut old.records));
            page.records.extend(batch);
            return Ok(());
        }
        if let Scope::RemoteCatalog {
            owner,
            after: Some(after),
            page,
        } = &mut self.scope
        {
            let Some(Self {
                scope:
                    Scope::RemoteCatalog {
                        owner: old_owner,
                        page: old,
                        ..
                    },
                ..
            }) = previous
            else {
                return Err("Watcher catalog changed; refresh to restart".into());
            };
            if owner != old_owner || old.next.as_ref() != Some(after) {
                return Err("Watcher catalog cursor changed; refresh to restart".into());
            }
            let batch = std::mem::replace(&mut page.owners, std::mem::take(&mut old.owners));
            page.owners.extend(batch);
            page.failures.append(&mut old.failures);
            page.inspected += old.inspected;
            return Ok(());
        }
        let Scope::Catalog {
            after: Some(after),
            page,
        } = &mut self.scope
        else {
            return Ok(());
        };
        let Some(Self {
            owner,
            scope: Scope::Catalog { page: old, .. },
            ..
        }) = previous
        else {
            return Err("Watcher catalog changed; refresh to restart".into());
        };
        if owner != &self.owner || old.next.as_ref() != Some(after) {
            return Err("Watcher catalog cursor changed; refresh to restart".into());
        }
        let batch = std::mem::replace(&mut page.entries, std::mem::take(&mut old.entries));
        page.entries.extend(batch);
        page.inspected += old.inspected;
        Ok(())
    }

    pub fn snapshot(&self, owner: &FlowRef) -> Option<&WatchCatalogSnapshot> {
        match &self.scope {
            Scope::Flow(snapshot) => (owner == &self.owner).then_some(snapshot),
            Scope::Catalog { page, .. } => page.entries.iter().find_map(|entry| match entry {
                WatchCatalogEntry::Flow {
                    owner: actual,
                    snapshot: Ok(snapshot),
                    ..
                } if actual == owner => Some(snapshot),
                _ => None,
            }),
            Scope::RemoteFlow { .. } | Scope::RemoteCatalog { .. } | Scope::Selected(_) => None,
        }
    }

    pub(super) fn refresh_owner(&mut self, incoming: &mut Self) -> Result<(), String> {
        let Scope::Catalog { page, .. } = &mut self.scope else {
            return Err("Watcher catalog is not open".into());
        };
        let Scope::Flow(fresh) = &mut incoming.scope else {
            return Err("Expected an owning Flow snapshot".into());
        };
        let entry = page
            .entries
            .iter_mut()
            .find_map(|entry| match entry {
                WatchCatalogEntry::Flow {
                    owner, snapshot, ..
                } if owner == &incoming.owner => Some(snapshot),
                _ => None,
            })
            .ok_or_else(|| "Watcher owner is no longer in this catalog".to_string())?;
        let Ok(old) = entry else {
            return Err("Watcher owner snapshot is unavailable; refresh to restart".into());
        };
        std::mem::swap(old, fresh);
        Ok(())
    }

    pub(super) fn total(&self) -> usize {
        match &self.scope {
            Scope::Selected(page) => page.total(),
            Scope::Flow(snapshot) => snapshot.records.len() + snapshot.remote_mesh.len(),
            Scope::RemoteFlow { page, .. } => page.records.len(),
            Scope::RemoteCatalog { page, .. } => page.owners.iter().map(|owner| owner.total).sum(),
            Scope::Catalog { page, .. } => page
                .entries
                .iter()
                .map(|entry| match entry {
                    WatchCatalogEntry::Flow {
                        snapshot: Ok(snapshot),
                        ..
                    } => snapshot.records.len() + snapshot.remote_mesh.len(),
                    _ => 0,
                })
                .sum(),
        }
    }

    pub(super) fn status(&self, matches: usize, compact: bool) -> String {
        match &self.scope {
            Scope::Selected(page) => page.status(matches),
            Scope::RemoteFlow { .. } => {
                format!("{} subscriptions · {matches} matches", self.total())
            }
            Scope::RemoteCatalog { page, .. } => format!(
                "{} checked / {} sessions · {} errors · {matches} matches",
                page.inspected,
                page.total_sessions,
                page.failures.len()
            ),
            Scope::Flow(_) if compact => format!("{} subs · {matches} matches", self.total()),
            Scope::Flow(_) => format!(
                "Recorded snapshot · {} subscriptions · {matches} matches",
                self.total()
            ),
            Scope::Catalog { page, .. } => {
                let errors = page
                    .entries
                    .iter()
                    .filter(|entry| {
                        !matches!(
                            entry,
                            WatchCatalogEntry::Flow {
                                snapshot: Ok(_),
                                ..
                            }
                        )
                    })
                    .count();
                let remaining = if page.next.is_some() {
                    "More PgDn"
                } else {
                    "End"
                };
                let summary = format!("{remaining} · {} subs · {errors} errors", self.total());
                if compact {
                    summary
                } else {
                    format!(
                        "{summary} · {matches} matches · {} checked / {} sessions",
                        page.inspected, page.total_sessions
                    )
                }
            }
        }
    }

    pub(super) fn rows(&self) -> Vec<Row> {
        match &self.scope {
            Scope::Selected(page) => page.rows(),
            Scope::Flow(snapshot) => rows(&self.owner, snapshot, None),
            Scope::RemoteFlow { owner, page, .. } => page.records.iter().map(|row| {
                let (kind, status, source, condition) = remote_summary(row);
                let (title, detail) = if let Some(meta) = &row.remote_mesh {
                    let mode = if row.definition.once { "Once" } else { "Continuous" };
                    let fires = format_fires(meta.fires_count, meta.max_fires);
                    let host = clean_host(&meta.host);
                    let mut parts = vec![
                        condition,
                        format!("{} matched", row.matched),
                        format!("{} pending", row.pending),
                        format!("fires {fires}"),
                        format!("cooldown {}", format_cooldown_ms(meta.cooldown_ms)),
                        format!("from {source}"),
                    ];
                    if let Some(err) = meta
                        .last_error
                        .as_deref()
                        .map(clean_single_line)
                        .filter(|s| !s.is_empty())
                    {
                        parts.push(format!("error: {err}"));
                    }
                    (
                        format!("{kind} · {status} · {mode} · @{host}"),
                        parts.join(" · "),
                    )
                } else {
                    (
                        format!("{kind} · {status} · {}", if row.definition.once { "once" } else { "persistent" }),
                        format!("{condition} · {} matched · {} pending · {} input committed · from {source}", row.matched, row.pending, row.input_committed),
                    )
                };
                Row {
                    key: RowKey::RemoteWatcher { owner: owner.clone(), id: row.definition.id },
                    title,
                    detail,
                    action: Action::None,
                }
            }).collect(),
            Scope::RemoteCatalog { owner, page, .. } => {
                let host_alias = clean_single_line(&owner.host.alias);
                page.owners.iter().map(|row| {
                    let target = RemoteWatchOwner { host: owner.host.clone(), flow: row.owner.clone() };
                    Row {
                        key: RowKey::RemoteWatchOwner(target.clone()),
                        title: clean_single_line(&row.title),
                        detail: format!("{host_alias} · {} active / {} subscriptions", row.active, row.total),
                        action: Action::Load(target.request()),
                    }
                }).chain(page.failures.iter().map(|reason| Row {
                    key: RowKey::RemoteWatchFailure { host: owner.host.clone(), reason: reason.clone() },
                    title: format!("{host_alias} · unavailable"),
                    detail: clean_single_line(reason),
                    action: Action::None,
                })).collect()
            }
            Scope::Catalog { page, .. } => page
                .entries
                .iter()
                .flat_map(|entry| match entry {
                    WatchCatalogEntry::Flow {
                        owner,
                        session_title,
                        snapshot: Ok(snapshot),
                    } => rows(
                        owner,
                        snapshot,
                        Some(session_title.as_deref().unwrap_or("Untitled session")),
                    ),
                    WatchCatalogEntry::Flow {
                        owner,
                        snapshot: Err(error),
                        ..
                    } => vec![Row {
                        key: RowKey::WatchFailure {
                            session: owner.session_id.0,
                            flow: Some(owner.instance_id.clone()),
                        },
                        title: "Unavailable Flow".into(),
                        detail: format!("{error} · {}/{}", owner.session_id, owner.instance_id),
                        action: Action::None,
                    }],
                    WatchCatalogEntry::SessionUnavailable { session_id, error } => vec![Row {
                        key: RowKey::WatchFailure {
                            session: *session_id,
                            flow: None,
                        },
                        title: "Unavailable session".into(),
                        detail: format!("{error} · {session_id}"),
                        action: Action::None,
                    }],
                })
                .collect(),
        }
    }
}

fn clean_single_line(raw: &str) -> String {
    crate::history::summary::clean_text(raw)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn clean_host(raw: &str) -> String {
    clean_single_line(raw).trim_start_matches('@').to_owned()
}

fn clean_target_handle(raw: &str) -> String {
    let cleaned = clean_single_line(raw);
    format!("@{}", cleaned.trim_start_matches('@'))
}

fn format_cooldown_ms(ms: u64) -> String {
    if ms == 0 {
        "0ms".into()
    } else if ms < 1_000 {
        format!("{ms}ms")
    } else if ms < 60_000 {
        if ms % 1_000 == 0 {
            format!("{}s", ms / 1_000)
        } else {
            format!("{:.1}s", ms as f64 / 1_000.0)
        }
    } else {
        let mins = ms / 60_000;
        let secs = (ms % 60_000) / 1_000;
        if secs == 0 {
            format!("{mins}m")
        } else {
            format!("{mins}m {secs}s")
        }
    }
}

fn format_fires(fires_count: u64, max_fires: Option<u64>) -> String {
    match max_fires {
        Some(max) => format!("{fires_count} / {max}"),
        None => fires_count.to_string(),
    }
}

fn format_unix_ms_local(ms: u64) -> String {
    chrono::DateTime::from_timestamp_millis(ms as i64).map_or_else(
        || ms.to_string(),
        |dt| {
            dt.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M:%S %:z")
                .to_string()
        },
    )
}

fn mesh_summary(
    mesh: &atman_runtime::remote_host::PersistedMeshWatcher,
) -> (&'static str, &'static str, String, String) {
    use atman_runtime::remote_host::{MeshFlowWatchEvent, MeshWatchTarget, MeshWatcherStatus};

    let status = match mesh.status {
        MeshWatcherStatus::Active => "Active",
        MeshWatcherStatus::Matched => "Matched",
        MeshWatcherStatus::Cancelled => "Cancelled",
        MeshWatcherStatus::Expired => "Expired",
        MeshWatcherStatus::Exited => "Exited",
        MeshWatcherStatus::SourceClosed => "Source closed",
    };
    let target = clean_target_handle(&mesh.display_handle());
    let clean_pattern = mesh
        .pattern
        .as_deref()
        .map(clean_single_line)
        .filter(|s| !s.is_empty());
    match &mesh.target {
        MeshWatchTarget::Flow { event, .. } => {
            let condition = match event {
                MeshFlowWatchEvent::FinalAnswer => match clean_pattern {
                    Some(pat) => format!("Answer contains: {pat}"),
                    None => "Final answers".into(),
                },
                MeshFlowWatchEvent::TurnCompleted { turn } => turn.map_or_else(
                    || "Turn completed".into(),
                    |turn| format!("Turn completed: {turn}"),
                ),
                MeshFlowWatchEvent::InstanceClosed => "Flow closed".into(),
            };
            ("Remote flow", status, target, condition)
        }
        MeshWatchTarget::Terminal { label, .. } => {
            let clean_label = clean_single_line(label);
            let condition = match (clean_pattern, clean_label.is_empty()) {
                (Some(pat), false) => format!("{pat} ({clean_label})"),
                (Some(pat), true) => pat,
                (None, false) => format!("Terminal exit ({clean_label})"),
                (None, true) => "Terminal exit".into(),
            };
            ("Remote terminal", status, target, condition)
        }
    }
}

fn remote_summary(row: &WatcherRow) -> (&'static str, &'static str, String, String) {
    let status = match row.status {
        WatcherStatus::Active => "Active",
        WatcherStatus::Matched => "Matched",
        WatcherStatus::Cancelled => "Cancelled",
        WatcherStatus::Expired => "Expired",
        WatcherStatus::SourceClosed => "Source closed",
        WatcherStatus::Exited => "Exited",
        WatcherStatus::SourceLost => "Source lost",
        WatcherStatus::HistoryGap => "History gap",
    };
    if let Some(meta) = &row.remote_mesh {
        let kind = if meta.target_kind == "terminal" {
            "Remote terminal"
        } else {
            "Remote flow"
        };
        let target = clean_target_handle(&meta.target);
        let clean_event = meta
            .event
            .as_deref()
            .map(clean_single_line)
            .filter(|s| !s.is_empty());
        let raw_pattern = match &row.definition.source {
            WatcherSource::Process { pattern, .. } => {
                let cleaned = clean_single_line(pattern);
                (!cleaned.is_empty()).then_some(cleaned)
            }
            _ => None,
        };
        let condition = if meta.target_kind == "flow" {
            let explicit_pattern =
                raw_pattern.filter(|p| clean_event.as_deref() != Some(p.as_str()));
            match clean_event.as_deref() {
                Some("final_answer") => match explicit_pattern {
                    Some(pat) => format!("Answer contains: {pat}"),
                    None => "Final answers".into(),
                },
                Some("turn_completed") => "Turn completed".into(),
                Some("instance_closed") => "Flow closed".into(),
                Some(other) => other.replace('_', " "),
                None => explicit_pattern.unwrap_or_else(|| "Remote flow".into()),
            }
        } else {
            raw_pattern.unwrap_or_else(|| "Terminal exit".into())
        };
        return (kind, status, target, condition);
    }
    match &row.definition.source {
        WatcherSource::Flow { source, filter } => {
            let description = match filter {
                WatchEventRule::FinalAnswers => "Final answers".into(),
                WatchEventRule::AnswerContains { text } => {
                    format!("Answer contains: {}", clean_single_line(text))
                }
                WatchEventRule::AnswersExceptTurn { turn } => {
                    format!("Final answers except turn {turn}")
                }
                WatchEventRule::TurnCompleted { turn } => turn.map_or_else(
                    || "Turn completed".into(),
                    |turn| format!("Turn completed: {turn}"),
                ),
                WatchEventRule::InstanceClosed => "Flow closed".into(),
            };
            (
                "Flow",
                status,
                format!("{}/{}", source.session_id.0, source.instance_id),
                description,
            )
        }
        WatcherSource::Process { source, pattern } => (
            "Process",
            status,
            clean_single_line(&source.handle),
            clean_single_line(pattern),
        ),
    }
}

fn rows(owner: &FlowRef, snapshot: &WatchCatalogSnapshot, session_title: Option<&str>) -> Vec<Row> {
    let prefix = session_title
        .map(|title| format!("{title} / {} · ", snapshot.title))
        .unwrap_or_default();
    let mut out: Vec<Row> = snapshot
        .records
        .iter()
        .map(|record| {
            let (kind, status, once, condition) = summary(record);
            let p = &record.progress;
            let source = match &record.registration {
                WatchRegistration::Flow(record) => format!(
                    "{}/{}",
                    record.subscription.source.session_id, record.subscription.source.instance_id
                ),
                WatchRegistration::Process(record) => record.watch.source.handle().into(),
            };
            Row {
                key: RowKey::Watcher {
                    owner: owner.clone(),
                    id: record.registration.id(),
                },
                title: format!(
                    "{prefix}{kind} · {status} · {}",
                    if once { "once" } else { "persistent" }
                ),
                detail: format!(
                    "{condition} · {} matched · {} pending · {} input committed · {} cancelled · from {source} · to {}/{} · {}",
                    p.matched,
                    p.pending,
                    p.input_committed,
                    p.cancelled,
                    owner.session_id,
                    owner.instance_id,
                    record.registration.id()
                ),
                action: Action::None,
            }
        })
        .collect();
    out.extend(snapshot.remote_mesh.iter().map(|mesh| {
        let (kind, status, target, condition) = mesh_summary(mesh);
        let mode = if mesh.once { "Once" } else { "Continuous" };
        let fires = format_fires(mesh.fires_count, mesh.max_fires);
        let mut detail_parts = vec![
            condition,
            format!("{} matched", mesh.matched_total),
            format!("{} pending", mesh.pending_coalesced_count()),
            format!("fires {fires}"),
            format!("cooldown {}", format_cooldown_ms(mesh.cooldown_ms)),
            format!("from {target}"),
            format!("to {}/{}", owner.session_id, owner.instance_id),
            mesh.watch_id.to_string(),
        ];
        if let Some(last_match) = mesh.last_matched_at_unix_ms {
            detail_parts.push(format!("last match {}", format_unix_ms_local(last_match)));
        }
        if let Some(err) = mesh
            .last_error
            .as_deref()
            .map(clean_single_line)
            .filter(|s| !s.is_empty())
        {
            detail_parts.push(format!("error: {err}"));
        }
        let host = clean_host(&mesh.entry.alias);
        Row {
            key: RowKey::Watcher {
                owner: owner.clone(),
                id: mesh.watch_id,
            },
            title: format!("{prefix}{kind} · {status} · {mode} · @{host}"),
            detail: detail_parts.join(" · "),
            action: Action::None,
        }
    }));
    out
}

pub(crate) fn summary(record: &WatchRecord) -> (&'static str, String, bool, String) {
    use atman_runtime::flow_store::{
        process_watch::ProcessWatchStatus,
        subscription::{FlowEventFilter, SubscriptionStatus},
    };
    match &record.registration {
        WatchRegistration::Flow(record) => (
            "Flow",
            match record.status {
                SubscriptionStatus::Active => "Active",
                SubscriptionStatus::Matched => "Matched",
                SubscriptionStatus::Cancelled => "Cancelled",
                SubscriptionStatus::Expired => "Expired",
                SubscriptionStatus::SourceClosed => "Source closed",
            }
            .into(),
            record.subscription.once,
            match &record.subscription.filter {
                FlowEventFilter::FinalAnswers => "Final answers".into(),
                FlowEventFilter::AnswerContains(pattern) => format!("Answer contains: {pattern}"),
                FlowEventFilter::AnswersExceptTurn(turn) => {
                    format!("Final answers except turn {turn}")
                }
                FlowEventFilter::TurnCompleted { turn } => turn.as_ref().map_or_else(
                    || "Turn completed".into(),
                    |turn| format!("Turn completed: {turn}"),
                ),
                FlowEventFilter::InstanceClosed => "Flow closed".into(),
            },
        ),
        WatchRegistration::Process(record) => (
            "Process",
            match record.status {
                ProcessWatchStatus::Active => "Active",
                ProcessWatchStatus::Matched => "Matched",
                ProcessWatchStatus::Cancelled => "Cancelled",
                ProcessWatchStatus::Exited => "Exited",
                ProcessWatchStatus::SourceLost => "Source lost",
                ProcessWatchStatus::HistoryGap => "History gap",
                ProcessWatchStatus::Expired => "Expired",
            }
            .into(),
            record.watch.once,
            record.watch.pattern.clone(),
        ),
    }
}

#[derive(Default)]
pub(super) struct Details {
    pub id: Option<Uuid>,
    pub owner: Option<FlowRef>,
    remote: Option<RemoteWatchOwner>,
    scroll: usize,
    selected: usize,
    targets: Vec<(&'static str, Action)>,
    hits: Vec<(Rect, usize)>,
    back: Rect,
    back_hovered: bool,
    hovered: Option<usize>,
}

impl Details {
    pub fn feedback(&mut self) {
        self.scroll = 0;
    }
    pub fn open(&mut self, owner: FlowRef, id: Uuid) {
        *self = Self {
            id: Some(id),
            owner: Some(owner),
            ..Self::default()
        };
    }

    pub fn open_remote(&mut self, owner: RemoteWatchOwner, id: Uuid) {
        self.open(owner.flow_ref(), id);
        self.remote = Some(owner);
    }

    pub fn key(&mut self, key: KeyAction) -> Action {
        match key {
            KeyAction::Escape => self.id = None,
            KeyAction::HistoryDown => self.scroll = self.scroll.saturating_add(1),
            KeyAction::HistoryUp => self.scroll = self.scroll.saturating_sub(1),
            KeyAction::PageDown => self.scroll = self.scroll.saturating_add(10),
            KeyAction::PageUp => self.scroll = self.scroll.saturating_sub(10),
            KeyAction::Tab => self.selected = (self.selected + 1) % self.targets.len().max(1),
            KeyAction::BackTab => {
                let count = self.targets.len().max(1);
                self.selected = (self.selected + count - 1) % count;
            }
            KeyAction::Delete => {
                if let Some((_, action)) = self.targets.iter().find(|(_, action)| {
                    matches!(
                        action,
                        Action::CancelWatcher { .. } | Action::CancelRemoteWatcher { .. }
                    )
                }) {
                    return action.clone();
                }
            }
            KeyAction::Char('e') => {
                if let Some((_, action)) = self.targets.iter().find(|(_, action)| {
                    matches!(
                        action,
                        Action::EditWatcher { .. } | Action::EditRemoteWatcher { .. }
                    )
                }) {
                    return action.clone();
                }
            }
            KeyAction::Submit | KeyAction::ToggleLastTool => {
                if let Some((_, action)) = self.targets.get(self.selected) {
                    return if key == KeyAction::Submit {
                        action.clone()
                    } else {
                        match action {
                            Action::Focus(target) => Action::Float(target.clone()),
                            _ => Action::None,
                        }
                    };
                }
            }
            _ => {}
        }
        Action::None
    }

    pub fn mouse(&mut self, event: MouseEvent) -> Action {
        let point = (event.column, event.row).into();
        self.back_hovered = self.back.contains(point);
        self.hovered = self
            .hits
            .iter()
            .find(|(rect, _)| rect.contains(point))
            .map(|(_, index)| *index);
        match event.kind {
            MouseEventKind::Down(MouseButton::Left) if self.back.contains(point) => {
                self.key(KeyAction::Escape)
            }
            MouseEventKind::Down(MouseButton::Left) => {
                if let Some(index) = self.hovered {
                    self.selected = index;
                    self.key(KeyAction::Submit)
                } else {
                    Action::None
                }
            }
            MouseEventKind::ScrollDown => self.key(KeyAction::HistoryDown),
            MouseEventKind::ScrollUp => self.key(KeyAction::HistoryUp),
            _ => Action::None,
        }
    }

    pub fn render(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        directory: &WatchDirectory,
        pending: bool,
        error: Option<&str>,
    ) {
        self.targets.clear();
        self.hits.clear();
        self.back = Rect::default();
        if let Some(remote) = self.remote.clone() {
            let Scope::RemoteFlow { owner, page, .. } = &directory.scope else {
                self.id = None;
                return;
            };
            let Some(row) = page
                .records
                .iter()
                .find(|row| remote == *owner && Some(row.definition.id) == self.id)
            else {
                self.id = None;
                return;
            };
            self.remote_record(frame, area, owner, row, pending, error);
            return;
        }
        let Some(owner) = self.owner.clone() else {
            self.id = None;
            return;
        };
        let Some(snapshot) = directory.snapshot(&owner) else {
            self.id = None;
            return;
        };
        if let Some(mesh) = snapshot
            .remote_mesh
            .iter()
            .find(|mesh| Some(mesh.watch_id) == self.id)
        {
            self.local_remote_mesh_record(frame, area, &owner, mesh, pending, error);
            return;
        }
        let Some(record) = snapshot
            .records
            .iter()
            .find(|record| Some(record.registration.id()) == self.id)
        else {
            self.id = None;
            return;
        };
        self.targets
            .push(("Recipient", Action::Focus(owner.clone().into())));
        let (kind, status, once, condition) = summary(record);
        let mut text = vec![
            format!(
                "{kind} · {status} · {}",
                if once { "once" } else { "persistent" }
            ),
            String::new(),
            format!("Subscription: {}", record.registration.id()),
            format!("Recipient: {}/{}", owner.session_id, owner.instance_id),
            format!("Condition: {condition}"),
        ];
        let (registered, expiry, position) = match &record.registration {
            WatchRegistration::Flow(record) => {
                let source = &record.subscription.source;
                text.push(format!(
                    "Source: {}/{}",
                    source.session_id, source.instance_id
                ));
                self.targets
                    .push(("Source", Action::Focus(source.clone().into())));
                (
                    record.registered_at,
                    record.subscription.expires_at,
                    format!("Source cursor: {}", record.cursor),
                )
            }
            WatchRegistration::Process(record) => {
                use atman_runtime::flow_store::process_watch::ProcessSource;
                let (kind, handle, incarnation) = match &record.watch.source {
                    ProcessSource::Bash {
                        handle,
                        incarnation,
                    } => ("Bash", handle, incarnation),
                    ProcessSource::Terminal {
                        handle,
                        incarnation,
                    } => ("Terminal", handle, incarnation),
                };
                text.push(format!("Source: {kind} / {handle}"));
                text.push(format!("Process incarnation: {incarnation}"));
                (
                    record.registered_at,
                    record.watch.expires_at,
                    format!("Registered after source position: {}", record.started_after),
                )
            }
        };
        let active = match &record.registration {
            WatchRegistration::Flow(record) => {
                record.status == atman_runtime::flow_store::subscription::SubscriptionStatus::Active
            }
            WatchRegistration::Process(record) => {
                record.status
                    == atman_runtime::flow_store::process_watch::ProcessWatchStatus::Active
            }
        };
        if active {
            self.targets.push((
                "Edit E",
                if pending {
                    Action::None
                } else {
                    Action::EditWatcher {
                        owner: owner.clone(),
                        expected: (&record.registration).into(),
                    }
                },
            ));
            self.targets.push((
                "Cancel Del",
                if pending {
                    Action::None
                } else {
                    Action::CancelWatcher {
                        owner: owner.clone(),
                        id: record.registration.id(),
                    }
                },
            ));
        }
        if let Some(error) = error {
            text.insert(0, format!("Failed: {error}"));
        } else if pending {
            text.insert(0, "Waiting for host acknowledgement…".into());
        }
        let local = |value: chrono::DateTime<chrono::Utc>| {
            value
                .with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M:%S %:z")
                .to_string()
        };
        text.extend([
            format!("Registered: {}", local(registered)),
            format!(
                "Expires: {}",
                expiry.map_or_else(|| "No deadline".into(), local)
            ),
            position,
            String::new(),
        ]);
        let p = &record.progress;
        text.extend([
            format!("Matches: {}", p.matched),
            format!("Pending: {}", p.pending),
            format!("Input committed: {}", p.input_committed),
            format!("Cancelled: {}", p.cancelled),
            "Input commitment does not mean processing completed.".into(),
            String::new(),
        ]);
        if let Some(last) = &p.last_delivery {
            text.push(format!(
                "Last notification: {} · {}",
                last.event,
                local(last.accepted_at)
            ));
            text.push(format!("Message: {}", last.message_id));
        }
        text.push(format!(
            "Recorded snapshot · journal {} · commit {} · trailing bytes {}",
            snapshot.cursor.journal_id, snapshot.cursor.sequence, snapshot.trailing_bytes
        ));
        text.push("Reading does not start execution or consume notifications.".into());
        self.paint(frame, area, text);
    }

    fn local_remote_mesh_record(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        owner: &FlowRef,
        mesh: &atman_runtime::remote_host::PersistedMeshWatcher,
        pending: bool,
        error: Option<&str>,
    ) {
        use atman_runtime::remote_host::{MeshFlowWatchEvent, MeshWatchTarget};

        self.targets
            .push(("Recipient", Action::Focus(owner.clone().into())));
        if mesh.status.is_active() {
            self.targets.push((
                "Cancel Del",
                if pending {
                    Action::None
                } else {
                    Action::CancelWatcher {
                        owner: owner.clone(),
                        id: mesh.watch_id,
                    }
                },
            ));
        }
        let (kind, status, target, condition) = mesh_summary(mesh);
        let mode = if mesh.once { "Once" } else { "Continuous" };
        let host = clean_host(&mesh.entry.alias);
        let mut text = vec![
            format!("{kind} · {status} · {mode}"),
            String::new(),
            format!("Subscription: {}", mesh.watch_id),
            format!("Recipient: {}/{}", owner.session_id, owner.instance_id),
            format!("Host: @{host}"),
            format!("Target: {target}"),
            format!("Condition: {condition}"),
        ];
        match &mesh.target {
            MeshWatchTarget::Flow { event, .. } => {
                let event_label = match event {
                    MeshFlowWatchEvent::FinalAnswer => "final_answer",
                    MeshFlowWatchEvent::TurnCompleted { .. } => "turn_completed",
                    MeshFlowWatchEvent::InstanceClosed => "instance_closed",
                };
                text.push(format!("Event: {event_label}"));
            }
            MeshWatchTarget::Terminal { label, .. } => {
                let clean_label = clean_single_line(label);
                if !clean_label.is_empty() {
                    text.push(format!("Terminal: {clean_label}"));
                }
            }
        }
        if let Some(pattern) = mesh
            .pattern
            .as_deref()
            .map(clean_single_line)
            .filter(|s| !s.is_empty())
        {
            text.push(format!("Pattern: {pattern}"));
        }
        text.extend([
            format!(
                "Registered: {}",
                format_unix_ms_local(mesh.registered_at_unix_ms)
            ),
            format!(
                "Expires: {}",
                mesh.expires_at_unix_ms
                    .map_or_else(|| "No deadline".into(), format_unix_ms_local)
            ),
            format!("Cooldown: {}", format_cooldown_ms(mesh.cooldown_ms)),
            String::new(),
            format!("Matches: {}", mesh.matched_total),
            format!("Fires: {}", format_fires(mesh.fires_count, mesh.max_fires)),
            format!(
                "Pending: {}{}",
                mesh.pending_coalesced_count(),
                if mesh.pending_coalesced_gap_detected() {
                    " (gap detected)"
                } else {
                    ""
                }
            ),
        ]);
        if let Some(last_match) = mesh.last_matched_at_unix_ms {
            text.push(format!("Last match: {}", format_unix_ms_local(last_match)));
        }
        if let Some(last_error) = mesh
            .last_error
            .as_deref()
            .map(clean_single_line)
            .filter(|s| !s.is_empty())
        {
            text.push(format!("Last error: {last_error}"));
        }
        text.push(String::new());
        text.push(
            "Remote mesh watchers are read-only in WatchHub; cancel and re-register to change settings."
                .into(),
        );
        if let Some(error) = error.map(clean_single_line).filter(|s| !s.is_empty()) {
            text.insert(0, format!("Failed: {error}"));
        } else if pending {
            text.insert(0, "Waiting for host acknowledgement…".into());
        }
        self.paint(frame, area, text);
    }

    fn remote_record(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        owner: &RemoteWatchOwner,
        row: &WatcherRow,
        pending: bool,
        error: Option<&str>,
    ) {
        let (kind, status, source, condition) = remote_summary(row);
        let owner_alias = clean_single_line(&owner.host.alias);
        let registered = clean_single_line(&row.registered_at);
        let expires = row
            .definition
            .expires_at
            .as_deref()
            .map(clean_single_line)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "No deadline".into());
        let mut text = if let Some(meta) = &row.remote_mesh {
            let mode = if row.definition.once {
                "Once"
            } else {
                "Continuous"
            };
            let host = clean_host(&meta.host);
            let mut lines = vec![
                format!("{owner_alias} · {kind} · {status} · {mode}"),
                format!("Subscription: {}", row.definition.id),
                format!(
                    "Recipient: {}/{}",
                    owner.flow.session_id.0, owner.flow.instance_id
                ),
                format!("Host: @{host}"),
                format!("Source: {source}"),
                format!("Condition: {condition}"),
            ];
            if let Some(event) = meta
                .event
                .as_deref()
                .map(clean_single_line)
                .filter(|s| !s.is_empty())
            {
                lines.push(format!("Event: {event}"));
            }
            lines.extend([
                format!("Registered: {registered}"),
                format!("Expires: {expires}"),
                format!("Cooldown: {}", format_cooldown_ms(meta.cooldown_ms)),
                String::new(),
                format!("Matches: {}", row.matched),
                format!("Fires: {}", format_fires(meta.fires_count, meta.max_fires)),
                format!("Pending: {}", row.pending),
                format!("Input committed: {}", row.input_committed),
                format!("Cancelled: {}", row.cancelled),
            ]);
            if let Some(last_match) = meta
                .last_matched_at
                .as_deref()
                .map(clean_single_line)
                .filter(|s| !s.is_empty())
            {
                lines.push(format!("Last match: {last_match}"));
            }
            if let Some(last_error) = meta
                .last_error
                .as_deref()
                .map(clean_single_line)
                .filter(|s| !s.is_empty())
            {
                lines.push(format!("Last error: {last_error}"));
            }
            lines
        } else {
            vec![
                format!("{owner_alias} · {kind} · {status}"),
                format!("Subscription: {}", row.definition.id),
                format!(
                    "Recipient: {}/{}",
                    owner.flow.session_id.0, owner.flow.instance_id
                ),
                format!("Source: {source}"),
                format!("Condition: {condition}"),
                format!("Registered: {registered}"),
                format!("Expires: {expires}"),
                String::new(),
                format!("Matches: {}", row.matched),
                format!("Pending: {}", row.pending),
                format!("Input committed: {}", row.input_committed),
                format!("Cancelled: {}", row.cancelled),
            ]
        };
        if let Some(last) = row
            .last_event
            .as_deref()
            .map(clean_single_line)
            .filter(|s| !s.is_empty())
        {
            text.push(format!("Last notification: {last}"));
        }
        if let Some(error) = error.map(clean_single_line).filter(|s| !s.is_empty()) {
            text.insert(0, error);
        } else if pending {
            text.insert(0, "Waiting for host acknowledgement…".into());
        }
        self.targets
            .push(("Recipient", Action::Focus(owner.address())));
        if row.remote_mesh.is_none()
            && let WatcherSource::Flow { source, .. } = &row.definition.source
        {
            let source = RemoteWatchOwner {
                host: owner.host.clone(),
                flow: source.clone(),
            };
            self.targets
                .push(("Source", Action::Focus(source.address())));
        }
        if row.status == WatcherStatus::Active {
            if row.remote_mesh.is_none() {
                self.targets.push((
                    "Edit E",
                    if pending {
                        Action::None
                    } else {
                        Action::EditRemoteWatcher {
                            owner: owner.clone(),
                            expected: row.definition.clone(),
                        }
                    },
                ));
            }
            self.targets.push((
                "Cancel Del",
                if pending {
                    Action::None
                } else {
                    Action::CancelRemoteWatcher {
                        owner: owner.clone(),
                        id: row.definition.id,
                    }
                },
            ));
        }
        self.paint(frame, area, text);
    }

    fn paint(&mut self, frame: &mut Frame, area: Rect, text: Vec<String>) {
        if area.width < 40 || area.height < 16 {
            frame.render_widget(Paragraph::new("WatchHub needs 40×16 · Esc back"), area);
            return;
        }
        let t = crate::theme::theme();
        let width = area.width.saturating_sub(4).min(100);
        let left = area.x + (area.width - width) / 2;
        let top = area.y + 1;
        let bottom = area.bottom() - 1;
        let fg = Style::default().fg(t.heading.into());
        let muted = Style::default().fg(t.meta_fg.into());
        frame.render_widget(
            Paragraph::new("WatchHub / Details").style(fg),
            Rect::new(left, top, width - 12, 1),
        );
        self.back = Rect::new(left + width - 10, top, 10, 3);
        frame.render_widget(
            Paragraph::new("\nBack Esc")
                .alignment(Alignment::Center)
                .style(muted.bg(if self.back_hovered {
                    t.work_bg.lerp(t.work_hover_bg, 0.5)
                } else {
                    t.work_bg.into_inner()
                })),
            self.back,
        );
        let lines: Vec<_> = text
            .iter()
            .flat_map(|line| crate::width::word_wrap(line, width.saturating_sub(4) as usize))
            .collect();
        let count = self.targets.len();
        let columns = if width < 70 { count.min(2) } else { count };
        let actions_height = (count.div_ceil(columns) * 4 - 1) as u16;
        let body = Rect::new(
            left,
            top + 4,
            width,
            bottom.saturating_sub(top + 6 + actions_height),
        );
        let inner = Rect::new(
            body.x + 2,
            body.y + 1,
            width - 4,
            body.height.saturating_sub(2),
        );
        self.scroll = self
            .scroll
            .min(lines.len().saturating_sub(inner.height as usize));
        frame.render_widget(Paragraph::new("").style(muted.bg(t.work_bg.into())), body);
        frame.render_widget(
            Paragraph::new(
                lines
                    .iter()
                    .skip(self.scroll)
                    .take(inner.height as usize)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join("\n"),
            )
            .style(
                Style::default()
                    .fg(t.work_title_fg.into())
                    .bg(t.work_bg.into()),
            ),
            inner,
        );
        self.selected = self.selected.min(count - 1);
        let button_w = (width - (columns - 1) as u16 * 2) / columns as u16;
        for index in 0..count {
            let rect = Rect::new(
                left + (index % columns) as u16 * (button_w + 2),
                bottom - actions_height - 1 + (index / columns) as u16 * 4,
                button_w,
                3,
            );
            let selected = index == self.selected;
            let bg = if selected {
                t.work_bg.lerp(t.accent, 0.15)
            } else if self.hovered == Some(index) {
                t.work_bg.lerp(t.work_hover_bg, 0.5)
            } else {
                t.work_bg.into_inner()
            };
            let label = self.targets[index].0;
            let label = if button_w < 12 {
                match label {
                    "Recipient" => "Target",
                    "Cancel Del" => "Cancel",
                    _ => label,
                }
            } else {
                label
            };
            frame.render_widget(
                Paragraph::new(format!("\n{label}"))
                    .alignment(Alignment::Center)
                    .style(fg.bg(bg)),
                rect,
            );
            if selected {
                frame.render_widget(
                    Paragraph::new("▌\n▌\n▌").style(Style::default().fg(t.accent.into()).bg(bg)),
                    Rect::new(rect.x, rect.y, 1, 3),
                );
            }
            self.hits.push((rect, index));
        }
        frame.render_widget(
            Paragraph::new(
                if self.targets.iter().any(|(_, action)| {
                    matches!(
                        action,
                        Action::EditWatcher { .. } | Action::EditRemoteWatcher { .. }
                    )
                }) {
                    if width < 60 {
                        "↑↓ scroll · Tab · E edit · Del cancel"
                    } else {
                        "↑↓ scroll · Tab · Enter select · E edit · Del cancel"
                    }
                } else if self.targets.iter().any(|(_, action)| {
                    matches!(
                        action,
                        Action::CancelWatcher { .. } | Action::CancelRemoteWatcher { .. }
                    )
                }) {
                    "↑↓ scroll · Tab target · Enter select · Del cancel"
                } else {
                    if width < 60 {
                        "↑↓ scroll · Tab · Enter · Ctrl+O"
                    } else {
                        "↑↓ scroll · Tab target · Enter open · Ctrl+O window"
                    }
                },
            )
            .style(muted),
            Rect::new(left, bottom, width, 1),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        control::{ControlTicket, ViewBinding},
        flow_hub::{FlowHub, FlowHubPage, HubRequest},
    };
    use atman_runtime::event_log::journal::CommitReceipt;
    use atman_runtime::flow_store::{
        FlowInstanceId,
        subscription::{
            FlowEventFilter, FlowSubscription, SubscriptionPurpose, SubscriptionRecord,
            SubscriptionStatus,
        },
        watch_view::WatchProgress,
    };
    use ratatui::{Terminal, backend::TestBackend};

    #[test]
    fn global_watchers_share_details_and_preserve_owner_and_acknowledged_updates() {
        let first = FlowRef {
            session_id: Uuid::now_v7().into(),
            instance_id: FlowInstanceId::now(),
        };
        let second = FlowRef {
            session_id: Uuid::now_v7().into(),
            instance_id: first.instance_id.clone(),
        };
        let id = Uuid::now_v7();
        let receipt = CommitReceipt {
            journal_id: Uuid::now_v7(),
            sequence: 2,
            digest: "test".into(),
        };
        let snapshot = |status| WatchCatalogSnapshot {
            title: "Observer".into(),
            cursor: receipt.clone(),
            trailing_bytes: 0,
            records: vec![WatchRecord {
                registration: WatchRegistration::Flow(SubscriptionRecord {
                    history_head: None,
                    subscription: FlowSubscription {
                        id,
                        source: first.clone(),
                        filter: FlowEventFilter::FinalAnswers,
                        once: false,
                        purpose: SubscriptionPurpose::Watcher,
                        expires_at: None,
                        reply: None,
                    },
                    registered_at: chrono::Utc::now(),
                    started_after: receipt.clone().into(),
                    cursor: 1,
                    status,
                }),
                progress: WatchProgress {
                    matched: 1,
                    pending: 1,
                    ..Default::default()
                },
            }],
            remote_mesh: Vec::new(),
        };
        let next = FlowCatalogCursor {
            session_id: second.session_id.0,
            before: None,
        };
        let page = |after: Option<FlowCatalogCursor>| {
            Box::new(FlowHubPage::Watchers(WatchDirectory::catalog(
                first.clone(),
                after.clone(),
                WatchCatalogPage {
                    entries: if after.is_none() {
                        vec![WatchCatalogEntry::Flow {
                            owner: first.clone(),
                            session_title: Some("Alpha".into()),
                            snapshot: Ok(snapshot(SubscriptionStatus::Active)),
                        }]
                    } else {
                        vec![
                            WatchCatalogEntry::Flow {
                                owner: second.clone(),
                                session_title: Some("Beta".into()),
                                snapshot: Ok(snapshot(SubscriptionStatus::Active)),
                            },
                            WatchCatalogEntry::SessionUnavailable {
                                session_id: Uuid::now_v7(),
                                error: "Unreadable journal".into(),
                            },
                        ]
                    },
                    next: after.is_none().then(|| next.clone()),
                    total_sessions: 3,
                    inspected: if after.is_none() { 1 } else { 2 },
                },
            )))
        };
        for (width, height) in [(40, 24), (120, 45)] {
            let ticket = ControlTicket {
                history_head: None,
                binding: ViewBinding {
                    view_id: Uuid::now_v7(),
                    revision: 1,
                    flow: first.clone().into(),
                },
                request_id: Uuid::now_v7(),
            };
            let newer = ControlTicket {
                history_head: None,
                request_id: Uuid::now_v7(),
                ..ticket.clone()
            };
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            let mut hub = FlowHub {
                pending: Some(ticket.clone()),
                ..Default::default()
            };
            let mut history = super::super::History::default();
            history.receive(&mut hub, Some(&ticket), Ok(page(None)));
            terminal
                .draw(|frame| hub.render(frame, &first.clone().into()))
                .unwrap();
            assert!(
                matches!(hub.key(KeyAction::PageDown), Action::Load(HubRequest::WatchCatalog { after: Some(ref cursor), .. }) if cursor == &next)
            );
            hub.pending = Some(newer.clone());
            history.receive(&mut hub, Some(&ticket), Ok(page(Some(next.clone()))));
            assert_eq!(hub.rows.len(), 1);
            history.receive(&mut hub, Some(&newer), Err("Temporary read error".into()));
            assert_eq!(hub.rows.len(), 1);
            hub.pending = Some(newer.clone());
            history.receive(&mut hub, Some(&newer), Ok(page(Some(next.clone()))));
            assert_eq!(hub.rows.len(), 3);
            assert!(
                matches!(&hub.rows[0].key, RowKey::Watcher { owner, id: actual } if owner == &first && actual == &id)
            );
            assert!(
                matches!(&hub.rows[1].key, RowKey::Watcher { owner, id: actual } if owner == &second && actual == &id)
            );
            hub.paste("Beta");
            terminal
                .draw(|frame| hub.render(frame, &first.clone().into()))
                .unwrap();
            assert_eq!(hub.filtered().len(), 1);
            let hit = hub.hits[0].0;
            hub.mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: hit.x + 1,
                row: hit.y,
                modifiers: crossterm::event::KeyModifiers::NONE,
            });
            terminal
                .draw(|frame| hub.render(frame, &first.clone().into()))
                .unwrap();
            assert_eq!(hub.watch_details.owner.as_ref(), Some(&second));
            assert!(
                matches!(hub.key(KeyAction::Submit), Action::Focus(address) if address.instance() == Some(&second))
            );
            hub.key(KeyAction::Tab);
            assert!(
                matches!(hub.key(KeyAction::ToggleLastTool), Action::Float(address) if address.instance() == Some(&first))
            );
            assert!(
                matches!(hub.key(KeyAction::Delete), Action::CancelWatcher { owner, id: actual } if owner == second && actual == id)
            );
            hub.pending = Some(ticket.clone());
            assert!(matches!(hub.key(KeyAction::Delete), Action::None));
            let updated = || {
                Box::new(FlowHubPage::Watchers(WatchDirectory::flow(
                    second.clone(),
                    snapshot(SubscriptionStatus::Cancelled),
                )))
            };
            history.receive(&mut hub, Some(&newer), Ok(updated()));
            assert!(hub.pending.is_some());
            history.receive(&mut hub, Some(&ticket), Ok(updated()));
            let Some(FlowHubPage::Watchers(directory)) = &hub.page else {
                panic!()
            };
            assert!(directory.global());
            assert_eq!(directory.total(), 2);
            assert_eq!(hub.query, "Beta");
            assert_eq!(hub.watch_details.owner.as_ref(), Some(&second));
            for (owner, expected) in [
                (&first, SubscriptionStatus::Active),
                (&second, SubscriptionStatus::Cancelled),
            ] {
                let WatchRegistration::Flow(record) =
                    &directory.snapshot(owner).unwrap().records[0].registration
                else {
                    panic!()
                };
                assert_eq!(record.status, expected);
                assert_eq!(
                    directory.snapshot(owner).unwrap().records[0]
                        .progress
                        .pending,
                    1
                );
            }
            terminal
                .draw(|frame| hub.render(frame, &first.clone().into()))
                .unwrap();
            assert!(matches!(hub.key(KeyAction::Delete), Action::None));
            hub.key(KeyAction::Escape);
            terminal
                .draw(|frame| hub.render(frame, &first.clone().into()))
                .unwrap();
            assert!(
                matches!(hub.key(KeyAction::NudgePrefill), Action::Load(HubRequest::Watchers { owner }) if owner == first)
            );
            let scope = hub.relations;
            assert!(
                matches!(hub.mouse(MouseEvent { kind: MouseEventKind::Down(MouseButton::Left), column: scope.x + 1, row: scope.y + 2, modifiers: crossterm::event::KeyModifiers::NONE }), Action::Load(HubRequest::Watchers { owner }) if owner == first)
            );
            assert!(matches!(
                hub.key(KeyAction::CoursePrefill),
                Action::Load(HubRequest::Flows { .. })
            ));
            assert_eq!(hub.create_watch.as_ref().unwrap().owner, first);
        }
        let mut initial = match *page(None) {
            FlowHubPage::Watchers(directory) => directory,
            _ => unreachable!(),
        };
        let mut wrong = match *page(Some(FlowCatalogCursor {
            session_id: Uuid::nil(),
            before: None,
        })) {
            FlowHubPage::Watchers(directory) => directory,
            _ => unreachable!(),
        };
        assert!(wrong.append(Some(&mut initial)).is_err());
        assert_eq!(initial.total(), 1);
    }

    #[test]
    fn watcher_directory_reuses_identity_navigation_and_scrolls_details_without_consuming() {
        let owner = FlowRef {
            session_id: Uuid::now_v7().into(),
            instance_id: FlowInstanceId::now(),
        };
        let source = FlowRef {
            session_id: Uuid::now_v7().into(),
            instance_id: owner.instance_id.clone(),
        };
        let receipt = CommitReceipt {
            journal_id: Uuid::now_v7(),
            sequence: 9,
            digest: "test".into(),
        };
        let records: Vec<_> = (0..65)
            .map(|index| WatchRecord {
                registration: WatchRegistration::Flow(SubscriptionRecord {
                    history_head: None,
                    subscription: FlowSubscription {
                        id: Uuid::from_u128(index + 1),
                        source: source.clone(),
                        filter: FlowEventFilter::AnswerContains(format!(
                            "ready-{index} {}",
                            "long condition ".repeat(200)
                        )),
                        once: false,
                        purpose: SubscriptionPurpose::Watcher,
                        expires_at: None,
                        reply: None,
                    },
                    registered_at: chrono::Utc::now(),
                    started_after: receipt.clone().into(),
                    cursor: 8,
                    status: SubscriptionStatus::Active,
                }),
                progress: WatchProgress {
                    matched: 3,
                    pending: 1,
                    input_committed: 2,
                    ..Default::default()
                },
            })
            .collect();
        let ticket = ControlTicket {
            history_head: None,
            binding: ViewBinding {
                view_id: Uuid::now_v7(),
                revision: 1,
                flow: owner.clone().into(),
            },
            request_id: Uuid::now_v7(),
        };
        let page = || {
            Box::new(FlowHubPage::Watchers(WatchDirectory::flow(
                owner.clone(),
                atman_runtime::flow_runtime::catalog::WatchCatalogSnapshot {
                    title: "WatchHub".into(),
                    cursor: receipt.clone(),
                    trailing_bytes: 0,
                    records: records.clone(),
                    remote_mesh: Vec::new(),
                },
            )))
        };
        for (width, height) in [(40, 24), (120, 45)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            let mut hub = FlowHub {
                pending: Some(ticket.clone()),
                ..Default::default()
            };
            hub.receive(Some(&ticket), Ok(page()));
            terminal
                .draw(|frame| hub.render(frame, &owner.clone().into()))
                .unwrap();
            assert!(!hub.hits.is_empty());
            hub.key(KeyAction::PageDown);
            assert!(
                hub.selected > 0,
                "record pages must scroll without an external cursor"
            );
            hub.key(KeyAction::Char('6'));
            let until = std::time::Instant::now() + std::time::Duration::from_secs(3);
            loop {
                terminal
                    .draw(|frame| hub.render(frame, &owner.clone().into()))
                    .unwrap();
                if !hub.preparing_text() {
                    break;
                }
                assert!(std::time::Instant::now() < until);
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            let selected_id = match hub.rows[hub.filtered()[hub.selected]].key {
                RowKey::Watcher { id, .. } => id,
                _ => panic!(),
            };
            hub.key(KeyAction::Submit);
            terminal
                .draw(|frame| hub.render(frame, &owner.clone().into()))
                .unwrap();
            assert_eq!(hub.watch_details.id, Some(selected_id));
            assert!(
                matches!(hub.key(KeyAction::Submit), Action::Focus(address) if address.instance() == Some(&owner))
            );
            hub.key(KeyAction::Tab);
            assert!(
                matches!(hub.key(KeyAction::ToggleLastTool), Action::Float(address) if address.instance() == Some(&source))
            );
            for (rect, index) in hub.watch_details.hits.clone() {
                for row in rect.y..rect.bottom() {
                    let event = MouseEvent {
                        kind: MouseEventKind::Down(MouseButton::Left),
                        row,
                        column: rect.x + 1,
                        modifiers: crossterm::event::KeyModifiers::NONE,
                    };
                    let action = if index == 2 {
                        hub.watch_details.mouse(event)
                    } else {
                        hub.mouse(event)
                    };
                    let expected = if index == 0 { &owner } else { &source };
                    if index == 2 {
                        assert!(
                            matches!(action, Action::EditWatcher { owner: target, expected } if target == owner && expected.id() == selected_id)
                        );
                    } else if index == 3 {
                        assert!(
                            matches!(action, Action::CancelWatcher { owner: target, id } if target == owner && id == selected_id)
                        );
                    } else {
                        assert!(
                            matches!(action, Action::Focus(address) if address.instance() == Some(expected))
                        );
                    }
                }
            }
            assert!(
                matches!(hub.key(KeyAction::Delete), Action::CancelWatcher { owner: target, id } if target == owner && id == selected_id)
            );
            hub.pending = Some(ticket.clone());
            assert!(matches!(hub.key(KeyAction::Delete), Action::None));
            hub.failed("permission denied".into());
            terminal
                .draw(|frame| hub.render(frame, &owner.clone().into()))
                .unwrap();
            assert!(matches!(
                hub.key(KeyAction::Delete),
                Action::CancelWatcher { .. }
            ));
            // A late response cannot replace this directory's selected subscription.
            let stale = ControlTicket {
                history_head: None,
                request_id: Uuid::now_v7(),
                ..ticket.clone()
            };
            hub.pending = Some(ticket.clone());
            hub.receive(Some(&stale), Err("stale".into()));
            assert_eq!(hub.pending.as_ref(), Some(&ticket));
            hub.receive(Some(&ticket), Ok(page()));
            hub.key(KeyAction::PageDown);
            terminal
                .draw(|frame| hub.render(frame, &owner.clone().into()))
                .unwrap();
            assert!(hub.watch_details.scroll > 0);
            hub.key(KeyAction::Escape);
            assert!(hub.watch_details.id.is_none());
            assert_eq!(hub.query, "6");
            assert!(
                matches!(hub.key(KeyAction::RedirectPrefill), Action::Load(HubRequest::Watchers { owner: target }) if target == owner)
            );
            hub.pending = Some(ticket.clone());
            hub.receive(Some(&ticket), Err("read failed".into()));
            assert_eq!(hub.rows.len(), 65);
            assert_eq!(hub.query, "6");
            let until = std::time::Instant::now() + std::time::Duration::from_secs(3);
            loop {
                terminal
                    .draw(|frame| hub.render(frame, &owner.clone().into()))
                    .unwrap();
                if !hub.preparing_text() {
                    break;
                }
                assert!(std::time::Instant::now() < until);
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            let hit = hub.hits[0].0;
            hub.mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                row: hit.y,
                column: hit.x + 1,
                modifiers: crossterm::event::KeyModifiers::NONE,
            });
            assert_eq!(hub.watch_details.id, Some(selected_id));
            let FlowHubPage::Watchers(directory) = hub.page.as_ref().unwrap() else {
                panic!()
            };
            assert!(
                directory
                    .snapshot(&owner)
                    .unwrap()
                    .records
                    .iter()
                    .all(|record| record.progress.pending == 1)
            );
        }
    }

    fn buffer_text(terminal: &Terminal<TestBackend>) -> String {
        let buf = terminal.backend().buffer();
        (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn local_and_remote_mesh_watchers_render_cleanly_are_cancelable_and_disable_edit() {
        use atman_proto::SessionId;
        use atman_proto::directories::{
            FlowWatchersPage, RemoteMeshWatcherMeta, WatcherDefinition, WatcherProcess,
            WatcherProcessKind, WatcherRow, WatcherSource, WatcherStatus,
        };
        use atman_proto::flows::FlowAddress;
        use atman_runtime::remote_host::{
            MeshWatchTarget, MeshWatcherStatus, PersistedMeshWatcher,
        };

        let owner = FlowRef {
            session_id: Uuid::now_v7().into(),
            instance_id: FlowInstanceId::now(),
        };
        let remote_sid = Uuid::now_v7();
        let remote_iid = Uuid::now_v7();
        let task_id = Uuid::now_v7();
        let watch_id = Uuid::now_v7();
        let receipt = CommitReceipt {
            journal_id: Uuid::now_v7(),
            sequence: 5,
            digest: "test".into(),
        };
        let mesh: PersistedMeshWatcher = serde_json::from_value(serde_json::json!({
            "watch_id": watch_id,
            "local_session_id": owner.session_id.0,
            "local_instance_id": owner.instance_id.0.0,
            "entry": {
                "alias": "gpu-box",
                "endpoint": "ssh://gpu-box.example",
            },
            "target": MeshWatchTarget::Terminal {
                session_id: remote_sid,
                instance_id: remote_iid,
                task_id,
                label: "train-loop".into(),
            },
            "pattern": "PANIC",
            "once": false,
            "cooldown_ms": 10_000,
            "max_fires": 5,
            "status": MeshWatcherStatus::Active,
            "registered_at_unix_ms": 1_766_000_000_000u64,
            "expires_at_unix_ms": null,
            "fires_count": 2,
            "matched_total": 7,
            "last_matched_at_unix_ms": 1_766_000_060_000u64,
            "last_error": "transient tunnel retry",
            "pending_coalesced": {
                "merged_count": 3,
                "samples": ["PANIC: OOM"],
                "exit_code": null,
                "gap_detected": true,
            },
        }))
        .expect("persisted mesh watcher");

        // 1. Local Flow WatchHub view with remote_mesh watcher.
        let local_dir = WatchDirectory::flow(
            owner.clone(),
            WatchCatalogSnapshot {
                title: "Observer".into(),
                cursor: receipt,
                trailing_bytes: 0,
                records: Vec::new(),
                remote_mesh: vec![mesh],
            },
        );
        assert_eq!(local_dir.total(), 1);
        let local_rows = local_dir.rows();
        assert_eq!(local_rows.len(), 1);
        assert!(local_rows[0].title.contains("Remote terminal"));
        assert!(local_rows[0].title.contains("Active"));
        assert!(local_rows[0].title.contains("Continuous"));
        assert!(local_rows[0].title.contains("@gpu-box"));
        assert!(local_rows[0].detail.contains("PANIC"));
        assert!(local_rows[0].detail.contains("7 matched"));
        assert!(local_rows[0].detail.contains("3 pending"));
        assert!(local_rows[0].detail.contains("fires 2 / 5"));
        assert!(local_rows[0].detail.contains("cooldown 10s"));

        let mut terminal = Terminal::new(TestBackend::new(110, 40)).unwrap();
        let mut details = Details::default();
        details.open(owner.clone(), watch_id);
        terminal
            .draw(|frame| details.render(frame, frame.area(), &local_dir, false, None))
            .unwrap();
        let local_detail_text = buffer_text(&terminal);
        assert!(local_detail_text.contains("Remote terminal"));
        assert!(local_detail_text.contains("Host: @gpu-box"));
        assert!(local_detail_text.contains("Cooldown: 10s"));
        assert!(local_detail_text.contains("Fires: 2 / 5"));
        assert!(local_detail_text.contains("Matches: 7"));
        assert!(local_detail_text.contains("Pending: 3 (gap detected)"));
        assert!(local_detail_text.contains("Last error: transient tunnel retry"));
        assert!(!local_detail_text.contains("Edit E"));
        assert!(local_detail_text.contains("Cancel Del"));
        assert!(
            matches!(details.key(KeyAction::Char('e')), Action::None),
            "E key must be ignored on local remote_mesh watchers"
        );
        assert!(
            matches!(details.key(KeyAction::Delete), Action::CancelWatcher { owner: target, id } if target == owner && id == watch_id),
            "Del key must cancel local remote_mesh watcher"
        );

        // 2. Remote Flow WatchHub view with WatcherRow.remote_mesh: Some(meta)
        // (even though wire definition.source uses WatcherProcessKind::Bash for flow mesh watchers).
        let remote_owner = RemoteWatchOwner {
            host: RemoteHost {
                alias: "hub-box".into(),
                profile: Uuid::now_v7(),
            },
            flow: FlowAddress {
                session_id: SessionId(owner.session_id.0),
                instance_id: owner.instance_id.0.0,
            },
        };
        let remote_mesh_row = WatcherRow {
            definition: WatcherDefinition {
                id: watch_id,
                once: false,
                expires_at: None,
                source: WatcherSource::Process {
                    source: WatcherProcess {
                        kind: WatcherProcessKind::Bash,
                        handle: format!("gpu-box:{remote_sid}/{remote_iid}"),
                        incarnation: remote_iid,
                    },
                    pattern: "READY".into(),
                },
            },
            status: WatcherStatus::Active,
            registered_at: "2026-12-18T10:00:00Z".into(),
            matched: 4,
            pending: 1,
            input_committed: 2,
            cancelled: 0,
            last_event: Some("matched (2026-12-18T10:05:00Z)".into()),
            remote_mesh: Some(RemoteMeshWatcherMeta {
                host: "gpu-box".into(),
                target_kind: "flow".into(),
                target: format!("@gpu-box:{remote_sid}/{remote_iid}"),
                event: Some("final_answer".into()),
                cooldown_ms: 10_000,
                max_fires: Some(10),
                fires_count: 2,
                last_matched_at: Some("2026-12-18T10:05:00Z".into()),
                last_error: Some("reconnecting".into()),
            }),
        };
        let remote_dir = WatchDirectory::remote_flow(
            remote_owner.clone(),
            None,
            FlowWatchersPage {
                flow: remote_owner.flow.clone(),
                next: None,
                title: "Remote Observer".into(),
                records: vec![remote_mesh_row],
                processes: Vec::new(),
            },
        );
        let remote_rows = remote_dir.rows();
        assert_eq!(remote_rows.len(), 1);
        assert!(remote_rows[0].title.contains("Remote flow"));
        assert!(remote_rows[0].title.contains("@gpu-box"));
        assert!(!remote_rows[0].title.contains("Bash"));
        assert!(!remote_rows[0].detail.contains("Bash"));

        let mut remote_details = Details::default();
        remote_details.open_remote(remote_owner.clone(), watch_id);
        terminal
            .draw(|frame| remote_details.render(frame, frame.area(), &remote_dir, false, None))
            .unwrap();
        let remote_detail_text = buffer_text(&terminal);
        assert!(remote_detail_text.contains("Remote flow"));
        assert!(!remote_detail_text.contains("Bash"));
        assert!(remote_detail_text.contains("Host: @gpu-box"));
        assert!(remote_detail_text.contains("Cooldown: 10s"));
        assert!(remote_detail_text.contains("Fires: 2 / 10"));
        assert!(remote_detail_text.contains("Last match: 2026-12-18T10:05:00Z"));
        assert!(remote_detail_text.contains("Last error: reconnecting"));
        assert!(!remote_detail_text.contains("Edit E"));
        assert!(remote_detail_text.contains("Cancel Del"));
        assert!(
            matches!(remote_details.key(KeyAction::Char('e')), Action::None),
            "E key must be ignored on remote WatcherRow.remote_mesh"
        );
        assert!(
            matches!(remote_details.key(KeyAction::Delete), Action::CancelRemoteWatcher { owner: target, id } if target == remote_owner && id == watch_id),
            "Del key must cancel remote WatcherRow.remote_mesh"
        );
    }

    #[test]
    fn watch_hub_sanitizes_ansi_and_newlines_and_labels_patternless_terminal_exit() {
        use atman_proto::SessionId;
        use atman_proto::directories::{
            FlowWatchersPage, RemoteMeshWatcherMeta, WatcherDefinition, WatcherProcess,
            WatcherProcessKind, WatcherRow, WatcherSource, WatcherStatus,
        };
        use atman_proto::flows::FlowAddress;
        use atman_runtime::remote_host::{
            MeshWatchTarget, MeshWatcherStatus, PersistedMeshWatcher,
        };

        let owner = FlowRef {
            session_id: Uuid::now_v7().into(),
            instance_id: FlowInstanceId::now(),
        };
        let remote_sid = Uuid::now_v7();
        let remote_iid = Uuid::now_v7();
        let task_id = Uuid::now_v7();
        let watch_id = Uuid::now_v7();
        let receipt = CommitReceipt {
            journal_id: Uuid::now_v7(),
            sequence: 1,
            digest: "test".into(),
        };
        let dirty_mesh: PersistedMeshWatcher = serde_json::from_value(serde_json::json!({
            "watch_id": watch_id,
            "local_session_id": owner.session_id.0,
            "local_instance_id": owner.instance_id.0.0,
            "entry": {
                "alias": "gpu\x1b[31m-box\ninjected",
                "endpoint": "ssh://gpu-box.example",
            },
            "target": MeshWatchTarget::Terminal {
                session_id: remote_sid,
                instance_id: remote_iid,
                task_id,
                label: "train\t\x1b[32mloop\nline".into(),
            },
            "pattern": null,
            "once": false,
            "cooldown_ms": 1_000,
            "max_fires": null,
            "status": MeshWatcherStatus::Active,
            "registered_at_unix_ms": 1_766_000_000_000u64,
            "expires_at_unix_ms": null,
            "fires_count": 0,
            "matched_total": 0,
            "last_error": "boom\x1b]0;evil\x07\nsecond\tline",
        }))
        .expect("dirty persisted mesh watcher");

        let local_dir = WatchDirectory::flow(
            owner.clone(),
            WatchCatalogSnapshot {
                title: "Observer".into(),
                cursor: receipt,
                trailing_bytes: 0,
                records: Vec::new(),
                remote_mesh: vec![dirty_mesh],
            },
        );
        let local_rows = local_dir.rows();
        assert_eq!(local_rows.len(), 1);
        assert!(!local_rows[0].title.contains('\x1b'));
        assert!(!local_rows[0].title.contains('\n'));
        assert!(local_rows[0].title.contains("@gpu-box injected"));
        assert!(!local_rows[0].detail.contains('\x1b'));
        assert!(!local_rows[0].detail.contains('\n'));
        assert!(
            local_rows[0]
                .detail
                .contains("Terminal exit (train loop line)")
        );
        assert!(!local_rows[0].detail.contains("Exit != 0"));
        assert!(local_rows[0].detail.contains("error: boom second line"));

        let mut terminal = Terminal::new(TestBackend::new(110, 40)).unwrap();
        let mut local_details = Details::default();
        local_details.open(owner.clone(), watch_id);
        terminal
            .draw(|frame| local_details.render(frame, frame.area(), &local_dir, false, None))
            .unwrap();
        let local_text = buffer_text(&terminal);
        assert!(!local_text.contains('\x1b'));
        assert!(local_text.contains("Host: @gpu-box injected"));
        assert!(local_text.contains("Condition: Terminal exit (train loop line)"));
        assert!(local_text.contains("Last error: boom second line"));

        let remote_owner = RemoteWatchOwner {
            host: RemoteHost {
                alias: "hub\x1b[31m-box\n".into(),
                profile: Uuid::now_v7(),
            },
            flow: FlowAddress {
                session_id: SessionId(owner.session_id.0),
                instance_id: owner.instance_id.0.0,
            },
        };
        let dirty_remote_row = WatcherRow {
            definition: WatcherDefinition {
                id: watch_id,
                once: false,
                expires_at: None,
                source: WatcherSource::Process {
                    source: WatcherProcess {
                        kind: WatcherProcessKind::Terminal,
                        handle: "gpu-box:1/2/term/3".into(),
                        incarnation: task_id,
                    },
                    pattern: "\x1b[31mPANIC\nNOW".into(),
                },
            },
            status: WatcherStatus::Active,
            registered_at: "2026-12-18T10:00:00Z".into(),
            matched: 0,
            pending: 0,
            input_committed: 0,
            cancelled: 0,
            last_event: Some("err\x1b[31m\nnext".into()),
            remote_mesh: Some(RemoteMeshWatcherMeta {
                host: "gpu\x1b[33m-box\nspoof".into(),
                target_kind: "terminal".into(),
                target: "@gpu-box:1/2/term/3\n\x1b[31m".into(),
                event: None,
                cooldown_ms: 5_000,
                max_fires: None,
                fires_count: 0,
                last_matched_at: None,
                last_error: Some("bad\x1b[31m\nline".into()),
            }),
        };
        let remote_dir = WatchDirectory::remote_flow(
            remote_owner.clone(),
            None,
            FlowWatchersPage {
                flow: remote_owner.flow.clone(),
                next: None,
                title: "Remote".into(),
                records: vec![dirty_remote_row],
                processes: Vec::new(),
            },
        );
        let remote_rows = remote_dir.rows();
        assert!(!remote_rows[0].title.contains('\x1b'));
        assert!(!remote_rows[0].title.contains('\n'));
        assert!(!remote_rows[0].detail.contains('\x1b'));
        assert!(!remote_rows[0].detail.contains('\n'));
        assert!(remote_rows[0].detail.contains("PANIC NOW"));
        assert!(remote_rows[0].detail.contains("error: bad line"));

        let mut remote_details = Details::default();
        remote_details.open_remote(remote_owner, watch_id);
        terminal
            .draw(|frame| remote_details.render(frame, frame.area(), &remote_dir, false, None))
            .unwrap();
        let remote_text = buffer_text(&terminal);
        assert!(!remote_text.contains('\x1b'));
        assert!(remote_text.contains("Host: @gpu-box spoof"));
        assert!(remote_text.contains("Last error: bad line"));
        assert!(remote_text.contains("Last notification: err next"));
    }
}
