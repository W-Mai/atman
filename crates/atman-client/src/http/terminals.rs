use atman_proto::{methods::Method, terminals::*};

use super::HttpClient;
use crate::{ClientError, Result, flow_identity};

impl HttpClient {
    pub async fn terminals(&self, request: &TerminalQuery) -> Result<TerminalDirectory> {
        flow_identity(&request.flow)?;
        let result: TerminalDirectory = self.typed(Method::FlowTerminals, request).await?;
        let valid = result.flow == request.flow
            && result.offset == request.offset
            && result.tasks.len() <= 32
            && result.tasks.len() <= result.total.saturating_sub(result.offset)
            && result.tasks.iter().all(|task| !task.id.is_nil());
        valid.then_some(result).ok_or(ClientError::ResponseSource)
    }

    pub async fn terminal_screen(&self, request: &TerminalScreenQuery) -> Result<TerminalFrame> {
        flow_identity(&request.flow)?;
        let result: TerminalFrame = self.typed(Method::FlowTerminalScreen, request).await?;
        let valid = result.flow == request.flow
            && result.task.id == request.task
            && !result.revision.is_empty()
            && result.top == request.top.min(result.rows.saturating_sub(1))
            && result.left == request.left.min(result.cols.saturating_sub(1))
            && result.lines.as_ref().map_or_else(
                || request.known.as_ref() == Some(&result.revision),
                |lines| {
                    lines.len() <= usize::from(result.rows.saturating_sub(result.top).min(64))
                        && lines.iter().all(|line| {
                            line.iter()
                                .map(|run| usize::from(run.columns))
                                .sum::<usize>()
                                <= usize::from(result.cols.saturating_sub(result.left).min(160))
                        })
                },
            );
        valid.then_some(result).ok_or(ClientError::ResponseSource)
    }

    pub async fn resize_terminal(&self, request: &TerminalSize) -> Result<()> {
        flow_identity(&request.flow)?;
        let result: TerminalSize = self.typed(Method::FlowTerminalResize, request).await?;
        if result.flow != request.flow
            || result.task != request.task
            || result.rows != request.rows
            || result.cols != request.cols
        {
            return Err(ClientError::ResponseSource);
        }
        Ok(())
    }
}
