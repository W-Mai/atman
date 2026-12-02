//! ACP v1 editor file buffers and terminal ownership.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use agent_client_protocol::{
    Client,
    v1::{ConnectionTo, schema},
};
use atman_runtime::{
    RuntimeError,
    editor_resources::{EditorResources, EditorTerminal, EditorTerminalOutput},
    tool::BoxFut,
};

pub(super) struct ResourceBridge {
    editor: ConnectionTo<Client>,
    session: schema::SessionId,
    cwd: PathBuf,
    fs: schema::FileSystemCapabilities,
    terminal: bool,
}

impl ResourceBridge {
    pub fn for_capabilities(
        editor: ConnectionTo<Client>,
        session: schema::SessionId,
        cwd: PathBuf,
        capabilities: &schema::ClientCapabilities,
    ) -> Option<Arc<dyn EditorResources>> {
        (capabilities.fs.read_text_file || capabilities.fs.write_text_file || capabilities.terminal)
            .then(|| {
                Arc::new(Self {
                    editor,
                    session,
                    cwd,
                    fs: capabilities.fs.clone(),
                    terminal: capabilities.terminal,
                }) as Arc<dyn EditorResources>
            })
    }

    fn in_project(&self, path: &Path) -> bool {
        path.is_absolute()
            && atman_runtime::fs_access::canonicalize_stable(path).starts_with(&self.cwd)
    }
}

impl EditorResources for ResourceBridge {
    fn read_text<'a>(&'a self, path: &'a Path) -> BoxFut<'a, Result<Option<String>, RuntimeError>> {
        Box::pin(async move {
            if !self.fs.read_text_file || !self.in_project(path) {
                return Ok(None);
            }
            let reply = self
                .editor
                .send_request(schema::ReadTextFileRequest::new(
                    self.session.clone(),
                    path.to_owned(),
                ))
                .block_task()
                .await
                .map_err(|error| rpc_failure("read file", error))?;
            Ok(Some(reply.content))
        })
    }

    fn can_write_text(&self, path: &Path) -> bool {
        self.fs.write_text_file && self.in_project(path)
    }

    fn write_text<'a>(
        &'a self,
        path: &'a Path,
        content: &'a str,
    ) -> BoxFut<'a, Result<bool, RuntimeError>> {
        Box::pin(async move {
            if !self.can_write_text(path) {
                return Ok(false);
            }
            self.editor
                .send_request(schema::WriteTextFileRequest::new(
                    self.session.clone(),
                    path.to_owned(),
                    content,
                ))
                .block_task()
                .await
                .map_err(|error| rpc_failure("write file", error))?;
            Ok(true)
        })
    }

    fn can_run_terminal(&self, cwd: &Path) -> bool {
        self.terminal && self.in_project(cwd)
    }

    fn create_terminal<'a>(
        &'a self,
        cwd: &'a Path,
        argv: &'a [String],
        output_byte_limit: u64,
    ) -> BoxFut<'a, Result<Arc<dyn EditorTerminal>, RuntimeError>> {
        Box::pin(async move {
            if !self.can_run_terminal(cwd) {
                return Err(RuntimeError::ToolFailed(
                    "Editor terminal is unavailable for this working directory".into(),
                ));
            }
            let Some((command, args)) = argv.split_first() else {
                return Err(RuntimeError::ToolFailed(
                    "Editor terminal requires a command".into(),
                ));
            };
            let request = schema::CreateTerminalRequest::new(self.session.clone(), command.clone())
                .args(args.to_vec())
                .cwd(cwd.to_owned())
                .output_byte_limit(output_byte_limit);
            let reply = self
                .editor
                .send_request(request)
                .block_task()
                .await
                .map_err(|error| rpc_failure("create terminal", error))?;
            Ok(Arc::new(Terminal {
                editor: self.editor.clone(),
                session: self.session.clone(),
                id: reply.terminal_id,
            }) as Arc<dyn EditorTerminal>)
        })
    }
}

struct Terminal {
    editor: ConnectionTo<Client>,
    session: schema::SessionId,
    id: schema::TerminalId,
}

impl EditorTerminal for Terminal {
    fn output(&self) -> BoxFut<'_, Result<EditorTerminalOutput, RuntimeError>> {
        Box::pin(async move {
            let reply = self
                .editor
                .send_request(schema::TerminalOutputRequest::new(
                    self.session.clone(),
                    self.id.clone(),
                ))
                .block_task()
                .await
                .map_err(|error| rpc_failure("read terminal output", error))?;
            Ok(EditorTerminalOutput {
                output: reply.output,
                truncated: reply.truncated,
            })
        })
    }

    fn wait(&self) -> BoxFut<'_, Result<i32, RuntimeError>> {
        Box::pin(async move {
            let reply = self
                .editor
                .send_request(schema::WaitForTerminalExitRequest::new(
                    self.session.clone(),
                    self.id.clone(),
                ))
                .block_task()
                .await
                .map_err(|error| rpc_failure("wait for terminal", error))?;
            Ok(reply
                .exit_status
                .exit_code
                .map_or(-1, |code| i32::try_from(code).unwrap_or(-1)))
        })
    }

    fn kill(&self) -> BoxFut<'_, Result<(), RuntimeError>> {
        Box::pin(async move {
            self.editor
                .send_request(schema::KillTerminalRequest::new(
                    self.session.clone(),
                    self.id.clone(),
                ))
                .block_task()
                .await
                .map_err(|error| rpc_failure("stop terminal", error))?;
            Ok(())
        })
    }

    fn release(&self) -> BoxFut<'_, Result<(), RuntimeError>> {
        Box::pin(async move {
            self.editor
                .send_request(schema::ReleaseTerminalRequest::new(
                    self.session.clone(),
                    self.id.clone(),
                ))
                .block_task()
                .await
                .map_err(|error| rpc_failure("release terminal", error))?;
            Ok(())
        })
    }
}

fn rpc_failure(operation: &str, error: agent_client_protocol::Error) -> RuntimeError {
    RuntimeError::ToolFailed(format!("Editor could not {operation} (ACP {})", error.code))
}
