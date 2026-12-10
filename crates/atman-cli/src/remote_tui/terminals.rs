use std::{collections::HashMap, sync::Arc, time::Duration};

use anyhow::{Context, Result, ensure};
use atman_client::HttpClient;
use atman_proto::{
    flows::FlowAddress,
    terminals::{TerminalQuery, TerminalScreenQuery, TerminalSize},
};
use atman_tui::{
    RemoteConversation, RemoteLive,
    remote_terminal::{RemoteTerminal, RemoteTerminals},
};
use futures::StreamExt;
use tokio::sync::watch;

pub(super) async fn observe(
    mut clients: watch::Receiver<HttpClient>,
    mut conversation: watch::Receiver<Arc<RemoteConversation>>,
    live: watch::Sender<RemoteLive>,
    wake: Arc<tokio::sync::Notify>,
) {
    loop {
        let client = clients.borrow_and_update().clone();
        live.send_if_modified(|snapshot| snapshot.terminals.take().is_some());
        tokio::select! {
            biased;
            _ = live.closed() => return,
            changed = clients.changed() => if changed.is_err() { return; },
            _ = read(&client, &mut conversation, &live, &wake) => return,
        }
    }
}

async fn read(
    client: &HttpClient,
    conversation: &mut watch::Receiver<Arc<RemoteConversation>>,
    live: &watch::Sender<RemoteLive>,
    wake: &tokio::sync::Notify,
) {
    let Some(generation) = client.host_generation() else {
        return;
    };
    let mut known = HashMap::<_, Arc<RemoteTerminal>>::new();
    loop {
        let current = conversation.borrow_and_update().clone();
        let mut active =
            current.turn_active || known.values().any(|terminal| !terminal.task.finished);
        if current.disconnected.is_none()
            && current.generation == generation
            && let Ok(directory) = client
                .terminals(&TerminalQuery {
                    flow: current.page.flow.clone(),
                    offset: 0,
                })
                .await
        {
            let previous = &known;
            let flow = &current.page.flow;
            let tasks = futures::stream::iter(directory.tasks.into_iter().rev())
                .map(|task| async move {
                    let old = previous.get(&task.id);
                    if let Some(old) = old
                        && task.finished
                        && old.task == task
                    {
                        return Some(old.clone());
                    }
                    let frame = client
                        .terminal_screen(&TerminalScreenQuery {
                            flow: flow.clone(),
                            task: task.id,
                            top: 0,
                            left: 0,
                            known: old.map(|terminal| terminal.revision.clone()),
                        })
                        .await;
                    let Ok(frame) = frame else {
                        return old.cloned();
                    };
                    if let Some(old) = old
                        && old.revision == frame.revision
                        && old.task == frame.task
                        && old.exit_code == frame.exit_code
                    {
                        return Some(old.clone());
                    }
                    RemoteTerminal::from_frame(frame, old.map(Arc::as_ref)).map(Arc::new)
                })
                .buffered(4)
                .filter_map(std::future::ready)
                .collect::<Vec<_>>()
                .await;
            active |= tasks.iter().any(|terminal| !terminal.task.finished);
            if known.len() != tasks.len()
                || tasks.iter().any(|terminal| {
                    known
                        .get(&terminal.task.id)
                        .is_none_or(|old| !Arc::ptr_eq(old, terminal))
                })
            {
                known = tasks
                    .iter()
                    .map(|terminal| (terminal.task.id, terminal.clone()))
                    .collect();
                live.send_modify(|snapshot| {
                    snapshot.terminals = Some(Arc::new(RemoteTerminals {
                        generation: generation.into(),
                        tasks,
                    }));
                });
            }
        }
        tokio::select! {
            changed = conversation.changed() => if changed.is_err() { return; },
            _ = wake.notified(), if active && current.disconnected.is_none() => {},
            _ = tokio::time::sleep(Duration::from_millis(200)), if active && current.disconnected.is_none() => {},
        }
    }
}

pub(super) async fn resize(
    client: &HttpClient,
    flow: &FlowAddress,
    handle: &str,
    rows: u16,
    cols: u16,
) -> Result<()> {
    let (generation, task) = handle
        .rsplit_once(':')
        .context("Invalid remote Terminal handle")?;
    ensure!(
        client.host_generation() == Some(generation),
        "Terminal belongs to a retired Host connection"
    );
    client
        .resize_terminal(&TerminalSize {
            flow: flow.clone(),
            task: task.parse()?,
            rows: rows.min(64),
            cols: cols.min(160),
        })
        .await?;
    Ok(())
}
