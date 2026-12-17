use atman_proto::flows::FlowCursor;

use super::*;

#[derive(Default)]
struct Flow {
    running: bool,
    waiting: bool,
    completion: Option<FlowCursor>,
}

#[derive(Default)]
pub(super) struct Status {
    flows: HashMap<Uuid, Flow>,
    unread: Option<TurnOutcome>,
}

impl Status {
    pub(super) fn marker(&self, current: bool) -> Option<SessionMarker> {
        if self.flows.values().any(|flow| flow.waiting) {
            return Some(SessionMarker::Waiting);
        }
        if self.flows.values().any(|flow| flow.running) {
            return Some(SessionMarker::Running);
        }
        (!current)
            .then_some(self.unread)
            .flatten()
            .map(SessionMarker::Finished)
    }

    pub(super) fn has_live_marker(&self) -> bool {
        self.flows
            .values()
            .any(|flow| flow.waiting || flow.running)
            || self.unread.is_some()
    }

    pub(super) fn clear_unread(&mut self) {
        self.unread = None;
    }

    /// Lightweight activity hint for a remote session that is NOT currently open as a TUI tab
    /// (e.g. triggered by a cross-Host `flow.interject` / `flow.open` or `remote_final_answer`
    /// watcher reply). Uses `Uuid::nil()` as a synthetic flow slot so any real open-view
    /// `observe_remote_status` updates supersede it cleanly.
    pub(super) fn note_hint(&mut self, running: bool, completed: bool) {
        let slot = self.flows.entry(Uuid::nil()).or_default();
        if running {
            slot.running = true;
            self.unread = None;
        } else {
            slot.running = false;
            if completed {
                self.unread = Some(TurnOutcome::Completed);
            }
        }
    }
}

impl ProjectSidebar {
    pub(crate) fn observe_remote_status(
        &mut self,
        address: &ViewAddress,
        view: &crate::instance_view::RemoteConversation,
        approval_waiting: bool,
    ) {
        let ViewAddress::Remote { host, flow } = address else {
            return;
        };
        let id = flow.instance_id.0.0;
        if view.page.flow.instance_id != id || view.page.flow.session_id.0 != flow.session_id.0 {
            return;
        }
        let status = self
            .remote_status
            .entry((host.clone(), flow.session_id.0))
            .or_default();
        // Real observation supersedes any synthetic cross-host activity hint.
        status.flows.remove(&Uuid::nil());
        let observed = status.flows.get(&id);
        let connected = view.disconnected.is_none();
        let running = connected && view.turn_active;
        let waiting = connected && (view.waiting_for_reply || approval_waiting);
        if running && observed.is_none_or(|observed| !observed.running) {
            status.unread = None;
        }
        let next_completion = view.completion.as_ref().filter(|(receipt, _)| {
            observed
                .and_then(|flow| flow.completion.as_ref())
                .is_none_or(|known| receipt.sequence > known.sequence)
        });
        if let Some((_, outcome)) = next_completion
            && observed.is_some()
        {
            status.unread = Some(*outcome);
        }
        let flow = status.flows.entry(id).or_default();
        flow.running = running;
        flow.waiting = waiting;
        if let Some((receipt, _)) = next_completion {
            flow.completion = Some(receipt.clone());
        }
    }

    /// Record cross-host activity (sent prompt or received reply) for a remote Host session and
    /// refresh that Host's sidebar directory so newly created or updated sessions appear.
    pub(crate) fn note_remote_session_activity(
        &mut self,
        host_alias: &str,
        session_id: Option<Uuid>,
        running: bool,
        completed: bool,
        refresh_directory: bool,
        tx: Option<&ControlSender>,
    ) {
        let remote_host = self
            .hosts
            .get(host_alias)
            .and_then(|state| state.as_ref())
            .and_then(|res| res.as_ref().ok())
            .map(|projects| projects.host.clone());
        if let (Some(host), Some(sid)) = (remote_host.clone(), session_id) {
            self.remote_status
                .entry((host, sid))
                .or_default()
                .note_hint(running, completed);
        }
        if refresh_directory
            && self.hosts.contains_key(host_alias)
            && let Some(tx) = tx
        {
            let _ = tx.send(TuiControl::RetryHostDirectory(host_alias.to_owned()));
        } else if let Some(host) = remote_host {
            // Re-read any already-expanded remote projects on this host so session order/titles
            // reflect the newly sent or completed work without clearing the host's project groups.
            let expanded_roots: Vec<Option<String>> = self
                .expanded_remote
                .iter()
                .filter(|(expanded_host, _)| expanded_host == &host)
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
}
