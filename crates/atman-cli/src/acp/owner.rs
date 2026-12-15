//! Route only the resumed ACP Session to its existing writer. The outer
//! connection can still manage independent local Sessions.
use std::{collections::HashMap, path::Path, sync::Arc, time::Duration};

use agent_client_protocol::{
    Agent, Builder, ByteStreams, Client, ConnectionTo, Dispatch, Error, HandleDispatchFrom,
    Handled, UntypedMessage,
};
use tokio::sync::mpsc;
use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};
use uuid::Uuid;

use super::{State, child_session_owner, runtime_error, takeover};

pub(super) struct Router {
    state: Arc<State>,
    initialize: Option<UntypedMessage>,
    routes: HashMap<Uuid, mpsc::Sender<Dispatch>>,
}

impl Router {
    pub(super) fn new(state: Arc<State>) -> Self {
        Self {
            state,
            initialize: None,
            routes: HashMap::new(),
        }
    }
}

impl HandleDispatchFrom<Client> for Router {
    fn describe_chain(&self) -> impl std::fmt::Debug {
        "ACP Session owner"
    }

    async fn handle_dispatch_from(
        &mut self,
        message: Dispatch,
        editor: ConnectionTo<Client>,
    ) -> Result<Handled<Dispatch>, Error> {
        let pass = |message| {
            Ok(Handled::No {
                message,
                retry: false,
            })
        };
        if self.state.host.is_native() {
            return pass(message);
        }
        let Some(payload) = message.message() else {
            return pass(message);
        };
        if payload.method == "initialize" {
            self.initialize.get_or_insert_with(|| payload.clone());
            return pass(message);
        }
        if payload.method == "auth/logout" {
            self.routes.clear();
        }
        if !payload.method.starts_with("session/") || payload.method == "session/new" {
            return pass(message);
        }
        let Some(session) = payload.params.get("sessionId").and_then(|v| v.as_str()) else {
            return pass(message);
        };
        let Some(id) = Uuid::parse_str(session)
            .ok()
            .or_else(|| child_session_owner(session))
        else {
            return pass(message);
        };
        self.routes.retain(|_, tx| !tx.is_closed());
        if let Some(tx) = self.routes.get(&id) {
            self.state.check_auth()?;
            tx.try_send(message).map_err(|error| match error {
                mpsc::error::TrySendError::Closed(_) => super::session_not_found(id),
                mpsc::error::TrySendError::Full(_) => runtime_error("ACP Session queue is full"),
            })?;
            return Ok(Handled::Yes);
        }
        if !matches!(payload.method.as_str(), "session/resume" | "session/load")
            || !matches!(message, Dispatch::Request(..))
            || child_session_owner(session).is_some()
        {
            return pass(message);
        }
        self.state.check_auth()?;
        let Some(initialize) = &self.initialize else {
            return pass(message);
        };
        let Some(cwd) = payload.params.get("cwd").and_then(|value| value.as_str()) else {
            return pass(message);
        };
        let Some(socket) = takeover::resume(&self.state, id, Path::new(cwd))
            .await
            .map_err(runtime_error)?
        else {
            return pass(message);
        };
        let initialize = initialize.clone();
        let (tx, rx) = mpsc::channel(32);
        let client = editor.clone();
        editor.spawn(async move {
            if let Err(error) = relay(client, socket, initialize, message, rx).await {
                atman_runtime::notify!(warn, "ACP Session connection retired: {error}");
            }
            Ok(())
        })?;
        self.routes.insert(id, tx);
        Ok(Handled::Yes)
    }
}

struct ToEditor(ConnectionTo<Client>);

impl HandleDispatchFrom<Agent> for ToEditor {
    fn describe_chain(&self) -> impl std::fmt::Debug {
        "ACP editor"
    }

    async fn handle_dispatch_from(
        &mut self,
        message: Dispatch,
        _: ConnectionTo<Agent>,
    ) -> Result<Handled<Dispatch>, Error> {
        self.0.send_proxied_message(message)?;
        Ok(Handled::Yes)
    }
}

async fn relay(
    editor: ConnectionTo<Client>,
    socket: reqwest::Upgraded,
    initialize: UntypedMessage,
    first: Dispatch,
    mut rx: mpsc::Receiver<Dispatch>,
) -> Result<(), Error> {
    let Dispatch::Request(request, responder) = first else {
        unreachable!()
    };
    let (read, write) = tokio::io::split(socket);
    let transport = ByteStreams::new(write.compat_write(), read.compat());
    Builder::new_with(Client, ToEditor(editor))
        .connect_with(transport, async move |agent| {
            let version = initialize.params.get("protocolVersion").cloned();
            let result = match tokio::time::timeout(
                Duration::from_secs(10),
                agent.send_request(initialize).block_task(),
            )
            .await
            {
                Err(error) => Err(runtime_error(error)),
                Ok(Err(error)) => Err(error),
                Ok(Ok(reply)) if reply.get("protocolVersion") != version.as_ref() => Err(
                    super::invalid("ACP host negotiated a different protocol version"),
                ),
                Ok(Ok(_)) => {
                    agent
                        .prepare_request(request)
                        .forwarded_from(&responder)
                        .block_task()
                        .await
                }
            };
            if result.is_err() {
                rx.close();
                return responder.respond_with_result(result);
            }
            responder.respond_with_result(result)?;
            while let Some(message) = rx.recv().await {
                match message {
                    Dispatch::Request(request, responder) if request.method == "session/close" => {
                        let result = agent
                            .prepare_request(request)
                            .forwarded_from(&responder)
                            .block_task()
                            .await;
                        if result.is_ok() {
                            rx.close();
                            return responder.respond_with_result(result);
                        }
                        responder.respond_with_result(result)?;
                    }
                    other => agent.send_proxied_message(other)?,
                }
            }
            Ok(())
        })
        .await
}
