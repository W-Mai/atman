//! Current-user approval review; every decision captures the displayed authority.

use crate::app::{AppState, PendingPermission, PendingPermissionGroup};
use atman_runtime::permission::{
    GrantScope, PermissionAction, PermissionRequestId, PermissionSelector,
};
use ratatui::{
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
};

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
}

pub(crate) fn height(app: &AppState, width: u16) -> u16 {
    if app.approval_review.open {
        let inner_width = width.saturating_sub(2).max(1);
        let mut details = Rows::new(inner_width);
        let selected = app.approval_review.reviewed.as_ref();
        let has_scope_row = match selected {
            Some(Reviewed::Request(request)) => {
                request_details(
                    &mut details,
                    request,
                    app.approval_scope_index,
                    app.approval_review.audit,
                );
                true
            }
            Some(Reviewed::Group(group, members)) => {
                details.heading(
                    &group.payload.label,
                    &format!("{} requests · Current call", group.payload.request_ids.len()),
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
                        &format!("{} requests · Current call", group.payload.request_ids.len()),
                    );
                    false
                } else if let Some(request) = app.pending_permissions.values().next() {
                    request_details(
                        &mut details,
                        request,
                        app.approval_scope_index,
                        app.approval_review.audit,
                    );
                    true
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
        let queue_rows = if entries > 1 {
            entries.min(5) + 1
        } else {
            0
        };
        let feedback = selected.is_some_and(|reviewed| {
            app.approval_decisions
                .feedback_for(&reviewed.ids())
                .is_some()
        });
        // Header(1) + top pad(1 if single) + queue + details + mid spacer(1) + scope(0/1)
        // + actions(1) + feedback(0/1) + bottom pad(1) + air gap above composer(1).
        let top_pad = usize::from(queue_rows == 0);
        let total = 1
            + top_pad
            + queue_rows
            + details.lines.len()
            + 1
            + usize::from(has_scope_row)
            + 1
            + usize::from(feedback)
            + 2;
        total.clamp(10, 22) as u16
    } else if !app.pending_permissions.is_empty() || app.approval_decisions.is_waiting() {
        1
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

fn request_details(
    rows: &mut Rows,
    request: &PendingPermission,
    scope_index: u8,
    audit: bool,
) {
    let payload = &request.payload;
    let provenance = &payload.provenance;
    let (title, _) = approval_labels(&payload.tool, payload.call_intent.as_ref());
    rows.heading(&title, &payload.tool);
    if let Some(flow_access) = &provenance.flow_access {
        let target_label = match &flow_access.target {
            atman_runtime::flow_store::access::AccessTarget::AllSessions => {
                "All sessions on host".to_string()
            }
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
        if scope_index == 1 && request.session_flow_grant {
            let (_, remembered) = flow_access.remembered_grant();
            let remembered_text = remembered
                .iter()
                .map(flow_action_label)
                .collect::<Vec<_>>()
                .join(", ");
            if !remembered_text.is_empty() {
                rows.detail("Remembers", &format!("{remembered_text}  (revoke in :links)"));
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
                && matches!(risk.as_str(), "CrossProject" | "CrossSession"))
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
                    rows.detail("Target ID", &format!("{}/{}", flow.session_id.0, flow.instance_id));
                }
                atman_runtime::flow_store::access::AccessTarget::AllSessions => {}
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

fn scope_options(request: &PendingPermission) -> Vec<(u8, &'static str)> {
    let candidates: &[(u8, &str)] = if request.payload.provenance.flow_access.is_some() {
        if is_all_sessions_access(request) {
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

fn approve_button_label(reviewed: &Reviewed, scope_index: u8, narrow: bool) -> &'static str {
    if narrow {
        return "[a] Allow";
    }
    match reviewed {
        Reviewed::Group(..) => "[a] Allow group",
        Reviewed::Request(request) => match crate::approval::grant_scope(request, scope_index) {
            Some(GrantScope::SessionFlowAccess) if is_all_sessions_access(request) => {
                "[a] Allow session"
            }
            Some(GrantScope::SessionFlowAccess) => "[a] Allow target",
            Some(GrantScope::ChildRunSameTool { .. }) => "[a] Allow tool",
            Some(GrantScope::ChildRunSamePathRule { .. }) => "[a] Allow path",
            _ => "[a] Allow once",
        },
    }
}

fn reviewed_accent(
    reviewed: Option<&Reviewed>,
    t: &crate::theme::Theme,
) -> (
    crate::theme::ThemeColor,
    Option<(&'static str, crate::theme::ThemeColor, crate::theme::ThemeColor)>,
) {
    if let Some(Reviewed::Request(request)) = reviewed {
        if let Some(fa) = &request.payload.provenance.flow_access {
            return if fa.cross_project {
                (t.warn, Some(("Cross Project", t.warn, t.note_warn_bg)))
            } else {
                (t.accent, Some(("Same Project", t.accent, t.note_info_bg)))
            };
        }
        let elevated = request.payload.provenance.risks.iter().any(|risk| {
            matches!(
                risk.as_str(),
                "CrossProject" | "DestructiveWrite" | "WorkspaceExternal" | "PrivilegeEscalation"
            )
        });
        if elevated {
            return (t.warn, None);
        }
    }
    (t.accent, None)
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

/// Fill a line's spans with `row_bg` (preserving explicit pill backgrounds) and pad right to `width`.
fn finalize_card_line(
    mut spans: Vec<Span<'static>>,
    width: u16,
    stripe: crate::theme::ThemeColor,
    row_bg: ratatui::style::Color,
) -> Line<'static> {
    let mut full = Vec::with_capacity(spans.len() + 2);
    full.push(Span::styled(
        "▎",
        Style::default().fg(stripe.into()).bg(row_bg),
    ));
    for span in spans.drain(..) {
        let style = if span.style.bg.is_none() {
            span.style.bg(row_bg)
        } else {
            span.style
        };
        full.push(Span::styled(span.content, style));
    }
    let mut truncated = crate::width::truncate_spans(full, width as usize, None);
    let used = crate::width::spans_width(truncated.iter());
    if used < width as usize {
        truncated.push(Span::styled(
            " ".repeat(width as usize - used),
            Style::default().bg(row_bg),
        ));
    }
    Line::from(truncated)
}

fn push_styled_button(
    spans: &mut Vec<Span<'static>>,
    hits: &mut Vec<(usize, u16, u16, ApprovalClick)>,
    row_index: usize,
    x_offset: u16,
    max_width: u16,
    label: &str,
    style: Style,
    action: ApprovalClick,
) {
    let x = x_offset.saturating_add(crate::width::spans_width(spans.iter()) as u16);
    let end = x
        .saturating_add(crate::width::width(label) as u16)
        .min(max_width);
    if x < end {
        hits.push((row_index, x, end, action));
    }
    spans.push(Span::styled(label.to_owned(), style));
}

pub fn render(frame: &mut ratatui::Frame, area: Rect, app: &mut AppState) -> ApprovalHitMap {
    if area.width == 0 || area.height == 0 {
        app.approval_review.actions_visible = false;
        return ApprovalHitMap::default();
    }
    app.approval_review.actions_visible = area.width >= 32 && area.height >= 10;
    app.approval_review.page_size = if app.approval_review.open {
        (area.height as usize).saturating_sub(11).clamp(1, 5)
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
    let header_bg: ratatui::style::Color = t.work_detail_bg.into();
    let card_bg: ratatui::style::Color = t.work_bg.into();
    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut hits: Vec<(usize, u16, u16, ApprovalClick)> = Vec::new();

    if !app.approval_review.open {
        let count = app.pending_permissions.len();
        let mut left = vec![Span::styled(
            format!(
                " ⚑ {count} pending {}",
                if count == 1 { "approval" } else { "approvals" }
            ),
            Style::default()
                .fg(t.warn.into())
                .add_modifier(Modifier::BOLD),
        )];
        let review_label = if area.width >= 36 {
            " Review ↗ "
        } else {
            " ↗ "
        };
        let waiting_suffix = if app.approval_decisions.is_waiting() {
            " … "
        } else {
            ""
        };
        let right_w = crate::width::width(review_label) + crate::width::width(waiting_suffix) + 1;
        let inner_w = area.width.saturating_sub(1) as usize;
        let left_w = crate::width::spans_width(left.iter());
        if let Some(first) = app.pending_permissions.values().next() {
            let avail = inner_w.saturating_sub(left_w + right_w + 3);
            if avail >= 8 {
                let (title, _) = approval_labels(&first.payload.tool, first.payload.call_intent.as_ref());
                left.push(Span::styled(
                    format!("  ·  {}", crate::width::truncate(&title, avail)),
                    Style::default().fg(t.work_meta_fg.into()),
                ));
            }
        }
        let used = crate::width::spans_width(left.iter());
        let gap = inner_w.saturating_sub(used + right_w);
        if gap > 0 {
            left.push(Span::raw(" ".repeat(gap)));
        }
        if !waiting_suffix.is_empty() {
            left.push(Span::styled(
                waiting_suffix,
                Style::default().fg(t.work_meta_fg.into()),
            ));
        }
        push_styled_button(
            &mut left,
            &mut hits,
            0,
            1,
            area.width,
            review_label,
            Style::default()
                .fg(t.accent.into())
                .bg(t.note_info_bg.into())
                .add_modifier(Modifier::BOLD),
            ApprovalClick::Open,
        );
        lines.push(finalize_card_line(left, area.width, t.warn, header_bg));
    } else {
        let total = app.approval_review.len();
        let multi = total > 1;
        let pages = total.saturating_sub(1) / page_size + 1;
        if app.approval_review.reviewed.is_none() {
            app.approval_review.reviewed = app.approval_review.entry(
                app.approval_review.page * page_size,
                &app.pending_permissions,
            );
        }

        let inner_width = area.width.saturating_sub(2).max(1);
        let (stripe, badge) = reviewed_accent(app.approval_review.reviewed.as_ref(), &t);

        // Pre-build details so we know exact overflow before assembling the header bar.
        let mut details = Rows::new(inner_width);
        let mut is_group = false;
        let mut is_request = false;
        if let Some(reviewed) = app.approval_review.reviewed.as_ref() {
            match reviewed {
                Reviewed::Request(request) => {
                    is_request = true;
                    request_details(
                        &mut details,
                        request,
                        app.approval_scope_index,
                        app.approval_review.audit,
                    );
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
        let queue_entries = if multi {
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
            .is_some_and(|reviewed| reviewed.current(app) && !waiting && app.approval_review.actions_visible);
        let show_stale = app
            .approval_review
            .reviewed
            .as_ref()
            .is_some_and(|reviewed| !reviewed.current(app) && !waiting);

        // Compute vertical layout inside `area.height`.
        let air_gap = usize::from(area.height >= 10);
        let card_height = (area.height as usize).saturating_sub(air_gap).max(1);
        let scope_rows = usize::from(is_request);
        let action_rows = usize::from(show_actions || show_stale);
        let feedback_rows = usize::from(feedback.is_some());
        let queue_sep = usize::from(queue_entries > 0);
        let mandatory = 1 + queue_entries + queue_sep + scope_rows + action_rows + feedback_rows;
        let free_after_mandatory = card_height.saturating_sub(mandatory);
        // Optional breathing rows (top pad, mid spacer, bottom pad) shrink gracefully on short screens.
        let need_details = details.lines.len();
        let extra = free_after_mandatory.saturating_sub(need_details);
        let top_pad = usize::from(!multi && extra >= 1);
        let mid_pad = usize::from(extra >= 1 + top_pad);
        let bottom_pad = usize::from(extra >= 1 + top_pad + mid_pad);
        let detail_budget = free_after_mandatory.saturating_sub(top_pad + mid_pad + bottom_pad);
        let details_overflow = details.lines.len() > detail_budget;
        app.approval_review.scroll = app
            .approval_review
            .scroll
            .min(details.lines.len().saturating_sub(detail_budget));

        // --- Row 0: Header band ---
        let mut header_left = Vec::new();
        let header_title = if multi {
            format!(" ⚑ Approvals ({total})")
        } else {
            " ⚑ Approval".to_string()
        };
        header_left.push(Span::styled(
            header_title,
            Style::default()
                .fg(stripe.into())
                .add_modifier(Modifier::BOLD),
        ));
        if let Some((badge_text, fg, bg)) = badge {
            if area.width >= 42 {
                header_left.push(Span::raw("  "));
                header_left.push(Span::styled(
                    format!(" {badge_text} "),
                    Style::default()
                        .fg(fg.into())
                        .bg(bg.into())
                        .add_modifier(Modifier::BOLD),
                ));
            }
        }

        // Right-aligned header controls.
        let mut right_items: Vec<(String, Style, Option<ApprovalClick>)> = Vec::new();
        let subtle_btn = Style::default().fg(t.work_title_fg.into());
        let meta_style = Style::default().fg(t.work_meta_fg.into());
        if multi && pages > 1 {
            right_items.push((" ‹ ".into(), subtle_btn, Some(ApprovalClick::Page(false))));
            right_items.push((
                format!("{}/{}", app.approval_review.page + 1, pages),
                meta_style,
                None,
            ));
            right_items.push((" › ".into(), subtle_btn, Some(ApprovalClick::Page(true))));
        }
        if multi && area.width >= 68 && !app.approval_review.requests.is_empty() {
            right_items.push((
                " Allow all ".into(),
                Style::default()
                    .fg(t.accent.into())
                    .bg(t.note_info_bg.into())
                    .add_modifier(Modifier::BOLD),
                Some(ApprovalClick::ApproveAll),
            ));
        }
        if is_group && area.width >= 48 {
            right_items.push((
                if app.approval_review.members {
                    " − Members ".into()
                } else {
                    " + Members ".into()
                },
                subtle_btn,
                Some(ApprovalClick::Members),
            ));
        }
        if details_overflow || app.approval_review.scroll > 0 {
            right_items.push((" ↑ ".into(), subtle_btn, Some(ApprovalClick::Scroll(false))));
            right_items.push((" ↓ ".into(), subtle_btn, Some(ApprovalClick::Scroll(true))));
        }
        if area.width >= 46 {
            right_items.push((
                if app.approval_review.audit {
                    " − Audit ".into()
                } else {
                    " + Audit ".into()
                },
                if app.approval_review.audit {
                    Style::default().fg(t.accent.into())
                } else {
                    subtle_btn
                },
                Some(ApprovalClick::Audit),
            ));
        } else if area.width >= 30 {
            right_items.push((
                if app.approval_review.audit {
                    " −# ".into()
                } else {
                    " +# ".into()
                },
                subtle_btn,
                Some(ApprovalClick::Audit),
            ));
        }
        right_items.push((" ↻ ".into(), subtle_btn, Some(ApprovalClick::Refresh)));
        right_items.push((" × ".into(), subtle_btn, Some(ApprovalClick::Close)));

        let inner_total_w = area.width.saturating_sub(1) as usize;
        let left_w = crate::width::spans_width(header_left.iter());
        let right_w: usize = right_items
            .iter()
            .map(|(text, _, _)| crate::width::width(text))
            .sum();
        let avail_right = inner_total_w.saturating_sub(left_w + 1);
        // Drop lowest-priority leading right items if narrow.
        let mut kept_start = 0;
        let mut kept_w = right_w;
        while kept_w > avail_right && kept_start + 2 < right_items.len() {
            kept_w -= crate::width::width(&right_items[kept_start].0);
            kept_start += 1;
        }
        let gap = inner_total_w.saturating_sub(left_w + kept_w);
        if gap > 0 {
            header_left.push(Span::raw(" ".repeat(gap)));
        }
        for (text, style, click) in &right_items[kept_start..] {
            if let Some(action) = click.clone() {
                push_styled_button(
                    &mut header_left,
                    &mut hits,
                    lines.len(),
                    1,
                    area.width,
                    text,
                    *style,
                    action,
                );
            } else {
                header_left.push(Span::styled(text.clone(), *style));
            }
        }
        lines.push(finalize_card_line(header_left, area.width, stripe, header_bg));

        // --- Optional top padding (single request) ---
        if top_pad > 0 {
            lines.push(finalize_card_line(Vec::new(), area.width, stripe, card_bg));
        }

        // --- Multi-request queue list ---
        if multi {
            let mut number = 0;
            for index in start..(start + queue_entries).min(total) {
                let selected = is_reviewed_entry(app.approval_review.reviewed.as_ref(), app, index);
                let marker = if selected { "▸" } else { " " };
                let label = if let Some(group) = app.approval_review.groups.get(index) {
                    format!(
                        " {marker} Ⓖ {}  {}",
                        group.payload.request_ids.len(),
                        group.payload.label
                    )
                } else {
                    number += 1;
                    let request =
                        &app.approval_review.requests[index - app.approval_review.groups.len()];
                    format!(
                        " {marker} {number}  {}",
                        approval_labels(
                            &request.payload.tool,
                            request.payload.call_intent.as_ref()
                        )
                        .0
                    )
                };
                let row_bg = if selected { header_bg } else { card_bg };
                let style = if selected {
                    Style::default()
                        .fg(t.work_action_fg.into())
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(t.work_meta_fg.into())
                };
                let mut row_spans = Vec::new();
                push_styled_button(
                    &mut row_spans,
                    &mut hits,
                    lines.len(),
                    1,
                    area.width,
                    &crate::width::truncate(&label, inner_width as usize),
                    style,
                    ApprovalClick::Select(index),
                );
                lines.push(finalize_card_line(row_spans, area.width, stripe, row_bg));
            }
            let sep = "─".repeat(inner_width.saturating_sub(2) as usize);
            lines.push(finalize_card_line(
                vec![Span::styled(
                    format!(" {sep}"),
                    Style::default().fg(t.work_boundary_fg.into()),
                )],
                area.width,
                stripe,
                card_bg,
            ));
        }

        // --- Detail lines ---
        for detail_line in details
            .lines
            .into_iter()
            .skip(app.approval_review.scroll)
            .take(detail_budget)
        {
            lines.push(finalize_card_line(
                detail_line.spans,
                area.width,
                stripe,
                card_bg,
            ));
        }

        // --- Inline Scope selector row (aligned directly under metadata rows) ---
        if let Some(Reviewed::Request(request)) = app.approval_review.reviewed.as_ref() {
            let options = scope_options(request);
            let mut scope_spans = vec![Span::styled(
                format!(" {} ", crate::width::pad_right("Scope", LABEL_COLUMN)),
                Style::default().fg(t.work_meta_fg.into()),
            )];
            for (pos, (index, label)) in options.iter().enumerate() {
                if pos > 0 {
                    scope_spans.push(Span::raw("  "));
                }
                let active = *index == app.approval_scope_index;
                let pill = if active {
                    format!(" ● {label} ")
                } else {
                    format!(" ○ {label} ")
                };
                let style = if active {
                    Style::default()
                        .fg(t.accent.into())
                        .bg(t.note_info_bg.into())
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default()
                        .fg(t.work_meta_fg.into())
                        .bg(header_bg)
                };
                push_styled_button(
                    &mut scope_spans,
                    &mut hits,
                    lines.len(),
                    1,
                    area.width,
                    &pill,
                    style,
                    ApprovalClick::Scope(*index),
                );
            }
            if options.len() > 1 && area.width >= 56 {
                scope_spans.push(Span::styled(
                    "  [s]",
                    Style::default().fg(t.work_meta_fg.into()),
                ));
            }
            lines.push(finalize_card_line(scope_spans, area.width, stripe, card_bg));
        }

        // --- Mid breathing spacer separating Request/Scope from Decision actions ---
        if mid_pad > 0 {
            lines.push(finalize_card_line(Vec::new(), area.width, stripe, card_bg));
        }

        // --- Feedback row (if submitting / settled error) ---
        if let Some((message, failed, _)) = feedback {
            lines.push(finalize_card_line(
                vec![Span::styled(
                    format!(" {message}"),
                    Style::default().fg(if failed { t.error } else { t.work_meta_fg }.into()),
                )],
                area.width,
                stripe,
                card_bg,
            ));
        }

        // --- Semantic Action bar ---
        if let Some(reviewed) = app.approval_review.reviewed.as_ref() {
            if show_actions {
                let narrow = area.width < 52;
                let allow_label = format!(
                    " {} ",
                    approve_button_label(reviewed, app.approval_scope_index, narrow)
                );
                let deny_label = " [d] Deny ";
                let cancel_label = " Cancel ";
                let mut action_spans = vec![Span::raw(" ")];
                let mut first_btn = true;
                for (label, style, action) in [
                    (
                        allow_label.as_str(),
                        Style::default()
                            .fg(t.accent.into())
                            .bg(t.note_info_bg.into())
                            .add_modifier(Modifier::BOLD),
                        PermissionAction::Approve,
                    ),
                    (
                        deny_label,
                        Style::default()
                            .fg(t.error.into())
                            .bg(t.note_error_bg.into())
                            .add_modifier(Modifier::BOLD),
                        PermissionAction::Deny,
                    ),
                    (
                        cancel_label,
                        Style::default()
                            .fg(t.work_title_fg.into())
                            .bg(header_bg),
                        PermissionAction::Defer,
                    ),
                ] {
                    if let Some(request) = decision(reviewed, action, app.approval_scope_index) {
                        if !first_btn {
                            action_spans.push(Span::raw("  "));
                        }
                        first_btn = false;
                        push_styled_button(
                            &mut action_spans,
                            &mut hits,
                            lines.len(),
                            1,
                            area.width,
                            label,
                            style,
                            ApprovalClick::Decide(request),
                        );
                    }
                }
                let esc_hint = if area.width >= 68 {
                    "Esc: deny & stop"
                } else if area.width >= 56 {
                    "Esc stop"
                } else {
                    ""
                };
                if !esc_hint.is_empty() {
                    let used = crate::width::spans_width(action_spans.iter());
                    let hint_w = crate::width::width(esc_hint);
                    let avail = inner_total_w.saturating_sub(used + 1);
                    if avail >= hint_w + 2 {
                        action_spans.push(Span::raw(" ".repeat(avail - hint_w)));
                        action_spans.push(Span::styled(
                            esc_hint,
                            Style::default().fg(t.work_meta_fg.into()),
                        ));
                    }
                }
                lines.push(finalize_card_line(action_spans, area.width, stripe, card_bg));
            } else if show_stale {
                lines.push(finalize_card_line(
                    vec![Span::styled(
                        " Changed / handled elsewhere · press r or ↻ to refresh",
                        Style::default().fg(t.warn.into()),
                    )],
                    area.width,
                    stripe,
                    card_bg,
                ));
            }
        }

        // --- Bottom card padding + fill to `card_height` ---
        if bottom_pad > 0 && lines.len() < card_height {
            lines.push(finalize_card_line(Vec::new(), area.width, stripe, card_bg));
        }
        while lines.len() < card_height {
            lines.push(finalize_card_line(Vec::new(), area.width, stripe, card_bg));
        }
    }

    let final_hits = hits
        .into_iter()
        .filter(|(row, x, end, _)| *row < area.height as usize && x < end && *end <= area.width)
        .map(|(row, x, end, action)| {
            (
                Rect::new(area.x + x, area.y + row as u16, end - x, 1),
                action,
            )
        })
        .collect();
    let hitmap = ApprovalHitMap(final_hits);
    if let Some((x, y)) = app.approval_review.pointer {
        if let Some((rect, _)) = hitmap
            .0
            .iter()
            .find(|(rect, _)| rect.contains((x, y).into()))
        {
            if let Some(line) = lines.get_mut((rect.y - area.y) as usize) {
                let mut column = area.x;
                for span in &mut line.spans {
                    let end = column.saturating_add(crate::width::width(&span.content) as u16);
                    if end > rect.x && column < rect.right() {
                        span.style = span.style.bg(t.work_hover_bg.into());
                    }
                    column = end;
                }
            }
        }
    }
    frame.render_widget(Paragraph::new(lines), area);
    hitmap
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
                // Header uses work_detail_bg, body uses work_bg, bottom air-gap row stays transparent.
                assert_eq!(buf[(1, 0)].bg, t.work_detail_bg.into_inner());
                assert_eq!(buf[(0, 0)].symbol(), "▎");
                assert_eq!(buf[(1, 1)].bg, t.work_bg.into_inner());
                assert_eq!(buf[(0, h - 1)].bg, ratatui::style::Color::Reset);
                // Title appears only once (no redundant single-item queue row).
                assert_eq!(joined.matches("检查当前可见的 session 列表").count(), 1, "{joined}");
                // Human-readable words, never raw Rust Debug enum variants or cryptic "+ #".
                assert!(joined.contains("Cross Project"), "{joined}");
                assert!(joined.contains("discover"), "{joined}");
                assert!(!joined.contains("Discover"), "{joined}");
                assert!(!joined.contains("CrossProject"), "{joined}");
                assert!(!joined.contains("+ #"), "{joined}");
                assert!(joined.contains("This session"), "{joined}");
                assert!(joined.contains("[a] Allow once"), "{joined}");
                assert!(joined.contains("[d] Deny"), "{joined}");
                // All hit rects stay within area and include Decide + Scope + Audit + Close.
                assert!(hits.0.iter().all(|(r, _)| r.right() <= 86 && r.bottom() <= h));
                assert!(hits.0.iter().any(|(_, a)| matches!(a, ApprovalClick::Decide(_))));
                assert!(hits.0.iter().any(|(_, a)| matches!(a, ApprovalClick::Scope(1))));
                assert!(hits.0.iter().any(|(_, a)| matches!(a, ApprovalClick::Audit)));
            });
        }

        // On a short 22-row terminal, a taller approval clamps cleanly instead of vanishing.
        let mut ui = crate::UiState::new(app);
        let editor = crate::input::InputEditor::default();
        let mut short =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(86, 22)).unwrap();
        short
            .draw(|f| crate::render::render_frame(f, &mut ui, &editor))
            .unwrap();
        assert!(
            !ui.app.approval_hitmap.0.is_empty(),
            "approval card must remain visible on short terminals"
        );
    }
}
