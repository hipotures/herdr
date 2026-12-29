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

    fn confirm(&mut self, n: u8) -> ClientShellInput {
        let prompt = self.key(KeyCode::F(n));
        assert!(prompt.actions.is_empty() && prompt.requests.is_empty());
        assert!(self
            .state
            .files
            .transfer
            .as_ref()
            .is_some_and(|t| t.prompt.is_some()));
        self.paint_files(90, 20);
        self.key(KeyCode::Enter)
    }

    fn paint_files(&mut self, width: u16, height: u16) {
        let bounds = Rect::new(0, 0, width, height);
        self.state.files.hits = self
            .state
            .render_files(&mut Buffer::empty(bounds), bounds, false);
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
                let dir = if endpoint_id == ClientEndpointId::Local {
                    "cache"
                } else {
                    "out"
                };
                fs::create_dir_all(self.root.join(dir)).unwrap();
                *directory = Some(self.root.join(dir).display().to_string())
            }
            _ => {}
        }
        let bytes = serde_json::to_string(&request).unwrap();
        assert!(bytes.len() <= LIMIT);
        let data = service.respond(&bytes).unwrap();
        assert!(data.len() <= LIMIT);
        let wrong = self
            .state
            .receive_files_reply(&endpoint_id, generation + 1, &data, true);
        assert!(wrong.actions.is_empty() && wrong.requests.is_empty() && !wrong.repaint);
        self.state
            .receive_files_reply(&endpoint_id, generation, &data, true)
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
    assert!(paste.repaint, "erase the menu after a local paste");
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
    let bounds = b.area;
    let hits = f.state.render_files(&mut b, bounds, true);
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
    assert!(out.repaint, "erase the menu after a remote paste");
    assert!(f.state.overlay.is_none());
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
    let request = f.confirm(5).actions.pop().unwrap();
    let stage = f.respond(request).actions.pop().unwrap();
    assert!(f.respond(stage).requests.is_empty());
    assert!(f
        .state
        .files
        .transfer
        .as_ref()
        .is_some_and(|t| t.prompt.is_some()));
    f.key(KeyCode::Esc);
    assert_eq!(fs::read(f.root.join("out/report.md")).unwrap(), b"existing");
    assert_eq!(fs::read_dir(f.root.join("out")).unwrap().count(), 1);
    let request = f.confirm(5).actions.pop().unwrap();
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
            f.state.render_files(
                &mut Buffer::empty(Rect::new(0, 0, w, h)),
                Rect::new(0, 0, w, h),
                false,
            );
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
    let bounds = b.area;
    f.state.files.hits = f.state.render_files(&mut b, bounds, false);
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
    f.key(KeyCode::F(7));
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
    let request = f.confirm(5).actions.pop().unwrap();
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

fn click(x: u16, y: u16) -> RawInputEvent {
    RawInputEvent::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: x,
        row: y,
        modifiers: KeyModifiers::NONE,
    })
}

#[test]
fn lone_browser_has_one_frame_with_or_without_a_scrollbar_gutter() {
    for (gutter, visible) in [(0, false), (1, false), (1, true)] {
        let mut f = Fixture::new();
        f.open();
        let mut surface = crate::client::shell::tests::surface();
        let full = Rect::new(0, 0, 80, 18);
        let mut buf = Buffer::empty(full);
        buf[(79, 3)].set_symbol("#");
        surface.frame = FrameData::from_ratatui_buffer(&buf, None);
        surface.panes[0].rect = full.into();
        surface.panes[0].inner_rect = Rect::new(0, 0, 80 - gutter, 18).into();
        surface.panes[0].scrollbar_rect = visible.then(|| Rect::new(79, 0, 1, 18).into());
        f.state.set_pane_surface(surface);
        let rendered = f
            .state
            .compose(120, 24)
            .unwrap()
            .to_ratatui_buffer()
            .unwrap();
        let pane = f.state.hits.panes[0].inner_rect;
        let (x, y) = (pane.x, pane.y);
        let (r, b) = (pane.right() - 1, pane.bottom() - 1);
        assert_eq!(f.state.visible_file_area(), Some(pane));
        for (pos, symbol) in [
            ((x, y), "┌"),
            ((r, y), "┐"),
            ((x, b), "└"),
            ((r, b), "┘"),
            ((x, y + 3), "│"),
            ((r, y + 3), "│"),
            ((x + 2, y + 1), "L"),
        ] {
            assert_eq!(rendered[pos].symbol(), symbol, "at {pos:?}");
        }
        if gutter == 1 {
            assert_eq!(rendered[(r + 1, y + 3)].symbol(), "#");
        }
        let hits = &f.state.files.hits;
        assert_eq!(hits.headers[0].x, x + 1);
        assert_eq!(hits.headers[1].right(), r);
        assert_eq!(hits.buttons[0].0.y, b - 1);
        let header = hits.headers[1];
        let ignored = f.state.handle_raw_events(vec![click(header.x, y)]);
        assert!(ignored.actions.is_empty() && ignored.requests.is_empty());
        assert!(f.state.files.picker.is_none());
        f.state.handle_raw_events(vec![click(header.x, header.y)]);
        assert!(f.state.files.picker.is_some());
        assert_eq!(f.state.files.active, 1);
        let picker = f
            .state
            .compose(120, 24)
            .unwrap()
            .to_ratatui_buffer()
            .unwrap();
        assert_eq!(picker[(x, y)].symbol(), "┌");
        assert_eq!(picker[(r, b)].symbol(), "┘");
    }
}

#[test]
fn files_reuses_shared_dividers_when_outer_borders_are_off() {
    let mut f = Fixture::new();
    f.open();
    let mut surface = crate::client::shell::tests::surface();
    let mut buf = Buffer::empty(Rect::new(0, 0, 90, 20));
    let mut pane = surface.panes[0].clone();
    pane.rect = Rect::new(0, 0, 45, 10).into();
    pane.inner_rect = pane.rect;
    surface.panes[0] = pane.clone();
    pane.focused = false;
    pane.pane_id = "right".into();
    pane.rect = Rect::new(45, 0, 45, 10).into();
    pane.inner_rect = Rect::new(46, 0, 44, 10).into();
    surface.panes.push(pane.clone());
    pane.pane_id = "below".into();
    pane.rect = Rect::new(0, 10, 90, 10).into();
    pane.inner_rect = Rect::new(0, 11, 90, 9).into();
    surface.panes.push(pane);
    buf[(45, 3)].set_symbol("│");
    buf[(9, 10)].set_symbol("─");
    surface.frame = FrameData::from_ratatui_buffer(&buf, None);
    f.state.set_pane_surface(surface);
    let rendered = f
        .state
        .compose(120, 24)
        .unwrap()
        .to_ratatui_buffer()
        .unwrap();
    let area = f.state.hits.panes[0].inner_rect;
    assert_eq!(rendered[(area.x, area.y)].symbol(), "┌");
    assert_eq!(rendered[(area.right(), area.y + 3)].symbol(), "│");
    assert_eq!(rendered[(area.x + 9, area.bottom())].symbol(), "─");
    assert_eq!(f.state.files.hits.headers[1].right(), area.right());
    assert_eq!(f.state.files.hits.buttons[0].0.bottom(), area.bottom());
}

#[test]
fn browser_replaces_only_the_pane_interior_and_keeps_sibling_input_live() {
    use crate::protocol::SurfaceRect;
    let mut f = Fixture::new();
    f.open();
    let mut surface = crate::client::shell::tests::surface();
    let mut buf = Buffer::empty(Rect::new(0, 0, 90, 18));
    for cell in &mut buf.content {
        cell.set_symbol("#");
    }
    let mut cursor = surface.frame.cursor.clone().unwrap();
    cursor.x = 4;
    surface.frame = FrameData::from_ratatui_buffer_with_hyperlinks(&buf, Some(cursor), &[]);
    surface.panes[0].rect = SurfaceRect {
        x: 40,
        y: 0,
        width: 50,
        height: 18,
    };
    surface.panes[0].inner_rect = SurfaceRect {
        x: 41,
        y: 1,
        width: 48,
        height: 16,
    };
    let mut other = surface.panes[0].clone();
    other.pane_id = "pane_2".into();
    other.rect = SurfaceRect {
        x: 0,
        y: 0,
        width: 40,
        height: 18,
    };
    other.inner_rect = SurfaceRect {
        x: 1,
        y: 1,
        width: 38,
        height: 16,
    };
    other.focused = false;
    surface.panes.push(other);
    f.state.set_pane_surface(surface.clone());
    let frame = f.state.compose(130, 24).unwrap();
    let pane = f.state.hits.panes[0].inner_rect;
    assert_eq!(f.state.files.hits.bounds, pane);
    assert!(frame.cursor.is_none());
    let rendered = frame.to_ratatui_buffer().unwrap();
    assert_eq!(rendered[(pane.x - 1, pane.y)].symbol(), "#");
    assert_eq!(rendered[(pane.right(), pane.y)].symbol(), "#");
    assert_eq!(rendered[(pane.x, pane.y - 1)].symbol(), "#");
    assert_eq!(rendered[(pane.x, pane.bottom())].symbol(), "#");
    assert_eq!(rendered[(pane.x + 1, pane.y)].symbol(), "L");
    assert_eq!(rendered[(pane.x + 23, pane.y + 7)].symbol(), "│");
    assert_eq!(rendered[(pane.x, pane.y + 7)].symbol(), " ");
    assert_eq!(f.state.files.hits.headers[1].right(), pane.right());
    let patch_row = |x| crate::protocol::PaneSurfacePatchRow {
        x,
        y: 1,
        cells: vec![crate::protocol::CellData::from_ratatui_cell(
            &ratatui::buffer::Cell::new("!"),
        )],
    };
    let patch = crate::protocol::PaneSurfacePatch {
        boot_id: surface.boot_id.clone(),
        projection_revision: 1,
        base_surface_revision: 1,
        surface_revision: 2,
        panes: surface.panes.clone(),
        rows: vec![patch_row(41), patch_row(1)],
        cursor: surface.frame.cursor.clone(),
    };
    let ClientPaneSurfacePatchOutcome::Applied(Some(update)) =
        f.state.apply_pane_surface_patch(patch)
    else {
        panic!("redrew the whole screen for a two-row update")
    };
    assert_eq!(update.rows.len(), 1);
    assert_eq!(update.rows[0].x, f.state.hits.panes[1].inner_rect.x);
    assert!(update.cursor.is_none());
    assert_eq!(
        f.state.pane_surface.as_ref().unwrap().frame.cells[90 + 41].symbol,
        "!"
    );
    assert!(f.state.clipboard_image_target().is_none());
    let paste = || RawInputEvent::Paste("guard".into());
    assert!(f.state.handle_raw_events(vec![paste()]).requests.is_empty());

    let mut s = snapshot();
    s.panes[0].focused = false;
    let mut second = s.panes[0].clone();
    second.pane_id = "pane_2".into();
    second.focused = true;
    s.focused_pane_id = Some(second.pane_id.clone());
    s.panes.push(second);
    s.revision += 1;
    surface.projection_revision = s.revision;
    surface.surface_revision = 3;
    surface.panes[0].focused = false;
    surface.panes[1].focused = true;
    f.state
        .set_endpoint_snapshot_for_generation(&ClientEndpointId::Local, 3, Box::new(s));
    f.state.set_pane_surface(surface);
    assert!(!f.state.browsing_files());
    let frame = f.state.compose(130, 24).unwrap();
    assert!(frame.cursor.is_some());
    assert_eq!(f.state.files.hits.bounds, pane);
    assert_eq!(f.state.visible_file_area(), Some(pane));
    let typed = f.state.handle_raw_events(vec![paste()]);
    assert!(
        matches!(typed.requests.as_slice(), [ClientMessage::ClientShellPaneInput{pane_id,..}] if pane_id == "pane_2")
    );
    let focus = f
        .state
        .handle_raw_events(vec![click(pane.x + 5, pane.y + 3)]);
    assert!(
        matches!(focus.actions.as_slice(), [ClientShellAction::Endpoint{request,..}] if matches!(&request.method,crate::api::schema::Method::PaneFocus(p) if p.pane_id=="pane_1"))
    );
    assert!(focus.requests.is_empty());
    let small = f.state.compose(96, 13).unwrap();
    let area = f.state.files.hits.bounds;
    assert_eq!(area, pane.intersection(f.state.layout(96, 13).pane_surface));
    assert!(area.right() <= small.width && area.bottom() <= small.height);
}

#[test]
fn agent_click_parks_the_browser_and_reused_pane_ids_cannot_take_it_over() {
    let mut f = Fixture::new();
    f.open();
    f.key(KeyCode::Tab);
    let mut buf = Buffer::empty(Rect::new(0, 0, 100, 20));
    f.state.files.hits = f
        .state
        .render_files(&mut buf, Rect::new(26, 1, 74, 19), false);
    f.state
        .hits
        .endpoint_agents
        .push((Rect::new(1, 10, 20, 1), f.remote.clone(), "pane_1".into()));
    let out = f.state.handle_raw_events(vec![click(3, 10)]);
    assert!(
        matches!(out.actions.as_slice(),[ClientShellAction::ActivateEndpoint{endpoint_id,..}] if endpoint_id == &f.remote)
    );
    assert!(f.state.activate_endpoint_projection(&f.remote));
    assert!(!f.state.browsing_files());
    assert_eq!(f.state.visible_file_area(), None);
    assert!(f
        .state
        .activate_endpoint_projection(&ClientEndpointId::Local));
    assert!(f.state.browsing_files());
    assert_eq!(f.state.files.active, 1);
    assert!(f.state.files.panels[1].listing.is_some());
    f.state
        .set_endpoint_snapshot_for_generation(&ClientEndpointId::Local, 4, Box::new(snapshot()));
    assert!(!f.state.browsing_files());
    assert!(f.state.files.owner.is_none());
}

#[test]
fn fixed_directory_copy_finishes_in_background_but_paste_cannot_follow_focus() {
    let mut f = Fixture::new();
    fs::write(f.root.join("in/one.md"), b"one").unwrap();
    f.open();
    f.remember();
    let read = f.confirm(5).actions.pop().unwrap();
    assert!(f.state.activate_endpoint_projection(&f.remote));
    let stage = f.respond(read).actions.pop().unwrap();
    let listing = f.respond(stage).actions.pop().unwrap();
    assert!(!f.respond(listing).repaint);
    assert_eq!(fs::read(f.root.join("out/one.md")).unwrap(), b"one");
    assert_eq!(f.state.files.panels[1].last(), 1);
    f.menu(ClientContextMenuAction::Clipboard);
    let request = f.key(KeyCode::Enter).actions.pop().unwrap();
    assert!(f
        .state
        .activate_endpoint_projection(&ClientEndpointId::Local));
    let late = f.respond(request);
    assert!(late.requests.is_empty() && late.actions.is_empty());
    assert!(f.state.browsing_files());
    f.key(KeyCode::Esc);
    assert!(f.state.files.owner.is_none());
}

#[test]
fn received_queue_can_be_reached_from_clipboard_without_pasting_into_a_pane() {
    let mut f = Fixture::new();
    f.state
        .set_pane_surface(crate::client::shell::tests::surface());
    f.state.remember_received_file(
        f.remote.clone(),
        None,
        "/cache/received.pdf".into(),
        None,
        false,
        Instant::now(),
    );
    f.menu(ClientContextMenuAction::Clipboard);
    f.state.compose(120, 24).unwrap();
    let button = f
        .state
        .files
        .hits
        .buttons
        .iter()
        .find(|(_, key)| *key == KeyCode::Char('r'))
        .unwrap()
        .0;
    let outcome = f.state.handle_raw_events(vec![click(button.x, button.y)]);
    assert!(outcome.actions.is_empty() && outcome.requests.is_empty());
    assert!(f.state.overlay.is_none());
    assert!(f.state.files.history.is_empty());
    assert_eq!(
        f.state
            .take_received_copy()
            .map(|r| r.paths.into_iter().next().unwrap()),
        Some("/cache/received.pdf".into())
    );
}

impl Fixture {
    fn receive(&mut self, name: &str, data: &[u8]) -> std::path::PathBuf {
        let path = self.root.join(name);
        fs::write(&path, data).unwrap();
        let stamp = crate::file_transfer::browser::Stamp::new(&path.metadata().unwrap());
        self.state.remember_received_file(
            self.remote.clone(),
            None,
            path.clone(),
            Some(stamp),
            true,
            Instant::now(),
        );
        path
    }

    fn complete_files(&mut self, out: ClientShellInput) {
        let mut actions = VecDeque::from(out.actions);
        assert!(out.requests.is_empty());
        for _ in 0..50 {
            let Some(action) = actions.pop_front() else {
                if self.state.files.transfer.is_some() {
                    self.paint_files(90, 20);
                }
                return;
            };
            let next = self.respond(action);
            assert!(next.requests.is_empty());
            actions.extend(next.actions);
        }
        panic!("unexpected transfer loop")
    }
}

#[test]
fn marked_move_freezes_the_selection_and_never_uses_terminal_input() {
    let mut f = Fixture::new();
    f.open();
    f.key(KeyCode::F(2));
    let source = f.receive("first.md", b"data");
    f.receive("second.md", &vec![0x42; CHUNK_BYTES + 1]);
    f.key(KeyCode::Insert);
    assert_eq!(f.state.files.queue_cursor, 1);
    f.key(KeyCode::Insert);
    let out = f.confirm(6);
    assert_eq!(out.actions.len(), 1);
    f.receive("later.md", b"later");
    assert_eq!(f.state.received.count(), 3);
    f.complete_files(out);
    assert_eq!(fs::read(f.root.join("out/first.md")).unwrap(), b"data");
    assert_eq!(
        fs::read(f.root.join("out/second.md")).unwrap(),
        vec![0x42; CHUNK_BYTES + 1]
    );
    assert!(source.exists());
    assert_eq!(f.state.received.count(), 1);
    assert!(!f.root.join("out/later.md").exists());
    let mut out = ClientShellInput::default();
    f.state
        .files_key(KeyCode::Char('v'), KeyModifiers::CONTROL, &mut out);
    assert!(out.actions.is_empty() && out.requests.is_empty());
    assert_eq!(f.state.received.count(), 1);
    assert!(!f.root.join("out/later.md").exists());
}

#[test]
fn marked_move_preserves_collisions_and_leaves_unconfirmed_entries_marked() {
    let mut f = Fixture::new();
    f.open();
    f.receive("a.md", b"new");
    f.receive("b.md", b"new");
    f.receive("c.md", b"new");
    fs::write(f.root.join("in/b.md"), b"existing").unwrap();
    f.key(KeyCode::Tab);
    f.key(KeyCode::F(2));
    f.key(KeyCode::Char('+'));
    let out = f.confirm(6);
    f.complete_files(out);
    assert_eq!(fs::read(f.root.join("in/a.md")).unwrap(), b"new");
    assert_eq!(fs::read(f.root.join("in/b.md")).unwrap(), b"existing");
    assert!(!f.root.join("in/c.md").exists());
    assert_eq!(f.state.files.queue_marks, BTreeSet::from([0, 1]));
    assert_eq!(f.state.received.count(), 2);
    assert!(!f
        .state
        .tick_received(Instant::now() + Duration::from_secs(999)));
}

#[test]
fn move_cancel_and_changed_source_keep_queue_and_no_destination() {
    let mut f = Fixture::new();
    f.open();
    let source = f.receive("a.md", b"original");
    f.key(KeyCode::Tab);
    f.key(KeyCode::F(2));
    let late = f.confirm(6).actions.pop().unwrap();
    let cancel = f.key(KeyCode::Esc);
    f.complete_files(cancel);
    assert!(f.respond(late).actions.is_empty());
    assert_eq!(f.state.received.count(), 1);
    fs::write(source, b"replacement").unwrap();
    let out = f.confirm(6);
    f.complete_files(out);
    assert_eq!(f.state.received.count(), 1);
    assert!(!f.root.join("in/a.md").exists());
}

#[test]
fn clipboard_panel_copy_keeps_entry_move_consumes_only_confirmed_selection() {
    let mut f = Fixture::new();
    f.open();
    let first = f.receive("a.md", b"first");
    let second = f.receive("b.md", b"second");
    f.key(KeyCode::F(2));
    assert!(f.state.files.queue_active());
    f.key(KeyCode::Down);
    let out = f.confirm(5);
    f.complete_files(out);
    assert_eq!(f.state.received.count(), 2);
    assert_eq!(fs::read(f.root.join("out/b.md")).unwrap(), b"second");
    assert!(!f.root.join("out/a.md").exists());
    // An existing destination is not overwritten or acknowledged as a move.
    fs::write(f.root.join("out/b.md"), b"keep").unwrap();
    let out = f.confirm(6);
    f.complete_files(out);
    let skipped = f.key(KeyCode::Enter);
    f.complete_files(skipped);
    assert_eq!(fs::read(f.root.join("out/b.md")).unwrap(), b"keep");
    assert_eq!(f.state.received.count(), 2);
    f.key(KeyCode::Home);
    let out = f.confirm(6);
    assert_eq!(f.state.received.count(), 2);
    f.complete_files(out);
    assert!(f.state.files.message.starts_with("Moved to "));
    assert_eq!(fs::read(f.root.join("out/a.md")).unwrap(), b"first");
    assert_eq!(f.state.received.count(), 1);
    assert_eq!(f.state.received.file_row(0).unwrap().0, "b.md");
    assert!(first.exists() && second.exists());
    assert!(f.state.take_received_copy().is_none());
    f.key(KeyCode::F(2));
    assert!(f.state.files.queue_side.is_none());
    assert!(f.key(KeyCode::F(6)).actions.is_empty());
    assert!(f.state.files.picker.is_none());
}

#[test]
fn both_machines_can_copy_into_clipboard_and_paste_the_private_copy() {
    for source in [0, 1] {
        let mut f = Fixture::new();
        let original = f.root.join(["in", "out"][source]).join("source file.md");
        fs::write(&original, b"original").unwrap();
        f.open();
        if source == 0 {
            f.key(KeyCode::Tab);
        }
        f.key(KeyCode::F(2));
        assert_eq!(f.state.files.queue_side, Some(1 ^ source));
        f.key(KeyCode::Tab);
        let out = f.confirm(5);
        f.complete_files(out);
        assert!(f.state.take_received_copy().is_none());
        assert_eq!(f.state.received.count(), 1);
        assert_eq!(fs::read(&original).unwrap(), b"original");
        fs::write(&original, b"changed").unwrap();
        f.key(KeyCode::Tab);
        f.key(KeyCode::F(2));
        assert!(f.state.files.queue_side.is_none());
        f.key(KeyCode::Tab);
        f.key(KeyCode::F(2));
        let out = f.confirm(6);
        f.complete_files(out);
        let dest = f.root.join(["out", "in"][source]).join("source file.md");
        assert_eq!(fs::read(dest).unwrap(), b"original");
        assert_eq!(fs::read(original).unwrap(), b"changed");
        assert_eq!(f.state.received.count(), 0);
        assert!(f.state.files.history.is_empty());
    }
}

#[test]
fn clipboard_panel_handles_buttons_mouse_and_keeps_folder_position() {
    let mut f = Fixture::new();
    fs::write(f.root.join("in/one"), []).unwrap();
    fs::write(f.root.join("in/two"), []).unwrap();
    f.open();
    f.key(KeyCode::End);
    f.receive("a.md", b"one");
    f.receive("b.md", b"two");
    f.key(KeyCode::F(2));
    for width in 24..=120 {
        let bounds = Rect::new(0, 0, width, 12);
        let mut b = Buffer::empty(bounds);
        f.state.files.hits = f.state.render_files(&mut b, bounds, false);
        for n in [2, 5, 6, 7, 8] {
            assert!(f
                .state
                .files
                .hits
                .buttons
                .iter()
                .any(|(_, key)| *key == KeyCode::F(n)));
        }
        assert!(
            f.state
                .files
                .hits
                .buttons
                .iter()
                .any(|(_, key)| *key == KeyCode::Insert),
            "width={width}"
        );
        assert_eq!(b[(1, 3)].symbol(), "b");
    }
    let rows = f.state.files.hits.rows[0];
    let mut out = ClientShellInput::default();
    let click = |x, y| MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: x,
        row: y,
        modifiers: KeyModifiers::NONE,
    };
    f.state.files_mouse(click(rows.x, rows.y + 1), &mut out);
    assert_eq!(f.state.files.queue_cursor, 1);
    f.state.files_mouse(click(2, 0), &mut out);
    assert!(f.state.files.queue_side.is_none());
    assert_eq!(f.state.files.panels[0].cursor, 2);
    assert!(out.actions.is_empty());
    f.key(KeyCode::F(2));
    f.key(KeyCode::F(7));
    assert!(f.state.files.picker.is_some());
    f.key(KeyCode::Enter);
    assert!(f.state.files.queue_side.is_none());
}

#[test]
fn queue_copy_keeps_notification_timers_and_tracks_selection_on_expiry() {
    let mut f = Fixture::new();
    f.open();
    f.receive("a.md", b"one");
    f.receive("b.md", b"two");
    let now = Instant::now();
    f.state.open_received(Rect::new(0, 0, 10, 1), None, true);
    f.state
        .received_key(KeyCode::Char('a'), &mut ClientShellInput::default());
    assert_eq!(f.state.take_received_copy().unwrap().paths.len(), 2);
    f.state
        .finish_received_copy(crate::client::received_files::FileOutcome::Copied, now);
    f.key(KeyCode::F(2));
    f.key(KeyCode::Down);
    let out = f.confirm(5);
    f.complete_files(out);
    assert!(f.state.tick_received(now + Duration::from_secs(61)));
    assert_eq!(f.state.received.count(), 2);
    assert_eq!(f.state.files.queue_cursor, 1);
    assert!(!f.state.received.has_source(&f.remote));
    assert_eq!(f.state.received.file_row(1).unwrap().0, "b.md");
    f.key(KeyCode::Up);
    let out = f.confirm(6);
    f.complete_files(out);
    assert_eq!(fs::read(f.root.join("out/a.md")).unwrap(), b"one");
    assert_eq!(f.state.received.count(), 1);
}

#[test]
fn delete_in_files_forgets_only_the_selected_version_and_never_touches_disk() {
    let mut f = Fixture::new();
    f.open();
    for dir in ["one", "two", "three"] {
        fs::create_dir(f.root.join(dir)).unwrap();
        f.receive(&format!("{dir}/report.md"), dir.as_bytes());
    }
    assert!(f.key(KeyCode::Delete).actions.is_empty());
    assert_eq!(f.state.received.count(), 3);
    f.key(KeyCode::F(2));
    f.key(KeyCode::Down);
    let response = f.state.handle_input_bytes(b"\x1b[3~");
    assert!(response.requests.is_empty() && response.actions.is_empty());
    assert_eq!(f.state.received.count(), 2);
    assert_eq!(f.state.received.file_row(0).unwrap().0, "#1 report.md");
    assert_eq!(f.state.received.file_row(1).unwrap().0, "#3 report.md");
    f.key(KeyCode::Home);
    let area = Rect::new(0, 0, 120, 14);
    f.state.files.hits = f.state.render_files(&mut Buffer::empty(area), area, false);
    let button = f
        .state
        .files
        .hits
        .buttons
        .iter()
        .find(|(_, k)| *k == KeyCode::F(8))
        .unwrap()
        .0;
    let out = f.state.handle_raw_events(vec![click(button.x, button.y)]);
    assert!(out.requests.is_empty() && out.actions.is_empty());
    assert_eq!(f.state.received.count(), 1);
    let out = f.confirm(6);
    f.complete_files(out);
    assert_eq!(fs::read(f.root.join("out/report.md")).unwrap(), b"three");
    assert_eq!(f.state.received.count(), 0);
    for dir in ["one", "two", "three"] {
        assert_eq!(
            fs::read(f.root.join(dir).join("report.md")).unwrap(),
            dir.as_bytes()
        );
    }
    assert!(f.state.take_received_copy().is_none());
}

#[test]
fn right_click_and_insert_pick_nonadjacent_versions_for_copy_and_delete() {
    let mut f = Fixture::new();
    f.open();
    let paths = ["one.md", "two.md", "three.md"].map(|s| f.receive(s, s.as_bytes()));
    f.key(KeyCode::F(2));
    let area = Rect::new(0, 0, 156, 15);
    let mut buf = Buffer::empty(area);
    f.state.files.hits = f.state.render_files(&mut buf, area, false);
    let rows = f.state.files.hits.rows[0];
    let row_text = |y| {
        (rows.x..rows.right())
            .map(|x| buf[(x, y)].symbol())
            .collect::<String>()
    };
    assert!(row_text(rows.y - 1).contains("Received"));
    let stamp = f.state.received.file_row(0).unwrap().3;
    assert_eq!(stamp.len(), 19);
    assert!(row_text(rows.y).ends_with(stamp));
    let out = f.state.handle_input_bytes(b"\x1b[2~");
    assert!(out.requests.is_empty());
    assert_eq!(f.state.files.queue_cursor, 1);
    let right = RawInputEvent::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Right),
        column: rows.x + 1,
        row: rows.y + 2,
        modifiers: KeyModifiers::NONE,
    });
    let out = f.state.handle_raw_events(vec![right]);
    assert!(out.requests.is_empty() && out.actions.is_empty());
    assert_eq!(f.state.files.queue_marks, BTreeSet::from([0, 2]));
    f.key(KeyCode::Up);
    assert_eq!(f.state.files.queue_cursor, 1);
    f.state.render_files(&mut buf, area, false);
    for delta in [0, 2] {
        assert_eq!(
            buf[(rows.x + 1, rows.y + delta)].fg,
            f.state.config.palette.yellow
        );
    }
    let out = f.confirm(5);
    f.complete_files(out);
    assert_eq!(f.state.received.count(), 3);
    assert!(f.state.files.queue_marks.is_empty());
    for name in ["one.md", "three.md"] {
        assert_eq!(
            fs::read(f.root.join("out").join(name)).unwrap(),
            name.as_bytes()
        );
    }
    assert!(!f.root.join("out/two.md").exists());
    f.key(KeyCode::Char(' '));
    f.key(KeyCode::Char('*'));
    assert_eq!(f.state.files.queue_marks, BTreeSet::from([0, 2]));
    let out = f.key(KeyCode::F(8));
    assert!(out.requests.is_empty() && out.actions.is_empty());
    assert_eq!(f.state.received.count(), 1);
    assert_eq!(f.state.received.file_row(0).unwrap().0, "two.md");
    assert!(paths.iter().all(|p| p.exists()));
    assert!(f.state.take_received_copy().is_none());
}

#[test]
fn folder_batch_can_go_to_another_folder_or_the_desktop_queue() {
    for to_queue in [false, true] {
        let mut f = Fixture::new();
        for name in ["a", "b", "c"] {
            fs::write(f.root.join("in").join(name), name).unwrap();
        }
        f.open();
        if to_queue {
            f.key(KeyCode::Tab);
            f.key(KeyCode::F(2));
            f.key(KeyCode::Tab);
        }
        f.key(KeyCode::Char('+'));
        assert_eq!(f.state.files.panels[0].marks.len(), 3);
        f.key(KeyCode::Char('-'));
        assert!(f.state.files.panels[0].marks.is_empty());
        f.key(KeyCode::Insert);
        f.key(KeyCode::Down);
        f.key(KeyCode::Insert);
        assert_eq!(f.state.files.panels[0].marks, BTreeSet::from([1, 3]));
        assert!(f.key(KeyCode::F(8)).actions.is_empty());
        let out = f.confirm(5);
        f.complete_files(out);
        assert!(f.state.files.panels[0].marks.is_empty());
        if to_queue {
            assert_eq!(f.state.received.count(), 2);
            assert_eq!(f.state.received.file_row(0).unwrap().0, "a");
            assert_eq!(f.state.received.file_row(1).unwrap().0, "c");
            assert!(!f.root.join("out/a").exists());
        } else {
            assert_eq!(fs::read(f.root.join("out/a")).unwrap(), b"a");
            assert_eq!(fs::read(f.root.join("out/c")).unwrap(), b"c");
            assert!(!f.root.join("out/b").exists());
        }
        assert!(f.root.join("in/b").exists());
    }
}

#[test]
fn marked_versions_follow_rotation_and_new_arrivals_never_join_a_move() {
    let mut f = Fixture::new();
    f.state.config.preferences.clipboard_history = Some(10);
    f.open();
    for i in 0..10 {
        f.receive(&format!("v{i}"), b"v");
    }
    f.key(KeyCode::F(2));
    f.key(KeyCode::Down);
    f.key(KeyCode::Insert);
    f.key(KeyCode::End);
    f.key(KeyCode::Insert);
    f.receive("v10", b"new");
    assert_eq!(f.state.files.queue_marks, BTreeSet::from([0, 8]));
    let out = f.confirm(6);
    f.receive("v11", b"newer");
    f.complete_files(out);
    for name in ["v1", "v9"] {
        assert!(f.root.join("out").join(name).exists());
    }
    for name in ["v2", "v10", "v11"] {
        assert!(!f.root.join("out").join(name).exists());
    }
    assert!(f.state.files.queue_marks.is_empty());
    assert_eq!(
        f.state
            .received
            .file_row(f.state.received.count() - 1)
            .unwrap()
            .0,
        "v11"
    );
}

#[test]
fn confirmation_can_wait_or_cancel_without_traffic_and_obeys_pane_bounds() {
    let mut f = Fixture::new();
    fs::write(f.root.join("in/one"), b"1").unwrap();
    fs::write(f.root.join("out/one"), b"saved").unwrap();
    f.open();
    assert!(f.key(KeyCode::F(5)).actions.is_empty());
    assert!(!f
        .state
        .tick_files(Instant::now() + Duration::from_secs(999)));
    f.paint_files(30, 6);
    assert!(f.key(KeyCode::Enter).actions.is_empty());
    assert!(f.key(KeyCode::Char('y')).actions.is_empty());
    assert!(f.key(KeyCode::Esc).actions.is_empty());
    assert!(f.state.files.transfer.is_none());
    assert!(f.key(KeyCode::F(5)).actions.is_empty());
    for prompt in [0, 1] {
        for width in 20..=92 {
            let bounds = Rect::new(4, 2, width, 15);
            let mut b = Buffer::empty(bounds);
            let hits = f.state.render_files(&mut b, bounds, false);
            assert!(hits
                .dialog
                .iter()
                .all(|(r, _)| r.intersection(bounds) == *r));
            f.state.files.hits = hits;
        }
        let (r, _) = f.state.files.hits.dialog[prompt];
        let mut out = ClientShellInput::default();
        f.state.files_mouse(
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: r.x,
                row: r.y,
                modifiers: KeyModifiers::NONE,
            },
            &mut out,
        );
        f.complete_files(out);
    }
    assert!(f.state.files.transfer.is_none());
    assert_eq!(fs::read(f.root.join("out/one")).unwrap(), b"saved");
}

#[test]
fn overwrite_all_and_skip_all_only_apply_to_conflicts_in_this_move() {
    for replace in [true, false] {
        let mut f = Fixture::new();
        f.open();
        for name in ["a", "b", "c"] {
            f.receive(name, b"new contents");
            if name != "b" {
                fs::write(f.root.join("out").join(name), b"original").unwrap();
            }
        }
        f.key(KeyCode::F(2));
        f.key(KeyCode::Char('+'));
        let out = f.confirm(6);
        f.complete_files(out);
        assert_eq!(f.state.received.count(), 3);
        assert!(!f.state.tick_files(Instant::now() + Duration::from_secs(90)));
        let out = f.key(KeyCode::Char(if replace { 'a' } else { 's' }));
        f.complete_files(out);
        assert!(f.state.files.transfer.is_none());
        assert_eq!(f.state.received.count(), if replace { 0 } else { 2 });
        assert_eq!(f.state.files.queue_marks.len(), f.state.received.count());
        for name in ["a", "b", "c"] {
            let expected: &[u8] = if name == "b" || replace {
                b"new contents"
            } else {
                b"original"
            };
            assert_eq!(fs::read(f.root.join("out").join(name)).unwrap(), expected);
        }
        f.receive("b", b"again");
        f.key(KeyCode::Char('-'));
        f.key(KeyCode::End);
        let out = f.confirm(5);
        f.complete_files(out);
        assert!(f
            .state
            .files
            .transfer
            .as_ref()
            .is_some_and(|t| t.prompt.is_some()));
        assert_eq!(fs::read(f.root.join("out/b")).unwrap(), b"new contents");
    }
}

#[test]
fn only_approved_unchanged_target_can_be_replaced_after_verified_multi_chunk_move() {
    for change in [false, true] {
        let mut f = Fixture::new();
        f.open();
        let data = vec![7; CHUNK_BYTES + 10];
        f.receive("large", &data);
        let target = f.root.join("out/large");
        fs::write(&target, b"v1").unwrap();
        f.key(KeyCode::F(2));
        let out = f.confirm(6);
        f.complete_files(out);
        let read = f.key(KeyCode::Char('y')).actions.pop().unwrap();
        let first = f.respond(read).actions.pop().unwrap();
        let rest = f.respond(first);
        assert_eq!(fs::read(&target).unwrap(), b"v1");
        if change {
            fs::write(&target, b"v2-changed").unwrap();
        }
        f.complete_files(rest);
        assert_eq!(
            fs::read(&target).unwrap(),
            if change { b"v2-changed".to_vec() } else { data }
        );
        assert_eq!(fs::read_dir(f.root.join("out")).unwrap().count(), 1);
        assert_eq!(f.state.received.count(), usize::from(change));
    }
}
