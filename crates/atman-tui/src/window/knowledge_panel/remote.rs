use std::sync::Arc;

use atman_proto::{
    SessionId,
    flows::FlowAddress,
    knowledge::{
        EditKnowledgeRequest, FlowKnowledgePage, FlowKnowledgeRequest, KnowledgeChange,
        KnowledgeSection,
    },
};

use super::{ArchiveConfirm, EditState, KnowledgePanelContent, MemoryId, projection};

use crate::{
    ControlSender, TuiControl,
    control::{ControlTicket, ViewAddress, ViewBinding},
    render_work,
};

#[derive(Clone)]
pub(super) struct Scope {
    pub binding: ViewBinding,
    pub flow: FlowAddress,
    pub store: String,
}

impl Scope {
    pub fn save(
        &self,
        tx: Option<&ControlSender>,
        change: KnowledgeChange,
    ) -> Option<ControlTicket> {
        let tx = tx.filter(|tx| tx.binding() == Some(&self.binding))?;
        tx.send_tracked(TuiControl::EditRemoteKnowledge(EditKnowledgeRequest {
            flow: self.flow.clone(),
            store: self.store.clone(),
            change,
        }))
        .ok()
        .flatten()
    }
}

pub(super) struct State {
    pub binding: ViewBinding,
    pub flow: FlowAddress,
    pub catalog: Option<Arc<FlowKnowledgePage>>,
    pub detail: Option<(FlowKnowledgeRequest, Arc<FlowKnowledgePage>)>,
    pub pending: Option<(ControlTicket, FlowKnowledgeRequest)>,
    pub error: Option<(FlowKnowledgeRequest, String)>,
    pub saving: Option<(ControlTicket, Edit)>,
    pub review: super::organization::Review,
}

pub(super) enum Edit {
    Reload,
    Revise(uuid::Uuid),
    Archive,
}

impl State {
    pub fn new(tx: &ControlSender) -> Option<Self> {
        let binding = tx.binding()?;
        let ViewAddress::Remote { flow, .. } = &binding.flow else {
            return None;
        };
        Some(Self {
            binding: binding.clone(),
            flow: FlowAddress {
                session_id: SessionId(flow.session_id.0),
                instance_id: flow.instance_id.0.0,
            },
            catalog: None,
            detail: None,
            pending: None,
            error: None,
            saving: None,
            review: Default::default(),
        })
    }

    pub fn scope(&self, page: &FlowKnowledgePage) -> Option<Scope> {
        (page.flow == self.flow).then_some(())?;
        Some(Scope {
            binding: self.binding.clone(),
            flow: self.flow.clone(),
            store: page.store.clone()?,
        })
    }

    pub fn read(&mut self, tx: Option<&ControlSender>, request: FlowKnowledgeRequest) {
        if self.pending.is_some()
            || self.saving.is_some()
            || self
                .error
                .as_ref()
                .is_some_and(|(failed, _)| failed == &request)
        {
            return;
        }
        let sent = tx
            .filter(|tx| tx.binding() == Some(&self.binding))
            .and_then(|tx| {
                tx.send_tracked(TuiControl::ReadRemoteKnowledge(request.clone()))
                    .ok()
            })
            .flatten();
        if let Some(ticket) = sent {
            self.error = None;
            self.pending = Some((ticket, request));
        } else {
            self.error = Some((request, "Host connection unavailable".into()));
        }
    }

    pub fn install(
        &mut self,
        ticket: Option<&ControlTicket>,
        result: Result<FlowKnowledgePage, String>,
    ) {
        if !self
            .pending
            .as_ref()
            .is_some_and(|(expected, _)| Some(expected) == ticket)
        {
            return;
        }
        let Some((_, request)) = self.pending.take() else {
            return;
        };
        match result {
            Ok(page) if request.selected.is_some() => {
                render_work::discard(self.detail.replace((request, Arc::new(page))));
            }
            Ok(page) => {
                render_work::discard(self.catalog.replace(Arc::new(page)));
                render_work::discard(self.detail.take());
            }
            Err(error) => self.error = Some((request, error)),
        }
    }

    pub fn refresh(&mut self) {
        render_work::discard(self.catalog.take());
        render_work::discard(self.detail.take());
        self.error = None;
    }
}

pub(super) fn detail_text(page: &FlowKnowledgePage, history: bool) -> String {
    use std::fmt::Write;
    if history {
        let Some(history) = &page.history else {
            return "No revision history".into();
        };
        if history.entries.is_empty() {
            return "No revision history".into();
        }
        return format!(
            "Revision history · {}–{}/{}\n\n{}",
            history.offset + 1,
            history.offset + history.entries.len(),
            history.total,
            history.entries.join("\n\n"),
        );
    }
    let Some(content) = &page.content else {
        return "Entry unavailable".into();
    };
    if let Some(source) = &page.rule_source {
        return format!(
            "{} · {}\n{}\n\n{content}",
            source.scope, source.source, source.path
        );
    }
    let mut text = String::new();
    if let Some(confession) = &page.confession {
        let _ = writeln!(
            text,
            "Revision {} · {} · {}\n",
            confession.revision,
            confession.category.as_deref().unwrap_or("Uncategorized"),
            confession.created_at.format("%Y-%m-%d %H:%M")
        );
    }
    text.push_str(content);
    if let Some(related) = page
        .confession
        .as_ref()
        .and_then(|confession| confession.related.as_ref())
    {
        let _ = writeln!(
            text,
            "\n\nRelated · {}–{}/{}",
            related.offset + 1,
            related.offset + related.rows.len(),
            related.total
        );
        for row in &related.rows {
            let _ = writeln!(
                text,
                "{} · {}",
                row.title.as_deref().unwrap_or("Archived entry"),
                row.id
            );
        }
    }
    text
}

impl KnowledgePanelContent {
    pub(super) fn prepare_remote(
        &mut self,
        remote: &mut State,
    ) -> (projection::Indices, Option<Arc<FlowKnowledgePage>>) {
        let section = if self.tab == 0 {
            KnowledgeSection::Confessions
        } else {
            KnowledgeSection::Rules
        };
        let query = self.search.buf();
        if self
            .displayed_catalog
            .as_ref()
            .is_some_and(|page| page.section != section || page.query != query)
        {
            self.remote_offset = 0;
        }
        let mut request = FlowKnowledgeRequest {
            flow: remote.flow.clone(),
            section,
            query: query.to_owned(),
            offset: self.remote_offset,
            selected: None,
            history_offset: None,
            related_offset: None,
        };
        let catalog = remote
            .catalog
            .as_ref()
            .filter(|page| {
                page.section == section && page.query == query && page.offset == request.offset
            })
            .cloned();
        let same = match (&self.displayed_catalog, &catalog) {
            (Some(shown), Some(catalog)) => Arc::ptr_eq(shown, catalog),
            (None, None) => true,
            _ => false,
        };
        if !same {
            render_work::discard(std::mem::replace(
                &mut self.displayed_catalog,
                catalog.clone(),
            ));
        }
        let Some(catalog) = catalog else {
            remote.read(self.control_tx.as_ref(), request);
            return (projection::Indices::All(0), None);
        };
        let count = catalog.rows.len();
        let row = catalog.rows.get(self.selected.min(count.saturating_sub(1)));
        let detail = row.and_then(|row| {
            request.selected = Some(row.id.clone());
            if self.show_history {
                request.history_offset = Some(self.remote_detail_offset);
            } else if section == KnowledgeSection::Confessions && self.remote_detail_offset != 0 {
                request.related_offset = Some(self.remote_detail_offset);
            }
            if let Some((key, page)) = &remote.detail
                && key == &request
            {
                Some(page.clone())
            } else {
                remote.read(self.control_tx.as_ref(), request);
                None
            }
        });
        (projection::Indices::All(count), detail)
    }

    pub(super) fn remote_action(&mut self, name: &str) {
        use atman_proto::knowledge::KnowledgeFields;
        let mut state = self.state.lock().unwrap();
        let Some(remote) = &mut state.remote else {
            return;
        };
        let catalog = self
            .displayed_catalog
            .as_ref()
            .zip(remote.catalog.as_ref())
            .filter(|(shown, current)| Arc::ptr_eq(shown, current))
            .map(|(catalog, _)| catalog.clone());
        let detail = catalog
            .as_ref()
            .and_then(|catalog| catalog.rows.get(self.selected))
            .and_then(|row| {
                remote
                    .detail
                    .as_ref()
                    .filter(|(_, page)| page.selected.as_deref() == Some(row.id.as_str()))
            })
            .map(|(_, page)| page.clone());
        if name == "Refresh" && remote.pending.is_none() && remote.saving.is_none() {
            remote.refresh();
            return;
        }
        if remote.pending.is_some() || remote.saving.is_some() {
            return;
        }
        let write = match name {
            "Edit" => {
                if let Some(page) = &detail
                    && let Some(confession) = &page.confession
                    && let Some(fields) = &confession.fields
                    && let Some(scope) = remote.scope(page)
                {
                    self.edit = Some(EditState::fields(
                        MemoryId(confession.id),
                        confession.revision,
                        [
                            &fields.trigger,
                            &fields.rule_violated,
                            &fields.what_i_did,
                            &fields.why,
                            &fields.mitigation,
                        ],
                        Some(scope),
                    ));
                }
                return;
            }
            "Archive" => {
                if let Some(page) = &detail
                    && let Some(confession) = &page.confession
                    && let Some(scope) = remote.scope(page)
                    && let Some(row) = catalog
                        .as_ref()
                        .and_then(|page| page.rows.get(self.selected))
                {
                    self.archive_confirm = Some(ArchiveConfirm {
                        id: MemoryId(confession.id),
                        base_revision: confession.revision,
                        trigger: row.title.as_str().into(),
                        scope: Some(scope),
                    });
                    self.detail_open = self.compact;
                    self.detail_scroll = 0;
                }
                return;
            }
            "History" => {
                self.show_history = !self.show_history;
                self.detail_open = self.compact;
                self.detail_scroll = 0;
                self.remote_detail_offset = 0;
                return;
            }
            "Previous" | "Next" => {
                if let Some(page) = catalog {
                    self.remote_offset = if name == "Previous" {
                        page.offset.saturating_sub(48)
                    } else {
                        let next = page.offset + page.rows.len();
                        if next >= page.total || page.rows.is_empty() {
                            return;
                        }
                        next
                    };
                    self.selected = 0;
                    self.scroll = 0;
                    self.detail_scroll = 0;
                    self.show_history = false;
                    self.remote_detail_offset = 0;
                }
                return;
            }
            "Earlier detail" | "More detail" => {
                if let Some(page) = detail {
                    let bounds = if self.show_history {
                        page.history
                            .as_ref()
                            .map(|h| (h.offset, h.entries.len(), h.total, 8))
                    } else {
                        page.confession
                            .as_ref()
                            .and_then(|c| c.related.as_ref())
                            .map(|r| (r.offset, r.rows.len(), r.total, 24))
                    };
                    if let Some((offset, count, total, size)) = bounds {
                        if name == "Earlier detail" {
                            self.remote_detail_offset = offset.saturating_sub(size);
                        } else if offset + count < total {
                            self.remote_detail_offset = offset + count;
                        }
                        self.detail_scroll = 0;
                    }
                }
                return;
            }
            "Reload" => catalog
                .as_ref()
                .and_then(|page| remote.scope(page))
                .map(|scope| (scope, KnowledgeChange::ReloadRules, Edit::Reload)),
            "Confirm Archive" => self.archive_confirm.take().and_then(|confirmation| {
                Some((
                    confirmation.scope?,
                    KnowledgeChange::Archive {
                        id: confirmation.id.0,
                        revision: confirmation.base_revision,
                    },
                    Edit::Archive,
                ))
            }),
            "Cancel Archive" => {
                self.archive_confirm = None;
                return;
            }
            "Save" => self.edit.as_ref().and_then(|edit| {
                let fields = edit.values();
                Some((
                    edit.scope.clone()?,
                    KnowledgeChange::Revise {
                        id: edit.id.0,
                        revision: edit.revision,
                        fields: KnowledgeFields {
                            trigger: fields.trigger,
                            rule_violated: fields.rule_violated,
                            what_i_did: fields.what_i_did,
                            why: fields.why,
                            mitigation: fields.mitigation,
                        },
                    },
                    Edit::Revise(edit.id.0),
                ))
            }),
            "Cancel" => {
                self.edit = None;
                return;
            }
            _ => return,
        };
        if let Some((scope, change, edit)) = write {
            if let Some(ticket) = scope.save(self.control_tx.as_ref(), change) {
                if let Edit::Revise(_) = edit
                    && let Some(draft) = &mut self.edit
                {
                    draft.saving = true;
                    state.saved_id = None;
                    state.failed_save_id = None;
                } else if matches!(edit, Edit::Archive) {
                    state.archiving = true;
                }
                state.message = "Saving on Host…".into();
                state.remote.as_mut().unwrap().saving = Some((ticket, edit));
            } else {
                state.message = "Host connection unavailable".into();
            }
        }
    }
}
