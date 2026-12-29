use super::*;
use std::time::Instant;

fn desktop() -> (ClientShellState, ClientEndpointId) {
    let mut config = ClientShellConfig::from_config(&Config::default());
    config.clipboard_toast_enabled = false;
    let mut shell = ClientShellState::new(config);
    let profile = SavedSshEndpoint::new("Build", "dev@build.example", "agents").unwrap();
    let remote = ClientEndpointId::Ssh(profile.id.clone());
    shell.set_endpoint_catalog(&[profile]);
    shell.set_endpoint_status(&remote, ClientEndpointStatus::Online);
    shell.set_snapshot(Box::new(snapshot()));
    shell.set_pane_surface(surface());
    (shell, remote)
}

fn send(shell: &mut ClientShellState, id: &ClientEndpointId, path: &str, copied: bool) {
    shell.remember_received_file(id.clone(), path.into(), copied, Instant::now());
}

fn click(shell: &mut ClientShellState, rect: Rect) {
    assert!(!rect.is_empty());
    let outcome = shell.handle_raw_events(vec![RawInputEvent::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: rect.right() - 1,
        row: rect.y,
        modifiers: KeyModifiers::NONE,
    })]);
    assert!(outcome.repaint);
    assert!(outcome.requests.is_empty() && outcome.actions.is_empty());
}

fn draw(shell: &mut ClientShellState) -> String {
    // A wide grapheme owns its following cell in the terminal.
    let frame = shell.compose(110, 30).unwrap().frame;
    let mut text = String::new();
    for row in frame.cells.chunks(usize::from(frame.width)) {
        let mut x = 0;
        while x < row.len() {
            let symbol = row[x].symbol.as_str();
            text.push_str(symbol);
            x += symbol.width().max(1);
        }
        text.push('\n');
    }
    text
}

#[test]
fn single_file_replaces_the_dot_until_a_successful_retry() {
    let (mut shell, remote) = desktop();
    shell.collapsed_endpoints.insert(remote.clone());
    let original = draw(&mut shell);
    assert!(original.contains('●'));
    send(&mut shell, &remote, "/cache/1/paper.pdf", true);
    let text = draw(&mut shell);
    assert!(text.contains("📋 1"), "{text}");
    assert!(!text.contains("paper.pdf"));
    assert!(text.contains("LIVE"));
    let button = shell.hits.received_button;
    assert_eq!(button.y, shell.layout(110, 30).tab_bar.y);
    assert!(!button.intersects(shell.hits.new_tab));
    assert_eq!(shell.hits.received_machines.len(), 1);
    let icon = shell.hits.received_machines[0].0;
    click(&mut shell, icon);
    assert_eq!(
        shell.take_received_copy(),
        Some("/cache/1/paper.pdf".into())
    );
    assert!(shell.take_received_copy().is_none());
    click(&mut shell, icon);
    assert!(shell.take_received_copy().is_none());
    shell.finish_received_copy(false, Instant::now());
    assert!(draw(&mut shell).contains("📋 1"));
    assert!(shell.collapsed_endpoints.contains(&remote));
    click(&mut shell, button);
    assert!(shell.take_received_copy().is_some());
    shell.finish_received_copy(true, Instant::now());
    let after = draw(&mut shell);
    assert!(!after.contains('📋'));
    assert!(after.contains('●'));
    assert!(shell.hits.received_machines.is_empty());
    assert!(shell.hits.received_button.is_empty());
}

#[test]
fn header_uses_only_the_right_border_and_keeps_real_filenames_private() {
    let (mut shell, remote) = desktop();
    let mut frame = surface();
    let buf = Buffer::with_lines([
        "┌ recta ───────────────────────┐",
        "│LIVE                          │",
        "└──────────────────────────────┘",
    ]);
    let outer = buf.area;
    frame.frame = FrameData::from_ratatui_buffer(&buf, None);
    frame.panes[0].rect = outer.into();
    frame.panes[0].inner_rect = Rect::new(1, 1, outer.width - 2, 1).into();
    shell.set_pane_surface(frame);
    send(
        &mut shell,
        &remote,
        "/cache/1/01234567890123456789full.pdf",
        true,
    );
    send(
        &mut shell,
        &remote,
        "/cache/2/01234567890123456789full.pdf",
        false,
    );
    let text = draw(&mut shell);
    assert!(text.contains("┌ recta ─"));
    assert!(text.contains("📋 2 ─┐"), "{text}");
    let button = shell.hits.received_button;
    assert_eq!(button.y, shell.hits.panes[0].rect.y);
    click(&mut shell, button);
    let text = draw(&mut shell);
    assert_eq!(text.matches("01234567890123456789..").count(), 2);
    assert!(!text.contains("/cache") && !text.contains("full.pdf"));
    assert_eq!(shell.hits.received_rows.len(), 2);
    send(&mut shell, &remote, "/cache/3/another.pdf", true);
    draw(&mut shell);
    let second = shell.hits.received_rows[1].0;
    click(&mut shell, second);
    assert!(shell.overlay.is_none());
    assert_eq!(
        shell.take_received_copy(),
        Some("/cache/2/01234567890123456789full.pdf".into())
    );
    shell.finish_received_copy(true, Instant::now());
    assert!(draw(&mut shell).contains("📋 2"));
    assert_eq!(shell.hits.received_machines.len(), 1);
}

#[test]
fn machine_icon_filters_while_header_keeps_the_whole_desktop_queue() {
    let (mut shell, remote) = desktop();
    send(&mut shell, &remote, "/cache/1/one.md", true);
    send(
        &mut shell,
        &ClientEndpointId::Local,
        "/cache/2/two.md",
        true,
    );
    send(&mut shell, &remote, "/cache/3/three.md", true);
    assert!(draw(&mut shell).contains("📋 3"));
    let icon = shell
        .hits
        .received_machines
        .iter()
        .find(|(_, id)| id == &remote)
        .unwrap()
        .0;
    click(&mut shell, icon);
    let menu = draw(&mut shell);
    assert!(menu.contains("one.md") && menu.contains("three.md"));
    assert!(!menu.contains("two.md"));
    assert!(shell.handle_input_bytes(b"\x1b").requests.is_empty());
    assert!(shell.overlay.is_none());
    draw(&mut shell);
    let button = shell.hits.received_button;
    click(&mut shell, button);
    assert!(draw(&mut shell).contains("two.md"));
    let local_row = shell.hits.received_rows[1].0;
    click(&mut shell, local_row);
    assert_eq!(shell.take_received_copy(), Some("/cache/2/two.md".into()));
    shell.finish_received_copy(true, Instant::now());
    shell.set_endpoint_status(&remote, ClientEndpointStatus::WaitingForKey);
    draw(&mut shell);
    assert!(shell.hits.received_machines.is_empty());
    assert!(!shell.hits.received_button.is_empty());
    assert!(shell
        .hits
        .machines
        .iter()
        .any(|m| m.endpoint_id == remote && !m.status_badge.is_empty()));
}

#[test]
fn long_list_handles_scroll_unicode_resize_and_cancellation() {
    let (mut shell, remote) = desktop();
    for index in 0..15 {
        send(
            &mut shell,
            &remote,
            &format!("/cache/{index}/界界界界界界界界界界界{index}.md"),
            true,
        );
    }
    draw(&mut shell);
    let button = shell.hits.received_button;
    click(&mut shell, button);
    assert!(draw(&mut shell).contains("界界界界界界界界界界.."));
    assert_eq!(shell.hits.received_rows.len(), 8);
    let mut outcome = ClientShellInput::default();
    shell.received_key(KeyCode::End, &mut outcome);
    draw(&mut shell);
    assert_eq!(shell.hits.received_rows.last().unwrap().1, 14);
    for (width, height) in [(12, 5), (2, 2), (1, 1), (90, 20)] {
        shell.compose(width, height).unwrap();
    }
    shell.received_key(KeyCode::Enter, &mut outcome);
    assert_eq!(
        shell.take_received_copy(),
        Some("/cache/14/界界界界界界界界界界界14.md".into())
    );
    shell.finish_received_copy(true, Instant::now());
    draw(&mut shell);
    click(&mut shell, button);
    draw(&mut shell);
    click(&mut shell, Rect::new(0, 0, 1, 1));
    assert!(shell.overlay.is_none());
    assert!(shell.take_received_copy().is_none());
    assert!(draw(&mut shell).contains("📋 14"));
}

#[test]
fn right_click_can_forget_a_missing_file_without_copying() {
    let (mut shell, remote) = desktop();
    send(&mut shell, &remote, "/cache/gone.pdf", false);
    draw(&mut shell);
    let rect = shell.hits.received_button;
    shell.handle_raw_events(vec![RawInputEvent::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Right),
        column: rect.x,
        row: rect.y,
        modifiers: KeyModifiers::NONE,
    })]);
    assert!(draw(&mut shell).contains("gone.pdf"));
    assert!(shell.handle_input_bytes(b"\x1b[3~").requests.is_empty());
    assert!(shell.overlay.is_none());
    assert!(shell.take_received_copy().is_none());
    assert!(!draw(&mut shell).contains('📋'));
}
