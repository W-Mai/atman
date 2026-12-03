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
    pub(super) fn marker(&self) -> Option<SessionMarker> {
        if self.flows.values().any(|flow| flow.waiting) {
            return Some(SessionMarker::Waiting);
        }
        if self.flows.values().any(|flow| flow.running) {
            return Some(SessionMarker::Running);
        }
        self.unread.map(SessionMarker::Finished)
    }

    pub(super) fn clear_unread(&mut self) {
        self.unread = None;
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
}
