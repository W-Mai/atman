//! Locate one invocation during the original scan. Replay only its branch-visible batches.

use super::*;
use crate::{
    event::{Event, FlowRunId},
    flow_store::trace::{ExecutionEvent, ExecutionScope},
    projection::{
        flow::{FlowRecord, FlowTranscriptEntry},
        flow_workflow::{FlowWorkflows, execution_run, permission_request},
        workflow::WorkflowProjection,
    },
};
use atman_rt::TurnLease;
use std::collections::HashSet;

const MAX_BATCHES: usize = 8192;
const MAX_REPLAY_BYTES: usize = 32 * 1024 * 1024;

pub(super) struct WorkflowCapture {
    lease: TurnLease<AtmanUuid>,
    runs: HashSet<FlowRunId>,
    through: u64,
    batches: Vec<u64>,
}

impl WorkflowCapture {
    pub(super) fn new(lease: TurnLease<AtmanUuid>, through: u64) -> Self {
        Self {
            runs: HashSet::from([lease.run.clone()]),
            lease,
            through,
            batches: Vec::new(),
        }
    }

    fn includes(&self, event: &ExecutionEvent) -> bool {
        match &event.scope {
            ExecutionScope::Invocation(lease) => lease == &self.lease,
            ExecutionScope::Instance(flow) if flow == &self.lease.flow => match &event.event {
                Event::FileEditApplied { flow_run_id, .. } => flow_run_id
                    .as_ref()
                    .is_some_and(|run| self.runs.contains(run)),
                Event::PermissionGroupCreated { .. }
                | Event::PermissionGroupUpdated { .. }
                | Event::PermissionGroupResolved { .. } => true, // The native graph resolves membership by request identity.
                event => permission_request(event).is_some_and(|request| {
                    self.runs.contains(&request.root_run_id)
                        || self.runs.contains(&request.requesting_run_id)
                }),
            },
            _ => false,
        }
    }

    pub(super) fn observe(&mut self, commit: u64, facts: &[FlowFact]) {
        if commit > self.through || self.batches.len() > MAX_BATCHES {
            return;
        }
        for fact in facts {
            match fact {
                FlowFact::MessagePublished(value) if value.lease == self.lease => {
                    self.runs.insert(value.run.clone());
                }
                FlowFact::ExecutionEvents(events) => self.runs.extend(
                    events
                        .iter()
                        .filter(|event| event.scope.lease() == Some(&self.lease))
                        .filter_map(|event| execution_run(&event.event))
                        .cloned(),
                ),
                _ => {}
            }
        }
        if facts.iter().any(|fact| match fact {
            FlowFact::InputCommitted(value) => value.lease == self.lease,
            FlowFact::MessagePublished(value) => value.lease == self.lease,
            FlowFact::TurnCompleted(value) => value.lease == self.lease,
            FlowFact::ExecutionEvents(events) => events.iter().any(|event| self.includes(event)),
            _ => false,
        }) {
            self.batches.push(commit);
        }
    }
}

impl PreparedConversationSource {
    pub(crate) fn read_workflow(
        &mut self,
        item: ConversationItemId,
    ) -> io::Result<Result<WorkflowProjection, ConversationCapacity>> {
        let capture = self.workflow.take().ok_or_else(missing_record)?;
        if let Err(capacity) = self.check_work_owner(item, &capture.lease)? {
            return Ok(Err(capacity));
        }
        let capacity = |required_at_least, allowed| ConversationCapacity {
            kind: ConversationCapacityKind::SelectionWork,
            required_at_least,
            allowed,
            restart_required: false,
        };
        if capture.batches.len() > MAX_BATCHES {
            return Ok(Err(capacity(capture.batches.len(), MAX_BATCHES)));
        }
        let mut workflows = FlowWorkflows::default();
        let mut bytes = 0usize;
        for &commit in &capture.batches {
            cancelled(&self.control)?;
            if !self.visible(commit) {
                continue;
            }
            let receipt = self.reader.receipt_at(commit)?;
            bytes = bytes.saturating_add(self.reader.encoded_batch_bytes(&receipt)?);
            if bytes > MAX_REPLAY_BYTES {
                return Ok(Err(capacity(bytes, MAX_REPLAY_BYTES)));
            }
            let facts = match self.read_visible_batch(commit)? {
                Ok(facts) => facts,
                Err(capacity) => return Ok(Err(capacity)),
            };
            for (fact, value) in facts.into_iter().enumerate() {
                let mut observe = |item, record| {
                    workflows.observe(&FlowTranscriptEntry {
                        id: FlowRecordId { commit, fact, item },
                        record,
                    })
                };
                match value {
                    FlowFact::InputCommitted(value) if value.lease == capture.lease => {
                        observe(0, FlowRecord::Input(Box::new((*value).into())))
                    }
                    FlowFact::MessagePublished(value) if value.lease == capture.lease => {
                        observe(0, FlowRecord::Publication(value))
                    }
                    FlowFact::TurnCompleted(value) if value.lease == capture.lease => {
                        observe(0, FlowRecord::Completion(value))
                    }
                    FlowFact::ExecutionEvents(events) => {
                        for (item, event) in events.into_iter().enumerate() {
                            if capture.includes(&event) {
                                observe(item, FlowRecord::Execution(Box::new(event)));
                            }
                        }
                    }
                    _ => {}
                }
            }
            workflows.finish_batch();
        }
        Ok(Ok(workflows.into_workflow(&capture.lease).unwrap_or_else(
            || WorkflowProjection::new(capture.lease.turn),
        )))
    }
}
