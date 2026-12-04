use std::{collections::HashMap, sync::Arc};

use atman_rt::TurnOutcome;
use atman_runtime::{
    flow_runtime::{
        host::SessionHandle,
        live::{CompactPreviewReader, PreviewCompletion},
    },
    flow_store::FlowInstanceId,
    session::{FormPendingReader, FormRegistry},
};
use tokio::sync::watch;

use super::changed;

struct FlowActivity {
    preview: CompactPreviewReader,
    forms: FormPendingReader,
    running: bool,
    completion: Option<PreviewCompletion>,
}

// Follow the Session owner independently of which Flow supplies the card's text.
pub(super) struct SessionActivity {
    pub(super) owner: SessionHandle,
    directory: watch::Receiver<()>,
    forms: Option<Arc<FormRegistry>>,
    flows: HashMap<FlowInstanceId, FlowActivity>,
}

impl SessionActivity {
    pub(super) fn new(
        owner: SessionHandle,
        directory: watch::Receiver<()>,
        forms: Option<Arc<FormRegistry>>,
    ) -> Self {
        let mut activity = Self {
            owner,
            directory,
            forms,
            flows: HashMap::new(),
        };
        activity.refresh_flows();
        activity
    }

    fn refresh_flows(&mut self) {
        self.directory.borrow_and_update();
        let mut previous = std::mem::take(&mut self.flows);
        for worker in self.owner.loaded_flows() {
            let Some(mut preview) = worker.observe_compact_preview() else {
                continue;
            };
            let id = &worker.address().instance_id;
            let flow = previous
                .remove(id)
                .filter(|flow| flow.preview.same_source(&preview))
                .unwrap_or_else(|| {
                    let context = worker.context();
                    let registry = self.forms.clone().unwrap_or_else(|| context.forms());
                    let forms = registry.observe_pending(context.deferred_form_inbox());
                    let (running, completion) = preview.lifecycle().unwrap_or_default();
                    FlowActivity {
                        preview,
                        forms,
                        running,
                        completion,
                    }
                });
            self.flows.insert(id.clone(), flow);
        }
    }

    pub(super) fn snapshot(&mut self) -> (bool, bool, Option<TurnOutcome>) {
        let mut running = false;
        let mut waiting = false;
        let outcome = self
            .flows
            .values_mut()
            .filter_map(|flow| {
                let (active, completion) = flow.preview.lifecycle()?;
                waiting |= flow.forms.has_pending();
                flow.running = active;
                running |= active;
                if flow.completion == completion {
                    return None;
                }
                flow.completion = completion;
                flow.completion.as_ref()
            })
            .max_by_key(|completion| completion.lease.turn.0.0)
            .map(|completion| completion.outcome);
        (running, waiting, outcome)
    }

    pub(super) async fn changed(&mut self) {
        let update = {
            let has_flows = !self.flows.is_empty();
            let flows = self.flows.iter_mut().map(|(id, flow)| {
                Box::pin(async move {
                    let alive = tokio::select! {
                        alive = flow.preview.lifecycle_changed(flow.running, flow.completion.as_ref()) => alive,
                        _ = flow.forms.changed() => true,
                    };
                    (!alive).then(|| id.clone())
                })
            });
            tokio::select! {
                _ = changed(Some(&mut self.directory)) => None,
                (retired, _, _) = async { futures::future::select_all(flows).await }, if has_flows => Some(retired),
            }
        };
        match update {
            None => self.refresh_flows(),
            Some(Some(retired)) => {
                self.flows.remove(&retired);
            }
            Some(None) => {}
        }
    }
}
