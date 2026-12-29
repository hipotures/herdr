use super::*;
use crate::client::shell::tests::{snapshot, surface};
use crate::protocol::{PaneSurfacePatch, PaneSurfacePatchRow, SurfaceRect};

fn launch() -> (ClientShellState, PaneId) {
    let mut state = ClientShellState::new(ClientShellConfig::from_config(&Config::default()));
    let mut data = snapshot();
    let mut sibling = data.panes[0].clone();
    sibling.pane_id = "pane_2".into();
    sibling.focused = false;
    data.panes.push(sibling);
    state.set_endpoint_snapshot_for_generation(&ClientEndpointId::Local, 3, Box::new(data));
    let mut view = surface();
    let mut buf = Buffer::empty(Rect::new(0, 0, 90, 18));
    for cell in &mut buf.content {
        cell.set_symbol("#");
    }
    view.frame = FrameData::from_ratatui_buffer(&buf, None);
    let mut other = view.panes[0].clone();
    other.focused = false;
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
    view.panes.push(other);
    view.panes[0].rect = SurfaceRect {
        x: 40,
        y: 0,
        width: 50,
        height: 18,
    };
    view.panes[0].inner_rect = SurfaceRect {
        x: 41,
        y: 1,
        width: 48,
        height: 16,
    };
    state.set_pane_surface(view);
    state.compose(130, 24).unwrap();
    let mut out = ClientShellInput::default();
    state.open_mc("pane_1".into(), &mut out);
    assert!(out.actions.is_empty() && out.requests.is_empty());
    let request = state.mc_request.take().unwrap();
    assert_eq!(request.size, (48, 16));
    (state, request.id)
}

#[test]
fn owns_only_the_clicked_interior_and_keeps_background_patches_until_exit() {
    let (mut state, id) = launch();
    let frame = state.compose(130, 24).unwrap().to_ratatui_buffer().unwrap();
    let area = state.hits.panes[0].inner_rect;
    assert_eq!(area, state.commanders[0].bounds);
    assert_eq!(frame[(area.x, area.y)].symbol(), "O");
    assert_eq!(frame[(area.x - 1, area.y)].symbol(), "#");
    assert_eq!(frame[(area.x, area.y - 1)].symbol(), "#");
    assert_eq!(frame[(area.x - 5, area.y)].symbol(), "#");
    let row = |x| PaneSurfacePatchRow {
        x,
        y: 1,
        cells: vec![CellData::from_ratatui_cell(&ratatui::buffer::Cell::new(
            "!",
        ))],
    };
    let patch = PaneSurfacePatch {
        boot_id: "boot-1".into(),
        projection_revision: 1,
        base_surface_revision: 1,
        surface_revision: 2,
        panes: state.pane_surface.as_ref().unwrap().panes.clone(),
        rows: vec![row(41), row(1)],
        cursor: None,
    };
    let ClientPaneSurfacePatchOutcome::Applied(Some(shown)) = state.apply_pane_surface_patch(patch)
    else {
        panic!("expected a sibling patch")
    };
    assert_eq!(shown.rows.len(), 1);
    assert_eq!(shown.rows[0].x, state.hits.panes[1].inner_rect.x);
    assert!(state.mc_finished(id, Ok(())));
    let frame = state.compose(130, 24).unwrap().to_ratatui_buffer().unwrap();
    assert_eq!(frame[(area.x, area.y)].symbol(), "!");
}

#[test]
fn alt_release_focus_loss_and_f12_restore_the_native_keybar() {
    let (mut state, _) = launch();
    state.compose(130, 24).unwrap();
    let alt = |kind| {
        RawInputEvent::Key(
            TerminalKey::new(
                KeyCode::Modifier(ModifierKeyCode::LeftAlt),
                KeyModifiers::ALT,
            )
            .with_kind(kind),
        )
    };
    let f12 = || RawInputEvent::Key(TerminalKey::new(KeyCode::F(12), KeyModifiers::NONE));
    for event in [
        alt(KeyEventKind::Press),
        alt(KeyEventKind::Release),
        f12(),
        f12(),
        alt(KeyEventKind::Press),
        RawInputEvent::OuterFocusLost,
    ] {
        let expected = !state.commanders[0].bar();
        let out = state.handle_raw_events(vec![event]);
        assert!(!out
            .requests
            .iter()
            .any(|r| matches!(r, ClientMessage::ClientShellPaneInput { .. })));
        let frame = state.compose(130, 24).unwrap().to_ratatui_buffer().unwrap();
        let area = state.commanders[0].bounds;
        assert_eq!(frame[(area.x, area.bottom() - 1)].symbol() == "1", expected);
        assert_eq!(frame[(area.x, area.bottom())].symbol(), "#");
    }
}

#[test]
fn keys_and_paste_never_reach_the_agent_even_while_mc_is_starting() {
    let (mut state, _) = launch();
    state.compose(130, 24).unwrap();
    assert!(state.host_keyboard_report_all_requested());
    assert!(state.clipboard_image_target().is_none());
    let out = state.handle_raw_events(vec![
        RawInputEvent::Paste("pwd".into()),
        RawInputEvent::Text(crate::input::TextCommit::new("text")),
        RawInputEvent::Key(TerminalKey::new(KeyCode::Down, KeyModifiers::NONE)),
        RawInputEvent::Key(TerminalKey::new(KeyCode::F(10), KeyModifiers::NONE)),
    ]);
    assert!(out.requests.is_empty() && out.actions.is_empty());
    state.snapshot.as_mut().unwrap().focused_pane_id = Some("pane_2".into());
    let out = state.handle_raw_events(vec![RawInputEvent::Paste("sibling".into())]);
    assert!(
        matches!(out.requests.as_slice(), [ClientMessage::ClientShellPaneInput {pane_id,..}] if pane_id=="pane_2")
    );
    assert_eq!(state.commanders.len(), 1);
    state.set_endpoint_snapshot_for_generation(&ClientEndpointId::Local, 4, Box::new(snapshot()));
    assert!(state.commanders.is_empty());
}

#[test]
fn only_choose_an_aligned_entry_in_the_generated_hotlist() {
    let labels = "header\n│ 中 Herdr Clipboard\n│    Herdr Local\n│    Herdr Server";
    assert_eq!(
        hotlist_position(labels, 2),
        Some(Position::Cell { column: 5, row: 3 })
    );
    assert_eq!(hotlist_position("Herdr Server", 2), None);
    assert_eq!(hotlist_position("Herdr Clipboard\n Herdr Local", 1), None);
    assert_eq!(hotlist_position("Herdr Clipboard\nHerdr Local", 2), None);
}
