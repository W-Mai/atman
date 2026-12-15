use std::collections::HashSet;

use crossterm::event::MouseEvent;
use ratatui::Frame;
use ratatui::layout::Rect;

use crate::keys::KeyAction;
use crate::wm::PanelBtn;

use super::window::{ContentKey, WindowContent, WindowId};

#[derive(Debug, Clone)]
pub enum WmEvent {
    Key(KeyAction),
    Mouse(MouseEvent),
    Paste(String),
    Scroll(u16, bool), // (delta, is_page)
    GoalSaved {
        request_id: u64,
        result: Result<(), String>,
    },
}

#[derive(Debug)]
pub enum WmEventResult {
    Consumed(Vec<WmCommand>),
    Ignored,
}

#[derive(Debug, Clone)]
pub enum WmCommand {
    FocusWindow(WindowId),
    CloseWindow(WindowId),
    ToggleMaximize(WindowId),
    TermResize {
        handle: String,
        rows: u16,
        cols: u16,
    },
    OpenTaskPanel {
        handle: String,
        maximized: bool,
    },
    OpenOutputSnapshot {
        id: String,
        item: Box<crate::app::OutputItem>,
    },
    OpenContentPanel {
        label: String,
        key: ContentKey,
        title: String,
        window_content: WindowContent,
    },
    PushToast(String),
    CancelTimer(uuid::Uuid),
    CancelWatcher(uuid::Uuid),
    /// Read timers and watchers again, for the Timers window's Retry control.
    RetryActivity,
    ReviewPermission(atman_runtime::permission::PermissionRequestId),
    SwitchSession {
        sid: String,
        project_root: std::path::PathBuf,
    },
    MutateProject(crate::ProjectMutation),
    RefreshProjects,
    EditRemoteProject(Box<crate::project_hub::RemoteProjectChange>),
    RefreshRemoteProjects(String),
    LoadRemoteSessions {
        host: crate::control::RemoteHost,
        project_root: Option<String>,
    },
    CreateRemoteSession {
        host: crate::control::RemoteHost,
        project_root: Option<String>,
    },
    SortProjects(crate::project_hub::ProjectSortRequest),
    OpenSession {
        session: uuid::Uuid,
        placement: crate::control::FlowPlacement,
    },
    OpenRemoteSession {
        host: crate::control::RemoteHost,
        session: uuid::Uuid,
        placement: crate::control::FlowPlacement,
    },
    OpenLegacySession {
        session: uuid::Uuid,
        placement: crate::control::FlowPlacement,
    },
    OpenFlow {
        flow: crate::control::ViewAddress,
        placement: crate::control::FlowPlacement,
    },
    BrowseIndexedHistory(atman_runtime::history_index::IndexedSource),
    GoalControl {
        request_id: Option<u64>,
        target: Option<String>,
        goal_id: Option<String>,
        revision: Option<u64>,
        action: atman_runtime::goal::GoalAction,
    },
    EditRemoteGoal {
        request_id: u64,
        edit: Box<atman_proto::overview::FlowGoalEdit>,
    },
}

#[derive(Debug, Clone)]
pub enum CloseOutcome {
    Close,
    Block(String),
}

#[derive(Debug, Clone, Copy)]
pub struct SizeHint {
    pub min: (u16, u16),
    pub max: Option<(u16, u16)>,
    pub preferred: (u16, u16),
}

impl Default for SizeHint {
    fn default() -> Self {
        Self {
            min: (20, 6),
            max: None,
            preferred: (88, 29),
        }
    }
}

#[derive(Debug, Clone)]
pub struct HitRegion {
    pub target: HitTarget,
    pub rect: Rect,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpPanelAction {
    Add,
    Edit,
    Test,
    Toggle,
    Remove,
    CancelRemove,
    NextTab,
    Reload,
    Previous,
    Next,
    Settings,
}

#[derive(Debug, Clone)]
pub enum HitTarget {
    Button(PanelBtn),
    Titlebar,
    ResizeHandle,
    Content,
    HistoryRow(String),
    WorkflowNode(usize, String),
    McpRow(String),
    McpAction(McpPanelAction),
    DocumentNode(usize, String),
}

/// Immutable render data passed to `WindowComponent::render_content`.
pub struct RenderCtx<'a> {
    pub window_id: crate::wm::WindowId,
    pub snapshots: &'a [atman_runtime::TaskSnapshot],
    pub items: crate::flow_view::OutputItems<'a>,
    pub item_revisions: &'a [crate::app::OutputRevision],
    pub handle_index: &'a std::collections::HashMap<String, usize>,
    pub detached_task_details:
        &'a std::collections::HashMap<String, crate::app::DetachedTaskDetail>,
    pub task_handle_index: &'a std::collections::HashMap<String, usize>,
    pub workflow_run_to_panel: &'a std::collections::HashMap<String, usize>,
    pub task_snapshots_revision: u64,
    pub interaction_revision: u64,
    pub animation_frame: u32,
    pub expanded_tools: &'a HashSet<String>,
    pub activity_nodes: &'a [crate::task_panel::ActivityNode],
    pub mcp_servers: &'a [atman_runtime::mcp::McpServerStatus],
    pub expanded_mcp_servers: &'a std::collections::HashSet<String>,
    pub mcp_selected: usize,
    pub hovered_mcp_row: &'a Option<String>,
    pub mcp_browser: &'a crate::mcp_manager::McpBrowserState<'a>,
    pub hovered_history_row: &'a Option<String>,
}

impl<'a> RenderCtx<'a> {
    pub(crate) fn capture_task_detail(
        &self,
        handle: &str,
    ) -> Option<crate::flow_view::OutputCapture> {
        let (index, _, _) = self.task_detail(handle)?;
        if index == usize::MAX {
            return Some(self.detached_task_details.get(handle)?.item.clone().into());
        }
        let captured = self.items.capture(index)?;
        if captured.item()?.handle() == Some(handle) {
            return Some(captured);
        }
        let crate::app::OutputItem::ToolDispatch { calls } = captured.item()? else {
            return None;
        };
        let id = calls
            .iter()
            .find(|call| {
                call.detail
                    .as_deref()
                    .and_then(crate::app::OutputItem::handle)
                    == Some(handle)
            })?
            .id
            .clone();
        Some(captured.detail(id))
    }

    pub fn task_detail(
        &self,
        handle: &str,
    ) -> Option<(
        usize,
        &'a crate::app::OutputItem,
        crate::app::OutputRevision,
    )> {
        let (index, item) = crate::app::resolve_task_detail(
            handle,
            self.items,
            self.handle_index,
            self.detached_task_details,
        )?;
        let revision = if index == usize::MAX {
            let revision = self.detached_task_details.get(handle)?.revision;
            crate::app::OutputRevision {
                id: revision,
                semantic: revision,
                layout: revision,
                source_generation: revision,
                ..Default::default()
            }
        } else {
            self.item_revisions.get(index).copied().unwrap_or_default()
        };
        Some((index, item, revision))
    }
}

/// Mutable event context — allows components to send commands and mutate
/// their own scroll/state.
pub struct EventCtx<'a> {
    pub scroll: &'a mut u32,
    pub h_scroll: &'a mut u16,
}

/// Content contract for floating windows.
///
/// The WM shell owns border, title, buttons, drag, resize, and shadow.
/// Content rendering and event handling are delegated to this trait.
pub trait WindowComponent: Send {
    /// Observed conversation identity for actions originating from selected window text.
    fn source_selection(
        &self,
    ) -> Option<atman_runtime::flow_store::source_capture::SourceSelection> {
        None
    }
    /// Whether visible content geometry needs the fast animation cadence.
    fn has_geometry_animation(&self) -> bool {
        false
    }

    /// Bind future actions to the attached source after original operations settle.
    fn bind_controls(&mut self, _controls: Option<crate::ControlSender>) {}

    /// Whether replacing the source would discard an outstanding operation receipt.
    fn retains_control_operation(&self) -> bool {
        false
    }

    fn has_active_animation(&self) -> bool {
        false
    }

    fn apply_project_sort(
        &mut self,
        _request: &crate::project_hub::ProjectSortRequest,
        _sort: crate::project_hub::ProjectSort,
    ) {
    }

    fn show_project_sessions(&mut self, _fingerprint: &str) {}

    fn show_remote_projects(&mut self, _host: &str, _project_fingerprint: Option<&str>) {}

    fn sync_remote_projects(&mut self, _snapshot: &crate::project_hub::RemoteHubSnapshot) {}

    fn begin_project_request(&mut self) -> Option<uuid::Uuid> {
        None
    }

    fn project_result(
        &mut self,
        _request: uuid::Uuid,
        _result: &Result<crate::project_hub::ProjectDirectory, String>,
    ) -> bool {
        false
    }

    fn set_flow_snapshot(
        &mut self,
        _snapshot: std::sync::Arc<atman_runtime::flow_runtime::FlowViewSnapshot>,
    ) {
    }

    fn set_remote_goal(&mut self, _goal: std::sync::Arc<crate::RemoteGoal>) {}

    fn set_timers(&mut self, _view: std::sync::Arc<crate::timers::TimersView>) {}

    fn select_timer(&mut self, _id: uuid::Uuid) {}

    fn timer_cancel_result(&mut self, _id: uuid::Uuid, _result: Result<(), String>) {}

    /// Whether visible text depends on the wall clock and needs a one-second tick.
    fn needs_clock(&self) -> bool {
        false
    }

    fn project_browse_details(
        &mut self,
        _source: uuid::Uuid,
        _session: uuid::Uuid,
        _details: &crate::project_hub::SessionBrowseDetails,
    ) {
    }

    fn project_indexed(
        &mut self,
        _source: uuid::Uuid,
        _result: Option<&crate::project_hub::IndexedSessionsResult>,
    ) {
    }
    /// Render content into the given area (inside the shell border).
    /// Return hit regions for mouse dispatch.
    fn render_content(&mut self, area: Rect, frame: &mut Frame, ctx: &RenderCtx) -> Vec<HitRegion>;

    /// Handle a key or mouse event. Return Consumed/Ignored.
    fn handle_event(&mut self, event: &WmEvent, ctx: &mut EventCtx) -> WmEventResult;

    /// Whether the focused content placed a visible terminal cursor this frame.
    fn cursor_visible(&self) -> bool {
        false
    }

    /// Preferred size for floating placement.
    #[allow(dead_code)]
    fn preferred_size(&self, viewport: Rect) -> SizeHint;

    /// Called when this window gains focus.
    #[allow(dead_code)]
    fn on_focus(&mut self) {}

    /// Called when this window loses focus.
    #[allow(dead_code)]
    fn on_blur(&mut self) {}

    /// Called when the window is about to close.
    /// Return `Block` to prevent closing (e.g., unsaved changes).
    #[allow(dead_code)]
    fn on_close(&mut self) -> CloseOutcome {
        CloseOutcome::Close
    }

    /// Called when the window's content area changes size.
    #[allow(dead_code)]
    fn on_resize(&mut self, _area: Rect, _ctx: &mut EventCtx) {}

    fn selection_projection(&self) -> Option<crate::selection::VisibleSelectionProjection> {
        None
    }

    /// Optional suffix appended to the title (e.g., Mermaid's "Tab: split").
    fn title_suffix(&self) -> Option<String> {
        None
    }

    /// Sync scroll/state from the Window shell into this content before
    /// rendering. Default no-op.
    fn sync_state(&mut self, _scroll: u32, _h_scroll: u16, _split: bool) {}

    /// Extract current scroll/state from this content after rendering.
    /// Returns `(scroll, h_scroll, split)`. Used to sync clamped values
    /// (e.g. scroll→max_scroll) back to the Window shell.
    fn extract_state(&self) -> (u32, u16, bool) {
        (0, 0, false)
    }
}
