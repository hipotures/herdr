use super::*;
use crate::client::received_files::{FileAction, FileOutcome};
use std::time::{Duration, Instant};

fn desktop() -> (ClientShellState, ClientEndpointId) {
    let mut config = ClientShellConfig::from_config(&Config::default());
    config.clipboard_toast_enabled = false;
    let mut shell = ClientShellState::new(config);
    let profile = SavedSshEndpoint::new("Build", "dev@build.example", "agents").unwrap();
    let remote = ClientEndpointId::Ssh(profile.id.clone());
    shell.set_endpoint_catalog(&[profile]);
    shell.set_endpoint_status(&remote, ClientEndpointStatus::Online);
    shell.set_endpoint_snapshot(&remote, Box::new(snapshot()));
    assert!(shell.activate_endpoint_projection(&remote));
    shell.set_pane_surface(surface());
    (shell, remote)
}

fn send(shell: &mut ClientShellState, id: &ClientEndpointId, path: &str, copied: bool) {
    shell.remember_received_file(
        id.clone(),
        Some("pane_1".into()),
        path.into(),
        None,
        copied,
        Instant::now(),
    );
}

fn click(shell: &mut ClientShellState, rect: Rect) {
    assert!(!rect.is_empty());
    let outcome = shell.handle_raw_events(vec![RawInputEvent::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: rect.x + rect.width / 2,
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
    let button = shell.hits.received_buttons[0].0;
    assert_eq!(button.y, shell.layout(110, 30).tab_bar.y);
    assert!(!button.intersects(shell.hits.new_tab));
    assert_eq!(shell.hits.received_machines.len(), 1);
    let icon = shell.hits.received_machines[0].0;
    click(&mut shell, icon);
    assert_eq!(
        shell
            .take_received_copy()
            .map(|r| r.paths.into_iter().next().unwrap()),
        Some("/cache/1/paper.pdf".into())
    );
    assert!(shell.take_received_copy().is_none());
    click(&mut shell, icon);
    assert!(shell.take_received_copy().is_none());
    shell.finish_received_copy(FileOutcome::Failed, Instant::now());
    assert!(draw(&mut shell).contains("📋 1"));
    assert!(shell.collapsed_endpoints.contains(&remote));
    click(&mut shell, button);
    assert!(shell.take_received_copy().is_some());
    let now = Instant::now();
    shell.finish_received_copy(FileOutcome::Copied, now);
    assert!(!shell.tick_received(now + Duration::from_secs(59)));
    assert!(draw(&mut shell).contains("📋 1"));
    assert!(shell.tick_received(now + Duration::from_secs(60)));
    let after = draw(&mut shell);
    assert!(!after.contains('📋'));
    assert!(after.contains('●'));
    assert!(shell.hits.received_machines.is_empty());
    assert!(shell.hits.received_buttons.is_empty());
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
    let button = shell.hits.received_buttons[0].0;
    assert_eq!(button.y, shell.hits.panes[0].rect.y);
    click(&mut shell, button);
    let text = draw(&mut shell);
    assert!(text.contains("#1 01234567890123456.."), "{text}");
    assert!(text.contains("#2 01234567890123456.."), "{text}");
    assert!(!text.contains("/cache") && !text.contains("full.pdf"));
    assert_eq!(shell.hits.received_rows.len(), 2);
    send(&mut shell, &remote, "/cache/3/another.pdf", true);
    draw(&mut shell);
    let second = shell.hits.received_rows[1].0;
    click(&mut shell, second);
    assert!(shell.overlay.is_none());
    assert_eq!(
        shell
            .take_received_copy()
            .map(|r| r.paths.into_iter().next().unwrap()),
        Some("/cache/2/01234567890123456789full.pdf".into())
    );
    let now = Instant::now();
    shell.finish_received_copy(FileOutcome::Copied, now);
    assert!(draw(&mut shell).contains("📋 3"));
    assert!(shell.tick_received(now + Duration::from_secs(60)));
    assert!(draw(&mut shell).contains("📋 2"));
    assert_eq!(shell.hits.received_machines.len(), 1);
}

#[test]
fn machine_and_pane_icons_filter_while_global_menu_keeps_all_sources() {
    let (mut shell, remote) = desktop();
    send(&mut shell, &remote, "/cache/1/one.md", true);
    send(
        &mut shell,
        &ClientEndpointId::Local,
        "/cache/2/two.md",
        true,
    );
    send(&mut shell, &remote, "/cache/3/three.md", true);
    assert!(draw(&mut shell).contains("📋 2"));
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
    let button = shell.hits.received_buttons[0].0;
    click(&mut shell, button);
    assert!(!draw(&mut shell).contains("two.md"));
    shell.handle_input_bytes(b"\x1b");
    shell.open_received(button, None, true);
    assert!(draw(&mut shell).contains("two.md"));
    let local_row = shell.hits.received_rows[1].0;
    click(&mut shell, local_row);
    assert_eq!(
        shell
            .take_received_copy()
            .map(|r| r.paths.into_iter().next().unwrap()),
        Some("/cache/2/two.md".into())
    );
    let now = Instant::now();
    shell.finish_received_copy(FileOutcome::Copied, now);
    assert!(shell.tick_received(now + Duration::from_secs(60)));
    shell.set_endpoint_status(&remote, ClientEndpointStatus::WaitingForKey);
    draw(&mut shell);
    assert!(shell.hits.received_machines.is_empty());
    assert_eq!(shell.received.count(), 3);
    assert!(!shell.received.has_source(&ClientEndpointId::Local));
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
    let button = shell.hits.received_buttons[0].0;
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
        shell
            .take_received_copy()
            .map(|r| r.paths.into_iter().next().unwrap()),
        Some("/cache/14/界界界界界界界界界界界14.md".into())
    );
    let now = Instant::now();
    shell.finish_received_copy(FileOutcome::Copied, now);
    assert!(shell.tick_received(now + Duration::from_secs(60)));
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
    let rect = shell.hits.received_buttons[0].0;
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

fn open_queue(shell: &mut ClientShellState) -> String {
    draw(shell);
    let rect = shell.hits.received_buttons[0].0;
    click(shell, rect);
    draw(shell)
}

#[test]
fn batch_uses_the_open_selection_and_new_arrivals_never_inherit_its_deadline() {
    for zip in [false, true] {
        let (mut shell, remote) = desktop();
        let now = Instant::now();
        send(&mut shell, &remote, "/cache/1/a.md", true);
        send(&mut shell, &remote, "/cache/2/b.md", false);
        let menu = open_queue(&mut shell);
        assert!(menu.contains("All (2)") && menu.contains("ZIP"), "{menu}");
        send(&mut shell, &remote, "/cache/3/c.md", true);
        assert!(!draw(&mut shell).contains("c.md"));
        let rect = shell.hits.received_batch[usize::from(zip)];
        click(&mut shell, rect);
        assert!(shell.overlay.is_none());
        let request = shell.take_received_copy().unwrap();
        assert_eq!(request.action == FileAction::Zip, zip);
        assert_eq!(
            request.paths,
            [
                std::path::Path::new("/cache/1/a.md"),
                std::path::Path::new("/cache/2/b.md")
            ]
        );
        send(&mut shell, &remote, "/cache/4/d.md", true);
        shell.finish_received_copy(FileOutcome::Copied, now);
        let text = open_queue(&mut shell);
        assert!(text.contains("All (4)") && !text.contains('✓'), "{text}");
        let buffer = shell.compose(110, 30).unwrap().to_ratatui_buffer().unwrap();
        let palette = &shell.config.palette;
        let row = |index: usize| {
            let rect = shell.hits.received_rows[index].0;
            assert_eq!(buffer[(rect.x, rect.y)].symbol(), " ");
            &buffer[(rect.x + 1, rect.y)]
        };
        assert_eq!(row(0).bg, palette.green);
        assert_eq!(row(0).fg, panel_contrast_fg(palette));
        assert_eq!(row(1).fg, palette.green);
        assert_eq!(row(2).fg, palette.text);
        assert!(!shell.tick_received(now + Duration::from_secs(59)));
        assert!(shell.tick_received(now + Duration::from_secs(60)));
        let text = draw(&mut shell);
        assert!(text.contains("All (2)") && !text.contains("a.md") && text.contains("d.md"));
        assert!(!shell.tick_received(now + Duration::from_secs(999)));
        let rect = shell.hits.received_batch[1];
        click(&mut shell, rect);
        let remaining = shell.take_received_copy().unwrap();
        assert_eq!(remaining.action, FileAction::Zip);
        assert!(remaining.paths[0].ends_with("c.md") && remaining.paths[1].ends_with("d.md"));
    }
}

#[test]
fn browsing_and_failed_copy_do_not_arm_timers_and_retry_extends_only_one_file() {
    let (mut shell, remote) = desktop();
    let now = Instant::now();
    for path in ["/cache/1/first.md", "/cache/2/second.md"] {
        send(&mut shell, &remote, path, true);
    }
    open_queue(&mut shell);
    let mut outcome = ClientShellInput::default();
    shell.received_key(KeyCode::Down, &mut outcome);
    shell.received_key(KeyCode::Esc, &mut outcome);
    assert!(!shell.tick_received(now + Duration::from_secs(90)));
    open_queue(&mut shell);
    shell.received_key(KeyCode::Char('z'), &mut outcome);
    assert!(shell.take_received_copy().unwrap().action == FileAction::Zip);
    shell.finish_received_copy(FileOutcome::Failed, now);
    assert!(!shell.tick_received(now + Duration::from_secs(90)));
    open_queue(&mut shell);
    shell.received_key(KeyCode::Char('a'), &mut outcome);
    assert_eq!(shell.take_received_copy().unwrap().paths.len(), 2);
    shell.finish_received_copy(FileOutcome::Copied, now);
    open_queue(&mut shell);
    let first = shell.hits.received_rows[0].0;
    click(&mut shell, first);
    assert_eq!(shell.take_received_copy().unwrap().paths.len(), 1);
    shell.finish_received_copy(FileOutcome::Copied, now + Duration::from_secs(40));
    assert!(shell.tick_received(now + Duration::from_secs(60)));
    assert!(draw(&mut shell).contains("📋 1"));
    assert!(!shell.tick_received(now + Duration::from_secs(99)));
    assert!(shell.tick_received(now + Duration::from_secs(100)));
    assert!(!draw(&mut shell).contains('📋'));
}

#[test]
fn batch_from_machine_excludes_other_sources() {
    let (mut shell, remote) = desktop();
    send(&mut shell, &remote, "/cache/1/a.md", true);
    send(
        &mut shell,
        &ClientEndpointId::Local,
        "/cache/2/local.md",
        true,
    );
    send(&mut shell, &remote, "/cache/3/b.md", true);
    draw(&mut shell);
    let icon = shell
        .hits
        .received_machines
        .iter()
        .find(|(_, id)| id == &remote)
        .unwrap()
        .0;
    click(&mut shell, icon);
    assert!(draw(&mut shell).contains("All (2)"));
    let zip = shell.hits.received_batch[1];
    click(&mut shell, zip);
    let selection = shell.take_received_copy().unwrap();
    assert!(selection.action == FileAction::Zip && selection.paths.len() == 2);
    assert!(selection.paths.iter().all(|p| !p.ends_with("local.md")));
}

#[test]
fn download_arrow_is_separate_from_copy_and_has_the_same_retry_window() {
    let (mut shell, remote) = desktop();
    shell.config.clipboard_toast_enabled = true;
    let now = Instant::now();
    for path in ["/cache/1/a.md", "/cache/2/b.md"] {
        send(&mut shell, &remote, path, true);
    }
    let text = open_queue(&mut shell);
    assert!(text.contains("│ ↓ "), "{text}");
    let row = shell.hits.received_rows[1].0;
    click(&mut shell, Rect::new(row.right() - 2, row.y, 1, 1));
    let req = shell.take_received_copy().unwrap();
    assert_eq!(req.action, FileAction::Download);
    assert_eq!(req.paths.len(), 1);
    assert!(req.paths[0].ends_with("b.md"));
    shell.finish_received_copy(
        FileOutcome::Saved("/home/demo/Downloads/b (2).md".into()),
        now,
    );
    assert!(shell
        .copy_feedback
        .as_ref()
        .unwrap()
        .message
        .contains("b (2).md"));
    assert!(!shell.tick_received(now + Duration::from_secs(59)));
    assert!(shell.tick_received(now + Duration::from_secs(60)));
    assert_eq!(shell.received.count(), 2);
    assert!(shell.received.file_row(1).unwrap().0.ends_with("b.md"));
}

#[test]
fn separate_pane_headers_keep_their_origin_across_focus_changes_and_arrivals() {
    let (mut shell, remote) = desktop();
    let mut snap = snapshot();
    let mut second = snap.panes[0].clone();
    second.pane_id = "pane_2".into();
    second.focused = false;
    snap.panes.push(second);
    shell.set_snapshot(Box::new(snap.clone()));
    let mut frame = surface();
    let buf = Buffer::with_lines([
        "┌ recta ───────────────────────┐",
        "│                              │",
        "└──────────────────────────────┘",
        "┌ astra ───────────────────────┐",
        "│                              │",
        "└──────────────────────────────┘",
    ]);
    frame.frame = FrameData::from_ratatui_buffer(&buf, None);
    let mut pane = frame.panes[0].clone();
    pane.pane_id = "pane_2".into();
    pane.focused = false;
    frame.panes.push(pane);
    for (i, pane) in frame.panes.iter_mut().enumerate() {
        let y = i as u16 * 3;
        pane.rect = Rect::new(0, y, buf.area.width, 3).into();
        pane.inner_rect = Rect::new(1, y + 1, buf.area.width - 2, 1).into();
    }
    shell.set_pane_surface(frame.clone());
    shell.remember_received_file(
        remote.clone(),
        None,
        "/cache/unknown.md".into(),
        None,
        false,
        Instant::now(),
    );
    assert!(!draw(&mut shell).contains("📋 1"));
    assert!(shell.hits.received_buttons.is_empty());
    send(&mut shell, &remote, "/cache/recta/one.md", true);
    assert!(draw(&mut shell)
        .lines()
        .any(|l| l.contains("recta") && l.contains("📋 1")));
    snap.panes[0].focused = false;
    snap.panes[1].focused = true;
    snap.focused_pane_id = Some("pane_2".into());
    shell.set_snapshot(Box::new(snap.clone()));
    frame.panes[0].focused = false;
    frame.panes[1].focused = true;
    frame.surface_revision += 1;
    shell.set_pane_surface(frame.clone());
    send(&mut shell, &remote, "/cache/recta/two.md", true);
    let view = draw(&mut shell);
    assert!(
        view.lines()
            .any(|l| l.contains("recta") && l.contains("📋 2")),
        "{view}"
    );
    assert!(view
        .lines()
        .any(|l| l.contains("astra") && !l.contains("📋")));
    shell.remember_received_file(
        remote.clone(),
        Some("pane_2".into()),
        "/cache/astra/one.md".into(),
        None,
        true,
        Instant::now(),
    );
    assert!(draw(&mut shell)
        .lines()
        .any(|l| l.contains("astra") && l.contains("📋 1")));
    assert_eq!(shell.hits.received_buttons.len(), 2);
    let recta = shell.hits.received_buttons[0].0;
    click(&mut shell, recta);
    let mut out = ClientShellInput::default();
    shell.received_key(KeyCode::Char('a'), &mut out);
    assert_eq!(
        shell.take_received_copy().unwrap().paths,
        vec![
            std::path::PathBuf::from("/cache/recta/one.md"),
            "/cache/recta/two.md".into()
        ]
    );
    let now = Instant::now();
    shell.finish_received_copy(FileOutcome::Copied, now);
    shell.tick_received(now + Duration::from_secs(60));
    draw(&mut shell);
    assert_eq!(shell.hits.received_buttons.len(), 1);
    let astra = shell.hits.received_buttons[0].0;
    click(&mut shell, astra);
    assert_eq!(
        shell.take_received_copy().unwrap().paths[0],
        std::path::Path::new("/cache/astra/one.md")
    );
    shell.finish_received_copy(FileOutcome::Failed, now);
    snap.boot_id = "replacement".into();
    frame.boot_id = snap.boot_id.clone();
    shell.set_snapshot(Box::new(snap));
    shell.set_pane_surface(frame);
    draw(&mut shell);
    assert!(shell.hits.received_buttons.is_empty());
    assert_eq!(shell.received.count(), 4);
}

#[test]
fn delete_button_in_the_pane_menu_forgets_a_duplicate_immediately() {
    let (mut shell, remote) = desktop();
    send(&mut shell, &remote, "/cache/one/report.md", true);
    send(&mut shell, &remote, "/cache/two/report.md", true);
    let menu = open_queue(&mut shell);
    assert!(menu.contains("#1 report.md") && menu.contains("#2 report.md"));
    let delete = shell.hits.received_delete;
    click(&mut shell, delete);
    assert_eq!(shell.received.count(), 1);
    assert!(shell.take_received_copy().is_none());
    draw(&mut shell);
    let button = shell.hits.received_buttons[0].0;
    click(&mut shell, button);
    assert_eq!(
        shell.take_received_copy().unwrap().paths[0],
        std::path::Path::new("/cache/two/report.md")
    );
}

#[test]
fn files_history_rotates_and_keeps_copied_entries_after_pane_expiry() {
    let (mut shell, remote) = desktop();
    for i in 0..51 {
        send(&mut shell, &remote, &format!("/cache/{i}.md"), true);
    }
    assert_eq!(shell.received.count(), 50);
    let first = shell.received.file_row(0).unwrap();
    assert_eq!(first.0, "1.md");
    let received_at = first.3.to_owned();
    assert_eq!(shell.received.file_row(49).unwrap().0, "50.md");
    let now = Instant::now();
    open_queue(&mut shell);
    shell.received_key(KeyCode::Char('a'), &mut ClientShellInput::default());
    assert_eq!(shell.take_received_copy().unwrap().paths.len(), 50);
    shell.finish_received_copy(FileOutcome::Copied, now);
    assert!(shell.tick_received(now + Duration::from_secs(60)));
    assert!(!draw(&mut shell).contains('📋'));
    assert_eq!(shell.received.count(), 50);
    assert_eq!(shell.received.file_row(0).unwrap().3, received_at);
    send(&mut shell, &remote, "/cache/new.md", false);
    assert!(draw(&mut shell).contains("📋 1"));
    let button = shell.hits.received_buttons[0].0;
    click(&mut shell, button);
    assert_eq!(
        shell.take_received_copy().unwrap().paths,
        [std::path::Path::new("/cache/new.md")]
    );
}

#[test]
fn clipboard_setting_trims_only_on_apply_and_persists_without_file_paths() {
    let path = std::env::temp_dir().join(format!(
        "herdr-history-{}.json",
        crate::client::endpoint::ProfileId::generate()
    ));
    let (mut shell, remote) = desktop();
    shell.config.preferences_path = Some(path.clone());
    shell.config.preferences.clipboard_history = Some(999);
    assert_eq!(shell.clipboard_history_limit(), 50);
    for i in 0..15 {
        send(&mut shell, &remote, &format!("/cache/{i}.md"), false);
    }
    shell.open_settings_overlay();
    draw(&mut shell);
    let tab = shell
        .hits
        .settings_tabs
        .iter()
        .find(|(_, s)| *s == ClientSettingsSection::Clipboard)
        .unwrap()
        .0;
    click(&mut shell, tab);
    assert!(draw(&mut shell).contains("50 files (default)"));
    assert_eq!(shell.hits.settings_choices.len(), 6);
    let choice = shell.hits.settings_choices[0].0;
    click(&mut shell, choice);
    shell.handle_input_bytes(b"\x1b");
    assert_eq!(shell.received.count(), 15);
    assert!(!path.exists());
    shell.open_settings_overlay();
    shell.handle_input_bytes(b"\x1b[D");
    assert!(matches!(
        shell.overlay,
        Some(ClientShellOverlay::Settings(ClientSettingsOverlay {
            section: ClientSettingsSection::Clipboard,
            selected: 2,
            ..
        }))
    ));
    shell.compose(42, 18).unwrap();
    assert!(shell
        .hits
        .settings_tabs
        .iter()
        .any(|(r, s)| *s == ClientSettingsSection::Clipboard && r.width >= 11));
    shell.move_settings_selection(-2);
    let out = shell.handle_input_bytes(b"\r");
    assert!(out.requests.is_empty() && out.actions.is_empty());
    assert_eq!(shell.received.count(), 10);
    assert_eq!(shell.received.file_row(0).unwrap().0, "5.md");
    shell.persist_chrome_preferences(&mut ClientShellInput::default());
    let json = std::fs::read_to_string(&path).unwrap();
    assert!(!json.contains("/cache/"));
    let restored = ClientShellState::new(
        ClientShellConfig::from_config(&Config::default()).with_preferences_path(path.clone()),
    );
    assert_eq!(restored.clipboard_history_limit(), 10);
    assert_eq!(restored.received.count(), 0);
    std::fs::remove_file(path).unwrap();
}
