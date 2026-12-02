//! The live execution owner provides entry names. The inbox remains the authority for acceptance and application.

use std::{
    collections::HashSet,
    io,
    sync::Mutex,
    sync::atomic::{AtomicBool, Ordering},
};

use atman_rt::{InstanceActivity, InstanceState, TurnLease, TurnPhase};

use super::FlowWorker;
use crate::flow_store::inbox::{
    Acceptance, AuthoredInputFingerprint, DeliveryRequest, InboxPayload,
};
use crate::flow_store::local_operator::LocalOperator;
use crate::{
    event::AtmanUuid,
    flow_store::{FlowStore, invalid},
    source_program::LinkedProgram,
};

pub(crate) const MAX_LINKED_RUNS: usize = 5;

#[derive(Debug, thiserror::Error)]
pub enum RedirectRejection {
    #[error("redirect requires an active invocation of the linked program")]
    Inactive,
    #[error("redirect requires one entry name without arguments or attachments")]
    InvalidInput,
    #[error("the running program has no entry `{0}` that accepts no arguments")]
    UnknownTarget(String),
    #[error("this invocation already has a redirect waiting to apply")]
    Pending,
    #[error("the invocation reached the redirect limit")]
    Limit,
}

fn rejected(error: RedirectRejection) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, error)
}

#[derive(Default)]
pub(super) struct RedirectControl {
    pending: AtomicBool,
    applied: AtomicBool,
    live: Mutex<Option<LiveEntries>>,
}

struct LiveEntries {
    lease: TurnLease<AtmanUuid>,
    entries: HashSet<String>,
    remaining: usize,
    applied: Option<String>,
}

pub(crate) struct RedirectScope {
    worker: FlowWorker,
}

impl Drop for RedirectScope {
    fn drop(&mut self) {
        let redirects = &self.worker.resources.redirects;
        *redirects.live.lock().unwrap() = None;
        redirects.pending.store(false, Ordering::Release);
        redirects.applied.store(false, Ordering::Release);
    }
}

impl FlowWorker {
    pub(crate) fn expose_redirect_entries(
        &self,
        lease: TurnLease<AtmanUuid>,
        program: &LinkedProgram,
    ) -> io::Result<RedirectScope> {
        // Use the captured program, including default arguments. No current source or path is re-resolved.
        let entries = program
            .entry_file()
            .flows
            .iter()
            .filter_map(|flow| {
                (flow.params.iter().all(|param| param.default.is_some())
                    && program.entry_flow(&flow.name.name).is_some())
                .then(|| flow.name.name.clone())
            })
            .collect();
        let mut live = self.resources.redirects.live.lock().unwrap();
        if live.is_some() || lease.flow != self.address {
            return Err(invalid(
                "redirect entries require the original live execution",
            ));
        }
        *live = Some(LiveEntries {
            lease,
            entries,
            remaining: MAX_LINKED_RUNS - 1,
            applied: None,
        });
        Ok(RedirectScope {
            worker: self.clone(),
        })
    }

    pub(crate) fn has_pending_redirect(&self) -> bool {
        self.resources.redirects.pending.load(Ordering::Acquire)
    }

    pub(crate) fn applied_redirect(&self, lease: &TurnLease<AtmanUuid>) -> Option<String> {
        let redirects = &self.resources.redirects;
        if !redirects.applied.load(Ordering::Acquire) {
            return None;
        }
        redirects
            .live
            .lock()
            .unwrap()
            .as_ref()
            .filter(|live| &live.lease == lease)?
            .applied
            .clone()
    }

    pub(crate) fn take_applied_redirect(&self, lease: &TurnLease<AtmanUuid>) -> Option<String> {
        let redirects = &self.resources.redirects;
        if !redirects.applied.load(Ordering::Acquire) {
            return None;
        }
        let mut current = redirects.live.lock().unwrap();
        let target = current
            .as_mut()
            .filter(|live| &live.lease == lease)?
            .applied
            .take();
        redirects.applied.store(false, Ordering::Release);
        target
    }

    pub(crate) async fn submit_redirect(
        &self,
        operator: LocalOperator,
        request: crate::user_input::HumanInputRequest,
        authored: AuthoredInputFingerprint,
        authorize: impl FnOnce(&DeliveryRequest) -> io::Result<()> + Send + 'static,
    ) -> io::Result<Acceptance> {
        let target = request.content.text.trim().to_owned();
        if target.is_empty()
            || target.len() > 128
            || target.chars().any(char::is_whitespace)
            || !request.invocation.is_empty()
            || !request.content.images.is_empty()
            || !request.content.audio.is_empty()
            || request
                .content
                .presentation
                .as_ref()
                .is_some_and(|presentation| presentation.quote.is_some())
        {
            return Err(rejected(RedirectRejection::InvalidInput));
        }
        let resources = self.resources.clone();
        let recipient = self.address.clone();
        self.request(move |store| {
            if let Some(existing) = store.observe_authored_input(operator, request.request_id, authored)? {
                return Ok(existing);
            }
            let redirects = &resources.redirects;
            let live = redirects.live.lock().unwrap();
            let Some(live) = live.as_ref() else { return Err(rejected(RedirectRejection::Inactive)); };
            if !matches!(store.state().state(), InstanceState::Open(InstanceActivity::Active(active)) if active.lease == live.lease && matches!(active.phase, TurnPhase::Running | TurnPhase::Waiting(_))) {
                return Err(rejected(RedirectRejection::Inactive));
            }
            if !live.entries.contains(&target) {
                return Err(rejected(RedirectRejection::UnknownTarget(target)));
            }
            if live.remaining == 0 {
                return Err(rejected(RedirectRejection::Limit));
            }
            if live.applied.is_some() || redirects.pending.load(Ordering::Acquire) {
                return Err(rejected(RedirectRejection::Pending));
            }
            let delivery = DeliveryRequest {
                expected_head: request.expected_head, request_id: request.request_id,
                sender: operator.sender(), recipient, delivery: crate::flow_store::inbox::DeliveryMode::Redirect,
                cause: None, correlation: None, scope: None,
                payload: InboxPayload::Redirect { lease: live.lease.clone(), target },
            };
            let receipt = store.accept_authored_input(operator, delivery, authored, authorize)?;
            redirects.pending.store(true, Ordering::Release);
            Ok(receipt)
        }).await
    }

    /// Only callers at an actual effect boundary may invoke this method.
    pub(crate) async fn apply_pending_redirect(
        &self,
        lease: TurnLease<AtmanUuid>,
    ) -> io::Result<Option<String>> {
        if !self.has_pending_redirect() {
            return Ok(None);
        }
        let resources = self.resources.clone();
        self.request(move |store| resources.redirects.apply(store, &lease))
            .await
    }
}

impl RedirectControl {
    pub(super) fn apply(
        &self,
        store: &mut FlowStore,
        lease: &TurnLease<AtmanUuid>,
    ) -> io::Result<Option<String>> {
        let mut current = self.live.lock().unwrap();
        let Some(live) = current
            .as_mut()
            .filter(|live| &live.lease == lease && live.remaining > 0)
        else {
            return Ok(None);
        };
        let target = store.apply_redirect(lease)?;
        if let Some(target) = &target {
            live.remaining -= 1;
            live.applied = Some(target.clone());
            self.applied.store(true, Ordering::Release);
            self.pending.store(false, Ordering::Release);
        }
        Ok(target)
    }
}
