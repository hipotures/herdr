//! Only the desktop client knows the live queue and the clicked machine.
use super::{
    endpoint::{ClientEndpointId, EndpointCatalog},
    ClientLoopEvent,
};
use crate::platform::mc::{Action, Entry, Panel, Window};
use tokio::sync::{mpsc, oneshot};

pub(super) struct Launch {
    pub endpoint: ClientEndpointId,
    pub panel: Panel,
    pub cwd: Option<String>,
}

pub(super) enum Message {
    Request(Action, oneshot::Sender<Result<Vec<Entry>, String>>),
    Error(String),
}

pub(super) fn launch(
    request: Launch,
    catalog: &EndpointCatalog,
    events: mpsc::Sender<ClientLoopEvent>,
) {
    let target = match &request.endpoint {
        ClientEndpointId::Local => None,
        ClientEndpointId::Ssh(id) => catalog
            .ssh
            .iter()
            .find(|p| p.enabled && &p.id == id)
            .map(|p| p.target.clone()),
    };
    tokio::spawn(async move {
        let session =
            tokio::task::spawn_blocking(move || Window::open(request.panel, request.cwd, target))
                .await;
        let result = match session {
            Ok(Ok(window)) => {
                window
                    .serve(
                        |action| async {
                            let (tx, rx) = oneshot::channel();
                            events
                                .send(ClientLoopEvent::Mc(Message::Request(action, tx)))
                                .await
                                .map_err(|_| "Herdr disconnected")?;
                            rx.await.map_err(|_| "Herdr disconnected")?
                        },
                        events.closed(),
                    )
                    .await
            }
            Ok(Err(err)) => Err(err),
            Err(err) => Err(std::io::Error::other(err)),
        };
        if let Err(e) = result {
            let _ = events
                .send(ClientLoopEvent::Mc(Message::Error(format!("MC: {e}"))))
                .await;
        }
    });
}
