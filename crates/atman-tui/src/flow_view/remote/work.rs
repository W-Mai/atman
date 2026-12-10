use super::*;
use atman_proto::conversation::{ConversationDiffLocator, ConversationLogLocator};
use std::iter::Peekable;

pub(super) struct Row {
    key: String,
    record: (u64, usize, usize),
    title: String,
    target: ToolOutputTarget,
}

impl Row {
    pub(super) fn changed_since(&self, outputs: &HashMap<String, ToolOutputTarget>) -> bool {
        let Some(previous) = outputs.get(&self.key) else {
            return true;
        };
        matches!(
            (&self.target.source, &previous.source),
            (ToolOutputSource::Log(next), ToolOutputSource::Log(previous))
                if next.receipt.sequence > previous.receipt.sequence
        )
    }
}

pub(super) fn rows(page: &ConversationPage) -> Vec<Row> {
    let mut rows = Vec::new();
    for source in page.work_diffs.iter().flat_map(|work| &work.entries) {
        let record = source.record;
        if !covers(&page.source.cursor, &source.receipt) || record.commit != source.receipt.sequence
        {
            continue;
        }
        let title = source.title.clone();
        rows.push(Row {
            key: format!("diff:{}:{}:{}", record.commit, record.fact, record.item),
            record: (record.commit, record.fact, record.item),
            title: title.clone(),
            target: ToolOutputTarget {
                source: ToolOutputSource::Diff {
                    locator: ConversationDiffLocator {
                        source: page.source.clone(),
                        head: page.head.clone(),
                        receipt: source.receipt.clone(),
                        record,
                    },
                    title,
                },
                bytes: None,
                failed: false,
                tool_meta: None,
            },
        });
    }
    let mut logs = HashMap::new();
    for source in page.work_logs.iter().flat_map(|work| &work.entries) {
        let record = source.record;
        if !covers(&page.source.cursor, &source.receipt) || record.commit != source.receipt.sequence
        {
            continue;
        }
        let key = format!("log:{}:{}", source.lease.run, source.handle);
        let row = Row {
            key: key.clone(),
            record: (record.commit, record.fact, record.item),
            title: format!("Process log · {}", source.handle),
            target: ToolOutputTarget {
                source: ToolOutputSource::Log(ConversationLogLocator {
                    source: page.source.clone(),
                    head: page.head.clone(),
                    receipt: source.receipt.clone(),
                    record,
                }),
                bytes: source.bytes.and_then(|value| usize::try_from(value).ok()),
                failed: false,
                tool_meta: None,
            },
        };
        if logs
            .get(&key)
            .is_none_or(|previous: &Row| row.record > previous.record)
        {
            logs.insert(key, row);
        }
    }
    rows.extend(logs.into_values());
    rows.sort_by_key(|row| row.record);
    rows
}

impl FlowViewModel {
    pub(super) fn install_work_before(
        &mut self,
        work: &mut Peekable<impl Iterator<Item = Row>>,
        item: ConversationItemId,
    ) {
        while let Some(row) = work.next_if(|row| row.record <= (item.commit, item.fact, item.item))
        {
            self.install_work(row);
        }
    }

    pub(super) fn install_work(&mut self, row: Row) {
        if !row.changed_since(&self.remote.tool_outputs) {
            return;
        }
        let (name, label, detail) = match &row.target.source {
            ToolOutputSource::Diff { .. } => (
                "Diff",
                row.title.as_str(),
                OutputItem::DiffPreview {
                    title: row.title.clone(),
                    old_content: None,
                    new_content: None,
                    unified_diff: None,
                    expanded: false,
                },
            ),
            _ => (
                "Process log",
                "Process log",
                OutputItem::FsDetail {
                    view: crate::app::FsDetail::Raw {
                        tool: row.title.clone(),
                        path: None,
                        content: String::new(),
                        is_error: false,
                    },
                    expanded: false,
                },
            ),
        };
        let key = row.key;
        if self
            .remote
            .tool_outputs
            .insert(key.clone(), row.target)
            .is_none()
        {
            let mut call = tool(key, name.into(), Some(label), None);
            call.status = ToolCallStatus::Ok;
            call.detail = Some(Arc::new(detail));
            self.push(OutputItem::ToolDispatch { calls: vec![call] });
        }
    }
}
