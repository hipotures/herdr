//! A local MC has its own PTY, independent of the server's pane process.
//! The client loop is the only owner of the clipboard and pane projection.
use super::{
    endpoint::{ClientEndpointId, EndpointCatalog},
    ClientLoopEvent,
};
use crate::{
    layout::PaneId,
    pane::{GhosttyPaneTerminal, PaneTerminal},
    platform::mc::{Action, Entry, Window},
    pty::actor::{PtyIoActor, PtyIoActorConfig, PtyIoActorHandle, PtyReadResult},
};
use std::io;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use tokio::sync::{mpsc, oneshot};

pub(super) struct Launch {
    pub id: PaneId,
    pub endpoint: ClientEndpointId,
    pub cwd: Option<String>,
    pub size: (u16, u16),
}

pub(super) enum Message {
    Request(Action, oneshot::Sender<Result<Vec<Entry>, String>>),
    Ready(PaneId, Box<Session>),
    Draw(PaneId),
    Finished(PaneId, Result<(), String>),
}

pub(super) struct Session {
    pub terminal: Arc<PaneTerminal>,
    pub server: bool,
    pub size: (u16, u16),
    io: PtyIoActorHandle,
    queued: Arc<AtomicBool>,
}

impl Drop for Session {
    fn drop(&mut self) {
        // Closing this master hangs up only the locally spawned MC.
        self.io.shutdown();
    }
}

impl Session {
    pub fn acknowledge(&self) {
        self.queued.store(false, Ordering::Release);
    }

    pub fn write(&self, bytes: impl Into<bytes::Bytes>) {
        let bytes = bytes.into();
        if !bytes.is_empty() && self.io.try_write_user_input(bytes).is_err() {
            tracing::warn!("MC terminal input queue unavailable");
        }
    }

    pub fn resize(&mut self, cols: u16, rows: u16) {
        if self.size != (cols, rows) {
            self.size = (cols, rows);
            let replies = self.terminal.resize(rows, cols, 0, 0);
            self.io.resize(rows, cols, 0, 0, replies);
        }
    }
}

type Started = (
    Window,
    Box<Session>,
    oneshot::Receiver<io::Result<portable_pty::ExitStatus>>,
);

fn start(
    request: Launch,
    target: Option<String>,
    events: mpsc::Sender<ClientLoopEvent>,
) -> io::Result<Started> {
    let Launch { id, cwd, size, .. } = request;
    let (cols, rows) = size;
    let (writer, _) = mpsc::channel(1);
    let emulator = crate::ghostty::Terminal::new(cols, rows, 0)
        .map_err(|e| io::Error::other(e.to_string()))?;
    let terminal = Arc::new(PaneTerminal::new(GhosttyPaneTerminal::new(
        emulator,
        writer.clone(),
    )?));
    let (window, pty) = Window::open(rows, cols, cwd, target)?;
    let (done, exit) = oneshot::channel();
    if let Err((mut child, err)) =
        crate::thread_spawn::spawn_named_with("mc-wait", pty.child, move |mut child| {
            let _ = done.send(child.wait());
        })
    {
        drop(pty.master_fd);
        let _ = child.wait();
        return Err(err);
    }
    let reader = terminal.clone();
    // Coalesce bursts until the client consumes the corresponding draw event.
    // Ready will paint everything read during startup.
    let queued = Arc::new(AtomicBool::new(true));
    let pending = queued.clone();
    let io = PtyIoActor::spawn(PtyIoActorConfig {
        pane_id: id.raw(),
        master_fd: pty.master_fd,
        initially_quiesced: false,
        on_read: Box::new(move |bytes| {
            let result = reader.process_pty_bytes(id, 0, bytes, &writer);
            if result.request_render && !pending.swap(true, Ordering::AcqRel) {
                let _ = events.blocking_send(ClientLoopEvent::Mc(Message::Draw(id)));
            }
            PtyReadResult {
                terminal_responses: result.terminal_responses,
            }
        }),
        on_reader_exit: None,
    })?;
    let session = Session {
        terminal,
        server: window.server,
        size,
        io,
        queued,
    };
    Ok((window, Box::new(session), exit))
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
    let id = request.id;
    tokio::spawn(async move {
        let reader = events.clone();
        let result = async {
            let (window, session, exit) =
                tokio::task::spawn_blocking(move || start(request, target, reader))
                    .await
                    .map_err(io::Error::other)??;
            if events
                .send(ClientLoopEvent::Mc(Message::Ready(id, session)))
                .await
                .is_err()
            {
                return Ok(());
            }
            tokio::select! {
                status = exit => {
                    let status = status.map_err(io::Error::other)??;
                    if status.success() {
                        Ok(())
                    } else {
                        Err(io::Error::other(format!("MC {status}")))
                    }
                }
                served = window.serve(|action| async {
                    let (tx, rx) = oneshot::channel();
                    events.send(ClientLoopEvent::Mc(Message::Request(action, tx)))
                        .await.map_err(|_| "Herdr disconnected")?;
                    rx.await.map_err(|_| "Herdr disconnected")?
                }, events.closed()) => served,
            }
        }
        .await;
        let _ = events
            .send(ClientLoopEvent::Mc(Message::Finished(
                id,
                result.map_err(|e| e.to_string()),
            )))
            .await;
    });
}
