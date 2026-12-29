//! Desktop downloads are opt-in. Stream ownership follows one active transport
//! generation. Disk I/O, digest verification and clipboard tools stay off the UI.

use std::{
    path::PathBuf,
    sync::{mpsc, Arc, Mutex},
    time::{Duration, Instant},
};

pub(crate) const RETRY_WINDOW: Duration = Duration::from_secs(60);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CopyRequest {
    pub(crate) paths: Vec<PathBuf>,
    pub(crate) action: FileAction,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FileAction {
    Copy,
    Zip,
    Download,
}

pub(crate) enum FileOutcome {
    Copied,
    Saved(PathBuf),
    Failed,
}

// The receive worker can outlive a change of endpoint. Serialize only the
// local clipboard writes, and let an explicit restore win over incoming files.
#[derive(Default)]
struct Clipboard {
    hold_until: Mutex<Option<Instant>>,
}

impl Clipboard {
    fn automatic(&self, now: Instant, write: impl FnOnce() -> bool) -> bool {
        let Ok(until) = self.hold_until.try_lock() else {
            return false;
        };
        until.is_none_or(|t| t <= now) && write()
    }

    fn explicit(&self, write: impl FnOnce() -> bool) -> bool {
        let mut until = self.hold_until.lock().unwrap_or_else(|e| e.into_inner());
        if !write() {
            return false;
        }
        *until = Some(Instant::now() + RETRY_WINDOW);
        true
    }
}

use super::endpoint::{ClientEndpointId, EndpointRegistry};
use super::ClientLoopEvent;
use crate::file_transfer::{
    browser::Stamp, receive::Receiver, FileAck, FilePart, ACK_KIND, CHUNK_BYTES, PART_KIND,
};
use crate::protocol::ClientMessage;

pub(super) fn enabled() -> bool {
    crate::platform::file_receive_supported()
        && std::env::var("HERDR_RECEIVE_FILES").is_ok_and(|value| value == "1")
}

#[derive(Clone)]
struct Source {
    id: ClientEndpointId,
    generation: u64,
}

impl Source {
    fn active(&self, endpoints: &EndpointRegistry) -> bool {
        endpoints.active_id() == &self.id
            && endpoints.active_surface_available()
            && endpoints.connection(&self.id).is_some_and(|connection| {
                connection.generation == self.generation
                    && connection.negotiation.supports_capability(PART_KIND)
            })
    }
}

#[derive(Default)]
pub(super) struct Inbox {
    clipboard: Arc<Clipboard>,
    worker: Option<(Source, mpsc::SyncSender<String>)>,
}

impl Inbox {
    pub(super) fn retain_active(&mut self, endpoints: &EndpointRegistry) {
        if self
            .worker
            .as_ref()
            .is_some_and(|(source, _)| !source.active(endpoints))
        {
            self.worker = None;
        }
    }

    pub(super) fn receive(
        &mut self,
        endpoints: &EndpointRegistry,
        id: ClientEndpointId,
        generation: u64,
        data: String,
        events: &tokio::sync::mpsc::Sender<ClientLoopEvent>,
    ) {
        let source = Source { id, generation };
        if !enabled() || !source.active(endpoints) || data.len() > CHUNK_BYTES * 2 {
            return;
        }

        self.retain_active(endpoints);
        if self.worker.is_none() {
            // The sender awaits an ACK after each part. A misbehaving peer
            // cannot grow the queue or block keyboard input.
            let (tx, rx) = mpsc::sync_channel(1);
            let owner = source.clone();
            let clipboard = self.clipboard.clone();
            let events = events.clone();
            if let Err(err) = crate::thread_spawn::spawn_named("file-receiver", move || {
                receive_files(owner, rx, events, &clipboard);
            }) {
                tracing::warn!(%err, "could not start desktop file receiver");
                return;
            }
            self.worker = Some((source, tx));
        }
        if let Some((_, tx)) = &self.worker {
            if let Err(mpsc::TrySendError::Disconnected(_)) = tx.try_send(data) {
                self.worker = None;
            }
        }
    }
}

fn receive_files(
    source: Source,
    rx: mpsc::Receiver<String>,
    events: tokio::sync::mpsc::Sender<ClientLoopEvent>,
    clipboard: &Clipboard,
) {
    // When idle there is no timer. A lost sender cannot leave a partial
    // file behind indefinitely while the endpoint stays connected.
    while let Ok(mut data) = rx.recv() {
        let mut receiver = Receiver::default();
        while let Ok(part) = serde_json::from_str::<FilePart>(&data) {
            if part.transfer_id.len() != 32 {
                break;
            }
            let result = receiver.accept(&part);
            let more = matches!(result, Ok(None));
            let (saved, error) = match result {
                Ok(saved) => (saved, None),
                Err(message) => (None, Some(message)),
            };
            let receipt = Receipt {
                pane_id: part.source_pane_id,
                source: source.clone(),
                ack: FileAck {
                    transfer_id: part.transfer_id,
                    index: part.index,
                    clipboard: saved.as_ref().is_some_and(|path| {
                        clipboard.automatic(Instant::now(), || {
                            crate::platform::write_clipboard_files(std::slice::from_ref(path))
                        })
                    }),
                    error,
                },
                saved: saved.map(|path| {
                    let stamp = path
                        .symlink_metadata()
                        .ok()
                        .filter(|m| m.is_file())
                        .map(|m| Stamp::new(&m));
                    (path, stamp)
                }),
            };
            if events
                .blocking_send(ClientLoopEvent::FileReceipt(receipt))
                .is_err()
            {
                return;
            }
            if !more {
                break;
            }
            match rx.recv_timeout(Duration::from_secs(15)) {
                Ok(next) => data = next,
                Err(_) => break,
            }
        }
    }
}

pub(super) struct Delivery {
    pub source: ClientEndpointId,
    pub pane_id: Option<String>,
    pub path: PathBuf,
    pub stamp: Option<Stamp>,
    pub copied: bool,
}

pub(super) struct Receipt {
    pane_id: Option<String>,
    source: Source,
    ack: FileAck,
    saved: Option<(PathBuf, Option<Stamp>)>,
}

impl Receipt {
    pub(super) fn acknowledge(self, endpoints: &mut EndpointRegistry) -> Option<Delivery> {
        if !endpoints.accepts(&self.source.id, self.source.generation) {
            return None;
        }
        endpoints.send_to(
            &self.source.id,
            &ClientMessage::EndpointControl {
                kind: ACK_KIND.into(),
                data: serde_json::to_string(&self.ack).ok()?,
            },
        );
        // Never send the desktop path to the remote peer.
        let (path, stamp) = self.saved.filter(|_| self.source.active(endpoints))?;
        Some(Delivery {
            source: self.source.id,
            pane_id: self.pane_id,
            path,
            stamp,
            copied: self.ack.clipboard,
        })
    }
}

pub(super) fn present_file_update(state: &mut super::ClientState) {
    if !state.presentation_frozen {
        let (width, height) = state.reported_size;
        if let Some(frame) = state
            .shell
            .as_mut()
            .and_then(|shell| shell.compose(width, height))
        {
            state.present_frame(frame);
        }
    }
}

/// Only the local, verified copy is eligible. A clipboard utility can block,
/// so keep it off the input loop even on a second copy.
impl Inbox {
    pub(super) fn restore(
        &self,
        request: CopyRequest,
        events: tokio::sync::mpsc::Sender<ClientLoopEvent>,
    ) -> Option<ClientLoopEvent> {
        let clipboard = self.clipboard.clone();
        crate::thread_spawn::spawn_named("file-clipboard", move || {
            if request.action == FileAction::Download {
                let result = match crate::platform::save_download(&request.paths[0]) {
                    Ok(path) => FileOutcome::Saved(path),
                    Err(err) => {
                        tracing::warn!(%err, "could not save download");
                        FileOutcome::Failed
                    }
                };
                let _ = events.blocking_send(ClientLoopEvent::FileRestored(result));
                return;
            }
            let copied = if request.action == FileAction::Zip {
                crate::platform::copy_file_zip(&request.paths, |zip| {
                    clipboard.explicit(|| {
                        crate::platform::write_clipboard_files(std::slice::from_ref(zip))
                    })
                })
                .unwrap_or_else(|err| {
                    tracing::warn!(%err, "could not prepare clipboard archive");
                    false
                })
            } else {
                request
                    .paths
                    .iter()
                    .all(|p| p.symlink_metadata().is_ok_and(|meta| meta.is_file()))
                    && clipboard.explicit(|| crate::platform::write_clipboard_files(&request.paths))
            };
            let _ = events.blocking_send(ClientLoopEvent::FileRestored(if copied {
                FileOutcome::Copied
            } else {
                FileOutcome::Failed
            }));
        })
        .err()
        .map(|err| {
            tracing::warn!(%err, "could not start desktop clipboard worker");
            ClientLoopEvent::FileRestored(FileOutcome::Failed)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::endpoint::{EndpointNegotiation, EndpointTransport, ProfileId};

    #[test]
    fn protected_clipboard_defers_arrivals_and_allows_explicit_retries() {
        let c = Clipboard::default();
        let now = Instant::now();
        assert!(!c.explicit(|| false));
        assert!(c.automatic(now, || true));
        assert!(c.explicit(|| {
            assert!(!c.automatic(now, || panic!("write in progress")));
            true
        }));
        let until = c.hold_until.lock().unwrap().unwrap();
        assert!(until >= now + RETRY_WINDOW);
        assert!(!c.automatic(until - Duration::from_secs(1), || panic!(
            "clipboard protected"
        )));
        assert!(c.automatic(until, || true));
        assert!(c.explicit(|| true));
    }

    struct Transport(mpsc::Sender<ClientMessage>);

    impl EndpointTransport for Transport {
        fn send(&mut self, message: &ClientMessage) -> std::io::Result<()> {
            self.0.send(message.clone()).map_err(std::io::Error::other)
        }
    }

    fn negotiated() -> EndpointNegotiation {
        EndpointNegotiation::new(Vec::new(), vec![PART_KIND.into()])
    }

    fn receipt(id: ClientEndpointId) -> Receipt {
        Receipt {
            source: Source { id, generation: 1 },
            pane_id: None,
            ack: FileAck {
                transfer_id: "a".repeat(32),
                index: 0,
                clipboard: true,
                error: None,
            },
            saved: Some(("/private/desktop/test.pdf".into(), None)),
        }
    }

    #[test]
    fn only_a_negotiated_active_surface_may_receive() {
        let (tx, _) = mpsc::channel();
        let mut endpoints =
            EndpointRegistry::new(Transport(tx.clone()), 1, EndpointNegotiation::default());
        let local = ClientEndpointId::Local;
        let source = receipt(local.clone()).source;
        assert!(!source.active(&endpoints));
        endpoints.insert(local.clone(), Transport(tx), 1, negotiated(), true);
        assert!(source.active(&endpoints));
        endpoints.freeze_input();
        assert!(!source.active(&endpoints));
        endpoints.unfreeze_input();
        endpoints.set_surface_active(&local, false);
        assert!(!source.active(&endpoints));
    }

    #[test]
    fn receipts_stay_on_original_connection_and_hide_paths() {
        let (tx, local) = mpsc::channel();
        let (other, ssh) = mpsc::channel();
        let mut endpoints = EndpointRegistry::new(Transport(tx.clone()), 1, negotiated());
        let remote = ClientEndpointId::Ssh(ProfileId::generate());
        endpoints.insert(remote.clone(), Transport(other), 1, negotiated(), true);
        assert!(endpoints.set_active(&remote));
        assert!(receipt(ClientEndpointId::Local)
            .acknowledge(&mut endpoints)
            .is_none());
        let ClientMessage::EndpointControl { kind, data } = local.try_recv().unwrap() else {
            panic!("expected receipt");
        };
        assert_eq!(kind, ACK_KIND);
        assert!(!data.contains("private"));
        assert!(serde_json::from_str::<FileAck>(&data).unwrap().clipboard);
        assert!(ssh.try_recv().is_err());

        endpoints.insert(
            ClientEndpointId::Local,
            Transport(tx),
            2,
            negotiated(),
            true,
        );
        assert!(receipt(ClientEndpointId::Local)
            .acknowledge(&mut endpoints)
            .is_none());
        assert!(local.try_recv().is_err());
    }

    #[test]
    fn rejected_parts_report_an_error_without_touching_disk() {
        let (tx, rx) = mpsc::sync_channel(1);
        let (events, mut replies) = tokio::sync::mpsc::channel(1);
        let part = FilePart {
            source_pane_id: None,
            transfer_id: "b".repeat(32),
            index: 0,
            name: "../a.md".into(),
            size: 0,
            data: String::new(),
            sha256: Some("0".repeat(64)),
        };
        tx.send(serde_json::to_string(&part).unwrap()).unwrap();
        drop(tx);
        receive_files(
            receipt(ClientEndpointId::Local).source,
            rx,
            events,
            &Clipboard::default(),
        );
        let ClientLoopEvent::FileReceipt(reply) = replies.try_recv().unwrap() else {
            panic!("missing file error");
        };
        assert_eq!(reply.ack.transfer_id, part.transfer_id);
        assert!(reply.ack.error.is_some());
        assert!(!reply.ack.clipboard);
        assert!(reply.saved.is_none());
    }
}
