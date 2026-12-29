//! Desktop downloads are opt-in. Stream ownership follows one active transport
//! generation. Disk I/O, digest verification and clipboard tools stay off the UI.

use std::{path::PathBuf, sync::mpsc, time::Duration};

use super::endpoint::{ClientEndpointId, EndpointRegistry};
use super::ClientLoopEvent;
use crate::file_transfer::{
    receive::Receiver, FileAck, FilePart, ACK_KIND, CHUNK_BYTES, PART_KIND,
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
            let events = events.clone();
            if let Err(err) = crate::thread_spawn::spawn_named("file-receiver", move || {
                receive_files(owner, rx, events);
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
                source: source.clone(),
                ack: FileAck {
                    transfer_id: part.transfer_id,
                    index: part.index,
                    clipboard: saved.as_ref().is_some_and(|(_, copied)| *copied),
                    error,
                },
                saved: saved.map(|(path, _)| path),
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

pub(super) struct Receipt {
    source: Source,
    ack: FileAck,
    saved: Option<PathBuf>,
}

impl Receipt {
    pub(super) fn acknowledge(
        self,
        endpoints: &mut EndpointRegistry,
    ) -> Option<(ClientEndpointId, PathBuf, bool)> {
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
        let path = self.saved.filter(|_| self.source.active(endpoints))?;
        Some((self.source.id, path, self.ack.clipboard))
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
pub(super) fn restore(
    path: PathBuf,
    events: tokio::sync::mpsc::Sender<ClientLoopEvent>,
) -> Option<ClientLoopEvent> {
    crate::thread_spawn::spawn_named("file-clipboard", move || {
        let copied = path.symlink_metadata().is_ok_and(|meta| meta.is_file())
            && crate::platform::write_clipboard_file(&path);
        let _ = events.blocking_send(ClientLoopEvent::FileRestored(copied));
    })
    .err()
    .map(|err| {
        tracing::warn!(%err, "could not start desktop clipboard worker");
        ClientLoopEvent::FileRestored(false)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::endpoint::{EndpointNegotiation, EndpointTransport, ProfileId};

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
            ack: FileAck {
                transfer_id: "a".repeat(32),
                index: 0,
                clipboard: true,
                error: None,
            },
            saved: Some("/private/desktop/test.pdf".into()),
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
            transfer_id: "b".repeat(32),
            index: 0,
            name: "../a.md".into(),
            size: 0,
            data: String::new(),
            sha256: Some("0".repeat(64)),
        };
        tx.send(serde_json::to_string(&part).unwrap()).unwrap();
        drop(tx);
        receive_files(receipt(ClientEndpointId::Local).source, rx, events);
        let ClientLoopEvent::FileReceipt(reply) = replies.try_recv().unwrap() else {
            panic!("missing file error");
        };
        assert_eq!(reply.ack.transfer_id, part.transfer_id);
        assert!(reply.ack.error.is_some());
        assert!(!reply.ack.clipboard);
        assert!(reply.saved.is_none());
    }
}
