//! Global project navigation. All disk operations belong to the bound host.

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

use atman_proto::projects::{
    ProjectDirectoryRows, ProjectDirectoryTarget, ProjectListCursor, ProjectSessionEntry,
    ProjectSessionKind,
};
use atman_rt::{Interruption, TurnOutcome};
use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind};
use ratatui::{
    Frame,
    layout::{Alignment, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Clear, Paragraph},
};
use uuid::Uuid;

use crate::{
    ProjectMutation, TuiControl,
    control::{ControlSender, RemoteHost, ViewAddress},
    host_registration::HostRegistration,
    project_hub::{
        ProjectDirectory, ProjectRequest, RemoteDirectoryPage, RemoteDirectoryRequest,
        RemoteProjectChange, RemoteProjectEdit, SessionTarget,
    },
};

const PROJECTS_TOP: u16 = 9;
const HEADER_ROWS: usize = if crate::panel_registry::EXTENDED {
    5
} else {
    4
};

mod host_filter;
mod remote_status;
const UNASSIGNED_PROJECT: &str = ":open-sessions";

struct OpenSession {
    flow: ViewAddress,
    project_root: Option<String>,
    title: Option<String>,
    preview: Option<String>,
    pin_when_resolved: bool,
}

#[derive(Default)]
struct SessionStatus {
    running: bool,
    waiting: bool,
    unread: Option<TurnOutcome>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SessionMarker {
    Running,
    Waiting,
    Finished(TurnOutcome),
    Current,
    Open,
}

impl SessionMarker {
    fn hint(self) -> &'static str {
        match self {
            Self::Running => "Running · Enter to open",
            Self::Waiting => "Waiting for your answer · Enter to open",
            Self::Finished(TurnOutcome::Completed) => "Completed · unread · Enter to open",
            Self::Finished(TurnOutcome::Interrupted(Interruption::Cancelled)) => {
                "Cancelled · unread · Enter to open"
            }
            Self::Finished(TurnOutcome::Interrupted(_)) => "Failed · unread · Enter to open",
            Self::Current | Self::Open => "Open · Enter to focus",
        }
    }
}

fn running_highlight(elapsed: Duration) -> f64 {
    let phase = (elapsed.as_secs_f64() % 1.8) / 1.8;
    (1.0 - (std::f64::consts::TAU * phase).cos()) * 0.5
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Action {
    Consume,
    Show,
    Hide,
    Hub(Option<String>),
    OpenFlowHub,
    Refresh,
    NewProject,
    Expand(String),
    CollapseHost(String),
    HostFilter(String),
    OpenHostFilter,
    CloseHostFilter,
    ShowAllHosts,
    AddHost,
    ImportSshHosts,
    EditHost(String),
    RemoveHost(String),
    RetryHost(String),
    RemoteProject(crate::control::RemoteHost, Option<String>),
    RemoteHub(String, Option<String>),
    EditRemoteProject(Box<RemoteProjectChange>),
    NewRemote(RemoteHost, Option<String>),
    Session(String, SessionTarget),
    Panel(String, SessionTarget),
    Close(String, SessionTarget),
    New(String),
    Pin(String, bool),
}

impl Action {
    fn symbol(&self) -> Option<&'static str> {
        match self {
            Self::Hub(_) | Self::RemoteHub(_, Some(_)) => Some("≡"),
            Self::OpenFlowHub => Some("Flows"),
            Self::Refresh => Some("↻"),
            Self::New(_) | Self::NewProject | Self::NewRemote(_, Some(_)) => Some("+"),
            Self::NewRemote(_, None) => Some("+ Session"),
            Self::Pin(_, false) => Some("×"),
            Self::Pin(_, true) => Some("↶"),
            Self::EditRemoteProject(change) => match change.edit {
                RemoteProjectEdit::Pin(false) => Some("×"),
                RemoteProjectEdit::Pin(true) => Some("↶"),
                RemoteProjectEdit::Archive(false) => Some("↶"),
                RemoteProjectEdit::Archive(true) | RemoteProjectEdit::Delete => None,
            },
            Self::Panel(..) => Some("↗"),
            Self::Close(..) => Some("×"),
            _ => None,
        }
    }

    fn is_compact_bar(&self) -> bool {
        matches!(
            self,
            Self::Hub(Some(_))
                | Self::RemoteHub(_, Some(_))
                | Self::New(_)
                | Self::Pin(_, false)
                | Self::NewRemote(..)
        ) || matches!(
            self,
            Self::EditRemoteProject(change)
                if matches!(
                    change.edit,
                    RemoteProjectEdit::Pin(false) | RemoteProjectEdit::Archive(false)
                )
        )
    }

    fn hint(&self) -> &'static str {
        match self {
            Self::Hub(None) => "All projects · Ctrl+L",
            Self::Hub(Some(_)) | Self::RemoteHub(_, Some(_)) => "All sessions in this project",
            Self::RemoteHub(_, None) => "All projects on this Host · Ctrl+L",
            Self::OpenFlowHub => "FlowHub · Esc",
            Self::Refresh => "Refresh projects · R",
            Self::NewProject => "New project · +",
            Self::New(_) | Self::NewRemote(_, Some(_)) => "New session in this project",
            Self::NewRemote(_, None) => "New session on this Host",
            Self::Pin(_, false) => "Unpin project · Undo available",
            Self::Pin(_, true) => "Undo unpin",
            Self::Hide => "Hide projects",
            Self::Expand(_) => "Expand or collapse project",
            Self::CollapseHost(_) => "Expand or collapse Host section · H to filter Hosts",
            Self::HostFilter(_) => "Show or hide this Host across panels",
            Self::OpenHostFilter => "Filter & manage Hosts · H / :hosts",
            Self::RetryHost(_) => "Retry loading this Host",
            Self::RemoteProject(..) => "Expand or collapse project",
            Self::EditRemoteProject(change) => match change.edit {
                RemoteProjectEdit::Pin(false) => "Unpin project on this Host",
                RemoteProjectEdit::Pin(true) => "Pin project on this Host",
                RemoteProjectEdit::Archive(false) => "Restore archived project on this Host",
                RemoteProjectEdit::Archive(true) => "Confirm archiving project on this Host",
                RemoteProjectEdit::Delete => "Confirm deleting project data on this Host",
            },
            Self::Session(..) => "Open conversation · Enter",
            Self::Panel(..) => "Open as panel · O",
            Self::Close(..) => "Close session · Del · execution continues",
            _ => "",
        }
    }

    fn row_action(&self) -> Self {
        match self {
            Self::Panel(id, target) | Self::Close(id, target) => {
                Self::Session(id.clone(), target.clone())
            }
            _ => self.clone(),
        }
    }
}

struct Row {
    action: Action,
    label: String,
    detail: Option<String>,
    disabled: bool,
}

#[derive(Default)]
struct RemoteSessions {
    entries: Vec<ProjectSessionEntry>,
    next: Option<ProjectListCursor>,
}

pub(crate) struct ProjectSidebar {
    pub directory: ProjectDirectory,
    pub source: Option<Uuid>,
    indexed_pending: bool,
    pub focused: bool,
    visible: bool,
    drawer: bool,
    area: Rect,
    reveal: Rect,
    reveal_hosts: Rect,
    reveal_hovered: bool,
    flow_hub_available: bool,
    expanded: HashSet<String>,
    selected: Option<Action>,
    hover: Option<Action>,
    hits: Vec<(Rect, Row)>,
    control_hits: Vec<(Rect, Action)>,
    offset: usize,
    pending: Option<ProjectRequest>,
    pub(crate) creating: Option<Uuid>,
    remote_creation: Option<(RemoteHost, Option<String>, Uuid)>,
    requests: HashMap<Uuid, u64>,
    issued: u64,
    applied: u64,
    refresh_needed: bool,
    undo: Option<String>,
    undo_remote: Option<RemoteProjectChange>,
    error: Option<String>,
    opened: Vec<OpenSession>,
    session_status: HashMap<Uuid, SessionStatus>,
    remote_status: HashMap<(RemoteHost, Uuid), remote_status::Status>,
    animation_started: Instant,
    memberships: HashMap<Uuid, Option<String>>,
    auto_pins: Vec<String>,
    close_requests: VecDeque<SessionTarget>,
    hosts: std::collections::BTreeMap<
        String,
        Option<Result<crate::project_hub::RemoteProjects, String>>,
    >,
    registrations: HashMap<String, HostRegistration>,
    registrations_read: Option<crate::control::ControlTicket>,
    hidden_hosts: BTreeSet<String>,
    collapsed_hosts: BTreeSet<String>,
    startup_host: Option<String>,
    host_filter: Option<host_filter::HostFilter>,
    expanded_remote: Vec<(crate::control::RemoteHost, Option<String>)>,
    remote_sessions: HashMap<(RemoteHost, Option<String>), RemoteSessions>,
    remote_requests: Vec<RemoteDirectoryRequest>,
    remote_errors: Vec<(RemoteDirectoryRequest, String)>,
    remote_edits: HashMap<RemoteHost, crate::control::ControlTicket>,
}

impl Default for ProjectSidebar {
    fn default() -> Self {
        Self {
            directory: ProjectDirectory::default(),
            source: None,
            indexed_pending: false,
            focused: false,
            visible: true,
            drawer: false,
            area: Rect::default(),
            reveal: Rect::default(),
            reveal_hosts: Rect::default(),
            reveal_hovered: false,
            flow_hub_available: false,
            expanded: HashSet::new(),
            selected: None,
            hover: None,
            hits: vec![],
            control_hits: vec![],
            offset: 0,
            pending: None,
            creating: None,
            remote_creation: None,
            requests: HashMap::new(),
            issued: 0,
            applied: 0,
            refresh_needed: false,
            undo: None,
            undo_remote: None,
            error: None,
            opened: vec![],
            session_status: HashMap::new(),
            remote_status: HashMap::new(),
            animation_started: Instant::now(),
            memberships: HashMap::new(),
            auto_pins: vec![],
            close_requests: VecDeque::new(),
            hosts: Default::default(),
            registrations: Default::default(),
            registrations_read: None,
            hidden_hosts: Default::default(),
            collapsed_hosts: Default::default(),
            startup_host: None,
            host_filter: None,
            expanded_remote: Vec::new(),
            remote_sessions: HashMap::new(),
            remote_requests: Vec::new(),
            remote_errors: Vec::new(),
            remote_edits: HashMap::new(),
        }
    }
}

impl ProjectSidebar {
    pub(crate) fn has_configured_hosts(&self) -> bool {
        !self.hosts.is_empty()
    }

    pub(crate) fn configured_host_aliases(&self) -> Vec<String> {
        self.hosts.keys().cloned().collect()
    }

    pub(crate) fn configured_remote_host(&self, alias: &str) -> Option<RemoteHost> {
        self.hosts
            .get(alias)?
            .as_ref()?
            .as_ref()
            .ok()
            .map(|projects| projects.host.clone())
    }

    pub(crate) fn host_status_summary(&self, alias: &str) -> Option<Result<usize, String>> {
        self.hosts.get(alias)?.as_ref().map(|result| match result {
            Ok(projects) => Ok(projects
                .groups
                .iter()
                .map(|group| group.session_count as usize)
                .sum()),
            Err(error) => Err(error.clone()),
        })
    }

    pub(crate) fn hidden_hosts(&self) -> BTreeSet<String> {
        let mut hidden = self.hidden_hosts.clone();
        if let Some(host) = &self.startup_host {
            hidden.remove(host);
        }
        hidden
    }

    pub(crate) fn saved_hidden_hosts(&self) -> BTreeSet<String> {
        self.hidden_hosts.clone()
    }

    pub(crate) fn reveal_startup_host(&mut self, host: String) {
        self.startup_host = Some(host);
    }

    pub(crate) fn open_host_filter(&mut self, tx: Option<&ControlSender>) {
        self.focused = true;
        self.host_filter = Some(host_filter::HostFilter::default());
        self.registrations_read = tx.and_then(|tx| {
            tx.send_tracked(TuiControl::ReadHostRegistrations)
                .ok()
                .flatten()
        });
    }

    pub(crate) fn finish_registration_read(
        &mut self,
        ticket: Option<&crate::control::ControlTicket>,
    ) -> bool {
        if self
            .registrations_read
            .as_ref()
            .is_some_and(|pending| Some(pending) == ticket)
        {
            self.registrations_read = None;
            true
        } else {
            false
        }
    }

    pub(crate) fn registration_saved(
        &mut self,
        registrations: Vec<HostRegistration>,
        tx: Option<&ControlSender>,
    ) {
        self.registrations_read = None;
        self.configured_hosts(registrations, tx);
    }

    fn host_hidden(&self, alias: &str) -> bool {
        self.startup_host.as_deref() != Some(alias) && self.hidden_hosts.contains(alias)
    }

    pub(crate) fn restore_hidden_hosts(&mut self, hidden: BTreeSet<String>) {
        self.hidden_hosts = hidden;
    }

    pub(crate) fn project_changed(&mut self, session: Uuid, project: Option<&std::path::Path>) {
        self.memberships.insert(
            session,
            project.map(|root| root.to_string_lossy().into_owned()),
        );
        for open in &mut self.opened {
            if open.flow.session_target() == Some(SessionTarget::Persistent(session)) {
                open.pin_when_resolved = true;
            }
        }
        self.refresh_needed = true;
    }

    pub(crate) fn take_close(&mut self) -> Option<SessionTarget> {
        self.close_requests.pop_front()
    }

    pub(crate) fn close(&mut self, target: &SessionTarget) {
        self.opened
            .retain(|session| session.flow.session_target().as_ref() != Some(target));
        if let SessionTarget::Remote { host, session } = target {
            self.remote_status.remove(&(host.clone(), *session));
        }
        if matches!(&self.selected, Some(Action::Close(_, selected)) if selected == target) {
            self.selected = self.selected.as_ref().map(Action::row_action);
        }
    }

    pub(crate) fn remote_session_removed(&mut self, target: &SessionTarget) {
        if let SessionTarget::Remote { host, session } = target {
            for ((source, _), page) in &mut self.remote_sessions {
                if source == host {
                    page.entries.retain(|entry| entry.id.0 != *session);
                }
            }
            if let Some(Some(Ok(projects))) = self.hosts.get_mut(host.alias.as_ref())
                && projects.host == *host
            {
                for group in &mut projects.groups {
                    group.preview.retain(|entry| entry.id.0 != *session);
                }
            }
        }
        if self.open_flow(target).is_some() && !self.close_requests.contains(target) {
            self.close_requests.push_back(target.clone());
        }
    }

    pub(crate) fn open_flow(&self, target: &SessionTarget) -> Option<&ViewAddress> {
        self.opened
            .iter()
            .find(|session| session.flow.session_target().as_ref() == Some(target))
            .map(|session| &session.flow)
    }

    pub(crate) fn focused(
        &mut self,
        handle: &crate::TuiHandle,
        snapshot: Option<atman_runtime::flow_runtime::live::PreviewSnapshot>,
    ) {
        let Some(binding) = handle.control_tx.as_ref().and_then(|tx| tx.binding()) else {
            return;
        };
        let Some(target) = binding.flow.session_target() else {
            return;
        };
        let index = self
            .opened
            .iter()
            .position(|session| session.flow.session_target().as_ref() == Some(&target))
            .unwrap_or_else(|| {
                self.opened.push(OpenSession {
                    flow: binding.flow.clone(),
                    project_root: handle.project_root.clone(),
                    title: None,
                    preview: None,
                    pin_when_resolved: true,
                });
                self.opened.len() - 1
            });
        let session = &mut self.opened[index];
        if session.flow != binding.flow {
            session.preview = None;
        }
        session.flow = binding.flow.clone();
        session.project_root = handle.project_root.clone();
        if handle.session_name.is_some() {
            session.title = handle.session_name.clone();
        }
        if let Some(snapshot) =
            snapshot.filter(|snapshot| binding.flow.instance() == Some(&snapshot.flow))
        {
            if !snapshot.text.is_empty() {
                session.preview = Some(snapshot.text);
            }
        }
        if let SessionTarget::Persistent(id) = target
            && let Some(status) = self.session_status.get_mut(&id)
        {
            status.unread = None;
        }
        if let SessionTarget::Remote { host, session } = &target
            && let Some(status) = self.remote_status.get_mut(&(host.clone(), *session))
        {
            status.clear_unread();
        }
        self.resolve_opened();
    }

    pub(crate) fn observe(
        &mut self,
        snapshot: atman_runtime::flow_runtime::live::PreviewSnapshot,
        title: Option<Option<String>>,
    ) {
        let Some(session) = self
            .opened
            .iter_mut()
            .find(|session| session.flow.instance() == Some(&snapshot.flow))
        else {
            return;
        };
        if !snapshot.text.is_empty() {
            session.preview = Some(snapshot.text);
        }
        if let Some(title) = title {
            session.title = title;
        }
    }

    pub(crate) fn mark_refresh_needed(&mut self) {
        self.refresh_needed = true;
    }

    pub(crate) fn knows_local_session(&self, id: Uuid) -> bool {
        let target = SessionTarget::Persistent(id);
        self.opened
            .iter()
            .any(|open| open.flow.session_target().as_ref() == Some(&target))
            || self
                .directory
                .sessions
                .values()
                .any(|rows| rows.iter().any(|row| row.target == target))
    }

    pub(crate) fn observe_status(
        &mut self,
        id: Uuid,
        (running, waiting, outcome): (bool, bool, Option<TurnOutcome>),
    ) {
        let status = self.session_status.entry(id).or_default();
        if running && !status.running {
            status.unread = None;
        }
        status.running = running;
        status.waiting = waiting;
        if let Some(outcome) = outcome {
            status.unread = Some(outcome);
        }
    }

    fn has_live_marker(&self, target: &SessionTarget) -> bool {
        match target {
            SessionTarget::Remote { host, session } => self
                .remote_status
                .get(&(host.clone(), *session))
                .is_some_and(remote_status::Status::has_live_marker),
            SessionTarget::Persistent(id) => self
                .session_status
                .get(id)
                .is_some_and(|status| status.waiting || status.running || status.unread.is_some()),
            _ => false,
        }
    }

    fn session_marker(&self, target: &SessionTarget, current: bool) -> Option<SessionMarker> {
        if let SessionTarget::Remote { host, session } = target
            && let Some(marker) = self
                .remote_status
                .get(&(host.clone(), *session))
                .and_then(|status| status.marker(current))
        {
            return Some(marker);
        }
        if let SessionTarget::Persistent(id) = target
            && let Some(status) = self.session_status.get(id)
        {
            if status.waiting {
                return Some(SessionMarker::Waiting);
            }
            if status.running {
                return Some(SessionMarker::Running);
            }
            if !current && let Some(outcome) = status.unread {
                return Some(SessionMarker::Finished(outcome));
            }
        }
        if current {
            return Some(SessionMarker::Current);
        }
        self.open_flow(target).map(|_| SessionMarker::Open)
    }

    /// Roll up child session activity (`Waiting` > `Running` > `Finished`) onto a collapsed project
    /// header so background cross-session work is visible even while the project is folded.
    fn collapsed_project_marker(
        &self,
        action: &Action,
        current: Option<&SessionTarget>,
    ) -> Option<SessionMarker> {
        let mut best: Option<SessionMarker> = None;
        let mut merge = |target: &SessionTarget| {
            let marker = self.session_marker(target, current == Some(target));
            let priority = |m: Option<SessionMarker>| match m {
                Some(SessionMarker::Waiting) => 3,
                Some(SessionMarker::Running) => 2,
                Some(SessionMarker::Finished(_)) => 1,
                _ => 0,
            };
            if priority(marker) > priority(best) {
                best = marker;
            }
        };
        match action {
            Action::Expand(id) if !self.expanded.contains(id) => {
                if let Some(sessions) = self.directory.sessions.get(id) {
                    for session in sessions {
                        merge(&session.target);
                    }
                }
            }
            Action::RemoteProject(host, project_root)
                if !self
                    .expanded_remote
                    .contains(&(host.clone(), project_root.clone())) =>
            {
                let selected = (host.clone(), project_root.clone());
                if let Some(page) = self.remote_sessions.get(&selected) {
                    for session in &page.entries {
                        merge(&SessionTarget::Remote {
                            host: host.clone(),
                            session: session.id.0,
                        });
                    }
                } else if let Some(Some(Ok(groups))) = self.hosts.get(host.alias.as_ref())
                    && let Some(group) = groups
                        .groups
                        .iter()
                        .find(|g| g.project_root == *project_root)
                {
                    for session in &group.preview {
                        merge(&SessionTarget::Remote {
                            host: host.clone(),
                            session: session.id.0,
                        });
                    }
                }
            }
            _ => {}
        }
        best
    }

    fn resolve_opened(&mut self) {
        for session in &mut self.opened {
            let Some(target) = session.flow.session_target() else {
                continue;
            };
            let membership = match &target {
                SessionTarget::Persistent(id) => self.memberships.get(id),
                _ => None,
            };
            let project = if let Some(membership) = membership {
                if let Some(root) = membership {
                    let id = self
                        .directory
                        .projects
                        .iter()
                        .find(|project| project.root.to_string_lossy() == root.as_str())
                        .map(|project| project.fingerprint.clone());
                    if id.is_none() {
                        continue;
                    }
                    id
                } else {
                    None
                }
            } else {
                self.directory
                    .sessions
                    .iter()
                    .find(|(_, rows)| rows.iter().any(|row| row.target == target))
                    .map(|(id, _)| id.clone())
                    .or_else(|| {
                        self.directory
                            .projects
                            .iter()
                            .find(|project| {
                                session.project_root.as_deref()
                                    == Some(project.root.to_string_lossy().as_ref())
                            })
                            .map(|project| project.fingerprint.clone())
                    })
            };
            let id = if let Some(id) = project {
                id
            } else {
                if self.source.is_none() {
                    continue;
                }
                if !self
                    .directory
                    .projects
                    .iter()
                    .any(|project| project.fingerprint == UNASSIGNED_PROJECT)
                {
                    let now = chrono::Utc::now();
                    self.directory
                        .projects
                        .push(atman_runtime::project_catalog::ProjectRecord {
                            fingerprint: UNASSIGNED_PROJECT.into(),
                            root: Default::default(),
                            display_name: "Sessions".into(),
                            pinned: false,
                            archived: false,
                            first_seen: now,
                            last_opened: now,
                        });
                }
                UNASSIGNED_PROJECT.into()
            };
            for (project, rows) in &mut self.directory.sessions {
                if project != &id {
                    rows.retain(|row| row.target != target);
                }
            }
            let rows = self.directory.sessions.entry(id.clone()).or_default();
            if !rows.iter().any(|row| row.target == target) {
                rows.push(crate::project_hub::ProjectSession {
                    target,
                    title: session
                        .title
                        .clone()
                        .unwrap_or_else(|| "New session".into()),
                    activity: String::new(),
                    preview: session.preview.clone(),
                    updated_at: String::new(),
                    updated_time: None,
                    goal: None,
                    is_current: false,
                });
            }
            if session.pin_when_resolved {
                session.pin_when_resolved = false;
                self.expanded.insert(id.clone());
                if id != UNASSIGNED_PROJECT
                    && self
                        .directory
                        .projects
                        .iter()
                        .any(|project| project.fingerprint == id && !project.pinned)
                    && !self.auto_pins.contains(&id)
                {
                    self.auto_pins.push(id);
                }
            }
        }
    }

    pub fn available(&self) -> bool {
        !self.area.is_empty()
    }

    pub fn has_pending(&self) -> bool {
        !self.requests.is_empty()
            || self.creating.is_some()
            || self.hosts.values().any(Option::is_none)
            || !self.remote_requests.is_empty()
            || !self.remote_edits.is_empty()
            || self.registrations_read.is_some()
    }

    pub(crate) fn has_active_animation(&self) -> bool {
        self.visible
            && !self.area.is_empty()
            && (self.has_pending()
                || self.indexed_pending
                || self.hits.iter().any(|(_, row)| match &row.action {
                    Action::Session(_, target) => {
                        self.session_marker(target, false) == Some(SessionMarker::Running)
                    }
                    Action::Expand(_) | Action::RemoteProject(..) => {
                        self.collapsed_project_marker(&row.action, None)
                            == Some(SessionMarker::Running)
                    }
                    _ => false,
                }))
    }

    pub fn creation_finished(&mut self, id: Uuid, error: Option<String>) -> bool {
        if self.creating != Some(id) {
            return false;
        }
        self.creating = None;
        if error.is_none() {
            self.remote_creation = None;
            self.focused = false;
            if self.drawer {
                self.hide();
            }
        }
        self.error = error;
        true
    }

    pub(crate) fn refresh_after_creation(
        &mut self,
        tx: Option<&ControlSender>,
        flow: &ViewAddress,
    ) {
        match flow {
            ViewAddress::Remote { host, .. } => {
                if let Some(tx) = tx {
                    let _ = tx.send(TuiControl::RetryHostDirectory(host.alias.to_string()));
                }
            }
            _ => self.request(tx, None),
        }
    }

    pub fn toggle(&mut self, tx: Option<&ControlSender>) {
        if self.area.is_empty() {
            self.visible = true;
            self.drawer = true;
            self.focused = true;
            self.request(tx, None);
        } else {
            self.hide();
        }
    }

    fn hide(&mut self) {
        self.visible = false;
        self.drawer = false;
        self.focused = false;
        self.reveal_hovered = false;
        self.host_filter = None;
    }

    /// Width negotiation happens once before any flow surface is rendered.
    pub fn layout(&mut self, canvas: Rect) -> Rect {
        self.area = Rect::default();
        self.reveal_hosts = Rect::default();
        self.reveal = Rect::new(
            canvas.x,
            canvas.y + 1,
            canvas.width.min(3),
            canvas.height.saturating_sub(1).min(3),
        );
        self.hits.clear();
        self.control_hits.clear();
        if !self.visible || (canvas.width < 110 && !self.drawer) {
            self.reveal_hosts =
                Rect::new(canvas.x, canvas.y + 5, canvas.width.min(3), 3).intersection(canvas);
        }
        if !self.visible {
            return canvas;
        }
        if canvas.width >= 110 {
            self.reveal = Rect::default();
            self.drawer = false;
            let width = if canvas.width >= 132 { 32 } else { 30 };
            self.area = Rect::new(canvas.x, canvas.y, width, canvas.height);
            Rect::new(
                canvas.x + width + 2,
                canvas.y,
                canvas.width - (width + 2),
                canvas.height,
            )
        } else if self.drawer {
            self.reveal = Rect::default();
            self.area = Rect::new(canvas.x, canvas.y, canvas.width.min(30), canvas.height);
            canvas
        } else {
            self.focused = self.host_filter.is_some();
            canvas
        }
    }

    pub fn request(&mut self, tx: Option<&ControlSender>, mutation: Option<ProjectMutation>) {
        if let Some(tx) = tx
            && mutation.is_none()
        {
            let hidden = self.hidden_hosts();
            for (alias, state) in &mut self.hosts {
                if state.is_some()
                    && !hidden.contains(alias)
                    && tx
                        .send(TuiControl::RetryHostDirectory(alias.clone()))
                        .is_ok()
                {
                    *state = None;
                }
            }
        }
        if self.pending.is_some() {
            self.refresh_needed |= mutation.is_none();
            return;
        }
        self.refresh_needed = false;
        let request = ProjectRequest {
            id: Uuid::new_v4(),
            mutation,
        };
        self.pending = Some(request.clone());
        self.track(request.id);
        self.error = None;
        if tx.is_none_or(|tx| tx.send(TuiControl::Projects(request.clone())).is_err()) {
            self.result(request.id, &Err("Project directory is unavailable".into()));
        }
    }

    pub fn track(&mut self, id: Uuid) {
        self.issued += 1;
        self.requests.insert(id, self.issued);
    }

    pub fn result(&mut self, id: Uuid, result: &Result<ProjectDirectory, String>) {
        let own = self
            .pending
            .as_ref()
            .is_some_and(|request| request.id == id);
        let generation = self.requests.remove(&id);
        // A newer read may have completed before an older mutation. Reconcile
        // after outstanding replies rather than restoring an old projection.
        self.refresh_needed |=
            result.is_ok() && generation.is_some_and(|generation| generation < self.applied);
        if let Ok(directory) = result
            && generation.is_some_and(|generation| generation >= self.applied)
        {
            self.applied = generation.unwrap();
            let mut directory = directory.clone();
            crate::project_hub::retain_details(&mut directory.sessions, &self.directory.sessions);
            for project in &self.directory.projects {
                if self.opened.iter().any(|session| {
                    session.project_root.as_deref() == Some(project.root.to_string_lossy().as_ref())
                }) && !directory
                    .projects
                    .iter()
                    .any(|incoming| incoming.fingerprint == project.fingerprint)
                {
                    directory.projects.push(project.clone());
                }
            }
            self.directory = directory;
            self.source = Some(id);
            self.resolve_opened();
        }
        if own {
            let request = self.pending.take().unwrap();
            match result {
                Ok(_) => {
                    if let Some(ProjectMutation::SetPinned {
                        fingerprint,
                        pinned,
                    }) = request.mutation
                    {
                        self.undo = (!pinned).then_some(fingerprint);
                    }
                }
                Err(error) => self.error = Some(error.clone()),
            }
        }
    }

    pub fn refresh_if_needed(&mut self, tx: Option<&ControlSender>) {
        if self.pending.is_none()
            && self.requests.is_empty()
            && let Some(fingerprint) = self.auto_pins.pop()
        {
            self.request(
                tx,
                Some(ProjectMutation::SetPinned {
                    fingerprint,
                    pinned: true,
                }),
            );
            return;
        }
        if self.refresh_needed && self.pending.is_none() {
            self.request(tx, None);
        }
    }

    pub(crate) fn browse_details(
        &mut self,
        source: Uuid,
        session: Uuid,
        details: &crate::project_hub::SessionBrowseDetails,
    ) {
        if self.source == Some(source) && self.requests.is_empty() {
            self.directory.apply_details(session, details);
        }
    }

    pub(crate) fn indexed(
        &mut self,
        source: Uuid,
        result: Option<&crate::project_hub::IndexedSessionsResult>,
    ) {
        if self.source != Some(source) {
            return;
        }
        self.indexed_pending = result.is_none();
        if !self.requests.is_empty() {
            return;
        }
        if let Some(result) = result {
            match result {
                Ok(indexed) => {
                    crate::project_hub::apply_indexed(&mut self.directory.sessions, indexed)
                }
                Err(error) => self.error = Some(error.clone()),
            }
        }
    }

    pub(crate) fn configured_hosts(
        &mut self,
        registrations: Vec<HostRegistration>,
        probe: Option<&ControlSender>,
    ) {
        let registrations: HashMap<_, _> = registrations
            .into_iter()
            .map(|entry| (entry.alias.clone(), entry))
            .collect();
        let unchanged = |alias: &str| {
            self.registrations
                .get(alias)
                .zip(registrations.get(alias))
                .is_some_and(|(old, new)| old == new)
        };
        self.hosts.retain(|alias, _| unchanged(alias));
        self.remote_sessions
            .retain(|(host, _), _| unchanged(&host.alias));
        self.remote_requests
            .retain(|request| unchanged(&request.host.alias));
        self.remote_errors
            .retain(|(request, _)| unchanged(&request.host.alias));
        self.remote_edits.retain(|host, _| unchanged(&host.alias));
        if self
            .undo_remote
            .as_ref()
            .is_some_and(|undo| !unchanged(&undo.host.alias))
        {
            self.undo_remote = None;
        }
        self.expanded_remote
            .retain(|(host, _)| unchanged(&host.alias));
        for alias in registrations.keys() {
            self.hosts.entry(alias.clone()).or_default();
            if !unchanged(alias)
                && let Some(tx) = probe
            {
                let _ = tx.send(TuiControl::RetryHostDirectory(alias.clone()));
            }
        }
        self.registrations = registrations;
    }

    pub(crate) fn host_result(
        &mut self,
        alias: String,
        registration: Option<&HostRegistration>,
        result: Result<crate::project_hub::RemoteProjects, String>,
        tx: Option<&ControlSender>,
    ) {
        if registration.is_some() && registration != self.registrations.get(&alias) {
            return;
        }
        let refreshed_host = result.as_ref().ok().map(|projects| projects.host.clone());
        if let Some(state) = self.hosts.get_mut(&alias) {
            *state = Some(result);
        }
        self.remote_sessions
            .retain(|(host, _), _| host.alias.as_ref() != alias);
        self.remote_requests
            .retain(|request| request.host.alias.as_ref() != alias);
        self.remote_errors
            .retain(|(request, _)| request.host.alias.as_ref() != alias);
        // Re-fetch session lists for any remote projects that are already expanded so refreshing
        // a remote host never leaves expanded projects empty or stale.
        if let Some(host) = refreshed_host {
            let expanded_roots: Vec<Option<String>> = self
                .expanded_remote
                .iter()
                .filter(|(expanded_host, _)| expanded_host.alias.as_ref() == alias)
                .map(|(_, root)| root.clone())
                .collect();
            for project_root in expanded_roots {
                self.read_remote_directory(
                    tx,
                    host.clone(),
                    ProjectDirectoryTarget::Sessions { project_root },
                    None,
                );
            }
        }
    }

    fn read_remote_directory(
        &mut self,
        tx: Option<&ControlSender>,
        host: RemoteHost,
        target: ProjectDirectoryTarget,
        after: Option<ProjectListCursor>,
    ) {
        if self
            .remote_requests
            .iter()
            .any(|request| request.host == host && request.target == target)
        {
            return;
        }
        let request = RemoteDirectoryRequest {
            id: Uuid::now_v7(),
            host,
            target,
            after,
        };
        if let Some(tx) = tx
            && tx
                .send(TuiControl::ReadRemoteDirectory(request.clone()))
                .is_ok()
        {
            self.remote_errors
                .retain(|(old, _)| old.host != request.host || old.target != request.target);
            self.remote_requests.push(request);
        }
    }

    pub(crate) fn remote_directory_result(
        &mut self,
        request: RemoteDirectoryRequest,
        result: Result<RemoteDirectoryPage, String>,
    ) {
        let Some(index) = self
            .remote_requests
            .iter()
            .position(|pending| pending == &request)
        else {
            return;
        };
        self.remote_requests.swap_remove(index);
        let Some(Some(Ok(host))) = self.hosts.get_mut(request.host.alias.as_ref()) else {
            return;
        };
        if host.host != request.host {
            return;
        }
        let RemoteDirectoryPage { page, restarted } = match result {
            Ok(page) => page,
            Err(error) => {
                self.remote_errors.push((request, error));
                return;
            }
        };
        match (request.target, page.rows) {
            (ProjectDirectoryTarget::Projects, ProjectDirectoryRows::Projects { projects })
                if host.next == request.after =>
            {
                if restarted {
                    host.groups.clear();
                    self.remote_sessions
                        .retain(|(host, _), _| host != &request.host);
                    self.remote_errors
                        .retain(|(failed, _)| failed.host != request.host);
                    self.remote_requests
                        .retain(|pending| pending.host != request.host);
                }
                host.groups.extend(projects);
                host.next = page.after;
                host.catalog_revision = page.catalog_revision;
            }
            (
                ProjectDirectoryTarget::Sessions { project_root },
                ProjectDirectoryRows::Sessions {
                    sessions,
                    project_root: observed,
                },
            ) if observed == project_root => {
                let directory = self
                    .remote_sessions
                    .entry((request.host, project_root))
                    .or_default();
                if directory.next == request.after {
                    if request.after.is_none() || restarted {
                        directory.entries.clear();
                    }
                    directory.entries.extend(sessions);
                    directory.next = page.after;
                }
            }
            _ => {}
        }
    }

    pub(crate) fn remote_project_result(
        &mut self,
        ticket: Option<&crate::control::ControlTicket>,
        change: RemoteProjectChange,
        result: Result<atman_proto::projects::EditProjectResponse, String>,
        tx: Option<&ControlSender>,
    ) {
        if ticket.is_none() || self.remote_edits.get(&change.host) != ticket {
            return;
        }
        self.remote_edits.remove(&change.host);
        let alias = change.host.alias.as_ref();
        let Some(Some(Ok(projects))) = self.hosts.get_mut(alias) else {
            return;
        };
        if projects.host != change.host {
            return;
        }
        match result {
            Ok(receipt) if projects.catalog_revision == change.expected_revision => {
                if let Some(index) = projects.groups.iter().position(|group| {
                    group
                        .record
                        .as_ref()
                        .is_some_and(|record| record.fingerprint == receipt.fingerprint)
                }) {
                    if let Some(project) = receipt.project {
                        if matches!(change.edit, RemoteProjectEdit::Pin(false)) {
                            self.undo_remote = Some(RemoteProjectChange {
                                host: change.host.clone(),
                                fingerprint: receipt.fingerprint.clone(),
                                expected_revision: receipt.revision.clone(),
                                edit: RemoteProjectEdit::Pin(true),
                            });
                        } else if matches!(change.edit, RemoteProjectEdit::Pin(true)) {
                            self.undo_remote = None;
                        }
                        projects.groups[index].record = Some(project);
                    } else {
                        let removed = projects.groups.remove(index);
                        let key = (change.host, removed.project_root);
                        self.expanded_remote.retain(|expanded| expanded != &key);
                        self.remote_sessions.remove(&key);
                    }
                    projects.catalog_revision = receipt.revision;
                    return;
                }
            }
            Ok(_) => {}
            Err(error) => self.error = Some(format!("{alias} · {error}")),
        }
        if let Some(tx) = tx {
            let _ = tx.send(TuiControl::RetryHostDirectory(alias.to_owned()));
        }
    }

    pub(crate) fn remote_hub_snapshot(
        &self,
        current: Option<SessionTarget>,
    ) -> crate::project_hub::RemoteHubSnapshot {
        let sessions = self
            .remote_sessions
            .iter()
            .map(|(k, v)| (k.clone(), v.entries.clone()))
            .collect();
        crate::project_hub::RemoteHubSnapshot {
            hosts: self.hosts.clone(),
            sessions,
            current,
        }
    }

    pub(crate) fn remote_hosts_available(&self) -> Vec<RemoteHost> {
        self.hosts
            .values()
            .filter_map(|state| state.as_ref()?.as_ref().ok().map(|p| p.host.clone()))
            .collect()
    }

    pub(crate) fn remote_edit_pending(&self, host: &RemoteHost) -> bool {
        self.remote_edits.contains_key(host)
    }

    pub(crate) fn track_remote_edit(
        &mut self,
        host: RemoteHost,
        ticket: crate::control::ControlTicket,
    ) {
        self.remote_edits.insert(host, ticket);
        self.error = None;
    }

    pub(crate) fn mark_host_loading(&mut self, alias: &str) {
        if let Some(entry) = self.hosts.get_mut(alias) {
            *entry = None;
        }
    }

    pub(crate) fn request_remote_sessions(
        &mut self,
        tx: Option<&ControlSender>,
        host: RemoteHost,
        project_root: Option<String>,
    ) {
        self.read_remote_directory(
            tx,
            host,
            ProjectDirectoryTarget::Sessions { project_root },
            None,
        );
    }

    pub(crate) fn set_remote_creation(
        &mut self,
        host: RemoteHost,
        project_root: Option<String>,
        session: Uuid,
    ) {
        self.remote_creation = Some((host, project_root, session));
        self.error = None;
    }

    fn rows(&self) -> Vec<Row> {
        let row = |action, label: &str| Row {
            action,
            label: label.into(),
            detail: None,
            disabled: false,
        };
        let mut rows = vec![
            row(Action::Hide, "Projects"),
            row(Action::Hub(None), "All projects"),
            row(
                Action::Refresh,
                if self.pending.is_some() {
                    "…"
                } else {
                    "Refresh"
                },
            ),
            row(Action::NewProject, "New project"),
        ];
        if crate::panel_registry::EXTENDED {
            rows.insert(
                2,
                Row {
                    disabled: !self.flow_hub_available,
                    ..row(Action::OpenFlowHub, "Flows")
                },
            );
        }
        if let Some(id) = &self.undo {
            rows.push(row(Action::Pin(id.clone(), true), "Undo unpin"));
        }
        if let Some(undo_remote) = &self.undo_remote {
            rows.push(Row {
                disabled: self.remote_edits.contains_key(&undo_remote.host),
                ..row(
                    Action::EditRemoteProject(Box::new(undo_remote.clone())),
                    "Undo unpin",
                )
            });
        }
        let push_local_projects = |rows: &mut Vec<Row>| {
            let project_has_active = |fingerprint: &str| {
                self.directory
                    .sessions
                    .get(fingerprint)
                    .is_some_and(|rows| {
                        rows.iter().any(|row| {
                            self.open_flow(&row.target).is_some()
                                || self.has_live_marker(&row.target)
                        })
                    })
            };
            let mut projects: Vec<_> = self
                .directory
                .projects
                .iter()
                .filter(|p| p.pinned || project_has_active(&p.fingerprint))
                .collect();
            projects.sort_by_key(|p| {
                (
                    !project_has_active(&p.fingerprint),
                    p.display_name.to_lowercase(),
                    &p.fingerprint,
                )
            });
            for project in projects {
                let id = &project.fingerprint;
                let expanded = self.expanded.contains(id);
                let unavailable = self
                    .directory
                    .details
                    .get(id)
                    .is_some_and(|d| !d.path_available);
                rows.push(Row {
                    action: Action::Expand(id.clone()),
                    label: project.display_name.clone(),
                    detail: Some(if id == UNASSIGNED_PROJECT {
                        "—".into()
                    } else if project.archived {
                        format!("Archived · {}", project.root.display())
                    } else if unavailable {
                        format!("Unavailable · {}", project.root.display())
                    } else {
                        project.root.display().to_string()
                    }),
                    disabled: false,
                });
                if !expanded {
                    continue;
                }
                if let Some(sessions) = self.directory.sessions.get(id) {
                    let ordered = sessions
                        .iter()
                        .filter(|row| {
                            self.open_flow(&row.target).is_some()
                                || self.has_live_marker(&row.target)
                        })
                        .chain(
                            sessions
                                .iter()
                                .filter(|row| {
                                    self.open_flow(&row.target).is_none()
                                        && !self.has_live_marker(&row.target)
                                })
                                .take(5),
                        );
                    for session in ordered {
                        let opened = self.opened.iter().find(|open| {
                            open.flow.session_target().as_ref() == Some(&session.target)
                        });
                        rows.push(Row {
                            action: Action::Session(id.clone(), session.target.clone()),
                            label: opened
                                .and_then(|open| open.title.clone())
                                .unwrap_or_else(|| session.title.clone()),
                            detail: opened
                                .and_then(|open| open.preview.clone())
                                .or_else(|| session.preview.clone())
                                .filter(|preview| !preview.is_empty()),
                            disabled: false,
                        });
                    }
                }
                let mut all = row(Action::Hub(Some(id.clone())), "All");
                all.disabled = id == UNASSIGNED_PROJECT;
                rows.push(all);
                let mut new = row(Action::New(id.clone()), "+ New");
                new.disabled = id == UNASSIGNED_PROJECT
                    || unavailable
                    || project.archived
                    || self.creating.is_some();
                rows.push(new);
                let mut unpin = row(Action::Pin(id.clone(), false), "Unpin");
                unpin.disabled = id == UNASSIGNED_PROJECT || self.pending.is_some();
                rows.push(unpin);
            }
        };

        if self.hosts.is_empty() {
            push_local_projects(&mut rows);
            return rows;
        }

        if !self.host_hidden("local") {
            rows.push(row(Action::CollapseHost("local".into()), "local"));
            if !self.collapsed_hosts.contains("local") {
                push_local_projects(&mut rows);
            }
        }

        for (alias, state) in &self.hosts {
            if self.host_hidden(alias) {
                continue;
            }
            rows.push(row(
                Action::CollapseHost(alias.clone()),
                &format!("@{alias}"),
            ));
            if self.collapsed_hosts.contains(alias) {
                continue;
            }
            let groups = match state {
                None => {
                    rows.push(Row {
                        disabled: true,
                        ..row(Action::Consume, "Loading…")
                    });
                    continue;
                }
                Some(Err(error)) => {
                    rows.push(Row {
                        detail: Some(error.clone()),
                        ..row(Action::RetryHost(alias.clone()), "Retry")
                    });
                    continue;
                }
                Some(Ok(groups)) => groups,
            };
            let group_has_open = |group: &atman_proto::projects::ProjectDirectoryGroup| {
                let selected = (groups.host.clone(), group.project_root.clone());
                let listed = self.remote_sessions.get(&selected);
                let entries =
                    listed.map_or(group.preview.as_slice(), |page| page.entries.as_slice());
                let in_entries = entries.iter().any(|session| {
                    let target = SessionTarget::Remote {
                        host: groups.host.clone(),
                        session: session.id.0,
                    };
                    self.open_flow(&target).is_some() || self.has_live_marker(&target)
                });
                if in_entries {
                    return true;
                }
                self.opened.iter().any(|open| {
                    matches!(
                        open.flow.session_target(),
                        Some(SessionTarget::Remote { ref host, .. }) if host == &groups.host
                    ) && open.project_root == group.project_root
                })
            };
            let mut visible_groups: Vec<_> = groups
                .groups
                .iter()
                .filter(|group| {
                    group.record.as_ref().is_some_and(|record| record.pinned)
                        || group_has_open(group)
                })
                .collect();
            visible_groups.sort_by_key(|group| {
                (
                    !group_has_open(group),
                    group.label.to_lowercase(),
                    group.project_root.clone(),
                )
            });
            if visible_groups.is_empty() {
                rows.push(Row {
                    action: Action::RemoteHub(alias.clone(), None),
                    label: "Pin projects in Hub · ≡".into(),
                    detail: None,
                    disabled: false,
                });
                continue;
            }
            for group in visible_groups {
                let selected = (groups.host.clone(), group.project_root.clone());
                let expanded = self.expanded_remote.contains(&selected);
                rows.push(Row {
                    action: Action::RemoteProject(groups.host.clone(), group.project_root.clone()),
                    label: group.label.clone(),
                    detail: Some(match &group.project_root {
                        Some(root) => match &group.record {
                            Some(record) if record.archived => format!("Archived · {root}"),
                            Some(record) if record.path_available == Some(false) => {
                                format!("Unavailable · {root}")
                            }
                            _ => root.clone(),
                        },
                        None => "—".into(),
                    }),
                    disabled: false,
                });
                if !expanded {
                    continue;
                }
                let listed = self.remote_sessions.get(&selected);
                let entries =
                    listed.map_or(group.preview.as_slice(), |page| page.entries.as_slice());
                let mut seen_sessions = HashSet::new();
                // Show open sessions first (matching local), then up to 5 unopened sessions.
                for open in &self.opened {
                    if let Some(SessionTarget::Remote { host, session }) =
                        open.flow.session_target()
                        && host == groups.host
                        && open.project_root == group.project_root
                        && seen_sessions.insert(session)
                    {
                        let entry = entries.iter().find(|e| e.id.0 == session);
                        let target = SessionTarget::Remote { host, session };
                        rows.push(Row {
                            action: Action::Session(String::new(), target),
                            label: open
                                .title
                                .clone()
                                .or_else(|| entry.map(|e| e.title.clone()))
                                .unwrap_or_else(|| "New session".into()),
                            detail: open
                                .preview
                                .clone()
                                .or_else(|| entry.and_then(|e| e.preview.clone()))
                                .filter(|preview| !preview.is_empty()),
                            disabled: false,
                        });
                    }
                }
                let mut unopened_count = 0usize;
                for session in entries {
                    if !seen_sessions.insert(session.id.0) {
                        continue;
                    }
                    let target = SessionTarget::Remote {
                        host: groups.host.clone(),
                        session: session.id.0,
                    };
                    let opened = self
                        .opened
                        .iter()
                        .find(|open| open.flow.session_target().as_ref() == Some(&target));
                    let live = self.has_live_marker(&target);
                    if opened.is_none() && !live {
                        if unopened_count >= 5 {
                            continue;
                        }
                        unopened_count += 1;
                    }
                    rows.push(Row {
                        action: Action::Session(String::new(), target),
                        label: opened
                            .and_then(|open| open.title.clone())
                            .unwrap_or_else(|| session.title.clone()),
                        detail: opened
                            .and_then(|open| open.preview.clone())
                            .or_else(|| session.preview.clone())
                            .filter(|preview| !preview.is_empty()),
                        disabled: !session.available || session.kind != ProjectSessionKind::Native,
                    });
                }

                // Exact same 3-button bottom action bar as local: `≡` (All in Hub) · `+` (New) · `×` (Unpin).
                let fingerprint = group
                    .record
                    .as_ref()
                    .map(|r| r.fingerprint.clone())
                    .or_else(|| group.project_root.clone())
                    .unwrap_or_else(|| "__unassigned__".to_string());
                rows.push(row(
                    Action::RemoteHub(alias.clone(), Some(fingerprint)),
                    "All",
                ));
                let archived = group.record.as_ref().is_some_and(|r| r.archived);
                let unavailable =
                    group.record.as_ref().and_then(|r| r.path_available) == Some(false);
                if let Some(root) = &group.project_root {
                    rows.push(Row {
                        disabled: self.creating.is_some() || archived || unavailable,
                        ..row(
                            Action::NewRemote(groups.host.clone(), Some(root.clone())),
                            "+ New",
                        )
                    });
                }
                let pending_edit = self.remote_edits.contains_key(&groups.host);
                if let Some(record) = &group.record {
                    let unpin_change = RemoteProjectChange {
                        host: groups.host.clone(),
                        fingerprint: record.fingerprint.clone(),
                        expected_revision: groups.catalog_revision.clone(),
                        edit: RemoteProjectEdit::Pin(false),
                    };
                    rows.push(Row {
                        disabled: pending_edit || !record.pinned,
                        ..row(Action::EditRemoteProject(Box::new(unpin_change)), "Unpin")
                    });
                }
            }
        }
        rows
    }

    pub fn render(
        &mut self,
        frame: &mut Frame,
        current: Option<&SessionTarget>,
        animation_frame: u32,
        flow_hub_available: bool,
    ) {
        self.flow_hub_available = flow_hub_available;
        self.render_projects(frame, current, animation_frame);
        if self.host_filter.is_none() {
            return;
        }
        let hidden = self.hidden_hosts();
        let anchor = self
            .control_hits
            .iter()
            .find_map(|(rect, action)| (*action == Action::OpenHostFilter).then_some(*rect))
            .unwrap_or(self.reveal_hosts);
        let (x, width) = if self.area.is_empty() {
            (anchor.right() + 1, 30)
        } else {
            (self.area.x, self.area.width.max(28))
        };
        if let Some(filter) = &mut self.host_filter {
            let hosts = std::iter::once("local".to_owned()).chain(self.hosts.keys().cloned());
            filter.render(frame, Rect { x, ..anchor }, width, hosts, &hidden);
        }
    }

    fn render_projects(
        &mut self,
        frame: &mut Frame,
        current: Option<&SessionTarget>,
        animation_frame: u32,
    ) {
        self.hits.clear();
        self.control_hits.clear();
        if self.area.is_empty() {
            for (rect, icon, hovered) in [
                (self.reveal, "P", self.reveal_hovered),
                (
                    self.reveal_hosts,
                    "H",
                    self.hover == Some(Action::OpenHostFilter),
                ),
            ] {
                if rect.height < 3 || rect.width < 3 {
                    continue;
                }
                let t = crate::theme::theme();
                let background = crate::settings_form::record_background(&t, false, hovered);
                crate::sanitize_widget_edges(frame, rect);
                frame.render_widget(
                    Paragraph::new(format!("\n{icon}"))
                        .alignment(Alignment::Center)
                        .style(
                            Style::default()
                                .bg(background)
                                .fg(t.project_title_fg.into()),
                        ),
                    rect,
                );
                if icon == "H" && hovered && self.host_filter.is_none() {
                    let hint = Rect::new(rect.right(), rect.y + 1, 7, 1).intersection(frame.area());
                    crate::sanitize_widget_edges(frame, hint);
                    frame.render_widget(
                        Paragraph::new(" Hosts ").style(
                            Style::default()
                                .bg(background)
                                .fg(t.project_title_fg.into()),
                        ),
                        hint,
                    );
                }
            }
            return;
        }
        let t = crate::theme::theme();
        let highlight = running_highlight(self.animation_started.elapsed());
        frame.render_widget(Clear, self.area);
        frame.render_widget(
            crate::surface::block(crate::surface::Role::ProjectRail),
            self.area,
        );
        let focused = self.focused && self.host_filter.is_none();
        let rows = self.rows();
        if !rows
            .iter()
            .any(|row| Some(row.action.clone()) == self.selected.as_ref().map(Action::row_action))
        {
            self.selected = rows.first().map(|row| row.action.clone());
        }
        self.offset = self.offset.min(rows.len().saturating_sub(1));
        let footer_height = 3u16;
        let bottom = self.area.bottom().saturating_sub(footer_height);
        let positions = record_positions(&rows, self.area.width);
        let max_scroll = positions.last().map_or(0, |rect| {
            rect.bottom()
                .saturating_sub(self.area.height.saturating_sub(3))
        });
        let scroll = positions
            .get(self.offset.max(HEADER_ROWS))
            .map_or(0, |rect| rect.y.saturating_sub(PROJECTS_TOP))
            .min(max_scroll);
        frame.render_widget(
            Paragraph::new(if self.hosts.is_empty() {
                "PINNED PROJECTS"
            } else {
                "HOSTS & PROJECTS"
            })
            .style(Style::default().fg(t.project_meta_fg.into())),
            Rect::new(
                self.area.x + 2,
                self.area.y + 7,
                self.area.width.saturating_sub(4),
                1,
            )
            .intersection(self.area),
        );
        for (index, (row, position)) in rows.into_iter().zip(positions).enumerate() {
            if index >= HEADER_ROWS && position.y < scroll + PROJECTS_TOP {
                continue;
            }
            let y = self.area.y
                + position
                    .y
                    .saturating_sub(if index >= HEADER_ROWS { scroll } else { 0 });
            if y + position.height > bottom {
                continue;
            }
            let rect = Rect::new(self.area.x + position.x, y, position.width, position.height);
            let is_selected = focused && self.selected.as_ref() == Some(&row.action);
            let is_hovered = self.hover.as_ref() == Some(&row.action);
            let bg =
                if matches!(&row.action, Action::CollapseHost(_)) && !is_selected && !is_hovered {
                    crate::theme::ThemeColor::new(crate::surface::Role::ProjectRail.background())
                        .lerp(t.work_hover_bg, 0.32)
                } else {
                    crate::settings_form::record_background(&t, is_selected, is_hovered)
                };
            frame.render_widget(
                crate::surface::block(crate::surface::Role::ProjectRail)
                    .style(Style::default().bg(bg)),
                rect,
            );
            let current_session =
                matches!(&row.action, Action::Session(_, target) if Some(target) == current);
            let session = matches!(row.action, Action::Session(..));
            let is_remote_host_action = matches!(row.action, Action::NewRemote(_, None));
            let symbol = row.action.symbol();
            let style = Style::default()
                .bg(bg)
                .fg(if row.disabled || symbol.is_some() {
                    t.project_meta_fg.into()
                } else if is_remote_host_action {
                    if is_selected || is_hovered {
                        t.project_title_fg.into()
                    } else {
                        t.project_meta_fg.into()
                    }
                } else if session {
                    t.project_session_fg.into()
                } else {
                    t.project_title_fg.into()
                });
            let style = if row.disabled {
                style.add_modifier(Modifier::DIM)
            } else {
                style
            };
            let row_marker = match &row.action {
                Action::Session(_, target) => self.session_marker(target, current_session),
                Action::Expand(_) | Action::RemoteProject(..) => {
                    self.collapsed_project_marker(&row.action, current)
                }
                _ => None,
            };
            if let Some(marker) = row_marker {
                for y in rect.y..rect.bottom() {
                    let row = y - rect.y;
                    let color = match marker {
                        SessionMarker::Running => {
                            let position =
                                f64::from(row) / f64::from(rect.height.saturating_sub(1).max(1));
                            t.accent
                                .lerp(t.work_bg, 0.68 * (position - highlight).abs())
                        }
                        SessionMarker::Waiting => *t.warn,
                        SessionMarker::Finished(TurnOutcome::Completed) => *t.project_completed_fg,
                        SessionMarker::Finished(TurnOutcome::Interrupted(
                            Interruption::Cancelled,
                        )) => *t.warn,
                        SessionMarker::Finished(TurnOutcome::Interrupted(_)) => *t.error,
                        SessionMarker::Current => *t.accent,
                        SessionMarker::Open => t.accent.lerp(t.work_bg, 0.65),
                    };
                    let symbol = if marker == SessionMarker::Waiting && row == 1 {
                        "?"
                    } else {
                        "▌"
                    };
                    frame.render_widget(
                        Paragraph::new(symbol).style(Style::default().fg(color).bg(bg)),
                        Rect::new(rect.x, y, 1, 1),
                    );
                }
            }
            let is_host_header = matches!(&row.action, Action::CollapseHost(_));
            let is_remote_host_header =
                matches!(&row.action, Action::CollapseHost(alias) if alias != "local");
            if is_host_header {
                let marker_color = if is_remote_host_header {
                    *t.accent
                } else {
                    *t.project_meta_fg
                };
                for marker_y in rect.y..rect.bottom() {
                    frame.render_widget(
                        Paragraph::new("▎").style(Style::default().fg(marker_color).bg(bg)),
                        Rect::new(rect.x, marker_y, 1, 1),
                    );
                }
            }
            let padding = if matches!(row.action, Action::Hub(None)) {
                2
            } else if rect.width < self.area.width {
                1
            } else {
                2
            };
            let width = rect.width.saturating_sub(padding * 2);
            let has_fold_toggle = matches!(
                row.action,
                Action::Expand(_) | Action::RemoteProject(..) | Action::CollapseHost(_)
            );
            let label = if let Some(symbol) = symbol {
                if row.action == Action::Refresh && (self.has_pending() || self.indexed_pending) {
                    crate::loading::glyph(animation_frame).into()
                } else {
                    symbol.into()
                }
            } else if matches!(row.action, Action::Hide) {
                format!("Projects{}‹", " ".repeat(width.saturating_sub(9) as usize))
            } else {
                crate::width::truncate(
                    &row.label,
                    width.saturating_sub(if session || has_fold_toggle { 2 } else { 0 }) as usize,
                )
            };
            let line = if session {
                Line::from(vec![Span::raw("  "), Span::styled(label, style)])
            } else if let Action::Expand(id) = &row.action {
                let gap = width.saturating_sub(crate::width::width(&label) as u16 + 1);
                Line::from(vec![
                    Span::styled(label, style.add_modifier(Modifier::BOLD)),
                    Span::raw(" ".repeat(gap as usize)),
                    Span::styled(
                        if self.expanded.contains(id) {
                            "−"
                        } else {
                            "+"
                        },
                        style.fg(t.project_meta_fg.into()),
                    ),
                ])
            } else if let Action::RemoteProject(host, root) = &row.action {
                let expanded = self
                    .expanded_remote
                    .iter()
                    .any(|(h, r)| h == host && r == root);
                let gap = width.saturating_sub(crate::width::width(&label) as u16 + 1);
                Line::from(vec![
                    Span::styled(label, style.add_modifier(Modifier::BOLD)),
                    Span::raw(" ".repeat(gap as usize)),
                    Span::styled(
                        if expanded { "−" } else { "+" },
                        style.fg(t.project_meta_fg.into()),
                    ),
                ])
            } else if let Action::CollapseHost(alias) = &row.action {
                let collapsed = self.collapsed_hosts.contains(alias);
                let title_style = if alias == "local" {
                    style.add_modifier(Modifier::BOLD)
                } else {
                    style.fg(t.accent.into()).add_modifier(Modifier::BOLD)
                };
                let gap = width.saturating_sub(crate::width::width(&label) as u16 + 1);
                Line::from(vec![
                    Span::styled(label, title_style),
                    Span::raw(" ".repeat(gap as usize)),
                    Span::styled(
                        if collapsed { "+" } else { "−" },
                        style.fg(t.project_meta_fg.into()),
                    ),
                ])
            } else {
                Line::from(Span::styled(
                    label,
                    if symbol.is_none() && !is_remote_host_action {
                        style.add_modifier(Modifier::BOLD)
                    } else {
                        style
                    },
                ))
            };
            frame.render_widget(
                Paragraph::new(line).style(style).alignment(
                    if symbol.is_some() || is_remote_host_action {
                        Alignment::Center
                    } else {
                        Alignment::Left
                    },
                ),
                Rect::new(
                    rect.x + padding,
                    y + if symbol.is_some() { rect.height / 2 } else { 1 },
                    width,
                    1,
                ),
            );
            if let Some(detail) = &row.detail {
                let indent = if session { 2 } else { 0 };
                let width = width.saturating_sub(indent);
                let text = if session {
                    Line::from(crate::width::streaming_ticker_spans(
                        vec![Span::styled(
                            detail.clone(),
                            style.fg(t.project_meta_fg.into()),
                        )],
                        width as usize,
                        bg,
                    ))
                } else {
                    Line::from(crate::width::middle_truncate(detail, width as usize))
                };
                frame.render_widget(
                    Paragraph::new(text).style(style.fg(t.project_meta_fg.into())),
                    Rect::new(rect.x + padding + indent, y + 2, width, 1),
                );
            }
            if let Action::Session(id, target) = &row.action {
                let mut actions = Vec::new();
                if !matches!(target, SessionTarget::Indexed(_)) {
                    actions.push(Action::Panel(id.clone(), target.clone()));
                }
                if self.open_flow(target).is_some() {
                    actions.push(Action::Close(id.clone(), target.clone()));
                }
                for (index, action) in actions.iter().enumerate() {
                    let control = Rect::new(
                        rect.right()
                            .saturating_sub(2 + ((actions.len() - index) as u16 * 4)),
                        rect.y,
                        3,
                        1,
                    )
                    .intersection(rect);
                    let background = crate::settings_form::record_background(
                        &t,
                        focused && self.selected.as_ref() == Some(action),
                        self.hover.as_ref() == Some(action),
                    );
                    frame.render_widget(
                        Paragraph::new(format!(" {} ", action.symbol().unwrap_or_default()))
                            .style(Style::default().fg(t.project_meta_fg.into()).bg(background)),
                        control,
                    );
                    self.control_hits.push((control, action.clone()));
                }
            }
            self.hits.push((rect, row));
        }
        if bottom >= self.area.y + 2 && self.area.width >= 21 {
            let total = self.hosts.len() + 1;
            let visible = usize::from(!self.host_hidden("local"))
                + self
                    .hosts
                    .keys()
                    .filter(|host| !self.host_hidden(host))
                    .count();
            let label = if visible == total {
                " Hosts ".to_owned()
            } else {
                format!(" Hosts {visible}/{total} ")
            };
            let width = (crate::width::width(&label) as u16).min(self.area.width - 13);
            let rect = Rect::new(self.area.right() - width - 4, self.area.y + 1, width, 1);
            let action = Action::OpenHostFilter;
            let active = self.host_filter.is_some() || self.hover.as_ref() == Some(&action);
            let bg = crate::settings_form::record_background(&t, false, active);
            frame.render_widget(
                Paragraph::new(crate::width::truncate(&label, usize::from(width))).style(
                    Style::default()
                        .fg(if active { t.accent } else { t.project_title_fg }.into())
                        .bg(bg),
                ),
                rect,
            );
            self.control_hits.push((rect, action));
        }
        if self.opened.is_empty()
            && self.hosts.is_empty()
            && !self.directory.projects.iter().any(|project| project.pinned)
            && self.undo.is_none()
        {
            frame.render_widget(
                Paragraph::new("Pin a project in\nProject Hub · Ctrl+L")
                    .style(Style::default().fg(t.project_meta_fg.into())),
                Rect::new(
                    self.area.x + 2,
                    self.area.y + 9,
                    self.area.width.saturating_sub(4),
                    bottom.saturating_sub(self.area.y + 9),
                )
                .intersection(self.area),
            );
        }
        let mut hint_is_error = self.error.is_some();
        let active_action = self
            .hover
            .as_ref()
            .or(self.selected.as_ref().filter(|_| self.focused));
        let host_retry_error = match active_action {
            Some(Action::RetryHost(alias)) => self
                .hosts
                .get(alias)
                .and_then(|state| state.as_ref())
                .and_then(|result| result.as_ref().err())
                .map(|detail| format!("{detail} · Enter to retry")),
            _ => None,
        };
        let hint_owned: String;
        let hint = if let Some(error) = self.error.as_deref() {
            error
        } else if let Some(detail) = host_retry_error {
            hint_is_error = true;
            hint_owned = detail;
            &hint_owned
        } else {
            active_action.map_or("", |action| {
                if let Action::Session(_, target) = action
                    && let Some(marker) = self.session_marker(target, current == Some(target))
                {
                    return marker.hint();
                }
                action.hint()
            })
        };
        frame.render_widget(
            Paragraph::new(hint)
                .style(Style::default().fg(if hint_is_error {
                    t.error.into()
                } else {
                    t.project_meta_fg.into()
                }))
                .wrap(ratatui::widgets::Wrap { trim: false }),
            Rect::new(
                self.area.x + 2,
                bottom + 1,
                self.area.width.saturating_sub(4),
                footer_height.saturating_sub(1),
            ),
        );
    }

    fn event(&mut self, event: &Event) -> Option<Action> {
        if let Some(filter) = &mut self.host_filter
            && matches!(event, Event::Key(_) | Event::Mouse(_) | Event::Paste(_))
        {
            return Some(filter.event(event));
        }
        match event {
            Event::Mouse(mouse) => {
                self.reveal_hovered = self.reveal.contains((mouse.column, mouse.row).into());
                if self.reveal_hosts.height == 3
                    && self.reveal_hosts.width == 3
                    && self.reveal_hosts.contains((mouse.column, mouse.row).into())
                {
                    self.hover = Some(Action::OpenHostFilter);
                    return Some(
                        if matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left)) {
                            Action::OpenHostFilter
                        } else {
                            Action::Consume
                        },
                    );
                }
                if self.reveal.contains((mouse.column, mouse.row).into()) {
                    self.hover = None;
                    return Some(
                        if matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left)) {
                            Action::Show
                        } else {
                            Action::Consume
                        },
                    );
                }
                let inside = self.area.contains((mouse.column, mouse.row).into());
                self.hover = self
                    .control_hits
                    .iter()
                    .find(|(r, _)| r.contains((mouse.column, mouse.row).into()))
                    .map(|(_, action)| action.clone())
                    .or_else(|| {
                        self.hits
                            .iter()
                            .find(|(r, _)| r.contains((mouse.column, mouse.row).into()))
                            .map(|(_, row)| row.action.clone())
                    });
                if !inside {
                    if matches!(mouse.kind, MouseEventKind::Down(_)) {
                        self.focused = false;
                        if self.drawer {
                            self.hide();
                            return Some(Action::Hide);
                        }
                    }
                    return None;
                }
                match mouse.kind {
                    MouseEventKind::Down(MouseButton::Left) => {
                        self.focused = true;
                        if let Some((_, action)) = self
                            .control_hits
                            .iter()
                            .find(|(rect, _)| rect.contains((mouse.column, mouse.row).into()))
                        {
                            if *action != Action::OpenHostFilter {
                                self.selected = Some(action.clone());
                            }
                            return Some(action.clone());
                        }
                        if let Some((_, row)) = self
                            .hits
                            .iter()
                            .find(|(r, _)| r.contains((mouse.column, mouse.row).into()))
                        {
                            self.selected = Some(row.action.clone());
                            if !row.disabled {
                                return Some(row.action.clone());
                            }
                        }
                    }
                    MouseEventKind::ScrollDown | MouseEventKind::ScrollUp => {
                        let rows = self.rows();
                        let positions = record_positions(&rows, self.area.width);
                        let max_scroll = positions.last().map_or(0, |rect| {
                            rect.bottom()
                                .saturating_sub(self.area.height.saturating_sub(3))
                        });
                        let current = positions
                            .get(self.offset.max(HEADER_ROWS))
                            .map_or(PROJECTS_TOP, |rect| rect.y)
                            .min(max_scroll + PROJECTS_TOP);
                        let next = if mouse.kind == MouseEventKind::ScrollDown {
                            (current < max_scroll + PROJECTS_TOP)
                                .then(|| {
                                    positions
                                        .iter()
                                        .enumerate()
                                        .find(|(_, rect)| rect.y > current)
                                })
                                .flatten()
                        } else {
                            positions
                                .iter()
                                .enumerate()
                                .rev()
                                .find(|(_, rect)| rect.y >= PROJECTS_TOP && rect.y < current)
                        };
                        if let Some((index, _)) = next {
                            self.offset = index;
                        }
                    }
                    _ => {}
                }
                Some(Action::Consume)
            }
            Event::Key(key) if self.focused && key.kind != KeyEventKind::Release => {
                if key.modifiers.contains(KeyModifiers::CONTROL) {
                    return None;
                }
                let rows = self.rows();
                let selected = rows
                    .iter()
                    .position(|row| {
                        Some(row.action.clone()) == self.selected.as_ref().map(Action::row_action)
                    })
                    .unwrap_or(0);
                match key.code {
                    KeyCode::Char('o' | 'O') => {
                        if let Action::Session(id, target) = rows[selected].action.clone()
                            && !matches!(target, SessionTarget::Indexed(_))
                        {
                            return Some(Action::Panel(id, target));
                        }
                    }
                    KeyCode::Delete => {
                        if let Action::Session(id, target) = rows[selected].action.clone()
                            && self.open_flow(&target).is_some()
                        {
                            return Some(Action::Close(id, target));
                        }
                    }
                    KeyCode::Left | KeyCode::Right => {
                        if let Action::Session(id, target) = rows[selected].action.clone() {
                            let mut actions = vec![rows[selected].action.clone()];
                            if !matches!(target, SessionTarget::Indexed(_)) {
                                actions.push(Action::Panel(id.clone(), target.clone()));
                            }
                            if self.open_flow(&target).is_some() {
                                actions.push(Action::Close(id, target));
                            }
                            let current = actions
                                .iter()
                                .position(|action| Some(action) == self.selected.as_ref())
                                .unwrap_or(0);
                            let next = if key.code == KeyCode::Right {
                                (current + 1).min(actions.len() - 1)
                            } else {
                                current.saturating_sub(1)
                            };
                            self.selected = Some(actions[next].clone());
                        }
                    }
                    KeyCode::Char('r' | 'R') => return Some(Action::Refresh),
                    KeyCode::Char('h' | 'H') => return Some(Action::OpenHostFilter),
                    KeyCode::Char('+') => return Some(Action::NewProject),
                    KeyCode::Esc => {
                        self.focused = false;
                        if self.drawer {
                            self.hide();
                        }
                    }
                    KeyCode::Up | KeyCode::Down | KeyCode::Home | KeyCode::End => {
                        let next = match key.code {
                            KeyCode::Up => selected.saturating_sub(1),
                            KeyCode::Down => (selected + 1).min(rows.len() - 1),
                            KeyCode::Home => 0,
                            _ => rows.len() - 1,
                        };
                        self.selected = Some(rows[next].action.clone());
                        if next < self.offset {
                            self.offset = next;
                        }
                        if !self
                            .hits
                            .iter()
                            .any(|(_, row)| Some(&row.action) == self.selected.as_ref())
                        {
                            self.offset = next;
                        }
                    }
                    KeyCode::Enter | KeyCode::Char(' ') if !rows[selected].disabled => {
                        return self
                            .selected
                            .clone()
                            .or_else(|| Some(rows[selected].action.clone()));
                    }
                    _ => {}
                }
                Some(Action::Consume)
            }
            Event::Paste(_) if self.focused => Some(Action::Consume),
            _ => None,
        }
    }
}

// One projection governs the visible cards, adjacent action bands and input targets.
fn record_positions(rows: &[Row], width: u16) -> Vec<Rect> {
    let mut positions = Vec::with_capacity(rows.len());
    let mut index = 0;
    let mut y = 0;
    while index < rows.len() {
        if index == 1 && rows.len() >= HEADER_ROWS {
            let columns = (HEADER_ROWS - 1) as u32;
            for column in 0..columns {
                let x = (u32::from(width) * column / columns) as u16;
                let right = (u32::from(width) * (column + 1) / columns) as u16;
                positions.push(Rect::new(x, 3, right - x, 3));
            }
            index = HEADER_ROWS;
            y = PROJECTS_TOP;
        } else if rows[index].action.is_compact_bar() {
            let mut end = index + 1;
            while end < rows.len() && rows[end].action.is_compact_bar() {
                end += 1;
            }
            let count = (end - index) as u16;
            let cell = width / count.max(1);
            for column in 0..count {
                let x = column * cell;
                positions.push(Rect::new(
                    x,
                    y,
                    if column + 1 == count { width - x } else { cell },
                    1,
                ));
            }
            index = end;
            y += 1;
        } else {
            let height = if rows[index].detail.is_some()
                || matches!(rows[index].action, Action::Session(..))
            {
                4
            } else {
                3
            };
            positions.push(Rect::new(0, y, width, height));
            index += 1;
            y += height;
        }
    }
    positions
}

pub(crate) fn handle_event(
    ui: &mut crate::UiState,
    event: &Event,
    tx: Option<&ControlSender>,
) -> bool {
    let shared = ui.app.project_sidebar.clone();
    let mut sidebar = shared.lock().unwrap();
    let Some(action) = sidebar.event(event) else {
        return false;
    };
    let filter_event = sidebar.host_filter.is_some() || action == Action::OpenHostFilter;
    let placement = if matches!(action, Action::Panel(..)) {
        crate::control::FlowPlacement::Floating
    } else {
        crate::control::FlowPlacement::Main
    };
    match action {
        Action::Close(_, target) => {
            if sidebar.open_flow(&target).is_some() && !sidebar.close_requests.contains(&target) {
                sidebar.close_requests.push_back(target);
            }
        }
        Action::Consume => {}
        Action::Show => sidebar.toggle(tx),
        Action::Hide => sidebar.hide(),
        Action::OpenFlowHub => {
            sidebar.focused = false;
            if sidebar.drawer {
                sidebar.hide();
            }
            ui.app.open_flow_hub = Some(crate::flow_hub::Action::Return);
        }
        Action::OpenHostFilter => sidebar.open_host_filter(tx),
        Action::AddHost | Action::EditHost(_) | Action::RemoveHost(_) => {
            let add = action == Action::AddHost;
            let (entry, remove) = match action {
                Action::EditHost(alias) => (sidebar.registrations.get(&alias).cloned(), false),
                Action::RemoveHost(alias) => (sidebar.registrations.get(&alias).cloned(), true),
                _ => (None, false),
            };
            let found = entry.is_some() || add;
            sidebar.host_filter = None;
            drop(sidebar);
            if found {
                if let Err(error) = ui
                    .wm
                    .modals
                    .form_modal
                    .open_host_registration(entry, remove)
                {
                    ui.app.push_note(error, crate::app::NoteLevel::Error);
                }
                ui.wm.sync_modals();
            } else {
                ui.app.push_note(
                    "Host registration has changed",
                    crate::app::NoteLevel::Error,
                );
            }
        }
        Action::ImportSshHosts => {
            sidebar.host_filter = None;
            drop(sidebar);
            let inventory = atman_runtime::ssh_config::load_remote_host_inventory(None);
            let total_scanned = inventory.ssh_config_hosts.len();
            let candidates: Vec<_> = inventory
                .ssh_config_hosts
                .into_iter()
                .filter(|entry| entry.registered_as.is_none())
                .collect();
            if candidates.is_empty() {
                let message = if total_scanned == 0 {
                    "No concrete SSH hosts found in ~/.ssh/config"
                } else {
                    "All SSH hosts from ~/.ssh/config are already registered"
                };
                ui.app.push_note(message, crate::app::NoteLevel::Info);
            } else {
                if let Err(error) = ui.wm.modals.form_modal.open_ssh_host_import(candidates) {
                    ui.app.push_note(error, crate::app::NoteLevel::Error);
                }
                ui.wm.sync_modals();
            }
        }
        Action::CloseHostFilter => {
            sidebar.host_filter = None;
            sidebar.focused = false;
        }
        Action::ShowAllHosts => {
            sidebar.hidden_hosts.clear();
            sidebar.startup_host = None;
            drop(sidebar);
            ui.app.save_ui_state();
        }
        Action::CollapseHost(alias) => {
            if !sidebar.collapsed_hosts.remove(&alias) {
                sidebar.collapsed_hosts.insert(alias);
            }
        }
        Action::HostFilter(alias) => {
            let hidden = sidebar.host_hidden(&alias);
            if sidebar.startup_host.as_ref() == Some(&alias) {
                sidebar.startup_host = None;
            }
            if hidden {
                sidebar.hidden_hosts.remove(&alias);
            } else {
                sidebar.hidden_hosts.insert(alias);
            }
            drop(sidebar);
            ui.app.save_ui_state();
        }
        Action::RetryHost(alias) => {
            if let Some(tx) = tx
                && tx
                    .send(TuiControl::RetryHostDirectory(alias.clone()))
                    .is_ok()
            {
                sidebar.hosts.insert(alias, None);
            }
        }
        Action::EditRemoteProject(change) => {
            if sidebar.remote_edits.contains_key(&change.host) {
                return true;
            }
            let host = change.host.clone();
            match tx.map(|tx| tx.send_tracked(TuiControl::EditRemoteProject(change))) {
                Some(Ok(Some(ticket))) => {
                    sidebar.remote_edits.insert(host, ticket);
                    sidebar.error = None;
                }
                _ => sidebar.error = Some(format!("{} · Project edit is unavailable", host.alias)),
            }
        }
        Action::RemoteProject(host, root) => {
            let key = (host, root);
            if let Some(index) = sidebar.expanded_remote.iter().position(|item| item == &key) {
                sidebar.expanded_remote.remove(index);
            } else {
                let (host, root) = &key;
                let preview_incomplete = sidebar
                    .hosts
                    .get(host.alias.as_ref())
                    .and_then(|state| state.as_ref()?.as_ref().ok())
                    .and_then(|projects| {
                        projects
                            .groups
                            .iter()
                            .find(|group| &group.project_root == root)
                    })
                    .is_some_and(|group| group.session_count as usize > group.preview.len());
                if preview_incomplete && !sidebar.remote_sessions.contains_key(&key) {
                    sidebar.read_remote_directory(
                        tx,
                        host.clone(),
                        ProjectDirectoryTarget::Sessions {
                            project_root: root.clone(),
                        },
                        None,
                    );
                }
                sidebar.expanded_remote.push(key);
            }
        }
        Action::NewRemote(host, project_root) => {
            if sidebar.creating.is_some() {
                return true;
            }
            let session = sidebar
                .remote_creation
                .as_ref()
                .filter(|(pending_host, root, _)| pending_host == &host && root == &project_root)
                .map_or_else(Uuid::now_v7, |(_, _, session)| *session);
            let control = TuiControl::CreateRemoteSession {
                host: host.clone(),
                project_root: project_root.clone(),
                session,
            };
            match tx.map(|tx| tx.send_tracked(control)) {
                Some(Ok(Some(ticket))) => {
                    sidebar.creating = Some(ticket.request_id);
                    sidebar.remote_creation = Some((host, project_root, session));
                    sidebar.error = None;
                }
                _ => sidebar.error = Some("Session creation is unavailable".into()),
            }
        }
        Action::RemoteHub(alias, fingerprint) => {
            let root = ui.app.project_root.clone();
            sidebar.focused = false;
            if sidebar.drawer {
                sidebar.hide();
            }
            drop(sidebar);
            ui.wm.open_project_hub(
                ui.app.maximized_canvas(),
                shared.clone(),
                root.as_deref(),
                tx,
            );
            ui.wm.show_remote_projects(&alias, fingerprint.as_deref());
        }
        Action::Refresh => sidebar.request(tx, None),
        Action::Expand(id) => {
            if !id.is_empty() && !sidebar.expanded.remove(&id) {
                sidebar.expanded.insert(id);
            }
        }
        Action::Pin(fingerprint, pinned) => sidebar.request(
            tx,
            Some(ProjectMutation::SetPinned {
                fingerprint,
                pinned,
            }),
        ),
        Action::New(fingerprint) => {
            if sidebar.creating.is_some() {
                return true;
            }
            match tx.map(|tx| tx.send_tracked(TuiControl::NewProjectSession { fingerprint })) {
                Some(Ok(Some(ticket))) => {
                    sidebar.creating = Some(ticket.request_id);
                    sidebar.error = None;
                }
                _ => sidebar.error = Some("Session creation is unavailable".into()),
            }
        }
        Action::NewProject => {
            let hosts = sidebar.remote_hosts_available();
            let active_remote = match ui.app.items.remote.address.as_ref() {
                Some(crate::control::ViewAddress::Remote { host, .. }) => Some(host.clone()),
                _ => None,
            };
            sidebar.focused = false;
            if sidebar.drawer {
                sidebar.hide();
            }
            drop(sidebar);
            ui.wm
                .modals
                .project_picker
                .open_with_hosts(hosts, active_remote, tx);
        }
        Action::Hub(id) => {
            let root = ui.app.project_root.clone();
            let active_remote = if id.is_none() {
                match ui.app.items.remote.address.as_ref() {
                    Some(crate::control::ViewAddress::Remote { host, .. }) => {
                        Some(host.alias.to_string())
                    }
                    _ => None,
                }
            } else {
                None
            };
            sidebar.focused = false;
            if sidebar.drawer {
                sidebar.hide();
            }
            drop(sidebar);
            ui.wm.open_project_hub(
                ui.app.maximized_canvas(),
                shared.clone(),
                root.as_deref(),
                tx,
            );
            if let Some(id) = id {
                ui.wm.show_project_sessions(&id);
            } else if let Some(alias) = active_remote {
                ui.wm.show_remote_projects(&alias, None);
            }
        }
        Action::Session(_, target) | Action::Panel(_, target) => {
            let bound = sidebar.open_flow(&target).cloned();
            sidebar.focused = false;
            if sidebar.drawer {
                sidebar.hide();
            }
            drop(sidebar);
            let command = if let Some(flow) = bound {
                crate::wm::WmCommand::OpenFlow { flow, placement }
            } else {
                match target {
                    SessionTarget::Legacy(sid) => match Uuid::parse_str(&sid) {
                        Ok(session) => {
                            crate::wm::WmCommand::OpenLegacySession { session, placement }
                        }
                        Err(_) => {
                            crate::wm::WmCommand::PushToast("This session is unavailable".into())
                        }
                    },
                    SessionTarget::Persistent(session) => {
                        crate::wm::WmCommand::OpenSession { session, placement }
                    }
                    SessionTarget::Remote { host, session } => {
                        crate::wm::WmCommand::OpenRemoteSession {
                            host,
                            session,
                            placement,
                        }
                    }
                    SessionTarget::Indexed(source) => {
                        crate::wm::WmCommand::BrowseIndexedHistory(source)
                    }
                }
            };
            ui.wm.apply_commands(&mut ui.app, vec![command], tx);
        }
    }
    if filter_event {
        ui.app.mark_visual_dirty();
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "extended-panels")]
    #[test]
    fn flows_toolbar_uses_the_existing_directory_return_action() {
        use crossterm::event::KeyModifiers;
        use ratatui::{Terminal, backend::TestBackend};

        let mut ui = crate::UiState::new(crate::app::AppState::new("flows-toolbar".into(), None));
        let shared = ui.app.project_sidebar.clone();
        let mut terminal = Terminal::new(TestBackend::new(128, 24)).unwrap();
        for available in [false, true] {
            terminal
                .draw(|frame| {
                    let mut sidebar = shared.lock().unwrap();
                    sidebar.layout(frame.area());
                    sidebar.render(frame, None, 0, available);
                })
                .unwrap();
            let rect = shared
                .lock()
                .unwrap()
                .hits
                .iter()
                .find(|(_, row)| row.action == Action::OpenFlowHub)
                .map(|(rect, _)| *rect)
                .unwrap();
            let row: String = (rect.x..rect.right())
                .map(|x| terminal.backend().buffer()[(x, rect.y + 1)].symbol())
                .collect();
            assert_eq!(row.trim(), "Flows");
            assert!(handle_event(
                &mut ui,
                &Event::Mouse(MouseEvent {
                    kind: MouseEventKind::Down(MouseButton::Left),
                    column: rect.x + 1,
                    row: rect.y + 1,
                    modifiers: KeyModifiers::NONE,
                }),
                None
            ));
            assert_eq!(
                matches!(
                    ui.app.open_flow_hub.take(),
                    Some(crate::flow_hub::Action::Return)
                ),
                available,
            );
        }
    }

    #[test]
    fn hosts_is_clickable_before_the_first_registration() {
        use crossterm::event::{KeyModifiers, MouseEvent};
        use ratatui::{Terminal, backend::TestBackend};

        for width in [90, 128] {
            let mut sidebar = ProjectSidebar::default();
            let mut terminal = Terminal::new(TestBackend::new(width, 24)).unwrap();
            let draw = |frame: &mut Frame, sidebar: &mut ProjectSidebar| {
                sidebar.layout(frame.area());
                sidebar.render(frame, None, 0, false);
            };
            terminal.draw(|frame| draw(frame, &mut sidebar)).unwrap();
            let open = sidebar
                .control_hits
                .iter()
                .find_map(|(rect, action)| (*action == Action::OpenHostFilter).then_some(*rect))
                .unwrap_or(sidebar.reveal_hosts);
            assert!(!open.is_empty());
            let click = |rect: Rect| {
                Event::Mouse(MouseEvent {
                    kind: MouseEventKind::Down(MouseButton::Left),
                    column: rect.x + 1,
                    row: rect.y + rect.height / 2,
                    modifiers: KeyModifiers::NONE,
                })
            };
            assert_eq!(sidebar.event(&click(open)), Some(Action::OpenHostFilter));
            let projects = sidebar.area;
            sidebar.open_host_filter(None);
            terminal.draw(|frame| draw(frame, &mut sidebar)).unwrap();
            assert_eq!(sidebar.area, projects);
            let painted: Vec<String> = (0..24)
                .map(|y| {
                    (0..width)
                        .map(|x| terminal.backend().buffer()[(x, y)].symbol())
                        .collect()
                })
                .collect();
            assert!(painted.iter().any(|row| row.contains("Add host")));
            assert!(
                painted
                    .iter()
                    .all(|row| !row.contains("Show all") && !row.contains("Search hosts"))
            );
            assert_eq!(sidebar.event(&click(open)), Some(Action::CloseHostFilter));
        }
    }
    use atman_runtime::project_catalog::ProjectRecord;
    use crossterm::event::{KeyEvent, MouseEvent};
    use std::path::PathBuf;

    fn project(id: &str, name: &str) -> ProjectRecord {
        ProjectRecord {
            fingerprint: id.into(),
            root: PathBuf::from(format!("/missing/{id}")),
            display_name: name.into(),
            pinned: true,
            archived: false,
            first_seen: chrono::Utc::now(),
            last_opened: chrono::Utc::now(),
        }
    }

    fn session_handle(session: Uuid, root: &str) -> crate::TuiHandle {
        let mut handle = crate::TuiHandle::from_session(std::sync::Arc::new(
            atman_runtime::Session::open_ephemeral(),
        ));
        let (commands, _) = tokio::sync::mpsc::unbounded_channel();
        let (sender, _) = ControlSender::for_flow(
            crate::control::ViewBinding {
                view_id: Uuid::now_v7(),
                revision: 1,
                flow: atman_runtime::flow_store::FlowRef {
                    session_id: session.into(),
                    instance_id: atman_runtime::flow_store::FlowInstanceId::now(),
                }
                .into(),
            },
            commands,
        );
        handle.control_tx = Some(sender);
        handle.project_root = Some(root.into());
        handle
    }

    #[test]
    fn committed_project_moves_survive_stale_directories_and_old_flow_focus() {
        let mut sidebar = ProjectSidebar {
            source: Some(Uuid::now_v7()),
            ..Default::default()
        };
        sidebar.directory.projects = vec![project("a", "Alpha")];
        let id = Uuid::now_v7();
        let handle = session_handle(id, "/missing/a");
        sidebar.focused(&handle, None);
        sidebar.project_changed(id, Some(std::path::Path::new("/missing/b")));
        sidebar.resolve_opened();
        assert!(
            sidebar.opened[0].pin_when_resolved,
            "old listing cannot consume move acknowledgement"
        );
        let mut beta = project("b", "Beta");
        beta.pinned = false;
        sidebar.directory.projects.push(beta);
        sidebar.resolve_opened();
        sidebar.focused(&handle, None);
        assert!(sidebar.expanded.contains("b"));
        assert!(sidebar.auto_pins.contains(&"b".into()));
        assert!(
            !sidebar.directory.sessions["a"]
                .iter()
                .any(|row| row.target == SessionTarget::Persistent(id))
        );
        assert!(
            sidebar.directory.sessions["b"]
                .iter()
                .any(|row| row.target == SessionTarget::Persistent(id))
        );
        assert_eq!(
            handle.project_root.as_deref(),
            Some("/missing/a"),
            "execution directory stays bound"
        );
        sidebar.project_changed(id, None);
        sidebar.resolve_opened();
        assert!(
            sidebar.directory.sessions[UNASSIGNED_PROJECT]
                .iter()
                .any(|row| row.target == SessionTarget::Persistent(id))
        );
    }

    #[test]
    fn opened_membership_is_unlimited_and_focus_cannot_change_catalog_order() {
        let mut sidebar = ProjectSidebar::default();
        sidebar.directory.projects = vec![project("a", "Alpha"), project("b", "Beta")];
        let ids: Vec<_> = (0..9).map(|_| Uuid::now_v7()).collect();
        sidebar.directory.sessions.insert(
            "a".into(),
            ids.iter()
                .enumerate()
                .map(|(index, id)| crate::project_hub::ProjectSession {
                    target: SessionTarget::Persistent(*id),
                    title: format!("Session {index}"),
                    preview: None,
                    activity: String::new(),
                    updated_at: String::new(),
                    updated_time: None,
                    goal: None,
                    is_current: false,
                })
                .collect(),
        );
        let handles: Vec<_> = ids
            .iter()
            .map(|id| session_handle(*id, "/missing/a"))
            .collect();
        for handle in handles.iter().take(7).rev() {
            sidebar.focused(handle, None);
        }
        let order = |sidebar: &ProjectSidebar| {
            sidebar
                .rows()
                .into_iter()
                .filter_map(|row| match row.action {
                    Action::Session(_, target) => Some(target),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(
            order(&sidebar),
            ids.iter()
                .map(|id| SessionTarget::Persistent(*id))
                .collect::<Vec<_>>()
        );
        let original = order(&sidebar);
        for handle in &handles[..7] {
            sidebar.focused(handle, None);
        }
        assert_eq!(order(&sidebar), original);
        assert_eq!(sidebar.opened.len(), 7);
    }

    #[test]
    fn live_preview_remains_bound_to_the_focused_flow() {
        use atman_runtime::flow_runtime::live::PreviewSnapshot;
        let mut sidebar = ProjectSidebar::default();
        let handle = session_handle(Uuid::now_v7(), "/missing/a");
        let flow = handle
            .control_tx
            .as_ref()
            .unwrap()
            .binding()
            .unwrap()
            .flow
            .instance()
            .unwrap()
            .clone();
        let mut snapshot = PreviewSnapshot {
            flow,
            text: "Initial output".into(),
            active: None,
            completion: None,
        };
        sidebar.focused(&handle, Some(snapshot.clone()));
        snapshot.text = "Latest streamed output".into();
        sidebar.observe(snapshot.clone(), None);
        snapshot.flow.instance_id = atman_runtime::flow_store::FlowInstanceId::now();
        snapshot.text = "Other flow".into();
        sidebar.observe(snapshot, None);
        assert_eq!(
            sidebar.opened[0].preview.as_deref(),
            Some("Latest streamed output")
        );
    }

    #[test]
    fn session_status_drives_the_visible_rail() {
        let mut sidebar = ProjectSidebar::default();
        sidebar.directory.projects = vec![project("a", "Alpha")];
        let id = Uuid::now_v7();
        let handle = session_handle(id, "/missing/a");
        let target = SessionTarget::Persistent(id);
        let canvas = Rect::new(0, 0, 140, 45);
        sidebar.focused(&handle, None);
        assert_eq!(
            sidebar.session_marker(&target, false),
            Some(SessionMarker::Open)
        );

        sidebar.observe_status(id, (true, false, None));
        assert!(!sidebar.has_active_animation());
        sidebar.layout(canvas);
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(140, 45)).unwrap();
        terminal
            .draw(|frame| sidebar.render(frame, None, 0, false))
            .unwrap();
        assert!(sidebar.has_active_animation());

        sidebar.observe_status(id, (true, true, None));
        assert_eq!(
            sidebar.session_marker(&target, false),
            Some(SessionMarker::Waiting)
        );
        assert!(!sidebar.has_active_animation());
        terminal
            .draw(|frame| sidebar.render(frame, None, 0, false))
            .unwrap();
        let (rect, _) = sidebar
            .hits
            .iter()
            .find(|(_, row)| matches!(&row.action, Action::Session(_, shown) if shown == &target))
            .unwrap();
        assert_eq!(
            terminal.backend().buffer()[(rect.x, rect.y + 1)].symbol(),
            "?"
        );

        sidebar.observe_status(id, (true, false, None));
        assert!(sidebar.has_active_animation());
        sidebar.hide();
        assert!(!sidebar.has_active_animation());

        for outcome in [
            TurnOutcome::Completed,
            TurnOutcome::Interrupted(Interruption::Failed),
            TurnOutcome::Interrupted(Interruption::Cancelled),
        ] {
            sidebar.observe_status(id, (false, false, Some(outcome)));
            assert_eq!(
                sidebar.session_marker(&target, false),
                Some(SessionMarker::Finished(outcome))
            );
        }
        sidebar.focused(&handle, None);
        assert_eq!(
            sidebar.session_marker(&target, false),
            Some(SessionMarker::Open)
        );

        let positions =
            [0, 450, 900, 1350, 1800].map(|ms| running_highlight(Duration::from_millis(ms)));
        assert!(positions[0] < positions[1] && positions[1] < positions[2]);
        assert!(positions[2] > positions[3] && positions[3] > positions[4]);
    }

    #[test]
    fn observing_questions_does_not_register_a_form_presenter() {
        use atman_runtime::form::{
            CompositeForm, FormKind, FormQuestion, FormSubmission, PendingForm,
        };

        let session = atman_runtime::Session::open_ephemeral();
        let registry = session.forms();
        let inbox = session.deferred_form_inbox();
        let mut status = registry.observe_pending(inbox.clone());
        let kind = FormKind::Confirm {
            prompt: "Continue?".into(),
        };
        let form = PendingForm {
            form_id: "form".into(),
            run_id: atman_rt::RunId::now(),
            tool_use_id: "tool".into(),
            form: CompositeForm {
                questions: vec![FormQuestion {
                    id: "question".into(),
                    kind: kind.clone(),
                }],
            },
            kind,
            emitted_at: chrono::Utc::now(),
        };
        let mut rejected = registry.request_with_inbox(form.clone(), inbox.clone());
        assert_eq!(rejected.try_recv().unwrap(), FormSubmission::Rejected);
        assert!(!status.has_pending());

        let _presenter = registry.subscribe();
        let _answer = registry.request_with_inbox(form, inbox);
        assert!(status.has_pending());
        registry.cancel("form");
        assert!(!status.has_pending());
    }

    #[test]
    fn session_controls_are_padded_and_dispatch_their_displayed_identity() {
        let mut sidebar = ProjectSidebar::default();
        sidebar.directory.projects = vec![project("a", "Alpha")];
        let handle = session_handle(Uuid::now_v7(), "/missing/a");
        let target = handle
            .control_tx
            .as_ref()
            .unwrap()
            .binding()
            .unwrap()
            .flow
            .session_target()
            .unwrap();
        sidebar.focused(&handle, None);
        sidebar.layout(Rect::new(0, 0, 140, 45));
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(140, 45)).unwrap();
        terminal
            .draw(|frame| sidebar.render(frame, Some(&target), 0, false))
            .unwrap();
        let controls: Vec<_> = sidebar
            .control_hits
            .iter()
            .filter(|(_, action)| matches!(action, Action::Panel(..) | Action::Close(..)))
            .cloned()
            .collect();
        assert_eq!(controls.len(), 2);
        assert!(controls[0].0.intersection(controls[1].0).is_empty());
        for (rect, action) in controls {
            assert_eq!(rect.width, 3);
            let buffer = terminal.backend().buffer();
            assert_eq!(buffer[(rect.x, rect.y)].symbol(), " ");
            assert_eq!(buffer[(rect.right() - 1, rect.y)].symbol(), " ");
            assert_eq!(
                sidebar.event(&Event::Mouse(MouseEvent {
                    kind: MouseEventKind::Down(MouseButton::Left),
                    column: rect.x,
                    row: rect.y,
                    modifiers: KeyModifiers::NONE
                })),
                Some(action.clone())
            );
            terminal
                .draw(|frame| sidebar.render(frame, Some(&target), 0, false))
                .unwrap();
            assert_eq!(
                sidebar.event(&Event::Key(KeyEvent::new(
                    KeyCode::Enter,
                    KeyModifiers::NONE
                ))),
                Some(action)
            );
        }
        assert_eq!(
            sidebar.event(&Event::Key(KeyEvent::new(
                KeyCode::Delete,
                KeyModifiers::NONE
            ))),
            Some(Action::Close("a".into(), target))
        );
    }

    #[test]
    fn unassigned_open_sessions_have_visible_rows_without_catalog_writes() {
        let mut sidebar = ProjectSidebar {
            source: Some(Uuid::now_v7()),
            ..Default::default()
        };
        let mut handle = session_handle(Uuid::now_v7(), "/missing/unassigned");
        handle.project_root = None;
        sidebar.focused(&handle, None);
        let before = record_positions(&sidebar.rows(), 28);
        let flow = handle
            .control_tx
            .as_ref()
            .unwrap()
            .binding()
            .unwrap()
            .flow
            .instance()
            .unwrap()
            .clone();
        sidebar.observe(
            atman_runtime::flow_runtime::live::PreviewSnapshot {
                flow,
                text: "Live output".into(),
                active: None,
                completion: None,
            },
            None,
        );
        assert_eq!(
            record_positions(&sidebar.rows(), 28),
            before,
            "first output must not change card geometry"
        );
        assert!(
            sidebar
                .rows()
                .iter()
                .any(|row| matches!(row.action, Action::Session(..)))
        );
        assert!(sidebar.auto_pins.is_empty());
        assert!(
            sidebar
                .rows()
                .iter()
                .filter(|row| matches!(
                    row.action,
                    Action::Hub(Some(_)) | Action::New(_) | Action::Pin(_, _)
                ))
                .all(|row| row.disabled)
        );
    }

    #[test]
    fn catalog_receipts_preserve_pins_until_success_and_reject_stale_projection() {
        let (tx, mut rx) = ControlSender::channel();
        let mut sidebar = ProjectSidebar::default();
        sidebar.directory.projects.push(project("a", "A"));
        sidebar.request(
            Some(&tx),
            Some(ProjectMutation::SetPinned {
                fingerprint: "a".into(),
                pinned: false,
            }),
        );
        let TuiControl::Projects(request) = rx.try_recv().unwrap() else {
            panic!("project request")
        };
        assert!(sidebar.directory.projects[0].pinned);
        sidebar.result(Uuid::new_v4(), &Err("unrelated failure".into()));
        assert!(sidebar.error.is_none());
        sidebar.result(request.id, &Err("disk unavailable".into()));
        assert!(sidebar.directory.projects[0].pinned);
        sidebar.request(
            Some(&tx),
            Some(ProjectMutation::SetPinned {
                fingerprint: "a".into(),
                pinned: false,
            }),
        );
        let TuiControl::Projects(request) = rx.try_recv().unwrap() else {
            panic!("project request")
        };
        let old = sidebar.directory.clone();
        let mut updated = old.clone();
        updated.projects[0].pinned = false;
        sidebar.result(request.id, &Ok(updated.clone()));
        assert_eq!(sidebar.undo.as_deref(), Some("a"));
        assert!(!sidebar.directory.projects[0].pinned);
        let earlier = Uuid::new_v4();
        let later = Uuid::new_v4();
        sidebar.track(earlier);
        sidebar.track(later);
        sidebar.result(later, &Ok(updated));
        sidebar.result(earlier, &Ok(old));
        assert!(!sidebar.directory.projects[0].pinned);
    }

    #[test]
    fn sidebar_records_share_keyboard_mouse_identity_and_keep_pins_when_hidden() {
        let mut sidebar = ProjectSidebar::default();
        sidebar.directory.projects = vec![project("b", "Beta"), project("a", "Alpha")];
        let canvas = Rect::new(7, 3, 120, 40);
        let content = sidebar.layout(canvas);
        assert_eq!(content, Rect::new(39, 3, 88, 40));
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(140, 50)).unwrap();
        terminal
            .draw(|f| {
                f.render_widget(
                    Paragraph::new(("UNDERLAY".repeat(20) + "\n").repeat(50)),
                    f.area(),
                );
                sidebar.render(f, None, 0, false);
            })
            .unwrap();
        assert_eq!(terminal.backend().buffer()[(8, 30)].symbol(), " ");
        let row = sidebar
            .hits
            .iter()
            .find(|(_, row)| row.action == Action::Expand("a".into()))
            .unwrap()
            .0;
        for y in row.y..row.bottom() {
            let event = Event::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: row.x + 2,
                row: y,
                modifiers: KeyModifiers::NONE,
            });
            assert_eq!(sidebar.event(&event), Some(Action::Expand("a".into())));
        }
        assert_eq!(
            sidebar.event(&Event::Key(KeyEvent::new(
                KeyCode::Enter,
                KeyModifiers::NONE
            ))),
            Some(Action::Expand("a".into()))
        );
        sidebar.hide();
        assert_eq!(sidebar.layout(canvas), canvas);
        assert!(sidebar.directory.projects.iter().all(|p| p.pinned));
        assert_eq!(
            sidebar.layout(Rect::new(7, 3, 80, 30)),
            Rect::new(7, 3, 80, 30)
        );
        sidebar.toggle(None);
        let small = Rect::new(7, 3, 80, 30);
        assert_eq!(sidebar.layout(small), small);
        assert_eq!(sidebar.area, Rect::new(7, 3, 30, 30));
    }

    #[test]
    fn grouped_actions_share_padded_geometry_without_overflow_or_empty_scrolling() {
        let mut sidebar = ProjectSidebar::default();
        sidebar.directory.projects = vec![project("a", "Alpha"), project("b", "Beta")];
        sidebar.expanded.insert("a".into());
        let target = SessionTarget::Persistent(Uuid::now_v7());
        sidebar.directory.sessions.insert(
            "a".into(),
            vec![crate::project_hub::ProjectSession {
                target: target.clone(),
                title: "A long session title · 中文".into(),
                activity: "Idle".into(),
                preview: Some("Recent output".into()),
                updated_at: "Now".into(),
                updated_time: None,
                goal: None,
                is_current: true,
            }],
        );
        sidebar.layout(Rect::new(0, 0, 150, 45));
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(150, 45)).unwrap();
        terminal
            .draw(|frame| sidebar.render(frame, Some(&target), 0, false))
            .unwrap();
        let all = sidebar
            .hits
            .iter()
            .find(|(_, row)| row.action == Action::Hub(None))
            .unwrap()
            .0;
        let refresh = sidebar
            .hits
            .iter()
            .find(|(_, row)| row.action == Action::Refresh)
            .unwrap()
            .0;
        assert_eq!(all.y, refresh.y);
        assert_eq!(all.height, 3);
        let create = sidebar
            .hits
            .iter()
            .find(|(_, row)| row.action == Action::NewProject)
            .unwrap()
            .0;
        assert_eq!(all.y, create.y);
        assert_eq!(all.right(), refresh.x);
        assert_eq!(refresh.right(), create.x);
        assert!(all.width.abs_diff(refresh.width) <= 1);
        assert!(all.width.abs_diff(create.width) <= 1);
        let theme = crate::theme::theme();
        let buffer = terminal.backend().buffer();
        for (rect, row) in &sidebar.hits {
            if let Some(symbol) = row.action.symbol() {
                let y = rect.y + rect.height / 2;
                let x = (rect.x..rect.right())
                    .find(|x| buffer[(*x, y)].symbol() == symbol)
                    .unwrap();
                let center = 2 * x + crate::width::width(symbol) as u16;
                assert!(
                    center.abs_diff(2 * rect.x + rect.width) <= 1,
                    "centering must stay within half a terminal cell"
                );
                assert_eq!(buffer[(x, y)].fg, theme.project_meta_fg.into());
                assert!(!row.action.hint().is_empty());
            }
            if matches!(row.action, Action::Expand(_)) {
                assert_eq!(
                    buffer[(rect.x + 2, rect.y + 1)].fg,
                    theme.project_title_fg.into()
                );
                assert_eq!(
                    buffer[(rect.x + 2, rect.y + 2)].fg,
                    theme.project_meta_fg.into()
                );
            }
            if matches!(row.action, Action::Session(..)) {
                assert_eq!(
                    buffer[(rect.x + 6, rect.y + 1)].fg,
                    theme.project_session_fg.into()
                );
                assert!((rect.y..rect.bottom()).all(|y| buffer[(rect.x, y)].symbol() == "▌"));
            }
        }
        let mut bands = Vec::new();
        for action in [
            Action::Hub(Some("a".into())),
            Action::New("a".into()),
            Action::Pin("a".into(), false),
        ] {
            let rect = sidebar
                .hits
                .iter()
                .find(|(_, row)| row.action == action)
                .unwrap()
                .0;
            assert_eq!(rect.height, 1);
            for row in rect.y..rect.bottom() {
                assert_eq!(
                    sidebar.event(&Event::Mouse(MouseEvent {
                        kind: MouseEventKind::Down(MouseButton::Left),
                        column: rect.x + 1,
                        row,
                        modifiers: KeyModifiers::NONE,
                    })),
                    Some(action.clone())
                );
            }
            bands.push(rect);
        }
        assert!(bands.iter().all(|rect| rect.y == bands[0].y));
        for (index, (rect, _)) in sidebar.hits.iter().enumerate() {
            assert_eq!(rect.intersection(sidebar.area), *rect);
            assert!(
                sidebar.hits[index + 1..]
                    .iter()
                    .all(|(other, _)| rect.intersection(*other).is_empty())
            );
        }
        assert_eq!(sidebar.offset, 0);
        sidebar.event(&Event::Mouse(MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: sidebar.area.x + 2,
            row: sidebar.area.y + 10,
            modifiers: KeyModifiers::NONE,
        }));
        assert_eq!(sidebar.offset, 0);
        let count = sidebar.hits.len();
        terminal
            .draw(|frame| sidebar.render(frame, Some(&target), 0, false))
            .unwrap();
        assert_eq!(sidebar.hits.len(), count);
    }

    #[test]
    fn remote_and_local_projects_share_unified_layout_order_and_no_triangles() {
        let mut sidebar = ProjectSidebar::default();
        sidebar.directory.projects = vec![project("local-p", "atman")];
        let remote_host = RemoteHost {
            alias: std::sync::Arc::from("comp"),
            profile: Uuid::now_v7(),
        };
        let remote_session_id = Uuid::now_v7();
        sidebar.hosts.insert(
            "comp".into(),
            Some(Ok(crate::project_hub::RemoteProjects {
                host: remote_host.clone(),
                catalog_revision: "rev-1".into(),
                groups: vec![
                    atman_proto::projects::ProjectDirectoryGroup {
                        project_root: Some("/home/user/mirui".into()),
                        label: "mirui".into(),
                        record: Some(atman_proto::projects::ProjectListEntry {
                            fingerprint: "fp-mirui".into(),
                            project_root: "/home/user/mirui".into(),
                            display_name: "mirui".into(),
                            pinned: true,
                            archived: false,
                            last_opened: chrono::Utc::now(),
                            path_available: Some(true),
                            storage_scope: None,
                        }),
                        session_count: 1,
                        preview: vec![atman_proto::projects::ProjectSessionEntry {
                            id: atman_proto::SessionId(remote_session_id),
                            title: "Remote work".into(),
                            updated_at: Some(chrono::Utc::now()),
                            available: true,
                            cleanup_pending: false,
                            kind: ProjectSessionKind::Native,
                            preview: Some("remote preview line".into()),
                            goal: None,
                        }],
                    },
                    atman_proto::projects::ProjectDirectoryGroup {
                        project_root: Some("/tmp/unpinned-scratch".into()),
                        label: "unpinned-scratch".into(),
                        record: Some(atman_proto::projects::ProjectListEntry {
                            fingerprint: "fp-scratch".into(),
                            project_root: "/tmp/unpinned-scratch".into(),
                            display_name: "unpinned-scratch".into(),
                            pinned: false,
                            archived: false,
                            last_opened: chrono::Utc::now(),
                            path_available: Some(true),
                            storage_scope: None,
                        }),
                        session_count: 1,
                        preview: vec![],
                    },
                ],
                next: None,
            })),
        );
        sidebar
            .expanded_remote
            .push((remote_host.clone(), Some("/home/user/mirui".into())));

        let rows = sidebar.rows();
        let local_header = rows
            .iter()
            .position(|r| r.action == Action::CollapseHost("local".into()))
            .unwrap();
        let local_proj = rows
            .iter()
            .position(|r| r.action == Action::Expand("local-p".into()))
            .unwrap();
        let remote_header = rows
            .iter()
            .position(|r| r.action == Action::CollapseHost("comp".into()))
            .unwrap();
        let remote_proj = rows
            .iter()
            .position(|r| {
                r.action
                    == Action::RemoteProject(remote_host.clone(), Some("/home/user/mirui".into()))
            })
            .unwrap();
        let remote_session = rows
            .iter()
            .position(|r| {
                r.action
                    == Action::Session(
                        String::new(),
                        SessionTarget::Remote {
                            host: remote_host.clone(),
                            session: remote_session_id,
                        },
                    )
            })
            .unwrap();
        let remote_action = rows
            .iter()
            .position(|r| {
                r.action == Action::NewRemote(remote_host.clone(), Some("/home/user/mirui".into()))
            })
            .unwrap();

        // Local projects appear directly under `local` and BEFORE remote host `@comp`.
        assert!(local_header < local_proj && local_proj < remote_header);
        // Remote project shows sessions BEFORE its compact bottom action bar, matching local.
        assert!(
            remote_header < remote_proj
                && remote_proj < remote_session
                && remote_session < remote_action
        );

        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(140, 44)).unwrap();
        terminal
            .draw(|frame| {
                sidebar.layout(frame.area());
                sidebar.render(frame, None, 0, false);
            })
            .unwrap();
        assert_eq!(sidebar.area.width, 32);

        let painted: String = (0..44)
            .map(|y| {
                (0..32)
                    .map(|x| terminal.backend().buffer()[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!painted.contains('▸') && !painted.contains('▾') && !painted.contains('▴'));
        assert!(!painted.contains("Pinned ·"));
        assert!(painted.contains("@comp"));
        assert!(painted.contains("mirui"));
        assert!(!painted.contains("unpinned-scratch"));
        assert!(!painted.contains("Folders"));
        assert!(painted.contains("atman"));
    }

    #[test]
    fn background_session_status_promotes_past_five_rolls_up_when_collapsed_and_reloads_expanded_remote()
     {
        use crate::project_hub::ProjectSession;

        let mut sidebar = ProjectSidebar::default();
        sidebar.directory.projects = vec![project("alpha", "Alpha")];
        // Seed 7 idle sessions; session #6 (index 6) would normally be cut off by `take(5)`.
        let mut sessions = Vec::new();
        let mut ids = Vec::new();
        for i in 0..7 {
            let sid = Uuid::now_v7();
            ids.push(sid);
            sessions.push(ProjectSession {
                target: SessionTarget::Persistent(sid),
                title: format!("Session {i}"),
                preview: None,
                activity: String::new(),
                updated_at: String::new(),
                updated_time: None,
                goal: None,
                is_current: false,
            });
        }
        sidebar.directory.sessions.insert("alpha".into(), sessions);

        // Background session #6 wakes up via `flow.interject`:
        let woken = ids[6];
        sidebar.observe_status(woken, (true, false, None));

        // 1. Even while project `alpha` is COLLAPSED, collapsed project marker rolls up Running
        // and drives `has_active_animation()`!
        assert_eq!(
            sidebar.collapsed_project_marker(&Action::Expand("alpha".into()), None),
            Some(SessionMarker::Running)
        );
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(140, 44)).unwrap();
        terminal
            .draw(|frame| {
                sidebar.layout(frame.area());
                sidebar.render(frame, None, 0, false);
            })
            .unwrap();
        assert!(
            sidebar.has_active_animation(),
            "collapsed project with a running background session must animate"
        );

        // 2. When expanded, woken session #6 is promoted into the visible rows (not hidden past 5).
        sidebar.expanded.insert("alpha".into());
        let rows = sidebar.rows();
        assert!(
            rows.iter().any(|row| row.action
                == Action::Session("alpha".into(), SessionTarget::Persistent(woken))),
            "running background session beyond top-5 must be promoted into visible rows"
        );

        // 3. Finishing sets unread on background (`current = false`) but NOT on focused (`current = true`).
        sidebar.observe_status(woken, (false, false, Some(TurnOutcome::Completed)));
        assert_eq!(
            sidebar.session_marker(&SessionTarget::Persistent(woken), false),
            Some(SessionMarker::Finished(TurnOutcome::Completed))
        );
        assert_eq!(
            sidebar.session_marker(&SessionTarget::Persistent(woken), true),
            Some(SessionMarker::Current)
        );

        // 4. Remote host refresh (`host_result`) auto-reloads already-expanded remote projects,
        // and `note_remote_session_activity` flips Running -> Completed cleanly.
        let remote_host = RemoteHost {
            alias: "peer".into(),
            profile: Uuid::now_v7(),
        };
        let remote_sid = Uuid::now_v7();
        let remote_proj = Some("/srv/app".to_string());
        sidebar.hosts.insert("peer".into(), None);
        sidebar
            .expanded_remote
            .push((remote_host.clone(), remote_proj.clone()));
        let (tx, mut rx) = ControlSender::channel();
        sidebar.host_result(
            "peer".into(),
            None,
            Ok(crate::project_hub::RemoteProjects {
                host: remote_host.clone(),
                groups: vec![atman_proto::projects::ProjectDirectoryGroup {
                    project_root: remote_proj.clone(),
                    label: "app".into(),
                    record: Some(atman_proto::projects::ProjectListEntry {
                        fingerprint: "fp-app".into(),
                        project_root: "/srv/app".into(),
                        display_name: "app".into(),
                        pinned: true,
                        archived: false,
                        last_opened: chrono::Utc::now(),
                        path_available: Some(true),
                        storage_scope: None,
                    }),
                    preview: vec![],
                    session_count: 1,
                }],
                next: None,
                catalog_revision: "rev1".into(),
            }),
            Some(&tx),
        );
        // Must immediately enqueue ReadRemoteDirectory(Sessions { project_root: "/srv/app" })!
        let cmd = rx
            .try_recv()
            .expect("expanded remote project must auto-reload on host_result");
        assert!(matches!(
            cmd,
            TuiControl::ReadRemoteDirectory(req)
                if req.host == remote_host
                    && req.target == ProjectDirectoryTarget::Sessions { project_root: remote_proj.clone() }
        ));

        let remote_target = SessionTarget::Remote {
            host: remote_host.clone(),
            session: remote_sid,
        };
        sidebar.note_remote_session_activity(
            "peer",
            Some(remote_sid),
            true,
            false,
            false,
            Some(&tx),
        );
        assert_eq!(
            sidebar.session_marker(&remote_target, false),
            Some(SessionMarker::Running)
        );
        sidebar.note_remote_session_activity(
            "peer",
            Some(remote_sid),
            false,
            true,
            false,
            Some(&tx),
        );
        assert_eq!(
            sidebar.session_marker(&remote_target, false),
            Some(SessionMarker::Finished(TurnOutcome::Completed))
        );
    }
}
