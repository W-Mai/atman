use std::collections::BTreeSet;

use atman_proto::activity::{ActivityPosition, ActivityState, HostActivityPage};

use super::{
    Action, CatalogHost, HubRequest,
    page::{Row, RowKey},
};
use crate::control::ViewAddress;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ActivityRequest {
    pub hidden: BTreeSet<String>,
    pub after: Vec<(CatalogHost, ActivityPosition)>,
}

impl ActivityRequest {
    pub(super) fn first(&self) -> Self {
        Self {
            hidden: self.hidden.clone(),
            after: Vec::new(),
        }
    }
}

pub struct ActivityPage {
    pub request: ActivityRequest,
    pub batches: Vec<(CatalogHost, HostActivityPage)>,
    pub failures: Vec<(String, String)>,
}

impl ActivityPage {
    pub(super) fn first(&self) -> HubRequest {
        HubRequest::SelectedActivity(self.request.first())
    }

    fn cursors(&self) -> Vec<(CatalogHost, ActivityPosition)> {
        self.batches
            .iter()
            .filter_map(|(host, page)| page.next.clone().map(|next| (host.clone(), next)))
            .collect()
    }

    pub(super) fn next(&self) -> Option<HubRequest> {
        let after = self.cursors();
        (!after.is_empty()).then(|| {
            HubRequest::SelectedActivity(ActivityRequest {
                after,
                ..self.request.first()
            })
        })
    }

    pub(super) fn append(&mut self, previous: Option<&mut Self>) -> Result<(), String> {
        if self.request.after.is_empty() {
            return Ok(());
        }
        let previous = previous.ok_or("Activity directory changed. Refresh to restart.")?;
        self.merge(previous, false)
    }

    pub(super) fn merge(&mut self, previous: &mut Self, continued: bool) -> Result<(), String> {
        let cursors = previous.cursors();
        if (continued && previous.request != self.request)
            || (!continued
                && (previous.request.hidden != self.request.hidden
                    || cursors != self.request.after))
        {
            return Err("Activity directory cursor changed. Refresh to restart.".into());
        }
        let updated = self
            .batches
            .iter()
            .map(|(source, _)| source.alias().to_owned())
            .chain(self.failures.iter().map(|(alias, _)| alias.clone()))
            .collect::<BTreeSet<_>>();
        for (source, page) in &self.batches {
            let scoped = self
                .request
                .after
                .iter()
                .find(|(host, _)| host == source)
                .map(|(_, after)| after);
            let observed = cursors
                .iter()
                .find(|(host, _)| host == source)
                .map(|(_, after)| after);
            if scoped != page.after.as_ref()
                || observed != scoped
                || (scoped.is_none() && previous.batches.iter().any(|(host, _)| host == source))
            {
                return Err("Activity page belongs to a different Host or cursor".into());
            }
        }
        for (source, mut incoming) in std::mem::take(&mut self.batches) {
            if incoming.after.is_none() {
                previous.batches.push((source, incoming));
                continue;
            }
            let (_, page) = previous
                .batches
                .iter_mut()
                .find(|(host, _)| *host == source)
                .ok_or("Activity source changed. Refresh to restart.")?;
            page.entries.append(&mut incoming.entries);
            page.next = incoming.next;
            page.warnings.append(&mut incoming.warnings);
        }
        self.batches = std::mem::take(&mut previous.batches);
        self.batches
            .sort_by(|(left, _), (right, _)| left.alias().cmp(right.alias()));
        self.failures.extend(
            previous
                .failures
                .drain(..)
                .filter(|(alias, _)| !updated.contains(alias)),
        );
        Ok(())
    }

    pub(super) fn total(&self) -> usize {
        self.batches
            .iter()
            .map(|(_, batch)| batch.entries.len())
            .sum()
    }

    pub(super) fn rows(&self, focused: Option<&ViewAddress>) -> Vec<Row> {
        let mut rows = Vec::new();
        let mut entries: Vec<_> = self
            .batches
            .iter()
            .flat_map(|(host, batch)| batch.entries.iter().map(move |entry| (host, entry)))
            .collect();
        entries.sort_by_key(|(host, entry)| (rank(entry.state), host.alias()));
        for (source, entry) in entries {
            let flow = atman_runtime::flow_store::FlowRef {
                session_id: entry.flow.session_id.0.into(),
                instance_id: atman_rt::FlowInstanceId(entry.flow.instance_id.into()),
            };
            let address = match source {
                CatalogHost::Local => ViewAddress::Instance(flow),
                CatalogHost::Remote(host) => ViewAddress::Remote {
                    host: host.clone(),
                    flow,
                },
            };
            let selected = if focused == Some(&address) {
                " · focused"
            } else {
                ""
            };
            let title = format!("{} · {}{selected}", source.alias(), entry.title);
            rows.push(Row {
                key: RowKey::Flow(address.clone()),
                title: title.clone(),
                detail: format!(
                    "{} · {}",
                    label(entry.state),
                    entry
                        .session_title
                        .clone()
                        .unwrap_or_else(|| entry.flow.session_id.to_string())
                ),
                action: match &entry.error {
                    Some(error) => Action::Inspect {
                        title,
                        body: error.clone(),
                    },
                    None => Action::Focus(address),
                },
            });
        }
        for (alias, error) in &self.failures {
            rows.push(issue(alias, error));
        }
        for (host, batch) in &self.batches {
            if !batch.warnings.is_empty() {
                rows.push(issue(host.alias(), &batch.warnings.join("\n")));
            }
        }
        rows
    }
}

fn issue(alias: &str, error: &str) -> Row {
    let title = format!("{alias} · Activity details");
    Row {
        key: RowKey::WorkspaceError(alias.to_owned()),
        title: title.clone(),
        detail: error.lines().next().unwrap_or_default().to_owned(),
        action: Action::Inspect {
            title,
            body: error.to_owned(),
        },
    }
}

fn rank(state: ActivityState) -> u8 {
    match state {
        ActivityState::Waiting => 0,
        ActivityState::Running | ActivityState::Closing => 1,
        ActivityState::Interrupted => 2,
        ActivityState::Idle => 3,
        _ => 4,
    }
}

fn label(state: ActivityState) -> &'static str {
    match state {
        ActivityState::Waiting => "Waiting for an answer",
        ActivityState::Running => "Running",
        ActivityState::Closing => "Closing",
        ActivityState::Interrupted => "Interrupted",
        ActivityState::Idle => "Idle",
        ActivityState::Closed => "Closed",
        ActivityState::Detached => "Detached",
        ActivityState::Unavailable => "Unavailable",
    }
}
