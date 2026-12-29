//! One acknowledged part at a time, bound to the exact foreground connection.
//! Only the pending API response and metadata survive dispatch of each part.
use super::HeadlessServer;
use crate::api::schema::{ResponseResult, SuccessResponse};
use crate::file_transfer::{FileAck, FilePart, PART_KIND};
use crate::protocol::ServerMessage;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

const IDLE_TIMEOUT: Duration = Duration::from_secs(12);

pub(super) struct Transfer {
    client_id: u64,
    source_pane_id: Option<String>,
    id: String,
    name: String,
    size: u64,
    index: u32,
    deadline: Instant,
    pending: Option<Reply>,
}

struct Reply {
    request_id: String,
    sender: Sender<String>,
    last: bool,
}

impl Reply {
    fn fail(self, message: impl Into<String>) {
        let response = crate::server::client_commands::error_response(
            self.request_id,
            "file_send_failed",
            message,
        );
        let _ = self.sender.send(response);
    }
}

impl HeadlessServer {
    pub(super) fn send_file_part(
        &mut self,
        request_id: String,
        mut part: FilePart,
        sender: Sender<String>,
    ) {
        let now = Instant::now();
        self.expire_file_send(now);
        let reply = Reply {
            request_id,
            sender,
            last: part.sha256.is_some(),
        };
        if self.shutting_down || self.handoff_in_progress || self.host_shutdown_requested() {
            return reply.fail("Server unavailable during shutdown or handoff");
        }
        if let Err(message) = part.validate() {
            return reply.fail(message);
        }
        // Never substitute the focused pane. A session can have many senders.
        part.source_pane_id = part
            .source_pane_id
            .filter(|id| self.app.parse_current_public_pane_id(id).is_some());
        let Some(client_id) = self.foreground_client_id else {
            return reply.fail("No foreground desktop is attached");
        };
        if !self.clients.get(&client_id).is_some_and(|client| {
            client.is_active_shell_client()
                && client.writer.as_ref().is_some_and(|w| w.receive_files)
        }) {
            return reply.fail("The active desktop must support file transfers and start with HERDR_RECEIVE_FILES=1");
        }
        if let Some(active) = &self.file_send {
            if active.pending.is_some() || active.id != part.transfer_id {
                return reply.fail("Another file transfer is in progress");
            }
            if active.client_id != client_id
                || active.source_pane_id != part.source_pane_id
                || active.name != part.name
                || active.size != part.size
                || active.index + 1 != part.index
            {
                return reply.fail("File transfer changed client or received an unexpected part");
            }
        } else if part.index != 0 {
            return reply.fail("File transfer ended or expired");
        }
        let Ok(data) = serde_json::to_string(&part) else {
            return reply.fail("Could not encode file part");
        };
        let control = ServerMessage::EndpointControl {
            kind: PART_KIND.into(),
            data,
        };
        if !self.send_to_client(client_id, control) {
            return reply.fail("Desktop connection closed");
        }
        self.file_send = Some(Transfer {
            client_id,
            source_pane_id: part.source_pane_id,
            id: part.transfer_id,
            name: part.name,
            size: part.size,
            index: part.index,
            deadline: now + IDLE_TIMEOUT,
            pending: Some(reply),
        });
    }

    pub(super) fn receive_file_ack(&mut self, client_id: u64, ack: FileAck) {
        let Some(active) = &mut self.file_send else {
            return;
        };
        if active.client_id != client_id
            || active.id != ack.transfer_id
            || active.index != ack.index
        {
            return;
        }
        let Some(reply) = active.pending.take() else {
            return;
        };
        if let Some(error) = ack.error {
            self.file_send = None;
            // Do not echo raw terminal control sequences supplied by the receiver.
            return reply.fail(format!("Desktop rejected the transfer: {error:?}"));
        }
        let response = SuccessResponse {
            id: reply.request_id,
            result: ResponseResult::FileSent {
                transfer_id: ack.transfer_id,
                index: ack.index,
                clipboard: reply.last && ack.clipboard,
            },
        };
        active.deadline = Instant::now() + IDLE_TIMEOUT;
        let sent =
            serde_json::to_string(&response).is_ok_and(|data| reply.sender.send(data).is_ok());
        if reply.last || !sent {
            self.file_send = None;
        }
    }

    pub(super) fn expire_file_send(&mut self, now: Instant) {
        if self.file_send.as_ref().is_some_and(|t| t.deadline <= now) {
            self.fail_file_send("Timed out waiting for the desktop. Delivery is unconfirmed");
        }
    }

    pub(super) fn disconnect_file_receiver(&mut self, client_id: u64) {
        if self
            .file_send
            .as_ref()
            .is_some_and(|t| t.client_id == client_id)
        {
            self.fail_file_send("Desktop disconnected. Delivery is unconfirmed");
        }
    }

    fn fail_file_send(&mut self, message: &str) {
        if let Some(reply) = self.file_send.take().and_then(|t| t.pending) {
            reply.fail(message);
        }
    }
}
