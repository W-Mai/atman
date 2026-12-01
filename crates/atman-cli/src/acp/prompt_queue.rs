//! Serialize prompt work in request receipt order for one attached session.

use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex},
};

use agent_client_protocol::{Error, RequestCancellation};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

#[derive(Default)]
struct QueueState {
    received: VecDeque<Uuid>,
    generation: CancellationToken,
    pending: HashMap<Uuid, Arc<Submission>>,
}

struct Submission {
    result: watch::Sender<Option<Result<Uuid, Error>>>,
    generation: CancellationToken,
    cancelled: CancellationToken,
}

impl Submission {
    fn settle(&self, outcome: Result<Uuid, Error>) {
        self.result.send_if_modified(|result| {
            if result.is_some() {
                return false;
            }
            *result = Some(outcome);
            true
        });
    }
}

pub(super) struct PromptQueue {
    state: Mutex<QueueState>,
    changed: watch::Sender<()>,
}

impl Default for PromptQueue {
    fn default() -> Self {
        Self {
            state: Mutex::default(),
            changed: watch::channel(()).0,
        }
    }
}

impl PromptQueue {
    pub(super) fn scope(&self) -> CancellationToken {
        self.state.lock().unwrap().generation.clone()
    }

    pub(super) fn enqueue(
        self: &Arc<Self>,
        key: Option<Uuid>,
        request: RequestCancellation,
    ) -> QueuedPrompt {
        let mut state = self.state.lock().unwrap();
        if let Some(submission) = key.and_then(|key| state.pending.get(&key))
            && (!submission.generation.is_cancelled()
                || submission
                    .result
                    .borrow()
                    .as_ref()
                    .is_some_and(Result::is_ok))
        {
            return QueuedPrompt::Retry(PromptRetry {
                submission: submission.clone(),
                request,
            });
        }
        let position = Uuid::now_v7();
        state.received.push_back(position);
        let submission = Arc::new(Submission {
            result: watch::channel(None).0,
            generation: state.generation.clone(),
            cancelled: CancellationToken::new(),
        });
        if let Some(key) = key {
            state.pending.insert(key, submission.clone());
        }
        QueuedPrompt::New(PromptSlot {
            queue: self.clone(),
            key,
            position,
            session: state.generation.clone(),
            request,
            submission,
        })
    }

    pub(super) fn cancel_received(&self) {
        std::mem::take(&mut self.state.lock().unwrap().generation).cancel();
    }
}

pub(super) enum QueuedPrompt {
    New(PromptSlot),
    Retry(PromptRetry),
}

pub(super) struct PromptRetry {
    submission: Arc<Submission>,
    request: RequestCancellation,
}

impl PromptRetry {
    pub(super) async fn result(self) -> Result<Uuid, Error> {
        let mut watch = self.submission.result.subscribe();
        let result = async {
            watch
                .wait_for(Option::is_some)
                .await
                .map(|result| result.clone())
        };
        tokio::pin!(result);
        let outcome = tokio::select! {
            outcome = &mut result => outcome,
            _ = self.request.cancelled() => {
                self.submission.cancelled.cancel();
                result.await
            }
        };
        outcome.map_err(super::runtime_error)?.unwrap()
    }
}

pub(super) struct PromptSlot {
    queue: Arc<PromptQueue>,
    key: Option<Uuid>,
    position: Uuid,
    pub(super) session: CancellationToken,
    request: RequestCancellation,
    submission: Arc<Submission>,
}

impl PromptSlot {
    pub(super) fn complete(&self, message: Uuid) {
        self.submission.settle(Ok(message));
    }

    pub(super) fn fail(&self, error: Error) {
        self.submission.settle(Err(error));
    }

    pub(super) async fn enter(&self, lifetime: &CancellationToken) -> Result<(), Error> {
        let mut changed = self.queue.changed.subscribe();
        loop {
            if self.request.is_cancelled() {
                self.submission.cancelled.cancel();
            }
            if self.session.is_cancelled()
                || self.submission.cancelled.is_cancelled()
                || lifetime.is_cancelled()
            {
                return Err(super::prompt_cancelled());
            }
            if self.queue.state.lock().unwrap().received.front() == Some(&self.position) {
                return Ok(());
            }
            tokio::select! {
                _ = self.cancelled_before_insertion() => return Err(super::prompt_cancelled()),
                _ = lifetime.cancelled() => return Err(super::prompt_cancelled()),
                _ = changed.changed() => {},
            }
        }
    }

    pub(super) async fn cancelled_before_insertion(&self) {
        tokio::select! {
            _ = self.session.cancelled() => {},
            _ = self.submission.cancelled.cancelled() => {},
            _ = self.request.cancelled() => self.submission.cancelled.cancel(),
        }
    }
}

impl Drop for PromptSlot {
    fn drop(&mut self) {
        self.fail(super::prompt_cancelled());
        let mut state = self.queue.state.lock().unwrap();
        if let Some(key) = self.key
            && state
                .pending
                .get(&key)
                .is_some_and(|pending| Arc::ptr_eq(pending, &self.submission))
        {
            state.pending.remove(&key);
        }
        if state.received.front() == Some(&self.position) {
            state.received.pop_front();
            self.queue.changed.send_replace(());
        } else {
            state.received.retain(|id| id != &self.position);
        }
    }
}
