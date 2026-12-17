//! Current-user approval review; every decision captures the displayed authority.

use crate::app::{AppState, PendingPermission, PendingPermissionGroup};
use atman_runtime::permission::{
    GrantScope, PermissionAction, PermissionRequestId, PermissionSelector,
};
use ratatui::{
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Paragraph},
};

pub(crate) const HEADER_ROWS: u16 = crate::submission_queue::HEADER_ROWS;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApprovalClick {
    Open,
    Close,
    Select(usize),
    Page(bool),
    Scroll(bool),
    Refresh,
    Scope(u8),
    Members,
    Audit,
    Decide(crate::approval::DecisionRequest),
    ApproveAll,
}

#[derive(Debug, Clone, Default)]
pub struct ApprovalHitMap(pub Vec<(Rect, ApprovalClick)>);

impl ApprovalHitMap {
    pub fn at(&self, x: u16, y: u16) -> Option<ApprovalClick> {
        self.0
            .iter()
            .find_map(|(rect, action)| rect.contains((x, y).into()).then(|| action.clone()))
    }
}

#[derive(Clone)]
enum Reviewed {
    Request(Box<PendingPermission>),
    Group(PendingPermissionGroup, Vec<PendingPermission>),
}

impl Reviewed {
    fn ids(&self) -> Vec<PermissionRequestId> {
        match self {
            Self::Request(request) => vec![request.request_id.clone()],
            Self::Group(group, _) => group.payload.request_ids.clone(),
        }
    }
    fn current(&self, app: &AppState) -> bool {
        match self {
            Self::Request(request) => app
                .pending_permissions
                .get(&request.request_id)
                .is_some_and(|current| current.revision == request.revision),
            Self::Group(group, _) => app
                .pending_permission_groups
                .get(&group.group_id)
                .is_some_and(|current| {
                    current.revision == group.revision
                        && current.payload.request_ids == group.payload.request_ids
                }),
        }
    }
}

#[derive(Default)]
pub(crate) struct Review {
    pub open: bool,
    pub page: usize,
    page_size: usize,
    pub focused: bool,
    pub pointer: Option<(u16, u16)>,
    pub actions_visible: bool,
    canonical: std::collections::BTreeMap<PermissionRequestId, PendingPermission>,
    pub scroll: usize,
    pub members: bool,
    pub audit: bool,
    reviewed: Option<Reviewed>,
    pub requests: Vec<PendingPermission>,
    pub groups: Vec<PendingPermissionGroup>,
    pub numbered: Vec<PendingPermission>,
}

impl Review {
    pub fn capture(
        &mut self,
        app_requests: &std::collections::BTreeMap<PermissionRequestId, PendingPermission>,
        app_groups: &std::collections::BTreeMap<
            atman_runtime::permission::PermissionGroupId,
            PendingPermissionGroup,
        >,
        grouped: &std::collections::BTreeSet<PermissionRequestId>,
    ) {
        if !app_requests
            .values()
            .map(|request| (&request.request_id, request.revision))
            .eq(self
                .canonical
                .values()
                .map(|request| (&request.request_id, request.revision)))
        {
            self.canonical = app_requests.clone();
        }
        let page_size = self.page_size.max(1);
        let requests = app_requests
            .values()
            .filter(|request| !grouped.contains(&request.request_id));
        if !requests
            .clone()
            .map(|request| (&request.request_id, request.revision))
            .eq(self
                .requests
                .iter()
                .map(|request| (&request.request_id, request.revision)))
        {
            self.requests = requests.cloned().collect();
        }
        if !app_groups
            .values()
            .map(|group| (&group.group_id, group.revision, group.expanded))
            .eq(self
                .groups
                .iter()
                .map(|group| (&group.group_id, group.revision, group.expanded)))
        {
            self.groups = app_groups.values().cloned().collect();
        }
        self.page = self.page.min(self.len().saturating_sub(1) / page_size);
        let start = self.page * page_size;
        self.numbered = self
            .requests
            .iter()
            .enumerate()
            .filter(|(index, _)| {
                let row = index + self.groups.len();
                row >= start && row < start + page_size
            })
            .map(|(_, request)| request.clone())
            .collect();
    }

    fn len(&self) -> usize {
        self.groups.len() + self.requests.len()
    }

    fn entry(
        &self,
        index: usize,
        _canonical: &std::collections::BTreeMap<PermissionRequestId, PendingPermission>,
    ) -> Option<Reviewed> {
        if let Some(group) = self.groups.get(index) {
            return Some(Reviewed::Group(
                group.clone(),
                group
                    .payload
                    .request_ids
                    .iter()
                    .filter_map(|id| self.canonical.get(id).cloned())
                    .collect(),
            ));
        }
        self.requests
            .get(index.checked_sub(self.groups.len())?)
            .cloned()
            .map(|request| Reviewed::Request(Box::new(request)))
    }

    pub fn select_request(&mut self, request: &PendingPermission) {
        self.open = true;
        self.focused = true;
        self.scroll = 0;
        self.reviewed = Some(Reviewed::Request(Box::new(request.clone())));
    }

    pub fn select_group(
        &mut self,
        group: &PendingPermissionGroup,
        canonical: &std::collections::BTreeMap<PermissionRequestId, PendingPermission>,
    ) {
        self.open = true;
        self.focused = true;
        self.scroll = 0;
        self.reviewed = Some(Reviewed::Group(
            group.clone(),
            group
                .payload
                .request_ids
                .iter()
                .filter_map(|id| canonical.get(id).cloned())
                .collect(),
        ));
    }

    pub fn selected_flow_access_request(&self) -> Option<PendingPermission> {
        if !self.open {
            return None;
        }
        match self.reviewed.as_ref() {
            Some(Reviewed::Request(request))
                if request.payload.provenance.flow_access.is_some() =>
            {
                Some((**request).clone())
            }
            _ => None,
        }
    }
}

fn is_rememberable_flow_access(request: &PendingPermission) -> bool {
    request.payload.provenance.flow_access.is_some() && request.session_flow_grant
}

fn needs_scope_row(request: &PendingPermission) -> bool {
    !is_rememberable_flow_access(request) && scope_options(request).len() > 1
}

pub(crate) fn height(app: &AppState, width: u16) -> u16 {
    if app.approval_review.open {
        let inner_width = width.saturating_sub(2).max(1);
        let content_width = inner_width.saturating_sub(2).max(1);
        let mut details = Rows::new(content_width);
        let selected = app.approval_review.reviewed.as_ref();
        let has_scope_row = match selected {
            Some(Reviewed::Request(request)) => {
                request_details(
                    &mut details,
                    request,
                    app.approval_scope_index,
                    app.approval_review.audit,
                );
                needs_scope_row(request)
            }
            Some(Reviewed::Group(group, members)) => {
                details.heading(
                    &group.payload.label,
                    &format!(
                        "{} requests · Current call",
                        group.payload.request_ids.len()
                    ),
                );
                if app.approval_review.members {
                    for member in members {
                        request_details(&mut details, member, 0, app.approval_review.audit);
                    }
                } else {
                    group_targets(&mut details, members);
                }
                false
            }
            None => {
                if let Some(group) = app.pending_permission_groups.values().next() {
                    details.heading(
                        &group.payload.label,
                        &format!(
                            "{} requests · Current call",
                            group.payload.request_ids.len()
                        ),
                    );
                    false
                } else if let Some(request) = app.pending_permissions.values().next() {
                    request_details(
                        &mut details,
                        request,
                        app.approval_scope_index,
                        app.approval_review.audit,
                    );
                    needs_scope_row(request)
                } else {
                    false
                }
            }
        };
        let entries = app.pending_permission_groups.len()
            + app
                .pending_permissions
                .keys()
                .filter(|id| !app.grouped_permission_request_ids.contains(*id))
                .count();
        let queue_rows = if entries > 1 { entries.min(4) + 1 } else { 0 };
        let feedback = selected.is_some_and(|reviewed| {
            app.approval_decisions
                .feedback_for(&reviewed.ids())
                .is_some()
        });
        // Header(3) + queue(0 or N+1) + detail card(lines + 2 pad) + scope(0/1)
        // + feedback(0/1) + button gutter(1) + 3-row buttons(3) + bottom pad(1).
        let total = usize::from(HEADER_ROWS)
            + queue_rows
            + details.lines.len()
            + 2
            + usize::from(has_scope_row)
            + usize::from(feedback)
            + 1
            + 3
            + 1;
        total.clamp(10, 22) as u16
    } else if !app.pending_permissions.is_empty() || app.approval_decisions.is_waiting() {
        // 1-row top pad + 3-row elevated clickable card + 1-row bottom pad (matches `submission_queue.rs`).
        5
    } else {
        0
    }
}

pub(crate) fn owns_key(action: &crate::keys::KeyAction, app: &AppState) -> bool {
    use crate::keys::KeyAction::*;
    app.approval_review.open
        && app.approval_review.focused
        && matches!(
            action,
            Tab | BackTab
                | HistoryUp
                | HistoryDown
                | CursorLeft
                | CursorRight
                | PageUp
                | PageDown
                | Char('r' | 'R')
        )
}

pub(crate) fn handle_key(action: &crate::keys::KeyAction, app: &mut AppState) {
    use crate::keys::KeyAction::*;
    let click = match action {
        CursorLeft => ApprovalClick::Page(false),
        CursorRight => ApprovalClick::Page(true),
        PageUp => ApprovalClick::Scroll(false),
        PageDown => ApprovalClick::Scroll(true),
        Char('r' | 'R') => ApprovalClick::Refresh,
        _ => {
            let current = match app.approval_review.reviewed.as_ref() {
                Some(Reviewed::Request(request)) => app
                    .approval_review
                    .requests
                    .iter()
                    .position(|entry| entry.request_id == request.request_id)
                    .map(|index| index + app.approval_review.groups.len()),
                Some(Reviewed::Group(group, _)) => app
                    .approval_review
                    .groups
                    .iter()
                    .position(|entry| entry.group_id == group.group_id),
                None => None,
            }
            .unwrap_or(0);
            let len = app.approval_review.len().max(1);
            let next = if matches!(action, BackTab | HistoryUp) {
                current.checked_sub(1).unwrap_or(len - 1)
            } else {
                (current + 1) % len
            };
            app.approval_review.page = next / app.approval_review.page_size.max(1);
            ApprovalClick::Select(next)
        }
    };
    dispatch(click, app, None);
}

struct Rows {
    lines: Vec<Line<'static>>,
    width: u16,
}

impl Rows {
    fn new(width: u16) -> Self {
        Self {
            lines: Vec::new(),
            width,
        }
    }
    fn line(&mut self, spans: Vec<Span<'static>>) {
        self.lines.push(Line::from(crate::width::truncate_spans(
            spans,
            self.width as usize,
            None,
        )));
    }
    /// Heading row: crisp bright title, with right-aligned dimmed technical name when space allows.
    fn heading(&mut self, title: &str, technical: &str) {
        let t = crate::theme::theme();
        let max = self.width.saturating_sub(2).max(1) as usize;
        let title_style = Style::default()
            .fg(t.work_action_fg.into())
            .add_modifier(Modifier::BOLD);
        let tech_style = Style::default().fg(t.work_meta_fg.into());
        let mut lines = crate::width::word_wrap(title, max);
        let last = lines.pop().unwrap_or_default();
        for line in lines {
            self.line(vec![Span::styled(format!(" {line}"), title_style)]);
        }
        let mut spans = vec![Span::styled(format!(" {last}"), title_style)];
        let last_w = crate::width::width(&last);
        let tech_w = crate::width::width(technical);
        if !technical.is_empty() && 1 + last_w + 2 + tech_w <= self.width as usize {
            let gap = (self.width as usize).saturating_sub(1 + last_w + tech_w);
            spans.push(Span::styled(" ".repeat(gap), tech_style));
            spans.push(Span::styled(technical.to_owned(), tech_style));
            self.line(spans);
        } else {
            self.line(spans);
            if !technical.is_empty() {
                self.line(vec![Span::styled(format!(" {technical}"), tech_style)]);
            }
        }
    }
    fn detail(&mut self, label: &str, text: &str) {
        self.detail_with(label, text, None);
    }
    /// Fixed label column; wrapped value rows stay aligned under the first.
    /// A label wider than the column gets its own row so nothing is cut.
    /// `emphasis` bolds and recolours the leading word of `text`.
    fn detail_with(
        &mut self,
        label: &str,
        text: &str,
        emphasis: Option<(&str, crate::theme::ThemeColor)>,
    ) {
        let t = crate::theme::theme();
        let meta = Style::default().fg(t.work_meta_fg.into());
        let value = Style::default().fg(t.tinted_fg.into());
        // An empty label is a plain status row: no label column, no indent.
        let column = if label.is_empty() { 0 } else { LABEL_COLUMN };
        let label_cell = if crate::width::width(label) > LABEL_COLUMN {
            self.line(vec![Span::styled(format!(" {label}"), meta)]);
            " ".repeat(LABEL_COLUMN)
        } else {
            crate::width::pad_right(label, column)
        };
        let value_width = (self.width as usize)
            .saturating_sub(if column == 0 { 1 } else { column + 2 })
            .max(1);
        for (index, line) in crate::width::word_wrap(text, value_width)
            .into_iter()
            .enumerate()
        {
            let cell = if index == 0 {
                label_cell.clone()
            } else {
                " ".repeat(column)
            };
            let gap = if column == 0 { "" } else { " " };
            let mut spans = vec![Span::styled(format!(" {cell}{gap}"), meta)];
            match emphasis {
                Some((word, color)) if index == 0 && line.starts_with(word) => {
                    spans.push(Span::styled(
                        word.to_owned(),
                        Style::default()
                            .fg(color.into())
                            .add_modifier(Modifier::BOLD),
                    ));
                    spans.push(Span::styled(line[word.len()..].to_owned(), value));
                }
                _ => spans.push(Span::styled(line, value)),
            }
            self.line(spans);
        }
    }
}

/// Label column of approval detail rows, in display columns.
const LABEL_COLUMN: usize = 10;

fn flow_action_label(action: &atman_runtime::flow_store::access::FlowAction) -> &'static str {
    use atman_runtime::flow_store::access::FlowAction;
    match action {
        FlowAction::Discover => "discover",
        FlowAction::ReadOutput => "read output",
        FlowAction::ReadContext => "read context",
        FlowAction::Send => "send",
        FlowAction::Watch => "watch",
        FlowAction::Control => "control",
        FlowAction::Rename => "rename",
        FlowAction::ManageGoal => "manage goal",
        FlowAction::ApprovePermission => "approve",
        FlowAction::Delegate => "delegate",
    }
}

fn risk_label(risk: &str) -> &str {
    match risk {
        "CrossHost" => "Cross-host access",
        "CrossProject" => "Cross-project access",
        "CrossSession" => "Cross-session access",
        "WorkspaceExternal" => "Outside workspace",
        "DestructiveWrite" => "Destructive write",
        "ProcessSpawn" => "Process execution",
        "NetworkAccess" | "Network" => "Network access",
        "SecretAccess" => "Secret access",
        "PrivilegeEscalation" => "Elevated privileges",
        _ => risk,
    }
}

fn request_details(rows: &mut Rows, request: &PendingPermission, scope_index: u8, audit: bool) {
    let payload = &request.payload;
    let provenance = &payload.provenance;
    let (title, _) = approval_labels(&payload.tool, payload.call_intent.as_ref());
    rows.heading(&title, &payload.tool);
    if let Some(flow_access) = &provenance.flow_access {
        let target_label = match &flow_access.target {
            atman_runtime::flow_store::access::AccessTarget::AllSessions => {
                "All sessions on host".to_string()
            }
            atman_runtime::flow_store::access::AccessTarget::RemoteHost(host) => flow_access
                .target_session_title
                .as_deref()
                .map(str::to_owned)
                .unwrap_or_else(|| format!("Remote host {host}")),
            atman_runtime::flow_store::access::AccessTarget::Session(id) => flow_access
                .target_session_title
                .as_deref()
                .map(str::to_owned)
                .unwrap_or_else(|| id.to_string()),
            atman_runtime::flow_store::access::AccessTarget::Flow(flow) => flow_access
                .target_session_title
                .as_deref()
                .map(str::to_owned)
                .unwrap_or_else(|| format!("{}/{}", flow.session_id.0, flow.instance_id)),
        };
        rows.detail("Target", &target_label);
        if let Some(target_root) = flow_access.target_project_root.as_deref() {
            let project_line = match flow_access.source_project_root.as_deref() {
                Some(source_root) if flow_access.cross_project => {
                    format!("{source_root} → {target_root}")
                }
                _ => target_root.to_string(),
            };
            rows.detail("Project", &project_line);
        }
        let actions = flow_access
            .actions
            .iter()
            .map(flow_action_label)
            .collect::<Vec<_>>()
            .join(", ");
        if !actions.is_empty() {
            rows.detail("Actions", &actions);
        }
        if (audit || (scope_index == 1 && !is_rememberable_flow_access(request)))
            && request.session_flow_grant
        {
            let (_, remembered) = flow_access.remembered_grant();
            let remembered_text = remembered
                .iter()
                .map(flow_action_label)
                .collect::<Vec<_>>()
                .join(", ");
            if !remembered_text.is_empty() {
                rows.detail(
                    "Remembers",
                    &format!("{remembered_text}  (revoke in :links)"),
                );
            }
        }
    }
    if let Some(preview) = &request.preview {
        rows.detail("Preview", preview);
    }
    if let Some(root) = &provenance.workspace_root {
        rows.detail("Workspace", root);
    }
    if let Some(path) = &provenance.path {
        rows.detail("Path", path);
    }
    if let Some(cwd) = &provenance.cwd {
        rows.detail("Cwd", cwd);
    }
    for target in &provenance.targets {
        rows.detail("Target", target);
    }
    if provenance.risks.contains("ProcessSpawn") {
        rows.detail(
            "Execution",
            match payload.execution_boundary {
                Some(atman_runtime::permission::ExecutionBoundary::Direct) => "Direct",
                Some(atman_runtime::permission::ExecutionBoundary::Sandboxed) => "Sandboxed",
                None => "Not executed",
            },
        );
    }
    // When flow_access is present, the header badge already communicates Cross Project / Same Project.
    let visible_risks: Vec<&str> = provenance
        .risks
        .iter()
        .filter(|risk| {
            !(provenance.flow_access.is_some()
                && matches!(risk.as_str(), "CrossHost" | "CrossProject" | "CrossSession"))
        })
        .map(|risk| risk_label(risk))
        .collect();
    if !visible_risks.is_empty() {
        rows.detail("Risks", &visible_risks.join(", "));
    }
    if provenance.network {
        rows.detail("Network", "requested");
    }
    if let Some(reason) = &payload.reason {
        rows.detail("Reason", reason);
    }
    if audit {
        if let Some(flow_access) = &provenance.flow_access {
            match &flow_access.target {
                atman_runtime::flow_store::access::AccessTarget::Session(id) => {
                    rows.detail("Target ID", &id.to_string());
                }
                atman_runtime::flow_store::access::AccessTarget::Flow(flow) => {
                    rows.detail(
                        "Target ID",
                        &format!("{}/{}", flow.session_id.0, flow.instance_id),
                    );
                }
                atman_runtime::flow_store::access::AccessTarget::AllSessions => {}
                atman_runtime::flow_store::access::AccessTarget::RemoteHost(host) => {
                    rows.detail("Remote Host", host);
                }
            }
        }
        rows.detail(
            "Request",
            &format!("{} · rev {}", request.request_id, request.revision),
        );
        rows.detail("Run", &payload.requesting_run_id.to_string());
        rows.detail("Call", &payload.tool_use_id);
        rows.detail(
            "Policy",
            &format!(
                "{} / {}",
                payload.policy.snapshot_id, payload.policy.rule_id
            ),
        );
        if let Some(actor) = &payload.actor {
            rows.detail("Actor", &crate::approval::actor_text(actor));
        }
        if let Some(scope) = &payload.scope {
            rows.detail("Scope", &crate::approval::scope_text(scope));
        }
    }
}

fn group_targets(rows: &mut Rows, members: &[PendingPermission]) {
    let mut roots = std::collections::BTreeSet::new();
    for request in members {
        if let Some(root) = request.payload.provenance.workspace_root.as_deref() {
            if roots.insert(root) {
                rows.detail("Workspace", root);
            }
        }
        let provenance = &request.payload.provenance;
        let mut targets = provenance
            .targets
            .iter()
            .map(String::as_str)
            .collect::<std::collections::BTreeSet<_>>();
        if let Some(path) = provenance.path.as_deref() {
            targets.insert(path);
        }
        for target in targets {
            rows.detail(&request.payload.tool, target);
        }
        if !provenance.risks.is_empty() {
            rows.detail(
                "Risks",
                &provenance
                    .risks
                    .iter()
                    .map(|risk| risk_label(risk))
                    .collect::<Vec<_>>()
                    .join(", "),
            );
        }
        if provenance.risks.contains("ProcessSpawn") {
            rows.detail(
                "Execution",
                &format!(
                    "{} · {}",
                    request.payload.tool_use_id,
                    match request.payload.execution_boundary {
                        Some(atman_runtime::permission::ExecutionBoundary::Direct) => "Direct",
                        Some(atman_runtime::permission::ExecutionBoundary::Sandboxed) =>
                            "Sandboxed",
                        None => "Not executed",
                    }
                ),
            );
        }
        if provenance.network {
            rows.detail("Network", &request.payload.tool);
        }
    }
}

fn decision(
    reviewed: &Reviewed,
    action: PermissionAction,
    scope_index: u8,
) -> Option<crate::approval::DecisionRequest> {
    let (selector, expected_revision, grant_scope) = match reviewed {
        Reviewed::Request(request) => (
            PermissionSelector::RequestIds(vec![request.request_id.clone()]),
            request.revision,
            if action == PermissionAction::Approve {
                Some(crate::approval::grant_scope(request, scope_index)?)
            } else {
                None
            },
        ),
        Reviewed::Group(group, _) => (
            PermissionSelector::Group(group.group_id.clone()),
            group.revision,
            (action == PermissionAction::Approve).then_some(GrantScope::CurrentCall),
        ),
    };
    Some(crate::approval::DecisionRequest {
        id: uuid::Uuid::now_v7(),
        selector,
        expected_revision,
        action,
        grant_scope,
        reason: (action == PermissionAction::Deny).then(|| "denied by user".into()),
    })
}

pub(crate) fn dispatch(
    click: ApprovalClick,
    app: &mut AppState,
    sender: Option<&crate::ControlSender>,
) {
    app.approval_review.focused = true;
    match click {
        ApprovalClick::Open => app.approval_review.open = true,
        ApprovalClick::Close => {
            app.approval_review.open = false;
            app.approval_review.focused = false;
        }
        ApprovalClick::Select(index) => {
            if let Some(group) = app.approval_review.groups.get(index) {
                app.selected_permission_group = Some(group.group_id.clone());
            }
            app.approval_review.reviewed =
                app.approval_review.entry(index, &app.pending_permissions);
            app.approval_review.scroll = 0;
        }
        ApprovalClick::Page(next) => {
            if next {
                app.approval_review.page += 1;
            } else {
                app.approval_review.page = app.approval_review.page.saturating_sub(1);
            }
        }
        ApprovalClick::Scroll(down) => {
            if down {
                app.approval_review.scroll = app.approval_review.scroll.saturating_add(3);
            } else {
                app.approval_review.scroll = app.approval_review.scroll.saturating_sub(3);
            }
        }
        ApprovalClick::Refresh => {
            app.approval_review.capture(
                &app.pending_permissions,
                &app.pending_permission_groups,
                &app.grouped_permission_request_ids,
            );
            let fresh = match app.approval_review.reviewed.as_ref() {
                Some(Reviewed::Request(request)) => app
                    .pending_permissions
                    .get(&request.request_id)
                    .cloned()
                    .map(|request| Reviewed::Request(Box::new(request))),
                Some(Reviewed::Group(group, _)) => app
                    .approval_review
                    .groups
                    .iter()
                    .position(|current| current.group_id == group.group_id)
                    .and_then(|index| app.approval_review.entry(index, &app.pending_permissions)),
                None => app.approval_review.entry(0, &app.pending_permissions),
            };
            if fresh.is_some() {
                app.approval_review.reviewed = fresh;
            }
        }
        ApprovalClick::Scope(index) => app.approval_scope_index = index,
        ApprovalClick::Members => app.approval_review.members = !app.approval_review.members,
        ApprovalClick::Audit => app.approval_review.audit = !app.approval_review.audit,
        ApprovalClick::Decide(request) => {
            if let Some(sender) = sender {
                app.submit_permission(sender, request);
            }
        }
        ApprovalClick::ApproveAll => {
            crate::key_handler::handle_approval_key(
                &crate::keys::KeyAction::Char('a'),
                app,
                sender,
            );
        }
    }
    app.mark_visual_dirty();
}

fn is_all_sessions_access(request: &PendingPermission) -> bool {
    request
        .payload
        .provenance
        .flow_access
        .as_ref()
        .is_some_and(|fa| {
            matches!(
                fa.target,
                atman_runtime::flow_store::access::AccessTarget::AllSessions
            )
        })
}

fn is_remote_host_access(request: &PendingPermission) -> bool {
    request
        .payload
        .provenance
        .flow_access
        .as_ref()
        .is_some_and(|fa| {
            matches!(
                fa.target,
                atman_runtime::flow_store::access::AccessTarget::RemoteHost(_)
            )
        })
}

fn scope_options(request: &PendingPermission) -> Vec<(u8, &'static str)> {
    let candidates: &[(u8, &str)] = if request.payload.provenance.flow_access.is_some() {
        if is_remote_host_access(request) {
            &[(0, "Once (1×)"), (1, "Remote host")]
        } else if is_all_sessions_access(request) {
            &[(0, "Once (1×)"), (1, "This session")]
        } else {
            &[(0, "Once (1×)"), (1, "Target session")]
        }
    } else {
        &[(0, "Once (1×)"), (1, "Same tool"), (2, "Same path")]
    };
    candidates
        .iter()
        .copied()
        .filter(|(index, _)| crate::approval::grant_scope(request, *index).is_some())
        .collect()
}

fn approve_button_label(reviewed: &Reviewed, scope_index: u8) -> (&'static str, &'static str) {
    match reviewed {
        Reviewed::Group(..) => ("Allow group", "Group"),
        Reviewed::Request(request) => match crate::approval::grant_scope(request, scope_index) {
            Some(GrantScope::SessionFlowAccess) if is_remote_host_access(request) => {
                ("Allow host", "Host")
            }
            Some(GrantScope::SessionFlowAccess) if is_all_sessions_access(request) => {
                ("Allow session", "Session")
            }
            Some(GrantScope::SessionFlowAccess) => ("Allow target", "Target"),
            Some(GrantScope::ChildRunSameTool { .. }) => ("Allow tool", "Tool"),
            Some(GrantScope::ChildRunSamePathRule { .. }) => ("Allow path", "Path"),
            _ => ("Allow once", "Once"),
        },
    }
}

fn reviewed_accent(
    reviewed: Option<&Reviewed>,
    t: &crate::theme::Theme,
) -> (crate::theme::ThemeColor, Option<&'static str>) {
    if let Some(Reviewed::Request(request)) = reviewed {
        if let Some(fa) = &request.payload.provenance.flow_access {
            if matches!(
                fa.target,
                atman_runtime::flow_store::access::AccessTarget::RemoteHost(_)
            ) {
                return (t.warn, Some("Cross Host"));
            }
            return if fa.cross_project {
                (t.warn, Some("Cross Project"))
            } else {
                (t.accent, Some("Same Project"))
            };
        }
        if request
            .payload
            .provenance
            .risks
            .iter()
            .any(|risk| risk == "CrossHost")
        {
            return (t.warn, Some("Cross Host"));
        }
        let elevated = request.payload.provenance.risks.iter().any(|risk| {
            matches!(
                risk.as_str(),
                "CrossHost"
                    | "CrossProject"
                    | "DestructiveWrite"
                    | "WorkspaceExternal"
                    | "PrivilegeEscalation"
            )
        });
        if elevated {
            return (t.warn, None);
        }
    }
    (t.accent, None)
}

fn reviewed_position(reviewed: Option<&Reviewed>, app: &AppState) -> usize {
    match reviewed {
        Some(Reviewed::Group(group, _)) => app
            .approval_review
            .groups
            .iter()
            .position(|candidate| candidate.group_id == group.group_id)
            .unwrap_or(0),
        Some(Reviewed::Request(request)) => app
            .approval_review
            .requests
            .iter()
            .position(|candidate| candidate.request_id == request.request_id)
            .map(|idx| idx + app.approval_review.groups.len())
            .unwrap_or(0),
        None => 0,
    }
}

fn is_reviewed_entry(reviewed: Option<&Reviewed>, app: &AppState, index: usize) -> bool {
    match reviewed {
        Some(Reviewed::Group(group, _)) => app
            .approval_review
            .groups
            .get(index)
            .is_some_and(|candidate| candidate.group_id == group.group_id),
        Some(Reviewed::Request(request)) => index
            .checked_sub(app.approval_review.groups.len())
            .and_then(|req_idx| app.approval_review.requests.get(req_idx))
            .is_some_and(|candidate| candidate.request_id == request.request_id),
        None => false,
    }
}

fn pointer_in(rect: Rect, pointer: Option<(u16, u16)>) -> bool {
    pointer.is_some_and(|(x, y)| rect.contains((x, y).into()))
}

struct ActionButton {
    label: &'static str,
    compact: &'static str,
    key: &'static str,
    style: Style,
    click: ApprovalClick,
}

fn render_button_block(
    frame: &mut ratatui::Frame,
    rect: Rect,
    button: &ActionButton,
    hovered: bool,
    t: &crate::theme::Theme,
) {
    if rect.width == 0 || rect.height == 0 {
        return;
    }
    let bg = if hovered {
        t.work_hover_bg
    } else {
        t.work_detail_bg
    };
    frame.render_widget(Block::default().style(Style::default().bg(bg.into())), rect);
    let max_w = rect.width as usize;
    let label_style = button.style.bg(bg.into());
    let key_style = Style::default().fg(t.subtle_fg.into()).bg(bg.into());
    let full_w = crate::width::width(button.label)
        + if button.key.is_empty() {
            0
        } else {
            2 + crate::width::width(button.key)
        };
    let compact_w = crate::width::width(button.compact)
        + if button.key.is_empty() {
            0
        } else {
            1 + crate::width::width(button.key)
        };
    let line = if full_w <= max_w {
        let mut spans = vec![Span::styled(button.label, label_style)];
        if !button.key.is_empty() {
            spans.push(Span::styled(format!("  {}", button.key), key_style));
        }
        Line::from(spans)
    } else if compact_w <= max_w {
        let mut spans = vec![Span::styled(button.compact, label_style)];
        if !button.key.is_empty() {
            spans.push(Span::styled(format!(" {}", button.key), key_style));
        }
        Line::from(spans)
    } else {
        Line::from(Span::styled(
            crate::width::truncate(button.compact, max_w),
            label_style,
        ))
    };
    frame.render_widget(
        Paragraph::new(line)
            .centered()
            .style(Style::default().bg(bg.into())),
        Rect::new(rect.x, rect.y + rect.height / 2, rect.width, 1),
    );
}

pub fn render(frame: &mut ratatui::Frame, area: Rect, app: &mut AppState) -> ApprovalHitMap {
    let mut hits = Vec::new();
    if area.width == 0 || area.height == 0 {
        app.approval_review.actions_visible = false;
        return ApprovalHitMap::default();
    }
    app.approval_review.actions_visible = area.width >= 32 && area.height >= 10;
    app.approval_review.page_size = if app.approval_review.open {
        (area.height as usize).saturating_sub(12).clamp(1, 4)
    } else {
        9
    };
    let page_size = app.approval_review.page_size;
    app.approval_review.capture(
        &app.pending_permissions,
        &app.pending_permission_groups,
        &app.grouped_permission_request_ids,
    );

    let t = crate::theme::theme();
    let pointer = app.approval_review.pointer;

    // Outer slab matches `submission_queue.rs` directly: calm flat `t.work_bg` across full area.
    frame.render_widget(
        Block::default().style(Style::default().bg(t.work_bg.into())),
        area,
    );

    if !app.approval_review.open {
        let card = if area.height >= 5 {
            Rect::new(
                area.x + 1,
                area.y + 1,
                area.width.saturating_sub(2),
                area.height.saturating_sub(2),
            )
        } else {
            Rect::new(
                area.x + 1,
                area.y,
                area.width.saturating_sub(2),
                area.height,
            )
        };
        if card.width < 4 || card.height == 0 {
            return ApprovalHitMap::default();
        }
        let hovered = pointer_in(area, pointer);
        let card_bg: ratatui::style::Color = if hovered {
            t.work_hover_bg.into()
        } else {
            t.work_detail_bg.into()
        };
        frame.render_widget(Block::default().style(Style::default().bg(card_bg)), card);
        // Signature `▌` accent bar across full card height (matching `submission_queue.rs:463`).
        let bar_lines: Vec<Line<'static>> = (0..card.height)
            .map(|_| {
                Line::from(Span::styled(
                    "▌",
                    Style::default().fg(t.warn.into()).bg(card_bg),
                ))
            })
            .collect();
        frame.render_widget(
            Paragraph::new(bar_lines),
            Rect::new(card.x, card.y, 1, card.height),
        );

        let mid_y = card.y + card.height / 2;
        let count = app.pending_permissions.len();
        let review_label = if card.width >= 38 {
            " Review  ↗ "
        } else if card.width >= 20 {
            " ↗ "
        } else {
            ""
        };
        let review_w = (crate::width::width(review_label) as u16).min(card.width.saturating_sub(3));
        let waiting_suffix = if app.approval_decisions.is_waiting() {
            " … "
        } else {
            ""
        };
        let waiting_w = crate::width::width(waiting_suffix) as u16;
        let content_x = card.x.saturating_add(2);
        let right_edge = card.right().saturating_sub(1);
        let review_x = right_edge.saturating_sub(review_w);
        let left_avail = review_x
            .saturating_sub(waiting_w)
            .saturating_sub(content_x)
            .saturating_sub(1) as usize;
        let mut left_spans = vec![Span::styled(
            format!("Approval · {count} waiting"),
            Style::default()
                .fg(t.warn.into())
                .bg(card_bg)
                .add_modifier(Modifier::BOLD),
        )];
        if let Some(first) = app.pending_permissions.values().next() {
            let used = crate::width::spans_width(left_spans.iter());
            let title_avail = left_avail.saturating_sub(used + 5);
            if title_avail >= 8 {
                let (title, _) =
                    approval_labels(&first.payload.tool, first.payload.call_intent.as_ref());
                left_spans.push(Span::styled(
                    format!("  ·  {}", crate::width::truncate(&title, title_avail)),
                    Style::default().fg(t.tinted_fg.into()).bg(card_bg),
                ));
            }
        }
        if left_avail > 0 {
            frame.render_widget(
                Paragraph::new(Line::from(crate::width::truncate_spans(
                    left_spans, left_avail, None,
                )))
                .style(Style::default().bg(card_bg)),
                Rect::new(content_x, mid_y, left_avail as u16, 1),
            );
        }
        if waiting_w > 0 && review_x >= content_x + waiting_w {
            frame.render_widget(
                Paragraph::new(waiting_suffix)
                    .style(Style::default().fg(t.subtle_fg.into()).bg(card_bg)),
                Rect::new(review_x - waiting_w, mid_y, waiting_w, 1),
            );
        }
        if review_w > 0 {
            frame.render_widget(
                Paragraph::new(crate::width::truncate(review_label, review_w as usize))
                    .right_aligned()
                    .style(
                        Style::default()
                            .fg(t.accent.into())
                            .bg(card_bg)
                            .add_modifier(Modifier::BOLD),
                    ),
                Rect::new(review_x, mid_y, review_w, 1),
            );
        }
        // Entire collapsed banner is clickable to open the approval review.
        hits.push((area, ApprovalClick::Open));
        return ApprovalHitMap(hits);
    }

    // Expanded approval review — sibling geometry to `submission_queue.rs`.
    let total = app.approval_review.len();
    let multi = total > 1;
    let pages = total.saturating_sub(1) / page_size + 1;
    if app.approval_review.reviewed.is_none() {
        app.approval_review.reviewed = app.approval_review.entry(
            app.approval_review.page * page_size,
            &app.pending_permissions,
        );
    }

    let header_rows = if area.height >= 12 { HEADER_ROWS } else { 1 };
    let bottom_pad = u16::from(area.height >= 10);
    let inner = Rect::new(
        area.x + 1,
        area.y + header_rows,
        area.width.saturating_sub(2),
        area.height.saturating_sub(header_rows + bottom_pad),
    );
    if inner.width < 4 || area.width < 6 {
        return ApprovalHitMap::default();
    }

    let (accent, boundary_label) = reviewed_accent(app.approval_review.reviewed.as_ref(), &t);
    let content_width = inner.width.saturating_sub(2).max(1);
    let mut details = Rows::new(content_width);
    let mut is_group = false;
    let mut show_scope_row = false;
    if let Some(reviewed) = app.approval_review.reviewed.as_ref() {
        match reviewed {
            Reviewed::Request(request) => {
                request_details(
                    &mut details,
                    request,
                    app.approval_scope_index,
                    app.approval_review.audit,
                );
                show_scope_row = needs_scope_row(request);
            }
            Reviewed::Group(group, members) => {
                is_group = true;
                details.heading(
                    &group.payload.label,
                    &format!(
                        "{} requests · Current call",
                        group.payload.request_ids.len()
                    ),
                );
                if app.approval_review.members {
                    for member in members {
                        request_details(&mut details, member, 0, app.approval_review.audit);
                    }
                    if members.len() < group.payload.request_ids.len() {
                        details.detail(
                            "Members",
                            "Some requests have already changed. Refresh before deciding.",
                        );
                    }
                } else {
                    group_targets(&mut details, members);
                }
                if app.approval_review.audit {
                    details.detail(
                        "Group",
                        &format!("{} · rev {}", group.group_id, group.revision),
                    );
                }
            }
        }
        if app.approval_review.audit {
            let members = reviewed.ids();
            if let Some(result) = app.approval_decisions.result_for(&members) {
                match result {
                    Ok(outcomes) => {
                        for resolution in outcomes {
                            let (verdict, facts) =
                                crate::approval::outcome_text(&resolution.outcome);
                            let color = match verdict {
                                "Approved" => t.success,
                                "Denied" | "Rejected" => t.error,
                                _ => t.warn,
                            };
                            details.detail_with(
                                "Decision",
                                &format!("{verdict} · {} · {facts}", resolution.request_id),
                                Some((verdict, color)),
                            );
                        }
                    }
                    Err(error) => details.detail("Decision", error),
                }
            }
        }
    }

    let start = app.approval_review.page * page_size;
    let mut queue_entries = if multi {
        total.saturating_sub(start).min(page_size)
    } else {
        0
    };
    let feedback = app
        .approval_review
        .reviewed
        .as_ref()
        .and_then(|reviewed| app.approval_decisions.feedback_for(&reviewed.ids()));
    let waiting = app
        .approval_review
        .reviewed
        .as_ref()
        .is_some_and(|reviewed| app.approval_decisions.blocks(&reviewed.ids()));
    let show_actions = app
        .approval_review
        .reviewed
        .as_ref()
        .is_some_and(|reviewed| {
            reviewed.current(app) && !waiting && app.approval_review.actions_visible
        });
    let show_stale = app
        .approval_review
        .reviewed
        .as_ref()
        .is_some_and(|reviewed| !reviewed.current(app) && !waiting);

    // Budget vertical rows inside `inner` so buttons and details never clip on short terminals.
    let inner_h = inner.height as usize;
    let feedback_rows = usize::from(feedback.is_some());
    let scope_rows = usize::from(show_scope_row && show_actions);
    let desired_buttons = if show_actions {
        if area.height >= 12 { 3 } else { 1 }
    } else if show_stale {
        1
    } else {
        0
    };
    let mut button_rows = desired_buttons.min(inner_h);
    let mut button_gutter = usize::from(button_rows > 0 && inner_h > button_rows + 2);
    let fixed_bottom = scope_rows + feedback_rows + button_gutter + button_rows;
    if queue_entries > 0 {
        let max_queue = inner_h.saturating_sub(fixed_bottom + 2).min(page_size);
        queue_entries = queue_entries.min(max_queue);
    }
    let queue_gutter = usize::from(queue_entries > 0 && inner_h > queue_entries + fixed_bottom + 2);
    let mut card_height = inner_h.saturating_sub(queue_entries + queue_gutter + fixed_bottom);
    // If card is too tight while 3-row buttons are taking space, compress buttons to 1 row first.
    if card_height < details.lines.len().min(3) && button_rows == 3 && show_actions {
        button_rows = 1;
        button_gutter =
            usize::from(inner_h > queue_entries + queue_gutter + scope_rows + feedback_rows + 3);
        let revised_bottom = scope_rows + feedback_rows + button_gutter + button_rows;
        card_height = inner_h.saturating_sub(queue_entries + queue_gutter + revised_bottom);
    }
    let need_details = details.lines.len();
    let card_extra = card_height.saturating_sub(need_details);
    let card_top_pad = usize::from(card_extra >= 2);
    let card_bottom_pad = usize::from(card_extra >= 2);
    let detail_budget = card_height.saturating_sub(card_top_pad + card_bottom_pad);
    let details_overflow = need_details > detail_budget;
    app.approval_review.scroll = app
        .approval_review
        .scroll
        .min(need_details.saturating_sub(detail_budget));

    // --- 1. Header band (3 rows on `t.work_bg`, vertically centered, matching `submission_queue.rs`) ---
    let header_y = area.y + header_rows / 2;
    let pos = reviewed_position(app.approval_review.reviewed.as_ref(), app) + 1;
    let full_title = match (multi, boundary_label) {
        (true, Some(boundary)) => format!(" Approvals · {total} · {pos} / {total} · {boundary} "),
        (true, None) => format!(" Approvals · {total} · {pos} / {total} "),
        (false, Some(boundary)) => format!(" Approval · {boundary} "),
        (false, None) => " Approval ".to_string(),
    };
    let short_title = if multi {
        format!(" Approvals · {pos}/{total} ")
    } else {
        " Approval ".to_string()
    };

    // Build right-aligned quiet header controls (exact `submission_queue.rs` hover tint).
    let header_hover_bg = t.work_bg.lerp(t.work_hover_bg, 0.5);
    let mut right_items: Vec<(String, crate::theme::ThemeColor, Option<ApprovalClick>)> =
        Vec::new();
    if multi && pages > 1 {
        right_items.push((" ‹ ".into(), t.subtle_fg, Some(ApprovalClick::Page(false))));
        right_items.push((
            format!("{}/{}", app.approval_review.page + 1, pages),
            t.subtle_fg,
            None,
        ));
        right_items.push((" › ".into(), t.subtle_fg, Some(ApprovalClick::Page(true))));
    }
    if multi && area.width >= 68 && !app.approval_review.requests.is_empty() {
        right_items.push((
            " Allow all ".into(),
            t.accent,
            Some(ApprovalClick::ApproveAll),
        ));
    }
    if is_group && area.width >= 48 {
        right_items.push((
            if app.approval_review.members {
                " − Members ".into()
            } else {
                " Members ".into()
            },
            if app.approval_review.members {
                t.accent
            } else {
                t.subtle_fg
            },
            Some(ApprovalClick::Members),
        ));
    }
    if details_overflow || app.approval_review.scroll > 0 {
        right_items.push((
            " ↑ ".into(),
            t.subtle_fg,
            Some(ApprovalClick::Scroll(false)),
        ));
        right_items.push((" ↓ ".into(), t.subtle_fg, Some(ApprovalClick::Scroll(true))));
    }
    if area.width >= 46 {
        right_items.push((
            if app.approval_review.audit {
                " − Audit ".into()
            } else {
                " Audit ".into()
            },
            if app.approval_review.audit {
                t.accent
            } else {
                t.subtle_fg
            },
            Some(ApprovalClick::Audit),
        ));
    } else if area.width >= 30 {
        right_items.push((
            if app.approval_review.audit {
                " −# ".into()
            } else {
                " # ".into()
            },
            if app.approval_review.audit {
                t.accent
            } else {
                t.subtle_fg
            },
            Some(ApprovalClick::Audit),
        ));
    }
    right_items.push((" ↻ ".into(), t.subtle_fg, Some(ApprovalClick::Refresh)));
    right_items.push((" × ".into(), t.subtle_fg, Some(ApprovalClick::Close)));

    let title_text = if crate::width::width(&full_title) + 12 <= inner.width as usize {
        full_title
    } else {
        short_title
    };
    let title_w = (crate::width::width(&title_text) as u16).min(inner.width);
    let avail_right = inner.width.saturating_sub(title_w.saturating_add(1)) as usize;
    let mut kept_start = 0;
    let mut kept_w: usize = right_items
        .iter()
        .map(|(text, _, _)| crate::width::width(text))
        .sum();
    while kept_w > avail_right && kept_start + 2 < right_items.len() {
        kept_w -= crate::width::width(&right_items[kept_start].0);
        kept_start += 1;
    }
    // Render left header title.
    frame.render_widget(
        Paragraph::new(crate::width::truncate(&title_text, title_w as usize))
            .style(Style::default().fg(accent.into()).bg(t.work_bg.into())),
        Rect::new(inner.x, header_y, title_w, 1),
    );
    // Render quiet non-interactive `Esc stop` hint between title and controls when plenty of space.
    let controls_start_x = inner.right().saturating_sub(kept_w as u16);
    let hint_x = inner.x.saturating_add(title_w).saturating_add(1);
    let hint_avail = controls_start_x.saturating_sub(hint_x) as usize;
    if show_actions && hint_avail >= 12 {
        let hint_text = if hint_avail >= 18 {
            "Esc deny & stop ·"
        } else {
            "Esc stop ·"
        };
        let hw = crate::width::width(hint_text) as u16;
        let hx = controls_start_x.saturating_sub(hw);
        if hx >= hint_x {
            frame.render_widget(
                Paragraph::new(hint_text)
                    .style(Style::default().fg(t.subtle_fg.into()).bg(t.work_bg.into())),
                Rect::new(hx, header_y, hw, 1),
            );
        }
    }
    // Render clickable header controls right-aligned.
    let mut cx = controls_start_x;
    for (text, fg, click) in &right_items[kept_start..] {
        let w = (crate::width::width(text) as u16).min(inner.right().saturating_sub(cx));
        if w == 0 {
            break;
        }
        let rect = Rect::new(cx, header_y, w, 1);
        let is_hovered = click.is_some() && pointer_in(rect, pointer);
        let bg = if is_hovered {
            header_hover_bg
        } else {
            t.work_bg.into_inner()
        };
        frame.render_widget(
            Paragraph::new(crate::width::truncate(text, w as usize))
                .style(Style::default().fg((*fg).into()).bg(bg)),
            rect,
        );
        if let Some(action) = click.clone() {
            hits.push((rect, action));
        }
        cx = cx.saturating_add(w);
    }

    let mut cursor_y = inner.y;

    // --- 2. Multi-request queue rows (only when > 1 pending) ---
    if multi && queue_entries > 0 {
        let mut number = 0;
        for index in start..(start + queue_entries).min(total) {
            if cursor_y >= inner.bottom() {
                break;
            }
            let selected = is_reviewed_entry(app.approval_review.reviewed.as_ref(), app, index);
            let row_rect = Rect::new(inner.x, cursor_y, inner.width, 1);
            let row_bg = if pointer_in(row_rect, pointer) {
                t.work_hover_bg
            } else if selected {
                t.work_detail_bg
            } else {
                t.work_bg
            };
            frame.render_widget(
                Block::default().style(Style::default().bg(row_bg.into())),
                row_rect,
            );
            if selected {
                frame.render_widget(
                    Paragraph::new("▌").style(Style::default().fg(accent.into()).bg(row_bg.into())),
                    Rect::new(row_rect.x, row_rect.y, 1, 1),
                );
            }
            let (prefix, label) = if let Some(group) = app.approval_review.groups.get(index) {
                (
                    format!("G{}  ", group.payload.request_ids.len()),
                    group.payload.label.clone(),
                )
            } else {
                number += 1;
                let request =
                    &app.approval_review.requests[index - app.approval_review.groups.len()];
                (
                    format!("{number}  "),
                    approval_labels(&request.payload.tool, request.payload.call_intent.as_ref()).0,
                )
            };
            let text_w = row_rect.width.saturating_sub(3) as usize;
            let prefix_w = crate::width::width(&prefix);
            let body_w = text_w.saturating_sub(prefix_w);
            let text_fg = if selected { t.tinted_fg } else { t.subtle_fg };
            frame.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled(
                        prefix,
                        Style::default().fg(t.subtle_fg.into()).bg(row_bg.into()),
                    ),
                    Span::styled(
                        crate::width::truncate(&label, body_w),
                        Style::default().fg(text_fg.into()).bg(row_bg.into()),
                    ),
                ]))
                .style(Style::default().bg(row_bg.into())),
                Rect::new(row_rect.x + 2, row_rect.y, text_w as u16, 1),
            );
            hits.push((row_rect, ApprovalClick::Select(index)));
            cursor_y += 1;
        }
        cursor_y = cursor_y.saturating_add(queue_gutter as u16);
    }

    // --- 3. Detail Card (`t.work_detail_bg` slab + left `▌` accent bar, exact `submission_queue.rs` active card) ---
    if card_height > 0 && cursor_y < inner.bottom() {
        let clamped_card_h = (card_height as u16).min(inner.bottom().saturating_sub(cursor_y));
        let card_rect = Rect::new(inner.x, cursor_y, inner.width, clamped_card_h);
        let card_bg: ratatui::style::Color = t.work_detail_bg.into();
        frame.render_widget(
            Block::default().style(Style::default().bg(card_bg)),
            card_rect,
        );
        // Signature `▌` left accent bar across full card height (matching `submission_queue.rs:463`).
        let bar_lines: Vec<Line<'static>> = (0..clamped_card_h)
            .map(|_| {
                Line::from(Span::styled(
                    "▌",
                    Style::default().fg(accent.into()).bg(card_bg),
                ))
            })
            .collect();
        frame.render_widget(
            Paragraph::new(bar_lines),
            Rect::new(card_rect.x, card_rect.y, 1, clamped_card_h),
        );
        let text_x = card_rect.x.saturating_add(1);
        let text_w = card_rect.width.saturating_sub(2);
        let visible_lines: Vec<Line<'static>> = details
            .lines
            .into_iter()
            .skip(app.approval_review.scroll)
            .take(detail_budget.min(clamped_card_h as usize))
            .map(|line| {
                let spans: Vec<Span<'static>> = line
                    .spans
                    .into_iter()
                    .map(|span| {
                        let style = if span.style.bg.is_none() {
                            span.style.bg(card_bg)
                        } else {
                            span.style
                        };
                        Span::styled(span.content, style)
                    })
                    .collect();
                Line::from(spans)
            })
            .collect();
        if text_w > 0 && !visible_lines.is_empty() {
            let content_y = card_rect.y.saturating_add(card_top_pad as u16);
            let content_h =
                (visible_lines.len() as u16).min(card_rect.bottom().saturating_sub(content_y));
            if content_h > 0 {
                frame.render_widget(
                    Paragraph::new(visible_lines).style(Style::default().bg(card_bg)),
                    Rect::new(text_x, content_y, text_w, content_h),
                );
            }
        }
        cursor_y = card_rect.bottom();
    }

    // --- 4. Non-flow Scope tabs (only for non-flow_access requests with > 1 scope) ---
    if scope_rows > 0 && cursor_y < inner.bottom() {
        if let Some(Reviewed::Request(request)) = app.approval_review.reviewed.as_ref() {
            let options = scope_options(request);
            let mut sx = inner.x;
            let scope_label = " Scope  ";
            let sw =
                (crate::width::width(scope_label) as u16).min(inner.right().saturating_sub(sx));
            frame.render_widget(
                Paragraph::new(scope_label)
                    .style(Style::default().fg(t.subtle_fg.into()).bg(t.work_bg.into())),
                Rect::new(sx, cursor_y, sw, 1),
            );
            sx = sx.saturating_add(sw);
            for (index, label) in &options {
                let active = *index == app.approval_scope_index;
                let text = format!(" {label} ");
                let w = (crate::width::width(&text) as u16).min(inner.right().saturating_sub(sx));
                if w == 0 {
                    break;
                }
                let rect = Rect::new(sx, cursor_y, w, 1);
                let bg = if pointer_in(rect, pointer) {
                    t.work_hover_bg
                } else if active {
                    t.work_detail_bg
                } else {
                    t.work_bg
                };
                let fg = if active { t.accent } else { t.subtle_fg };
                frame.render_widget(
                    Paragraph::new(crate::width::truncate(&text, w as usize))
                        .style(Style::default().fg(fg.into()).bg(bg.into())),
                    rect,
                );
                hits.push((rect, ApprovalClick::Scope(*index)));
                sx = sx.saturating_add(w).saturating_add(1);
            }
            if sx + 2 <= inner.right() {
                frame.render_widget(
                    Paragraph::new(" s")
                        .style(Style::default().fg(t.subtle_fg.into()).bg(t.work_bg.into())),
                    Rect::new(sx, cursor_y, 2, 1),
                );
            }
        }
        cursor_y += 1;
    }

    // --- 5. Feedback row (if submitting or failed) ---
    if let Some((message, failed, _)) = feedback {
        if cursor_y < inner.bottom() {
            frame.render_widget(
                Paragraph::new(crate::width::truncate(
                    &format!(" {message}"),
                    inner.width as usize,
                ))
                .style(
                    Style::default()
                        .fg(if failed { t.error } else { t.subtle_fg }.into())
                        .bg(t.work_bg.into()),
                ),
                Rect::new(inner.x, cursor_y, inner.width, 1),
            );
            cursor_y += 1;
        }
    }

    // --- 6. Action Button Bar (3-row flat `t.work_detail_bg` blocks matching `submission_queue.rs`) ---
    cursor_y = cursor_y.saturating_add(button_gutter as u16);
    if let Some(reviewed) = app.approval_review.reviewed.as_ref() {
        if show_actions && button_rows > 0 && cursor_y < inner.bottom() {
            let btn_h = (button_rows as u16).min(inner.bottom().saturating_sub(cursor_y));
            let mut buttons: Vec<ActionButton> = Vec::new();
            let is_rememberable_flow = matches!(
                reviewed,
                Reviewed::Request(req) if is_rememberable_flow_access(req)
            );
            if is_rememberable_flow {
                if let Some(req_once) = decision(reviewed, PermissionAction::Approve, 0) {
                    buttons.push(ActionButton {
                        label: "Allow once",
                        compact: "Once",
                        key: "a",
                        style: Style::default().fg(t.tinted_fg.into()),
                        click: ApprovalClick::Decide(req_once),
                    });
                }
                if let Some(req_remember) = decision(reviewed, PermissionAction::Approve, 1) {
                    let remote_host = matches!(
                        reviewed,
                        Reviewed::Request(req) if is_remote_host_access(req)
                    );
                    let all_sessions = matches!(
                        reviewed,
                        Reviewed::Request(req) if is_all_sessions_access(req)
                    );
                    let (label, compact) = if remote_host {
                        ("Allow host", "Host")
                    } else if all_sessions {
                        ("Allow session", "Session")
                    } else {
                        ("Allow target", "Target")
                    };
                    buttons.push(ActionButton {
                        label,
                        compact,
                        key: "m",
                        style: Style::default()
                            .fg(t.accent.into())
                            .add_modifier(Modifier::BOLD),
                        click: ApprovalClick::Decide(req_remember),
                    });
                }
                if let Some(req_deny) = decision(reviewed, PermissionAction::Deny, 0) {
                    buttons.push(ActionButton {
                        label: "Deny",
                        compact: "Deny",
                        key: "d",
                        style: Style::default().fg(t.error.into()),
                        click: ApprovalClick::Decide(req_deny),
                    });
                }
                if let Some(req_defer) = decision(reviewed, PermissionAction::Defer, 0) {
                    buttons.push(ActionButton {
                        label: "Cancel",
                        compact: "Cancel",
                        key: "",
                        style: Style::default().fg(t.subtle_fg.into()),
                        click: ApprovalClick::Decide(req_defer),
                    });
                }
            } else {
                let (allow_label, allow_compact) =
                    approve_button_label(reviewed, app.approval_scope_index);
                if let Some(req_allow) = decision(
                    reviewed,
                    PermissionAction::Approve,
                    app.approval_scope_index,
                ) {
                    buttons.push(ActionButton {
                        label: allow_label,
                        compact: allow_compact,
                        key: "a",
                        style: Style::default()
                            .fg(t.accent.into())
                            .add_modifier(Modifier::BOLD),
                        click: ApprovalClick::Decide(req_allow),
                    });
                }
                if let Some(req_deny) =
                    decision(reviewed, PermissionAction::Deny, app.approval_scope_index)
                {
                    buttons.push(ActionButton {
                        label: "Deny",
                        compact: "Deny",
                        key: "d",
                        style: Style::default().fg(t.error.into()),
                        click: ApprovalClick::Decide(req_deny),
                    });
                }
                if let Some(req_defer) =
                    decision(reviewed, PermissionAction::Defer, app.approval_scope_index)
                {
                    buttons.push(ActionButton {
                        label: "Cancel",
                        compact: "Cancel",
                        key: "",
                        style: Style::default().fg(t.subtle_fg.into()),
                        click: ApprovalClick::Decide(req_defer),
                    });
                }
            }

            let count = buttons.len();
            if count > 0 && btn_h > 0 {
                let gutters = (count.saturating_sub(1)) as u16;
                let usable = inner.width.saturating_sub(gutters);
                let base_w = usable / count as u16;
                let rem = (usable % count as u16) as usize;
                let mut bx = inner.x;
                for (i, button) in buttons.into_iter().enumerate() {
                    let bw = base_w + u16::from(i < rem);
                    let rect = Rect::new(bx, cursor_y, bw, btn_h);
                    let hovered = pointer_in(rect, pointer);
                    render_button_block(frame, rect, &button, hovered, &t);
                    hits.push((rect, button.click));
                    bx = bx.saturating_add(bw).saturating_add(1);
                }
            }
        } else if show_stale && cursor_y < inner.bottom() {
            frame.render_widget(
                Paragraph::new(crate::width::truncate(
                    " Changed / handled elsewhere · press r or ↻ to refresh",
                    inner.width as usize,
                ))
                .style(Style::default().fg(t.warn.into()).bg(t.work_bg.into())),
                Rect::new(inner.x, cursor_y, inner.width, 1),
            );
        }
    }

    ApprovalHitMap(
        hits.into_iter()
            .filter(|(rect, _)| {
                rect.width > 0
                    && rect.height > 0
                    && rect.x >= area.x
                    && rect.y >= area.y
                    && rect.right() <= area.right()
                    && rect.bottom() <= area.bottom()
            })
            .collect(),
    )
}

fn approval_labels(
    tool: &str,
    call_intent: Option<&atman_runtime::message::ToolCallIntent>,
) -> (String, Option<String>) {
    match call_intent {
        Some(intent) => (intent.as_str().to_owned(), Some(tool.to_owned())),
        None => (
            fallback_approval_label(tool).to_owned(),
            Some(tool.to_owned()),
        ),
    }
}

fn fallback_approval_label(tool: &str) -> &'static str {
    if tool.starts_with("bash.") || tool.starts_with("terminal.") {
        "Run command"
    } else if tool.starts_with("fs.write") || tool.starts_with("fs.edit") {
        "Modify files"
    } else if tool.starts_with("fs.") || tool == "image.read" {
        "Read files"
    } else if tool.starts_with("web.") || tool.starts_with("http.") {
        "Access network"
    } else if tool.starts_with("flow.") {
        "Start flow"
    } else {
        "Allow tool call"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn approval_labels_put_intent_before_technical_tool_name() {
        let intent = atman_runtime::message::ToolCallIntent::new("检查活动进程").unwrap();
        let (title, technical) = approval_labels("bash.spawn", Some(&intent));
        assert_eq!(title, "检查活动进程");
        assert_eq!(technical.as_deref(), Some("bash.spawn"));
    }

    #[test]
    fn detail_rows_use_a_fixed_label_column_with_aligned_wrapped_values() {
        let mut rows = Rows::new(30);
        rows.detail(
            "Path",
            "/very/long/workspace/path/to/some/file.rs and more words",
        );
        rows.detail("Longer-than-column", "value");
        let text = rows
            .lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>();
        assert!(text[0].starts_with(" Path       /very"), "{text:?}");
        assert!(text[1].starts_with(&" ".repeat(12)) && !text[1].starts_with(&" ".repeat(13)));
        assert_eq!(text[text.len() - 2], " Longer-than-column");
        assert_eq!(text[text.len() - 1], format!("{}value", " ".repeat(12)));
    }

    #[test]
    fn empty_label_status_row_is_not_indented_and_group_labels_wrap() {
        let plain = |rows: &Rows| {
            rows.lines
                .iter()
                .map(|line| {
                    line.spans
                        .iter()
                        .map(|s| s.content.as_ref())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
        };
        let mut rows = Rows::new(40);
        rows.detail("", "Changed / handled elsewhere · ↻");
        assert_eq!(plain(&rows), [" Changed / handled elsewhere · ↻"]);

        let mut rows = Rows::new(30);
        rows.heading(
            "Run the full integration suite against staging",
            "2 requests · Current call",
        );
        let text = plain(&rows);
        assert!(text.len() >= 3, "{text:?}");
        assert!(text.iter().all(|row| crate::width::width(row) <= 30));
        // word_wrap may split inside a word; every character must still be there.
        let joined = text.concat().replace(' ', "");
        assert!(
            joined.contains("Runthefullintegrationsuiteagainststaging"),
            "{text:?}"
        );
    }

    #[test]
    fn approval_labels_keep_tool_as_legacy_fallback() {
        let (title, technical) = approval_labels("bash.spawn", None);
        assert_eq!(title, "Run command");
        assert_eq!(technical.as_deref(), Some("bash.spawn"));
    }

    #[test]
    fn single_flow_access_card_renders_clean_surface_without_duplication_or_debug_enums() {
        use atman_runtime::flow_store::access::{AccessTarget, FlowAction};
        use atman_runtime::flow_store::{FlowInstanceId, FlowRef};
        use atman_runtime::permission::FlowAccessIntent;
        use atman_runtime::permission_audit::{
            PermissionAuditTarget, PermissionPolicyReference, PermissionProvenanceSummary,
            PermissionRequestAudit,
        };
        use std::collections::BTreeSet;

        let mut app = AppState::new("Greeting".into(), None);
        let req_id = PermissionRequestId::now();
        let run_id = atman_rt::RunId::<atman_runtime::event::AtmanUuid>::now();
        let flow = FlowRef {
            session_id: uuid::Uuid::now_v7().into(),
            instance_id: FlowInstanceId::now(),
        };
        let intent =
            atman_runtime::message::ToolCallIntent::new("检查当前可见的 session 列表").unwrap();
        let req = PendingPermission {
            request_id: req_id.clone(),
            revision: 1,
            payload: PermissionRequestAudit {
                request_id: Some(req_id.clone()),
                revision: 1,
                session_id: flow.session_id.0.to_string(),
                requesting_run_id: run_id.clone(),
                parent_run_id: None,
                root_run_id: run_id,
                tool: "flow.sessions".into(),
                tool_use_id: "call_1".into(),
                call_intent: Some(intent),
                tier: atman_runtime::tool::Tier::Zero,
                execution_boundary: None,
                provenance: PermissionProvenanceSummary {
                    risks: BTreeSet::from(["CrossProject".into()]),
                    flow_access: Some(FlowAccessIntent {
                        source: flow,
                        target: AccessTarget::AllSessions,
                        actions: BTreeSet::from([FlowAction::Discover]),
                        source_project_root: None,
                        target_session_title: None,
                        target_project_root: None,
                        cross_project: true,
                    }),
                    ..Default::default()
                },
                target: PermissionAuditTarget::User,
                group_ids: Vec::new(),
                policy: PermissionPolicyReference {
                    snapshot_id: "snap".into(),
                    rule_id: "cross_project".into(),
                },
                escalation_path: Vec::new(),
                decision_id: None,
                user_approval: None,
                actor: None,
                scope: None,
                reason: None,
                at: chrono::Utc::now(),
            },
            preview: None,
            one_time_only: false,
            session_flow_grant: true,
        };
        app.pending_permissions.insert(req_id, req);
        app.approval_review.open = true;

        for mode in crate::theme::Theme::test_modes() {
            mode.with(|| {
                let t = crate::theme::theme();
                let h = height(&app, 86);
                let mut terminal =
                    ratatui::Terminal::new(ratatui::backend::TestBackend::new(86, h)).unwrap();
                let mut hits = ApprovalHitMap::default();
                terminal
                    .draw(|frame| {
                        hits = render(frame, frame.area(), &mut app);
                    })
                    .unwrap();
                let buf = terminal.backend().buffer();
                let rendered_lines: Vec<String> = (0..h)
                    .map(|y| {
                        let mut line = String::new();
                        let mut x = 0u16;
                        while x < 86 {
                            let sym = buf[(x, y)].symbol();
                            line.push_str(sym);
                            x += (crate::width::width(sym) as u16).max(1);
                        }
                        line
                    })
                    .collect();
                let joined = rendered_lines.join("\n");
                // Matches `submission_queue.rs` grammar: outer slab + 3-row header use `work_bg`,
                // inner detail card & 3-row buttons use `work_detail_bg` with `▌` left bar,
                // bottom padding row uses `work_bg` (no outer stripe, no neon pills).
                assert_eq!(buf[(0, 0)].bg, t.work_bg.into_inner());
                assert_eq!(buf[(0, 0)].symbol(), " ");
                assert_eq!(buf[(1, 3)].symbol(), "▌");
                assert_eq!(buf[(2, 3)].bg, t.work_detail_bg.into_inner());
                assert_eq!(buf[(0, h - 1)].bg, t.work_bg.into_inner());
                // Title appears only once (no redundant single-item queue row).
                assert_eq!(
                    joined.matches("检查当前可见的 session 列表").count(),
                    1,
                    "{joined}"
                );
                // Human-readable words, quiet trailing keys (no `[a]` brackets, no raw enums).
                assert!(joined.contains("Approval · Cross Project"), "{joined}");
                assert!(joined.contains("discover"), "{joined}");
                assert!(!joined.contains("Discover"), "{joined}");
                assert!(!joined.contains("CrossProject"), "{joined}");
                assert!(!joined.contains("+ #"), "{joined}");
                assert!(!joined.contains("[a]"), "{joined}");
                assert!(joined.contains("Allow once  a"), "{joined}");
                assert!(joined.contains("Allow session  m"), "{joined}");
                assert!(joined.contains("Deny  d"), "{joined}");
                // All hit rects stay within area and include both CurrentCall and SessionFlowAccess
                // 3-row button hits plus Audit.
                assert!(
                    hits.0
                        .iter()
                        .all(|(r, _)| r.right() <= 86 && r.bottom() <= h)
                );
                assert!(hits.0.iter().any(|(r, a)| {
                    r.height == 3
                        && matches!(
                            a,
                            ApprovalClick::Decide(req)
                                if req.action == PermissionAction::Approve
                                    && req.grant_scope == Some(GrantScope::CurrentCall)
                        )
                }));
                assert!(hits.0.iter().any(|(r, a)| {
                    r.height == 3
                        && matches!(
                            a,
                            ApprovalClick::Decide(req)
                                if req.action == PermissionAction::Approve
                                    && req.grant_scope == Some(GrantScope::SessionFlowAccess)
                        )
                }));
                assert!(
                    hits.0
                        .iter()
                        .any(|(_, a)| matches!(a, ApprovalClick::Audit))
                );
            });
        }

        // On a short 22-row terminal, a taller approval clamps cleanly instead of vanishing.
        let mut ui = crate::UiState::new(app);
        let editor = crate::input::InputEditor::default();
        let mut short = ratatui::Terminal::new(ratatui::backend::TestBackend::new(86, 22)).unwrap();
        short
            .draw(|f| crate::render::render_frame(f, &mut ui, &editor))
            .unwrap();
        assert!(
            !ui.app.approval_hitmap.0.is_empty(),
            "approval card must remain visible on short terminals"
        );

        // Collapsed banner uses generous 5-row padded card with full-area click target + hover.
        ui.app.approval_review.open = false;
        let collapsed_h = height(&ui.app, 86);
        assert_eq!(collapsed_h, 5);
        let mut collapsed =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(86, collapsed_h)).unwrap();
        let mut collapsed_hits = ApprovalHitMap::default();
        ui.app.approval_review.pointer = Some((4, 2));
        collapsed
            .draw(|f| {
                collapsed_hits = render(f, f.area(), &mut ui.app);
            })
            .unwrap();
        assert_eq!(collapsed_hits.at(2, 0), Some(ApprovalClick::Open));
        assert_eq!(collapsed_hits.at(12, 2), Some(ApprovalClick::Open));
        assert_eq!(collapsed_hits.at(80, 4), Some(ApprovalClick::Open));
        let t = crate::theme::theme();
        let cbuf = collapsed.backend().buffer();
        assert_eq!(cbuf[(0, 0)].bg, t.work_bg.into_inner());
        assert_eq!(cbuf[(1, 2)].symbol(), "▌");
        assert_eq!(cbuf[(4, 2)].bg, t.work_hover_bg.into_inner());
        assert_eq!(cbuf[(0, 4)].bg, t.work_bg.into_inner());
    }

    #[test]
    fn cross_host_approval_card_renders_cross_host_title_and_allow_host_button() {
        use atman_runtime::flow_store::access::{AccessTarget, FlowAction};
        use atman_runtime::flow_store::{FlowInstanceId, FlowRef};
        use atman_runtime::permission::FlowAccessIntent;
        use atman_runtime::permission_audit::{
            PermissionAuditTarget, PermissionPolicyReference, PermissionProvenanceSummary,
            PermissionRequestAudit,
        };
        use std::collections::BTreeSet;

        let mut app = AppState::new("Main".into(), None);
        let req_id = PermissionRequestId::now();
        let run_id = atman_rt::RunId::<atman_runtime::event::AtmanUuid>::now();
        let flow = FlowRef {
            session_id: uuid::Uuid::now_v7().into(),
            instance_id: FlowInstanceId::now(),
        };
        let intent =
            atman_runtime::message::ToolCallIntent::new("列出远端主机 comp 的 session").unwrap();
        let req = PendingPermission {
            request_id: req_id.clone(),
            revision: 1,
            payload: PermissionRequestAudit {
                request_id: Some(req_id.clone()),
                revision: 1,
                session_id: flow.session_id.0.to_string(),
                requesting_run_id: run_id.clone(),
                parent_run_id: None,
                root_run_id: run_id,
                tool: "flow.sessions".into(),
                tool_use_id: "call_remote_1".into(),
                call_intent: Some(intent),
                tier: atman_runtime::tool::Tier::Zero,
                execution_boundary: None,
                provenance: PermissionProvenanceSummary {
                    risks: BTreeSet::from(["CrossHost".into()]),
                    flow_access: Some(FlowAccessIntent {
                        source: flow,
                        target: AccessTarget::RemoteHost("comp".into()),
                        actions: BTreeSet::from([FlowAction::Discover]),
                        source_project_root: None,
                        target_session_title: Some("Remote host comp".into()),
                        target_project_root: None,
                        cross_project: true,
                    }),
                    ..Default::default()
                },
                target: PermissionAuditTarget::User,
                group_ids: Vec::new(),
                policy: PermissionPolicyReference {
                    snapshot_id: "snap".into(),
                    rule_id: "cross_host".into(),
                },
                escalation_path: Vec::new(),
                decision_id: None,
                user_approval: None,
                actor: None,
                scope: None,
                reason: None,
                at: chrono::Utc::now(),
            },
            preview: None,
            one_time_only: false,
            session_flow_grant: true,
        };
        app.pending_permissions.insert(req_id, req);
        app.approval_review.open = true;

        let h = height(&app, 88);
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(88, h)).unwrap();
        let mut hits = ApprovalHitMap::default();
        term.draw(|frame| {
            hits = render(frame, frame.area(), &mut app);
        })
        .unwrap();
        let buf = term.backend().buffer();
        let joined: String = (0..h)
            .map(|y| {
                let mut row = String::new();
                let mut x = 0u16;
                while x < 88 {
                    let sym = buf[(x, y)].symbol();
                    row.push_str(sym);
                    x += (crate::width::width(sym) as u16).max(1);
                }
                row
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(joined.contains("Approval · Cross Host"), "{joined}");
        assert!(joined.contains("Remote host comp"), "{joined}");
        assert!(joined.contains("Allow host  m"), "{joined}");
        assert!(hits.0.iter().any(|(_, a)| matches!(
            a,
            ApprovalClick::Decide(req)
                if req.grant_scope == Some(GrantScope::SessionFlowAccess)
        )));
    }
}
