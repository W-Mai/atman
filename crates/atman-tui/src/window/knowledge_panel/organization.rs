use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use atman_proto::knowledge::{
    FlowKnowledgePage, FlowKnowledgeRequest, KnowledgeOrganizationAction as Action,
    KnowledgeOrganizationOutcome as Outcome, KnowledgeOrganizationPage,
    KnowledgeOrganizationRequest, KnowledgeSection,
};

use crate::{ControlSender, OrganizationProposal, TuiControl, control::ControlTicket, render_work};

use super::{KnowledgePanelContent, KnowledgeState, MemoryId, projection, remote::Scope};

#[derive(Default)]
pub(super) struct Review {
    scope: Option<Scope>,
    pub page: Option<Arc<KnowledgeOrganizationPage>>,
    pub pending: Option<(ControlTicket, bool)>,
    pub error: Option<String>,
    poll_after: Option<Instant>,
    generate: bool,
}

impl Review {
    pub fn watching(&self) -> bool {
        self.error.is_none()
            && self.page.as_ref().is_some_and(|page| {
                matches!(page.outcome, Outcome::Generating { .. } | Outcome::Applying)
            })
    }

    pub fn status(&self, catalog: Option<&FlowKnowledgePage>) -> String {
        if let Some(error) = &self.error {
            return error.clone();
        }
        let Some(page) = &self.page else {
            return if self.scope.is_none() && catalog.is_some_and(|page| page.store.is_none()) {
                "Organization requires a project".into()
            } else {
                "Loading review…".into()
            };
        };
        match &page.outcome {
            Outcome::Idle => "Organize to generate suggestions".into(),
            Outcome::Generating { completed, total } => {
                format!("Analyzing confessions {completed}/{total}…")
            }
            Outcome::Review { matches, total, .. } => format!("{matches} / {total} suggestions"),
            Outcome::Applying => "Applying organization…".into(),
            Outcome::Applied { count } => format!("Organization applied · {count}"),
            Outcome::Cancelled => "Organization cancelled".into(),
            Outcome::GenerationFailed => "Organization failed · Organize to retry".into(),
            Outcome::ApplyFailed => "Apply failed · Generate a fresh review".into(),
        }
    }

    fn request(
        &mut self,
        tx: Option<&ControlSender>,
        action: Action,
        query: String,
        offset: usize,
    ) {
        if self.pending.is_some() {
            return;
        }
        let Some(scope) = &self.scope else {
            return;
        };
        let publishing = !matches!(action, Action::Inspect);
        let sent = tx
            .filter(|tx| tx.binding() == Some(&scope.binding))
            .and_then(|tx| {
                tx.send_tracked(TuiControl::OrganizeRemoteKnowledge(
                    KnowledgeOrganizationRequest {
                        flow: scope.flow.clone(),
                        store: scope.store.clone(),
                        offset,
                        query,
                        action,
                    },
                ))
                .ok()
            })
            .flatten();
        if let Some(ticket) = sent {
            self.pending = Some((ticket, publishing));
            self.error = None;
        } else {
            self.error = Some("Host connection unavailable".into());
        }
    }

    pub fn cancel(&mut self, tx: Option<&ControlSender>) {
        if let Some(page) = &self.page
            && matches!(
                page.outcome,
                Outcome::Generating { .. } | Outcome::Review { .. }
            )
        {
            if self.pending.as_ref().is_some_and(|(_, writes)| !writes) {
                self.pending = None;
            }
            self.request(
                tx,
                Action::Cancel {
                    revision: page.revision,
                },
                page.query.clone(),
                page.offset,
            );
        }
    }
}

impl KnowledgeState {
    pub(crate) fn install_review(
        &mut self,
        ticket: Option<&ControlTicket>,
        result: Result<KnowledgeOrganizationPage, String>,
    ) {
        let Some(remote) = &mut self.remote else {
            return;
        };
        let review = &mut remote.review;
        if !review
            .pending
            .as_ref()
            .is_some_and(|(expected, _)| Some(expected) == ticket)
        {
            return;
        }
        review.pending = None;
        let page = match result {
            Ok(page) => page,
            Err(error) => {
                review.generate = false;
                review.error = Some(error);
                return;
            }
        };
        let rows = match &page.outcome {
            Outcome::Review { rows, .. } => rows
                .iter()
                .map(|row| OrganizationProposal {
                    id: MemoryId(row.id),
                    base_revision: row.revision,
                    title: row.title.clone(),
                    category: row.category.clone(),
                    related_ids: row.related_ids.iter().copied().map(MemoryId).collect(),
                    reason: row.reason.clone(),
                })
                .collect(),
            _ => Vec::new(),
        };
        let applied = matches!(page.outcome, Outcome::Applied { .. })
            && review
                .page
                .as_ref()
                .is_none_or(|old| !matches!(old.outcome, Outcome::Applied { .. }));
        render_work::discard(review.page.replace(Arc::new(page)));
        review.poll_after = Some(Instant::now() + Duration::from_millis(400));
        review.error = None;
        if applied {
            remote.refresh();
        }
        self.replace_proposals(rows);
    }
}

impl KnowledgePanelContent {
    pub(super) fn prepare_review(&mut self, state: &mut KnowledgeState) -> projection::Indices {
        let Some(remote) = &mut state.remote else {
            return projection::Indices::All(0);
        };
        if remote.review.scope.is_none() {
            remote.review.scope = remote.catalog.as_ref().and_then(|page| remote.scope(page));
            if remote.catalog.is_none() {
                remote.read(
                    self.control_tx.as_ref(),
                    FlowKnowledgeRequest {
                        flow: remote.flow.clone(),
                        section: KnowledgeSection::Confessions,
                        query: String::new(),
                        offset: 0,
                        history_offset: None,
                        related_offset: None,
                        selected: None,
                    },
                );
            }
        }
        let review = &mut remote.review;
        let current = review
            .page
            .as_ref()
            .filter(|page| page.query == self.search.buf() && page.offset == self.remote_offset)
            .cloned();
        if let Some(page) = &current
            && self.remote_review_revision != Some(page.revision)
        {
            self.remote_review_revision = Some(page.revision);
            self.selected_proposals.clear();
            self.select_all_remote = false;
        }
        if match (&self.displayed_review, &current) {
            (None, None) => false,
            (Some(a), Some(b)) => !Arc::ptr_eq(a, b),
            _ => true,
        } {
            render_work::discard(std::mem::replace(
                &mut self.displayed_review,
                current.clone(),
            ));
        }
        if review.error.is_none() && review.pending.is_none() {
            if review.generate
                && let Some(page) = &review.page
            {
                review.generate = false;
                if !matches!(page.outcome, Outcome::Generating { .. } | Outcome::Applying) {
                    review.request(
                        self.control_tx.as_ref(),
                        Action::Generate {
                            previous: page.revision,
                            request: uuid::Uuid::now_v7(),
                        },
                        self.search.buf().to_owned(),
                        self.remote_offset,
                    );
                }
            } else if current.is_none()
                || (review.watching() && review.poll_after.is_none_or(|at| Instant::now() >= at))
            {
                review.request(
                    self.control_tx.as_ref(),
                    Action::Inspect,
                    self.search.buf().to_owned(),
                    self.remote_offset,
                );
            }
        }
        projection::Indices::All(if current.is_some() {
            state.proposals.len()
        } else {
            0
        })
    }

    pub(super) fn organize_remote(&mut self, name: &str) {
        let mut state = self.state.lock().unwrap();
        let Some(remote) = &mut state.remote else {
            return;
        };
        let review = &mut remote.review;
        if name == "Organize" {
            if self.tab != 2 {
                self.tab = 2;
                self.selected = 0;
                self.scroll = 0;
                self.detail_scroll = 0;
                self.detail_open = false;
                self.remote_offset = 0;
                self.show_history = false;
            }
            if review.pending.is_none() && !review.watching() {
                if review.error.take().is_some() {
                    render_work::discard(review.page.take());
                }
                review.generate = true;
            }
            return;
        }
        if name == "Refresh" && review.pending.is_none() {
            review.error = None;
            render_work::discard(review.page.take());
            return;
        }
        let Some(page) = self
            .displayed_review
            .as_ref()
            .zip(review.page.as_ref())
            .filter(|(shown, current)| Arc::ptr_eq(shown, current))
            .map(|(page, _)| page.clone())
        else {
            return;
        };
        match name {
            "Stop" => review.cancel(self.control_tx.as_ref()),
            "Previous" | "Next" => {
                let Outcome::Review { matches, rows, .. } = &page.outcome else {
                    return;
                };
                let next = page.offset + rows.len();
                if name == "Next" && (rows.is_empty() || next >= *matches) {
                    return;
                }
                self.remote_offset = if name == "Next" {
                    next
                } else {
                    page.offset.saturating_sub(25)
                };
                self.selected = 0;
                self.scroll = 0;
                self.detail_scroll = 0;
            }
            "Apply" => {
                let Outcome::Review { total, .. } = &page.outcome else {
                    return;
                };
                let mut ids = self
                    .selected_proposals
                    .iter()
                    .map(|id| id.0)
                    .collect::<Vec<_>>();
                if (self.select_all_remote && ids.len() < *total)
                    || (!self.select_all_remote && !ids.is_empty())
                {
                    ids.sort_unstable();
                    review.request(
                        self.control_tx.as_ref(),
                        Action::Apply {
                            revision: page.revision,
                            except: self.select_all_remote,
                            ids,
                        },
                        page.query.clone(),
                        page.offset,
                    );
                }
            }
            "Select All" if matches!(page.outcome, Outcome::Review { .. }) => {
                self.select_all_remote =
                    !self.select_all_remote || !self.selected_proposals.is_empty();
                self.selected_proposals.clear();
            }
            "Select" => {
                if let Outcome::Review { rows, .. } = &page.outcome
                    && let Some(row) = rows.get(self.selected)
                {
                    let id = MemoryId(row.id);
                    if !self.selected_proposals.remove(&id) {
                        self.selected_proposals.insert(id);
                    }
                }
            }
            _ => {}
        }
    }
}
