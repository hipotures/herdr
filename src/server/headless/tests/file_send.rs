use super::*;
use crate::file_transfer::{FileAck, FilePart, CHUNK_BYTES, PART_KIND};

fn connect(server: &mut HeadlessServer, client_id: u64, opt_in: bool) -> ClientWriter {
    let mut writer = ClientWriter::test_paused();
    writer.receive_files = opt_in;
    server.clients.insert(
        client_id,
        ClientConnection::new(
            (80, 24),
            Default::default(),
            client_id,
            RenderEncoding::SemanticFrame,
            Some(writer.clone()),
        ),
    );
    server.foreground_client_id = Some(client_id);
    writer
}

fn part(index: u32) -> FilePart {
    FilePart {
        source_pane_id: None,
        transfer_id: "a".repeat(32),
        name: "test.md".into(),
        index,
        size: CHUNK_BYTES as u64 + 1,
        data: if index == 0 {
            "A".repeat(CHUNK_BYTES / 3 * 4)
        } else {
            "AA==".into()
        },
        sha256: (index == 1).then(|| "0".repeat(64)),
    }
}

fn send(server: &mut HeadlessServer, index: u32) -> std::sync::mpsc::Receiver<String> {
    let (respond_to, rx) = std::sync::mpsc::channel();
    assert!(
        !server.handle_api_request_with_shutdown_check(api::ApiRequestMessage {
            request: api::schema::Request {
                id: "file-api-test".into(),
                method: api::schema::Method::FileSend(part(index)),
            },
            respond_to,
            response_write_complete: None,
        })
    );
    rx
}

fn ack(server: &mut HeadlessServer, client_id: u64, index: u32) {
    assert!(!server.handle_server_event(ServerEvent::FileAck {
        client_id,
        ack: FileAck {
            transfer_id: part(index).transfer_id,
            index,
            error: None,
            clipboard: true
        },
    }));
}

#[test]
fn no_file_data_for_legacy_or_inactive_clients() {
    let mut server = test_headless_server();
    assert!(send(&mut server, 0)
        .try_recv()
        .unwrap()
        .contains("No foreground"));
    let legacy = connect(&mut server, 1, false);
    assert!(send(&mut server, 0)
        .try_recv()
        .unwrap()
        .contains("HERDR_RECEIVE_FILES"));
    assert!(legacy.test_drain().is_empty());
    let desktop = connect(&mut server, 2, true);
    server.clients.get_mut(&2).unwrap().shell_surface_active = false;
    assert!(send(&mut server, 0)
        .try_recv()
        .unwrap()
        .contains("file_send_failed"));
    assert!(desktop.test_drain().is_empty());
}

#[test]
fn file_transfer_is_bound_to_one_client_and_one_pending_part() {
    let mut server = test_headless_server();
    let other = connect(&mut server, 9, true);
    let primary = connect(&mut server, 1, true);
    let rx = send(&mut server, 0);
    assert!(send(&mut server, 1)
        .try_recv()
        .unwrap()
        .contains("progress"));
    let mut frames = primary.test_drain();
    assert_eq!(frames.len(), 1);
    let ServerMessage::EndpointControl { kind, data } = read_server_message(frames.remove(0))
    else {
        panic!("expected a file part")
    };
    assert_eq!(kind, PART_KIND);
    assert_eq!(serde_json::from_str::<FilePart>(&data).unwrap(), part(0));
    ack(&mut server, 9, 0);
    ack(&mut server, 1, 1);
    assert!(rx.try_recv().is_err());
    ack(&mut server, 1, 0);
    assert!(rx.try_recv().unwrap().contains("\"clipboard\":false"));
    server.foreground_client_id = Some(9);
    assert!(send(&mut server, 1)
        .try_recv()
        .unwrap()
        .contains("changed client"));
    assert!(other.test_drain().is_empty());
    server.foreground_client_id = Some(1);
    let rx = send(&mut server, 1);
    ack(&mut server, 1, 1);
    assert!(rx.try_recv().unwrap().contains("\"clipboard\":true"));
    assert!(server.file_send.is_none());
}

#[test]
fn file_timeouts_and_disconnects_release_pending_api_responses() {
    let mut server = test_headless_server();
    let _writer = connect(&mut server, 1, true);
    let rx = send(&mut server, 0);
    server.expire_file_send(Instant::now() + Duration::from_secs(30));
    assert!(rx.try_recv().unwrap().contains("Timed out"));
    let retry = send(&mut server, 0);
    server.remove_client(1);
    assert!(retry.try_recv().unwrap().contains("disconnected"));
    assert!(server.file_send.is_none());
}
