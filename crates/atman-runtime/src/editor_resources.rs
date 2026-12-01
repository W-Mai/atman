//! An editor may serve file buffers and approved direct processes for one Session.

use std::{path::Path, sync::Arc};

use crate::{RuntimeError, tool::BoxFut};

pub trait EditorResources: Send + Sync {
    /// `None` means this editor does not provide reads for the supplied path.
    fn read_text<'a>(&'a self, path: &'a Path) -> BoxFut<'a, Result<Option<String>, RuntimeError>>;

    fn can_write_text(&self, path: &Path) -> bool;

    /// `false` means no editor write was attempted. An error must not be retried locally.
    fn write_text<'a>(
        &'a self,
        path: &'a Path,
        content: &'a str,
    ) -> BoxFut<'a, Result<bool, RuntimeError>>;

    fn can_run_terminal(&self, cwd: &Path) -> bool;

    /// Call only after the original tool authorizes direct process execution.
    fn create_terminal<'a>(
        &'a self,
        cwd: &'a Path,
        argv: &'a [String],
        output_byte_limit: u64,
    ) -> BoxFut<'a, Result<Arc<dyn EditorTerminal>, RuntimeError>>;
}

pub struct EditorTerminalOutput {
    pub output: String,
    pub truncated: bool,
}

pub trait EditorTerminal: Send + Sync {
    fn output(&self) -> BoxFut<'_, Result<EditorTerminalOutput, RuntimeError>>;
    fn wait(&self) -> BoxFut<'_, Result<i32, RuntimeError>>;
    fn kill(&self) -> BoxFut<'_, Result<(), RuntimeError>>;
    fn release(&self) -> BoxFut<'_, Result<(), RuntimeError>>;
}
