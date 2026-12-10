//! Retained process logs live in the Fork's original publication, independent of message pagination.

use super::*;
use atman_proto::{
    conversation::{ConversationInheritedLogCursor, ConversationLogLocator},
    flows::FlowAddress,
    history::HistoryHead as WireHead,
};

pub(super) struct Directory {
    flow: FlowAddress,
    head: WireHead,
    row: u64,
    next: Option<ConversationInheritedLogCursor>,
    pending: Option<ControlTicket>,
}

struct Batch {
    calls: Vec<ToolCallView>,
    targets: Vec<(String, ToolOutputTarget)>,
    next: Option<ConversationInheritedLogCursor>,
}

impl Batch {
    fn read(
        page: &ConversationPage,
        after: Option<&ConversationInheritedLogCursor>,
    ) -> Option<Self> {
        let logs = page.inherited_logs.as_ref()?;
        let first = &logs.entries.first()?.receipt;
        let digest = logs.publication_digest.as_ref()?;
        let start = after.map_or(0, |cursor| cursor.offset);
        if page.flow != page.source.flow
            || !covers(&page.source.cursor, first)
            || after.is_some_and(|cursor| {
                &cursor.activation != first || &cursor.publication_digest != digest
            })
            || logs.truncated != logs.next.is_some()
            || logs.next.as_ref().is_some_and(|cursor| {
                &cursor.activation != first
                    || &cursor.publication_digest != digest
                    || start.checked_add(logs.entries.len()) != Some(cursor.offset)
            })
        {
            return None;
        }

        let mut calls = Vec::with_capacity(logs.entries.len());
        let mut targets = Vec::with_capacity(logs.entries.len());
        for (index, entry) in logs.entries.iter().enumerate() {
            if &entry.receipt != first
                || entry.record.commit != first.sequence
                || start.checked_add(index) != Some(entry.record.item)
            {
                return None;
            }
            let key = format!(
                "inherited-log:{}:{}:{}",
                entry.record.commit, entry.record.fact, entry.record.item
            );
            let label = format!("Inherited log · {}", entry.handle);
            let source = format!(
                "{}/{}",
                entry.original.session_id.0, entry.original.instance_id
            );
            let mut call = tool(key.clone(), "Process log".into(), Some(&label), None);
            call.status = ToolCallStatus::Ok;
            call.detail = Some(Arc::new(OutputItem::FsDetail {
                view: crate::app::FsDetail::Raw {
                    tool: label,
                    path: Some(source),
                    content: String::new(),
                    is_error: false,
                },
                expanded: false,
            }));
            calls.push(call);
            targets.push((
                key,
                ToolOutputTarget {
                    source: ToolOutputSource::Log(ConversationLogLocator {
                        source: page.source.clone(),
                        head: page.head.clone(),
                        receipt: entry.receipt.clone(),
                        record: entry.record,
                    }),
                    bytes: Some(entry.bytes),
                    failed: false,
                    tool_meta: None,
                },
            ));
        }
        Some(Self {
            calls,
            targets,
            next: logs.next.clone(),
        })
    }
}

impl FlowViewModel {
    pub(super) fn install_first_inherited_logs(&mut self, page: &ConversationPage) {
        let Some(batch) = Batch::read(page, None) else {
            return;
        };
        self.document
            .push(OutputItem::ToolDispatch { calls: batch.calls });
        self.remote.tool_outputs.extend(batch.targets);
        let row = self.document.revisions().last().expect("new log row").id;
        self.remote.inherited = Some(Directory {
            flow: page.flow.clone(),
            head: page.head.clone(),
            row,
            next: batch.next,
            pending: None,
        });
    }

    pub(super) fn read_inherited_logs(&mut self, control: &crate::ControlSender) -> bool {
        let Some(directory) = &mut self.remote.inherited else {
            return false;
        };
        let Some(cursor) = directory
            .next
            .as_ref()
            .filter(|_| directory.pending.is_none())
        else {
            return false;
        };
        if let Ok(Some(ticket)) =
            control.send_tracked(crate::TuiControl::ReadInheritedLogs(cursor.clone()))
        {
            directory.pending = Some(ticket);
            return true;
        }
        false
    }

    pub(crate) fn install_inherited_log_page(
        &mut self,
        ticket: Option<&ControlTicket>,
        result: Result<ConversationPage, String>,
    ) -> Result<bool, String> {
        let Some(directory) = self.remote.inherited.as_mut().filter(|directory| {
            directory.pending.is_some() && directory.pending.as_ref() == ticket
        }) else {
            return Ok(false);
        };
        directory.pending = None;
        let page = result?;
        if page.flow != directory.flow || page.head != directory.head {
            return Err("The inherited log directory changed. Reload the conversation.".into());
        }
        let batch = Batch::read(&page, directory.next.as_ref())
            .ok_or("The Host returned a different log directory page")?;
        let Some(index) = self
            .document
            .revisions()
            .iter()
            .position(|revision| revision.id == directory.row)
        else {
            return Ok(false);
        };
        let changed = self
            .document
            .mutate(index, OutputMutation::Semantic, |item| {
                let OutputItem::ToolDispatch { calls } = item else {
                    return false;
                };
                calls.extend(batch.calls);
                true
            });
        if changed {
            self.remote.tool_outputs.extend(batch.targets);
            directory.next = batch.next;
        }
        Ok(changed)
    }
}
