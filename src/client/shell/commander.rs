//! Only the contents of the originating pane belong to MC. A hidden instance
//! keeps its PTY and screen, but has no hit targets and does not request draws.
use super::*;
use crate::{
    client::mc::{Launch, Session},
    input::{mouse::Position, TerminalKey},
    layout::PaneId,
    protocol::{CellData, CursorState},
    raw_input::RawInputEvent,
};
use crossterm::event::{
    KeyEventKind, KeyModifiers, ModifierKeyCode, MouseButton, MouseEvent, MouseEventKind,
};
use std::time::{Duration, Instant};

use crate::platform::mc::PLACES;
const LABELS: [&str; 3] = ["1 Clipboard", "2 Local", "3 Server"];

pub(super) struct Instance {
    pub(super) id: PaneId,
    endpoint: ClientEndpointId,
    generation: Option<u64>,
    boot: String,
    pub(super) pane: String,
    pub(super) bounds: Rect,
    session: Option<Box<Session>>,
    screen: Buffer,
    cells: Vec<CellData>,
    dirty: bool,
    position: Option<crate::pane::TerminalCursorState>,
    pinned: bool,
    alt: bool,
    pending: Option<(usize, Instant)>,
}

impl Instance {
    pub(super) fn matches(
        &self,
        endpoint: &ClientEndpointId,
        generation: Option<u64>,
        boot: &str,
    ) -> bool {
        &self.endpoint == endpoint && self.generation == generation && self.boot == boot
    }

    fn hide_shortcuts(&mut self) {
        self.alt = false;
        self.pinned = false;
        self.pending = None;
    }

    fn count(&self) -> usize {
        if self.session.as_ref().is_some_and(|s| s.server) {
            3
        } else {
            2
        }
    }

    fn bar(&self) -> bool {
        self.alt || self.pinned
    }

    pub(super) fn project(&mut self, bounds: Rect, focused: bool) {
        if !focused || self.bounds != bounds {
            self.hide_shortcuts();
        }
        self.bounds = bounds;
        if bounds.is_empty() {
            return;
        }
        let area = Rect::new(0, 0, bounds.width, bounds.height);
        if self.screen.area != area {
            self.screen = Buffer::empty(area);
            self.dirty = true;
        }
        if !self.dirty {
            return;
        }
        self.dirty = false;
        if let Some(session) = self.session.as_mut() {
            session.resize(bounds.width, bounds.height);
            self.position = session
                .terminal
                .ghostty
                .render_buffer(&mut self.screen, area, true);
        } else {
            self.screen
                .set_stringn(0, 0, "Opening MC…", bounds.width as usize, Style::default());
        }
        // Keep the parsed screen while unrelated panes update. Cells in the
        // destination frame reuse their symbol storage on each composition.
        self.cells.clear();
        self.cells
            .extend(self.screen.content.iter().map(CellData::from_ratatui_cell));
    }

    pub(super) fn cursor(&self) -> Option<CursorState> {
        let c = self.position?;
        Some(CursorState {
            x: self.bounds.x + c.x,
            y: self.bounds.y + c.y,
            visible: c.visible,
            shape: c.shape,
        })
    }

    pub(super) fn compose(&self, frame: &mut FrameData, palette: &Palette, focused: bool) {
        let b = self.bounds;
        for (dy, row) in self.cells.chunks_exact(b.width as usize).enumerate() {
            let from = (usize::from(b.y) + dy) * usize::from(frame.width) + usize::from(b.x);
            frame.cells[from..from + row.len()].clone_from_slice(row);
        }
        if focused {
            frame.cursor = self.cursor();
        }
        if focused && self.bar() {
            let mut strip = Buffer::empty(Rect::new(0, 0, b.width, 1));
            let base = Style::default().fg(palette.text).bg(palette.surface0);
            strip.set_style(strip.area, base);
            for (index, label) in LABELS.iter().take(self.count()).enumerate() {
                let x = index * usize::from(b.width) / self.count();
                let end = (index + 1) * usize::from(b.width) / self.count();
                if end > x {
                    strip.set_stringn(x as u16, 0, label, end - x, base);
                    strip[(x as u16, 0)]
                        .set_style(base.fg(palette.yellow).add_modifier(Modifier::BOLD));
                }
            }
            let start = usize::from(b.bottom() - 1) * usize::from(frame.width) + usize::from(b.x);
            for (to, cell) in frame.cells[start..].iter_mut().zip(strip.content.iter()) {
                *to = CellData::from_ratatui_cell(cell);
            }
        }
    }

    fn choose(&mut self, index: usize) {
        self.hide_shortcuts();
        if index >= self.count() {
            return;
        }
        if let Some(session) = &self.session {
            // Use MC's own directory hotlist. Do not type a path, a command
            // or an Enter key into an unknown program, editor or dialog.
            if session.terminal.mouse_reporting_enabled() {
                self.pending = Some((index, Instant::now()));
                session.write(&b"\x1c"[..]);
            }
        }
    }

    fn follow_hotlist(&mut self) {
        let Some((index, since)) = self.pending else {
            return;
        };
        let Some(session) = &self.session else { return };
        if since.elapsed() > Duration::from_secs(2) {
            self.pending = None;
            return;
        }
        let Some(pos) = hotlist_position(&session.terminal.visible_text(), index) else {
            return;
        };
        self.pending = None;
        let mut bytes = vec![];
        for _ in 0..2 {
            for kind in [
                MouseEventKind::Down(MouseButton::Left),
                MouseEventKind::Up(MouseButton::Left),
            ] {
                let Some(event) =
                    session
                        .terminal
                        .encode_mouse_button(kind, pos, KeyModifiers::NONE)
                else {
                    return;
                };
                bytes.extend(event);
            }
        }
        session.write(bytes);
    }

    fn key(&mut self, key: &TerminalKey) -> bool {
        self.pending = None;
        if key.code == KeyCode::F(12) && key.modifiers.is_empty() {
            if key.kind == KeyEventKind::Press {
                self.pinned = !self.pinned;
            }
            return true;
        }
        if self.bar() || key.modifiers == KeyModifiers::ALT {
            let index = match key.code {
                KeyCode::F(n @ 1..=3) => Some(usize::from(n - 1)),
                KeyCode::Char(c @ '1'..='3') => Some(c as usize - '1' as usize),
                _ => None,
            };
            if let Some(index) = index {
                if key.kind == KeyEventKind::Press {
                    self.choose(index);
                }
                return true;
            }
        }
        let bar = self.bar();
        self.hide_shortcuts();
        if !(bar && key.code == KeyCode::Esc) {
            if let Some(session) = &self.session {
                session.write(session.terminal.encode_terminal_key(key.clone()));
            }
        }
        bar
    }

    fn mouse(&mut self, event: MouseEvent) -> bool {
        let column = event.column - self.bounds.x;
        let row = event.row - self.bounds.y;
        if matches!(event.kind, MouseEventKind::Down(_)) {
            self.pending = None;
        }
        if self.bar() && event.row == self.bounds.bottom() - 1 {
            if event.kind == MouseEventKind::Down(MouseButton::Left) {
                let index =
                    ((usize::from(column) + 1) * self.count() - 1) / usize::from(self.bounds.width);
                self.choose(index);
                return true;
            }
            return false;
        }
        let Some(session) = &self.session else {
            return false;
        };
        let pos = Position::Cell { column, row };
        let t = &session.terminal;
        let k = event.kind;
        let m = event.modifiers;
        let bytes = match k {
            MouseEventKind::Down(_) | MouseEventKind::Up(_) => t.encode_mouse_button(k, pos, m),
            MouseEventKind::Drag(_) | MouseEventKind::Moved => t.encode_mouse_motion(k, pos, m),
            _ => t.encode_mouse_wheel(k, pos, m),
        };
        if let Some(bytes) = bytes {
            session.write(bytes);
        }
        false
    }
}

// Look for the two adjacent, aligned profile entries before targeting a row.
// If a keymap remaps Ctrl+backslash or a dialog is in front, fail closed.
fn hotlist_position(text: &str, index: usize) -> Option<Position> {
    let rows: Vec<_> = text.lines().collect();
    for (i, row) in rows.iter().enumerate() {
        let Some((prefix, _)) = row.split_once(PLACES[0]) else {
            continue;
        };
        let col = prefix.width();
        let same = |n: usize| {
            rows.get(i + n)
                .and_then(|line| line.split_once(PLACES[n]))
                .is_some_and(|(p, _)| p.width() == col)
        };
        if same(1) && same(index) {
            return Some(Position::Cell {
                column: u16::try_from(col).ok()?,
                row: u16::try_from(i + index).ok()?,
            });
        }
    }
    None
}

impl ClientShellState {
    pub(super) fn mc_for(&self, pane: &str) -> Option<usize> {
        if self.commanders.is_empty() {
            return None;
        }
        let boot = &self.snapshot.as_ref()?.boot_id;
        self.commanders.iter().position(|mc| {
            mc.pane == pane
                && mc.matches(
                    &self.active_endpoint_id,
                    self.active_snapshot_generation,
                    boot,
                )
        })
    }

    pub(super) fn active_mc(&self) -> Option<usize> {
        if self.commanders.is_empty()
            || self.mode != ClientShellMode::Terminal
            || self.overlay.is_some()
            || self.popup_pending
            || self.popup_terminal_id.is_some()
        {
            return None;
        }
        self.mc_for(self.snapshot.as_ref()?.focused_pane_id.as_deref()?)
    }

    pub(super) fn open_mc(&mut self, pane: String, out: &mut ClientShellInput) {
        if self.file_pane() == Some(&pane) {
            self.set_endpoint_error("Close Files with Esc first");
            return;
        }
        if self.focused_pane_id().as_ref() != Some(&pane) {
            self.push_endpoint_method(
                crate::api::schema::Method::PaneFocus(crate::api::schema::PaneTarget {
                    pane_id: pane.clone(),
                }),
                out,
            );
        }
        if self.mc_for(&pane).is_some() {
            return;
        }
        let Some(snapshot) = &self.snapshot else {
            return;
        };
        let Some(owner) = snapshot.panes.iter().find(|p| p.pane_id == pane) else {
            return;
        };
        let cwd = owner
            .foreground_cwd
            .as_ref()
            .or(owner.cwd.as_ref())
            .filter(|s| crate::file_transfer::browser::safe_path(s))
            .cloned();
        let size = self
            .hits
            .panes
            .iter()
            .find(|h| h.pane_id == pane && !h.inner_rect.is_empty())
            .map_or((80, 24), |h| (h.inner_rect.width, h.inner_rect.height));
        let id = PaneId::alloc();
        let endpoint = self.active_endpoint_id.clone();
        self.commanders.push(Instance {
            id,
            endpoint: endpoint.clone(),
            generation: self.active_snapshot_generation,
            boot: snapshot.boot_id.clone(),
            pane,
            bounds: Rect::default(),
            session: None,
            screen: Buffer::empty(Rect::default()),
            cells: Vec::new(),
            dirty: true,
            position: None,
            pinned: false,
            alt: false,
            pending: None,
        });
        self.mc_request = Some(Launch {
            id,
            endpoint,
            cwd,
            size,
        });
        self.selection = None;
        self.clear_link_hover();
        out.repaint = true;
    }

    pub(super) fn reset_mc_hits(&mut self) {
        for mc in &mut self.commanders {
            mc.bounds = Rect::default();
            mc.hide_shortcuts();
        }
    }

    pub(super) fn reconcile_mc(&mut self) {
        let Some(snapshot) = &self.snapshot else {
            return;
        };
        self.commanders.retain(|mc| {
            mc.endpoint != self.active_endpoint_id
                || (mc.matches(
                    &self.active_endpoint_id,
                    self.active_snapshot_generation,
                    &snapshot.boot_id,
                ) && snapshot.panes.iter().any(|p| p.pane_id == mc.pane))
        });
    }

    pub(super) fn mc_ready(&mut self, id: PaneId, session: Box<Session>) -> bool {
        let Some(mc) = self.commanders.iter_mut().find(|m| m.id == id) else {
            return false;
        };
        mc.session = Some(session);
        self.mc_draw(id)
    }

    pub(super) fn mc_draw(&mut self, id: PaneId) -> bool {
        let Some(mc) = self.commanders.iter_mut().find(|m| m.id == id) else {
            return false;
        };
        if let Some(session) = &mc.session {
            session.acknowledge();
        }
        mc.dirty = true;
        mc.follow_hotlist();
        !mc.bounds.is_empty()
    }

    pub(super) fn mc_finished(&mut self, id: PaneId, result: Result<(), String>) -> bool {
        let Some(index) = self.commanders.iter().position(|m| m.id == id) else {
            return false;
        };
        let mc = self.commanders.remove(index);
        if let Err(e) = result {
            self.set_endpoint_error(format!("MC: {e}"));
            return true;
        }
        !mc.bounds.is_empty()
    }

    pub(super) fn mc_special_input(
        &mut self,
        event: &RawInputEvent,
        out: &mut ClientShellInput,
    ) -> bool {
        let Some(index) = self.active_mc() else {
            return false;
        };
        let mc = &mut self.commanders[index];
        match event {
            RawInputEvent::Key(key)
                if matches!(
                    key.code,
                    KeyCode::Modifier(ModifierKeyCode::LeftAlt | ModifierKeyCode::RightAlt)
                ) =>
            {
                mc.alt = key.kind != KeyEventKind::Release;
                out.repaint = true;
                true
            }
            RawInputEvent::OuterFocusLost => {
                out.repaint |= mc.bar();
                mc.hide_shortcuts();
                false
            }
            RawInputEvent::Text(text) => {
                if mc.bar() {
                    if let [n @ b'1'..=b'3'] = text.as_str().as_bytes() {
                        mc.choose(usize::from(*n - b'1'));
                        out.repaint = true;
                        return true;
                    }
                }
                mc.pending = None;
                if let Some(session) = &mc.session {
                    session.write(text.as_str().to_owned());
                }
                true
            }
            RawInputEvent::Paste(text) => {
                mc.pending = None;
                if let Some(session) = &mc.session {
                    let text = text.as_str();
                    if session.terminal.bracketed_paste_enabled() {
                        session.write(format!("\x1b[200~{text}\x1b[201~"));
                    } else {
                        session.write(text.to_owned());
                    }
                }
                true
            }
            _ => false,
        }
    }

    pub(super) fn mc_key(&mut self, key: &TerminalKey, out: &mut ClientShellInput) -> bool {
        let Some(i) = self.active_mc() else {
            return false;
        };
        out.repaint |= self.commanders[i].key(key);
        true
    }

    pub(super) fn mc_mouse(&mut self, event: MouseEvent, out: &mut ClientShellInput) -> bool {
        if self.commanders.is_empty()
            || self.overlay.is_some()
            || self.popup_terminal_id.is_some()
            || self.popup_pending
            || self.mode != ClientShellMode::Terminal
            || self.chrome_drag.is_some()
            || self.workspace_press.is_some()
            || self.tab_press.is_some()
            || self.pane_mouse_gesture.is_some()
        {
            return false;
        }
        let Some(index) = self
            .commanders
            .iter()
            .position(|m| contains(m.bounds, (event.column, event.row)))
        else {
            return false;
        };
        if self.active_mc() != Some(index) {
            if matches!(event.kind, MouseEventKind::Down(_)) {
                let pane_id = self.commanders[index].pane.clone();
                self.push_endpoint_method(
                    crate::api::schema::Method::PaneFocus(crate::api::schema::PaneTarget {
                        pane_id,
                    }),
                    out,
                );
            }
            return true;
        }
        out.repaint |= self.commanders[index].mouse(event);
        true
    }
}

#[cfg(test)]
mod tests;
