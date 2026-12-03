//! Objective facts share the instance journal and never change execution state.

#[cfg(test)]
mod tests;

use std::{collections::HashMap, io};

use atman_rt::{FlowInstance, InstanceState};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    FlowFact, FlowStore,
    inbox::{AcceptedEnvelope, DeliveryMode, DeliveryRequest, InboxPayload, SenderIdentity},
    invalid,
};
use crate::{
    event::AtmanUuid,
    flow_store::position::FlowPosition,
    memory::goal::{GoalEdit, GoalRecord},
};

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct GoalVersion {
    pub id: String,
    pub revision: u64,
}

impl From<&GoalRecord> for GoalVersion {
    fn from(goal: &GoalRecord) -> Self {
        Self {
            id: goal.id.clone(),
            revision: goal.revision,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct GoalRequest {
    pub id: Uuid,
    /// Authenticated by the host before calling the storage owner.
    pub sender: SenderIdentity,
    /// None explicitly expects no current objective.
    pub expected: Option<GoalVersion>,
    /// The client's observed conversation head when explicitly starting a resumed turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_head: Option<super::branches::HistoryHead>,
    pub edit: GoalEdit,
    /// An explicit user resume also submits one next-turn input in the same commit.
    pub start_turn: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct GoalUpdate {
    pub request: GoalRequest,
    pub new_goal_id: Uuid,
    pub at: chrono::DateTime<chrono::Utc>,
    pub input: Option<AcceptedEnvelope>,
}

impl GoalUpdate {
    fn resume_input(
        &self,
        state: &FlowInstance<AtmanUuid>,
        goal: Option<&GoalRecord>,
    ) -> io::Result<Option<AcceptedEnvelope>> {
        if !self.request.start_turn {
            return Ok(None);
        }
        if !matches!(self.request.sender, SenderIdentity::User(_))
            || self.request.edit
                != (GoalEdit::Resume {
                    actor: crate::memory::goal::GoalActor::User,
                })
        {
            return Err(invalid(
                "starting a goal turn requires an explicit user resume",
            ));
        }
        let goal = goal.ok_or_else(|| invalid("goal resume requires an objective"))?;
        Ok(Some(AcceptedEnvelope {
            id: self.new_goal_id,
            accepted_at: self.at,
            authored: None,
            provider_bound: false,
            request: DeliveryRequest {
                expected_head: self.request.expected_head.clone(),
                request_id: self.request.id,
                sender: self.request.sender.clone(),
                recipient: state.address().clone(),
                delivery: DeliveryMode::NextTurn,
                cause: None,
                correlation: None,
                scope: None,
                payload: InboxPayload::GoalResume {
                    goal: GoalVersion::from(goal),
                    objective: goal.objective.clone(),
                },
            },
        }))
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct CommittedGoalUpdate {
    pub update: GoalUpdate,
    pub goal: Option<GoalRecord>,
    pub receipt: FlowPosition,
}

#[derive(Default)]
pub(super) struct Goals {
    current: Option<GoalRecord>,
    records: Vec<CommittedGoalUpdate>,
    indices: HashMap<(SenderIdentity, Uuid), usize>,
}

impl Goals {
    pub(super) fn current(&self) -> Option<&GoalRecord> {
        self.current.as_ref()
    }
    fn previous(&self, request: &GoalRequest) -> io::Result<Option<&CommittedGoalUpdate>> {
        let record = self
            .indices
            .get(&(request.sender.clone(), request.id))
            .map(|index| &self.records[*index]);
        match record {
            Some(record) if &record.update.request != request => Err(invalid(
                "goal request identity conflicts with recorded data",
            )),
            record => Ok(record),
        }
    }

    pub fn prepare(
        &self,
        state: &FlowInstance<AtmanUuid>,
        update: &GoalUpdate,
    ) -> io::Result<Option<GoalRecord>> {
        let record = self.prepare_record(state, update)?;
        if update.input != update.resume_input(state, record.as_ref())? {
            return Err(invalid("goal update has no matching resume input"));
        }
        Ok(record)
    }

    fn prepare_record(
        &self,
        state: &FlowInstance<AtmanUuid>,
        update: &GoalUpdate,
    ) -> io::Result<Option<GoalRecord>> {
        let request = &update.request;
        if !matches!(state.state(), InstanceState::Open(_))
            || request.id.is_nil()
            || update.new_goal_id.is_nil()
            || self.previous(request)?.is_some()
            || request.expected != self.current.as_ref().map(GoalVersion::from)
        {
            return Err(invalid("stale or invalid goal update"));
        }
        if request.start_turn
            && !self
                .current
                .as_ref()
                .is_some_and(|goal| goal.status == crate::memory::goal::GoalStatus::Paused)
        {
            return Err(invalid(
                "an explicit goal resume requires a paused objective",
            ));
        }
        let mut record = self.current.clone();
        request.edit.apply(
            &mut record,
            &state.address().instance_id.to_string(),
            None,
            update.new_goal_id,
            update.at,
        )?;
        crate::memory::goal::advance_revision(&self.current, &mut record, update.at)?;
        Ok(record)
    }

    pub fn apply(
        &mut self,
        update: GoalUpdate,
        goal: Option<GoalRecord>,
        receipt: FlowPosition,
    ) -> CommittedGoalUpdate {
        self.indices.insert(
            (update.request.sender.clone(), update.request.id),
            self.records.len(),
        );
        self.current = goal.clone();
        let record = CommittedGoalUpdate {
            update,
            goal,
            receipt,
        };
        self.records.push(record.clone());
        record
    }
}

impl FlowStore {
    /// Reconcile only the authenticated operator's original goal request namespace.
    pub fn edit_operator_goal(
        &mut self,
        operator: super::local_operator::LocalOperator,
        mut request: GoalRequest,
        authorize_new: impl FnOnce(&GoalRequest) -> io::Result<()>,
    ) -> io::Result<CommittedGoalUpdate> {
        request.sender = operator.resolve(Some(&request.sender), |sender| {
            self.goals
                .indices
                .contains_key(&(sender.clone(), request.id))
        })?;
        self.edit_goal(request, authorize_new)
    }

    /// Observe an original goal receipt without changing its authenticated sender.
    pub fn operator_goal_update(
        &self,
        operator: super::local_operator::LocalOperator,
        id: Uuid,
    ) -> io::Result<Option<CommittedGoalUpdate>> {
        let sender = operator.resolve(None, |sender| {
            self.goals.indices.contains_key(&(sender.clone(), id))
        })?;
        Ok(self
            .goals
            .indices
            .get(&(sender, id))
            .map(|index| self.goals.records[*index].clone()))
    }

    pub fn goal(&self) -> Option<&GoalRecord> {
        self.goals.current.as_ref()
    }

    pub fn goal_updates(&self) -> &[CommittedGoalUpdate] {
        &self.goals.records
    }

    /// Authenticate the sender before calling; matching retries precede new-change authorization.
    pub fn edit_goal(
        &mut self,
        request: GoalRequest,
        authorize_new: impl FnOnce(&GoalRequest) -> io::Result<()>,
    ) -> io::Result<CommittedGoalUpdate> {
        if let Some(record) = self.goals.previous(&request)? {
            return Ok(record.clone());
        }
        authorize_new(&request)?;
        let mut update = GoalUpdate {
            request,
            new_goal_id: Uuid::now_v7(),
            at: chrono::Utc::now(),
            input: None,
        };
        let goal = self.goals.prepare_record(&self.state, &update)?;
        update.input = update.resume_input(&self.state, goal.as_ref())?;
        let prepared = update
            .input
            .as_ref()
            .map(|input| self.inbox.validate(input))
            .transpose()?;
        let receipt = self
            .journal
            .commit(&[FlowFact::GoalUpdated(Box::new(update.clone()))])?;
        self.inbox.goal_changed(goal.as_ref(), &receipt);
        self.task_scopes.goal_changed(goal.as_ref(), &receipt);
        if let Some(prepared) = prepared {
            self.inbox.apply(prepared, receipt.clone());
        }
        let record = self.goals.apply(update, goal, receipt.clone());
        self.cursor = receipt;
        Ok(record)
    }
}
