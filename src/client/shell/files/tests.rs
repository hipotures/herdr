use super::*;
use crate::client::shell::tests::snapshot;
use crate::file_transfer::{browser::Service, CHUNK_BYTES};
use std::fs;

struct Fixture {
    state: ClientShellState,
    remote: ClientEndpointId,
    root: std::path::PathBuf,
    local_files: Service,
    remote_files: Service,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

impl Fixture {
    fn new() -> Self {
        let profile = SavedSshEndpoint::new("Build", "dev@build.example", "agents").unwrap();
        let remote = ClientEndpointId::Ssh(profile.id.clone());
        let root = std::env::temp_dir().join(format!("herdr-files-{}", profile.id));
        fs::create_dir(&root).unwrap();
        fs::create_dir(root.join("out")).unwrap();
        fs::create_dir(root.join("in")).unwrap();
        let mut state = ClientShellState::new(ClientShellConfig::from_config(&Config::default()));
        state.set_endpoint_catalog(&[profile]);
        state.set_endpoint_status(&remote, ClientEndpointStatus::Online);
        let mut s = snapshot();
        s.panes[0].foreground_cwd = Some(root.join("in").display().to_string());
        state.set_endpoint_snapshot_for_generation(
            &ClientEndpointId::Local,
            3,
            Box::new(s.clone()),
        );
        state.set_endpoint_snapshot_for_generation(&remote, 7, Box::new(s));
        Self {
            state,
            remote,
            root,
            local_files: Service::default(),
            remote_files: Service::default(),
        }
    }

    fn key(&mut self, code: KeyCode) -> ClientShellInput {
        let mut out = ClientShellInput::default();
        self.state.route_overlay_key(
            &crate::input::TerminalKey::new(code, KeyModifiers::NONE),
            &mut out,
        );
        out
    }

    fn menu(&mut self, action: ClientContextMenuAction) -> ClientShellInput {
        self.state.open_pane_context_menu("pane_1".into(), 10, 3);
        let Some(ClientShellOverlay::ContextMenu(m)) = &mut self.state.overlay else {
            panic!("menu")
        };
        m.highlighted = m.items().iter().position(|v| v.action == action).unwrap();
        self.key(if action == ClientContextMenuAction::Clipboard {
            KeyCode::Right
        } else {
            KeyCode::Enter
        })
    }

    fn respond(&mut self, action: ClientShellAction) -> ClientShellInput {
        let ClientShellAction::FileRequest {
            endpoint_id,
            generation,
            mut request,
        } = action
        else {
            panic!("file request")
        };
        let service = if endpoint_id == self.remote {
            assert_eq!(generation, 7);
            &mut self.remote_files
        } else {
            assert_eq!(endpoint_id, ClientEndpointId::Local);
            assert_eq!(generation, 3);
            &mut self.local_files
        };
        // Isolate both home listings and destination cache from the host.
        match &mut request.op {
            Operation::List { path, .. } if path.is_none() => {
                *path = Some(self.root.join("out").display().to_string())
            }
            Operation::Stage { directory, .. } if directory.is_none() => {
                *directory = Some(self.root.join("out").display().to_string())
            }
            _ => {}
        }
        let bytes = serde_json::to_string(&request).unwrap();
        assert!(bytes.len() <= LIMIT);
        let data = service.respond(&bytes).unwrap();
        assert!(data.len() <= LIMIT);
        let wrong = self
            .state
            .receive_files_reply(&endpoint_id, generation + 1, &data);
        assert!(wrong.actions.is_empty() && wrong.requests.is_empty() && !wrong.repaint);
        self.state
            .receive_files_reply(&endpoint_id, generation, &data)
    }

    fn open(&mut self) {
        let out = self.menu(ClientContextMenuAction::Files);
        assert_eq!(out.actions.len(), 2);
        for act in out.actions {
            assert!(
                matches!(act,ClientShellAction::FileRequest{ref request,..} if matches!(request.op,Operation::List{..}))
            );
            assert!(self.respond(act).repaint);
        }
    }

    fn remember(&mut self) {
        let mut out = ClientShellInput::default();
        self.state.route_overlay_key(
            &crate::input::TerminalKey::new(KeyCode::Enter, KeyModifiers::SHIFT),
            &mut out,
        );
        assert!(out.actions.is_empty() && out.requests.is_empty());
    }
}

#[test]
fn clipboard_is_bounded_deduplicated_and_checked_before_same_machine_paste() {
    let mut f = Fixture::new();
    for index in 0..7 {
        fs::write(f.root.join(format!("in/{index} zdjęcie's.md")), b"x").unwrap();
    }
    f.open();
    for _ in 0..7 {
        f.remember();
        f.key(KeyCode::Down);
    }
    f.remember();
    assert_eq!(f.state.files.history.len(), HISTORY);
    assert_eq!(
        f.state.files.history.front().unwrap().selection.name(),
        "6 zdjęcie's.md"
    );
    f.key(KeyCode::Esc);
    assert!(f
        .menu(ClientContextMenuAction::Clipboard)
        .actions
        .is_empty());
    let mut out = f.key(KeyCode::Char('2'));
    let check = out.actions.pop().unwrap();
    assert!(
        matches!(check,ClientShellAction::FileRequest{ref request,..} if matches!(request.op,Operation::Check(_)))
    );
    let paste = f.respond(check);
    let [ClientMessage::ClientShellPaneInput { pane_id, events }] = paste.requests.as_slice()
    else {
        panic!("single paste")
    };
    assert_eq!(pane_id, "pane_1");
    assert!(
        matches!(events.as_slice(),[ClientPaneInputEvent::Paste(path)] if path.ends_with("5 zdjęcie'\\''s.md'"))
    );
    assert!(f.state.overlay.is_none());
}

#[test]
fn clipboard_relays_binary_chunks_to_selected_machine_only_on_paste() {
    let mut f = Fixture::new();
    let data = vec![0xff; CHUNK_BYTES + 15];
    fs::write(f.root.join("in/paper.pdf"), &data).unwrap();
    f.open();
    f.remember();
    f.key(KeyCode::Esc);
    assert!(f.state.activate_endpoint_projection(&f.remote));
    f.menu(ClientContextMenuAction::Clipboard);
    let mut b = Buffer::empty(Rect::new(0, 0, 95, 24));
    let hits = f.state.render_files(&mut b);
    let r = hits.rows[0];
    f.state.files.hits = hits;
    let mut out = ClientShellInput::default();
    f.state.handle_mouse(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: r.x + 1,
            row: r.y,
            modifiers: KeyModifiers::NONE,
        },
        &mut out,
    );
    for expected in [true, false, true, false] {
        assert!(out.requests.is_empty());
        assert_eq!(out.actions.len(), 1);
        assert!(!f.root.join("out/paper.pdf").exists());
        let action = out.actions.pop().unwrap();
        assert!(
            matches!(action,ClientShellAction::FileRequest{ref endpoint_id,..} if endpoint_id.is_local()==expected)
        );
        out = f.respond(action);
    }
    assert_eq!(fs::read(f.root.join("out/paper.pdf")).unwrap(), data);
    assert!(
        matches!(out.requests.as_slice(),[ClientMessage::ClientShellPaneInput{events,..}] if matches!(events.as_slice(),[ClientPaneInputEvent::Paste(path)] if path.ends_with("/out/paper.pdf")))
    );
}

#[test]
fn changed_source_and_closed_target_never_inject_paths() {
    let mut f = Fixture::new();
    let name = f.root.join("in/report.md");
    fs::write(&name, b"old").unwrap();
    f.open();
    f.remember();
    f.key(KeyCode::Esc);
    f.menu(ClientContextMenuAction::Clipboard);
    fs::write(&name, b"updated").unwrap();
    let request = f.key(KeyCode::Enter).actions.pop().unwrap();
    assert!(f.respond(request).requests.is_empty());
    assert!(f.state.files.message.contains("changed"));
    f.open();
    f.remember();
    f.key(KeyCode::Esc);
    f.menu(ClientContextMenuAction::Clipboard);
    let request = f.key(KeyCode::Enter).actions.pop().unwrap();
    f.state.snapshot.as_mut().unwrap().panes.clear();
    assert!(f.respond(request).requests.is_empty());
    assert!(f.state.files.message.contains("no longer"));
}

#[test]
fn f5_never_overwrites_or_prunes_destination_and_late_reply_is_ignored() {
    let mut f = Fixture::new();
    fs::write(f.root.join("in/report.md"), b"new").unwrap();
    fs::write(f.root.join("out/report.md"), b"existing").unwrap();
    f.open();
    let request = f.key(KeyCode::F(5)).actions.pop().unwrap();
    let stage = f.respond(request).actions.pop().unwrap();
    assert!(f.respond(stage).requests.is_empty());
    assert!(!f.state.files.message.is_empty());
    assert_eq!(fs::read(f.root.join("out/report.md")).unwrap(), b"existing");
    assert_eq!(fs::read_dir(f.root.join("out")).unwrap().count(), 1);
    let request = f.key(KeyCode::F(5)).actions.pop().unwrap();
    f.key(KeyCode::Esc);
    let late = f.respond(request);
    assert!(late.requests.is_empty() && late.actions.is_empty());
}

#[test]
fn empty_dirs_paging_hidden_and_small_viewports() {
    let mut f = Fixture::new();
    std::os::unix::fs::symlink("missing", f.root.join("in/link")).unwrap();
    fs::create_dir(f.root.join("in/.private")).unwrap();
    f.open();
    assert_eq!(f.state.files.panels[0].last(), 0);
    for w in [1, 22, 24, 52, 81, 102] {
        for h in [1, 6, 7, 10, 35] {
            f.state
                .render_files(&mut Buffer::empty(Rect::new(0, 0, w, h)));
        }
    }
    let hidden = f.key(KeyCode::F(4)).actions.pop().unwrap();
    f.respond(hidden);
    assert_eq!(f.state.files.panels[0].last(), 1);
    for i in 0..515 {
        fs::write(f.root.join(format!("in/{i:04}.md")), b"").unwrap();
    }
    let reload = f.key(KeyCode::F(9)).actions.pop().unwrap();
    f.respond(reload);
    f.key(KeyCode::End);
    let next = f.key(KeyCode::Enter).actions.pop().unwrap();
    f.respond(next);
    assert_eq!(f.state.files.panels[0].last(), 4);
    let previous = f.key(KeyCode::Backspace).actions.pop().unwrap();
    f.respond(previous);
    assert!(f.state.files.panels[0].listing.as_ref().unwrap().more);
}

#[test]
fn machine_picker_uses_the_clicked_panel_and_rejects_replaced_connections() {
    let mut f = Fixture::new();
    f.open();
    let mut b = Buffer::empty(Rect::new(0, 0, 100, 20));
    f.state.files.hits = f.state.render_files(&mut b);
    let r = f.state.files.hits.headers[1];
    let mut out = ClientShellInput::default();
    f.state.handle_mouse(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: r.x,
            row: r.y,
            modifiers: KeyModifiers::NONE,
        },
        &mut out,
    );
    assert!(f.state.files.picker.is_some());
    assert_eq!(f.state.files.active, 1);
    f.key(KeyCode::Home);
    let load = f.key(KeyCode::Enter).actions.pop().unwrap();
    assert!(matches!(
        load,
        ClientShellAction::FileRequest {
            endpoint_id: ClientEndpointId::Local,
            ..
        }
    ));
    f.respond(load);
    f.key(KeyCode::F(6));
    f.key(KeyCode::End);
    f.state
        .set_endpoint_snapshot_for_generation(&f.remote, 8, Box::new(snapshot()));
    assert!(f.key(KeyCode::Enter).actions.is_empty());
    assert!(f.state.files.message.contains("disconnected"));
}

#[test]
fn stalled_directory_allows_navigation_on_the_other_machine() {
    let mut f = Fixture::new();
    let mut requests = f.menu(ClientContextMenuAction::Files).actions;
    f.respond(requests.pop().unwrap());
    assert!(f.state.tick_files(Instant::now() + Duration::from_secs(31)));
    assert!(f.state.files.panels[0].error.is_some());
    assert!(f.state.files.panels[1].listing.is_some());
    assert!(!f.respond(requests.pop().unwrap()).repaint);
    assert!(f.state.files.panels[0].listing.is_none());
}

#[test]
fn modified_part_never_appears_in_destination() {
    let mut f = Fixture::new();
    fs::write(f.root.join("in/empty"), b"").unwrap();
    f.open();
    let request = f.key(KeyCode::F(5)).actions.pop().unwrap();
    let mut stage = f.respond(request).actions.pop().unwrap();
    let ClientShellAction::FileRequest { request, .. } = &mut stage else {
        panic!("stage")
    };
    let Operation::Stage { part, .. } = &mut request.op else {
        panic!("write")
    };
    part.sha256 = Some("f".repeat(64));
    let out = f.respond(stage);
    assert!(out.requests.is_empty());
    assert!(f.state.files.message.contains("SHA-256"));
    assert_eq!(fs::read_dir(f.root.join("out")).unwrap().count(), 0);
}
