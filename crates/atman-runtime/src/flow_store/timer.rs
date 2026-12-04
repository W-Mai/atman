//! Durable deadlines whose delivery and terminal status share one journal commit.

use std::{collections::BTreeMap, io};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::inbox::{
    AcceptedEnvelope, DeliveryMode, DeliveryRequest, Inbox, InboxPayload, SenderIdentity,
};
use super::{FlowFact, FlowPosition, FlowRef, FlowStore, invalid};

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Timer {
    pub id: Uuid,
    pub due_at: DateTime<Utc>,
    pub content: serde_json::Value,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TimerStatus {
    Scheduled,
    Fired,
    Cancelled,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct TimerRecord {
    pub timer: Timer,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_head: Option<super::branches::HistoryHead>,
    pub scheduled_at: DateTime<Utc>,
    pub status: TimerStatus,
    /// When the timer fired or was cancelled. Absent while scheduled, in records written before this field
    /// existed, and for timers cancelled by closing the flow.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<DateTime<Utc>>,
}

/// Journal payload of a cancellation. Facts written before cancellation time was recorded hold a bare id.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(untagged)]
pub enum TimerCancellation {
    At { id: Uuid, at: DateTime<Utc> },
    Legacy(Uuid),
}

impl TimerCancellation {
    pub fn id(&self) -> Uuid {
        match self {
            Self::At { id, .. } | Self::Legacy(id) => *id,
        }
    }

    pub fn at(&self) -> Option<DateTime<Utc>> {
        match self {
            Self::At { at, .. } => Some(*at),
            Self::Legacy(_) => None,
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct TimerDelivery {
    pub at: DateTime<Utc>,
    pub envelopes: Vec<AcceptedEnvelope>,
}

#[derive(Default)]
pub(super) struct Timers {
    records: BTreeMap<Uuid, TimerRecord>,
}

impl Timers {
    pub fn records(&self) -> impl Iterator<Item = &TimerRecord> {
        self.records.values()
    }

    pub fn register(&mut self, record: TimerRecord, inbox: &Inbox) -> io::Result<()> {
        inbox.head().validate_write(record.history_head.as_ref())?;
        if record.timer.id.is_nil()
            || record.status != TimerStatus::Scheduled
            || record.ended_at.is_some()
            || self.records.contains_key(&record.timer.id)
        {
            return Err(invalid("invalid timer registration"));
        }
        self.records.insert(record.timer.id, record);
        Ok(())
    }

    pub fn cancel(&mut self, cancellation: TimerCancellation) -> io::Result<()> {
        let record = self
            .records
            .get_mut(&cancellation.id())
            .ok_or_else(|| invalid("unknown timer"))?;
        if record.status != TimerStatus::Scheduled {
            return Err(invalid("timer is no longer scheduled"));
        }
        record.status = TimerStatus::Cancelled;
        record.ended_at = cancellation.at();
        Ok(())
    }

    pub fn close(&mut self) {
        for record in self.records.values_mut() {
            if record.status == TimerStatus::Scheduled {
                record.status = TimerStatus::Cancelled;
            }
        }
    }

    fn due(&self, at: DateTime<Utc>) -> Vec<&TimerRecord> {
        let mut timers: Vec<_> = self
            .records
            .values()
            .filter(|record| record.status == TimerStatus::Scheduled && record.timer.due_at <= at)
            .collect();
        timers.sort_by_key(|record| (record.timer.due_at, record.timer.id));
        timers
    }

    pub fn validate_delivery(
        &self,
        delivery: &TimerDelivery,
        inbox: &Inbox,
        address: &FlowRef,
    ) -> io::Result<Vec<super::inbox::PreparedInput>> {
        let due = self.due(delivery.at);
        if due.is_empty() || due.len() != delivery.envelopes.len() {
            return Err(invalid("timer delivery does not match due registrations"));
        }
        let mut ids = std::collections::HashSet::new();
        let mut prepared = Vec::new();
        for (timer, envelope) in due.into_iter().zip(&delivery.envelopes) {
            if envelope.request != request(timer, address)
                || envelope.accepted_at != delivery.at
                || !ids.insert(envelope.id)
            {
                return Err(invalid("timer delivery conflicts with registration"));
            }
            prepared.push(
                inbox.validate_registered_notification(envelope, timer.history_head.as_ref())?,
            );
        }
        Ok(prepared)
    }

    pub fn apply_delivery(
        &mut self,
        delivery: TimerDelivery,
        inbox: &mut Inbox,
        receipt: &FlowPosition,
        prepared: Vec<super::inbox::PreparedInput>,
    ) {
        let delivery_at = delivery.at;
        for (envelope, prepared) in delivery.envelopes.into_iter().zip(prepared) {
            let InboxPayload::Timer { timer, .. } = &envelope.request.payload else {
                unreachable!("validated timer payload")
            };
            let record = self.records.get_mut(timer).expect("validated timer");
            record.status = TimerStatus::Fired;
            record.ended_at = Some(delivery_at);
            inbox.apply(prepared, receipt.clone());
        }
    }
}

fn request(record: &TimerRecord, address: &FlowRef) -> DeliveryRequest {
    let timer = &record.timer;
    let mut digest = Sha256::new();
    digest.update(b"atman.timer.delivery");
    digest.update(address.session_id.0.as_bytes());
    digest.update(address.instance_id.0.0.as_bytes());
    digest.update(timer.id.as_bytes());
    DeliveryRequest {
        expected_head: record.history_head.clone(),
        request_id: Uuid::from_bytes(digest.finalize()[..16].try_into().expect("digest prefix")),
        sender: SenderIdentity::Host(address.instance_id.0.0),
        recipient: address.clone(),
        delivery: DeliveryMode::AtBoundary,
        cause: None,
        correlation: None,
        scope: None,
        payload: InboxPayload::Timer {
            timer: timer.id,
            due_at: timer.due_at,
            purpose: super::inbox::TimerPurpose::Notification,
            content: timer.content.clone(),
        },
    }
}

impl FlowStore {
    pub fn timers(&self) -> impl Iterator<Item = &TimerRecord> {
        self.timers.records()
    }

    pub fn next_timer_deadline(&self) -> Option<DateTime<Utc>> {
        self.timers()
            .filter(|record| record.status == TimerStatus::Scheduled)
            .map(|record| record.timer.due_at)
            .min()
    }

    /// Retries preserve the recorded status, including delivery or cancellation. Identity reuse with different content is rejected.
    pub fn schedule_timer(&mut self, timer: Timer) -> io::Result<TimerRecord> {
        if let Some(record) = self.timers.records.get(&timer.id) {
            return if record.timer == timer {
                Ok(record.clone())
            } else {
                Err(invalid(
                    "timer identity conflicts with recorded registration",
                ))
            };
        }
        if !self.state.accepts_input() || timer.id.is_nil() {
            return Err(invalid("flow cannot schedule timer"));
        }
        let record = TimerRecord {
            history_head: Some(self.history_head()),
            timer,
            scheduled_at: Utc::now(),
            status: TimerStatus::Scheduled,
            ended_at: None,
        };
        let receipt = self
            .journal
            .commit(&[FlowFact::TimerScheduled(Box::new(record.clone()))])?;
        self.timers.register(record.clone(), &self.inbox)?;
        self.cursor = receipt;
        Ok(record)
    }

    /// Cancellation prevents future delivery; it never retracts an already accepted notification.
    pub fn cancel_timer(&mut self, id: Uuid) -> io::Result<FlowPosition> {
        let record = self
            .timers
            .records
            .get(&id)
            .ok_or_else(|| invalid("unknown timer"))?;
        if record.status != TimerStatus::Scheduled {
            return Ok(self.cursor.clone());
        }
        let cancellation = TimerCancellation::At { id, at: Utc::now() };
        let receipt = self
            .journal
            .commit(&[FlowFact::TimerCancelled(cancellation)])?;
        self.timers.cancel(cancellation)?;
        self.cursor = receipt.clone();
        Ok(receipt)
    }

    /// Persist due input even while execution is paused. Reading or reopening storage never fires timers.
    pub fn fire_due_timers(&mut self, at: DateTime<Utc>) -> io::Result<FlowPosition> {
        if !self.state.accepts_input() {
            return Err(invalid("flow cannot receive timer notifications"));
        }
        let envelopes: Vec<_> = self
            .timers
            .due(at)
            .into_iter()
            .map(|timer| AcceptedEnvelope {
                id: Uuid::now_v7(),
                accepted_at: at,
                authored: None,
                provider_bound: false,
                request: request(timer, &self.descriptor.address),
            })
            .collect();
        if envelopes.is_empty() {
            return Ok(self.cursor.clone());
        }
        let delivery = TimerDelivery { at, envelopes };
        let prepared =
            self.timers
                .validate_delivery(&delivery, &self.inbox, &self.descriptor.address)?;
        let receipt = self
            .journal
            .commit(&[FlowFact::TimersFired(Box::new(delivery.clone()))])?;
        self.timers
            .apply_delivery(delivery, &mut self.inbox, &receipt, prepared);
        self.cursor = receipt.clone();
        Ok(receipt)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancellation_reads_a_bare_id_written_before_end_times_existed() {
        let id = Uuid::new_v4();
        let legacy: TimerCancellation = serde_json::from_value(serde_json::json!(id)).unwrap();
        assert_eq!((legacy.id(), legacy.at()), (id, None));
        let at = Utc::now();
        let written = serde_json::to_value(TimerCancellation::At { id, at }).unwrap();
        let read: TimerCancellation = serde_json::from_value(written).unwrap();
        assert_eq!((read.id(), read.at()), (id, Some(at)));
    }

    #[test]
    fn record_without_end_time_still_reads() {
        let record = serde_json::json!({
            "timer": {"id": Uuid::new_v4(), "due_at": Utc::now(), "content": "x"},
            "scheduled_at": Utc::now(),
            "status": "scheduled",
        });
        let record: TimerRecord = serde_json::from_value(record).unwrap();
        assert_eq!(record.ended_at, None);
    }
}
