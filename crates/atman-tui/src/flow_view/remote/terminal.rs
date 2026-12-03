use std::sync::Arc;

use super::{FlowViewModel, OutputItem, OutputMutation, RemoteConversation};
use crate::{
    app::TerminalViewMode,
    remote_terminal::{RemoteTerminal, RemoteTerminals},
};

impl FlowViewModel {
    pub(crate) fn sync_remote_terminals(
        &mut self,
        conversation: &RemoteConversation,
        terminals: Option<Arc<RemoteTerminals>>,
        document_changed: bool,
    ) -> bool {
        let Some(terminals) = terminals.filter(|terminals| {
            conversation.disconnected.is_none() && conversation.generation == terminals.generation
        }) else {
            return false;
        };
        if !document_changed
            && self
                .remote
                .terminals
                .as_ref()
                .is_some_and(|old| Arc::ptr_eq(old, &terminals))
        {
            return false;
        }
        let mut changed = false;
        for terminal in &terminals.tasks {
            let handle = format!("{}:{}", terminals.generation, terminal.task.id);
            let row = self
                .remote
                .terminal_rows
                .get(&terminal.task.id)
                .and_then(|id| self.document.index_by_id(*id))
                .filter(|index| self.document[*index].handle() == Some(handle.as_str()));
            if let Some(index) = row {
                changed |=
                    self.document
                        .mutate(index, OutputMutation::SemanticPreserveSource, |output| {
                            update(output, terminal, &handle)
                        });
                continue;
            }
            let call = terminal.task.call_key.as_deref().and_then(|key| {
                let tail = self.document.len().saturating_sub(self.remote.previews.len());
                let matches_call = |index| matches!(self.document.get(index), Some(OutputItem::ToolDispatch { calls }) if calls.iter().any(|call| call.id == key));
                self.remote.calls.get(key).copied().filter(|index| matches_call(*index))
                    .or_else(|| (tail..self.document.len()).rev().find(|index| matches_call(*index)))
                    .map(|index| (index, key))
            });
            if let Some((index, key)) = call {
                changed |=
                    self.document
                        .mutate(index, OutputMutation::SemanticPreserveSource, |output| {
                            let OutputItem::ToolDispatch { calls } = output else {
                                return false;
                            };
                            let Some(call) = calls.iter_mut().find(|call| call.id == key) else {
                                return false;
                            };
                            if let Some(detail) = &mut call.detail
                                && detail.handle() == Some(handle.as_str())
                            {
                                return update(Arc::make_mut(detail), terminal, &handle);
                            }
                            call.detail = Some(Arc::new(item(terminal, handle)));
                            true
                        });
                continue;
            }
            let index = self
                .document
                .len()
                .saturating_sub(self.remote.previews.len());
            self.document.push(item(terminal, handle));
            self.document.values[index..].rotate_right(1);
            self.document.revisions[index..].rotate_right(1);
            self.remote
                .terminal_rows
                .insert(terminal.task.id, self.document.revisions[index].id);
            changed = true;
        }
        self.remote.terminals = Some(terminals);
        changed
    }
}

fn item(terminal: &RemoteTerminal, handle: String) -> OutputItem {
    OutputItem::Terminal {
        handle,
        title: Some(terminal.title()),
        command: terminal.task.command.clone(),
        screen: (*terminal.screen).clone(),
        accumulated_bytes: Vec::new(),
        mode: TerminalViewMode::Capture,
        done: terminal.task.finished,
        expanded: false,
        scroll_offset: None,
    }
}

fn update(output: &mut OutputItem, terminal: &RemoteTerminal, handle: &str) -> bool {
    let OutputItem::Terminal {
        handle: current,
        title,
        command,
        screen,
        done,
        ..
    } = output
    else {
        return false;
    };
    let label = terminal.title();
    if current != handle
        || (title.as_ref() == Some(&label)
            && command == &terminal.task.command
            && screen == &*terminal.screen
            && *done == terminal.task.finished)
    {
        return false;
    }
    *title = Some(label);
    command.clone_from(&terminal.task.command);
    screen.clone_from(&terminal.screen);
    *done = terminal.task.finished;
    true
}
