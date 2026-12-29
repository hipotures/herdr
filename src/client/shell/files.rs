//! Session-local file browser. Path history and the desktop file queue are separate.
use super::*;
use crate::file_transfer::{
    browser::{
        printable, safe_path, EntryKey, Listing, Operation, Reply, Request, Response, Selection,
        LIMIT,
    },
    MAX_BYTES,
};
use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use std::collections::BTreeSet;
use std::time::{Duration, Instant};

mod transfer;
mod view;
use transfer::{QueueAction, Transfer};
use view::Hits;

const HISTORY: usize = 5;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Machine {
    id: ClientEndpointId,
    generation: u64,
}

#[derive(Clone)]
struct Item {
    machine: Machine,
    selection: Selection,
}

struct Pending {
    id: u64,
    since: Instant,
    machine: Machine,
}

impl Pending {
    fn accepts(&self, id: u64, endpoint: &ClientEndpointId, generation: u64) -> bool {
        self.id == id && &self.machine.id == endpoint && self.machine.generation == generation
    }
}

#[derive(Default)]
struct Panel {
    machine: Option<Machine>,
    listing: Option<Listing>,
    pages: Vec<EntryKey>,
    hidden: bool,
    cursor: usize,
    marks: BTreeSet<usize>,
    pending: Option<Pending>,
    error: Option<String>,
}

impl Panel {
    fn last(&self) -> usize {
        self.listing
            .as_ref()
            .map_or(0, |l| l.entries.len() + usize::from(l.more))
    }

    fn path(&self) -> Option<String> {
        self.listing.as_ref().map(|l| l.path.clone())
    }

    fn choose(&self) -> Result<Item, &'static str> {
        self.choose_at(self.cursor)
    }

    fn selected(&self) -> Result<VecDeque<Item>, &'static str> {
        if self.marks.is_empty() {
            return Ok(VecDeque::from([self.choose()?]));
        }
        self.marks.iter().map(|&row| self.choose_at(row)).collect()
    }

    fn choose_at(&self, row: usize) -> Result<Item, &'static str> {
        let listing = self.listing.as_ref().ok_or("No directory")?;
        let entry = row
            .checked_sub(1)
            .and_then(|i| listing.entries.get(i))
            .ok_or("Choose a file")?;
        let stamp = entry
            .stamp
            .clone()
            .ok_or("Select a regular, non-hidden file")?;
        if stamp.size > MAX_BYTES {
            return Err("File exceeds 100 MiB");
        }
        let path = join(&listing.path, &entry.key.name);
        if !entry.key.file
            || !crate::file_transfer::valid_name(&entry.key.name)
            || !safe_path(&path)
        {
            return Err("Unsupported file name");
        }
        Ok(Item {
            machine: self.machine.clone().ok_or("No machine")?,
            selection: Selection { path, stamp },
        })
    }
}

fn join(dir: &str, name: &str) -> String {
    format!("{}/{name}", dir.trim_end_matches('/'))
}

fn clean(text: &str) -> String {
    if printable(text) {
        text.chars().take(240).collect()
    } else {
        "Invalid display text".into()
    }
}

struct Picker {
    machines: Vec<Machine>,
    cursor: usize,
}

/// Only resume the browser on the same live connection and pane.
struct BrowserOwner {
    machine: Machine,
    boot: String,
    pane: String,
}

#[derive(Default)]
pub(super) struct Files {
    owner: Option<BrowserOwner>,
    picker: Option<Picker>,
    panels: [Panel; 2],
    active: usize,
    // Preserve the directory, pagination and cursor underneath this panel.
    queue_side: Option<usize>,
    queue_cursor: usize,
    queue_marks: BTreeSet<usize>,
    history: VecDeque<Item>,
    clipboard: Option<usize>,
    parent: Option<ClientContextMenuOverlay>,
    target: Option<Machine>,
    next_id: u64,
    transfer: Option<Transfer>,
    message: String,
    pub(super) hits: Hits,
}

impl Files {
    fn queue_active(&self) -> bool {
        self.queue_side == Some(self.active)
    }

    pub(super) fn queue_row(&self, len: usize) -> usize {
        self.queue_cursor.min(len.saturating_sub(1))
    }

    pub(super) fn queue_removed(&mut self, index: usize, len: usize) {
        // Preserve the identity of marked versions when older entries rotate out.
        let mut tail = self.queue_marks.split_off(&index);
        tail.remove(&index);
        self.queue_marks.extend(tail.into_iter().map(|i| i - 1));
        if index < self.queue_cursor {
            self.queue_cursor -= 1;
        }
        self.queue_cursor = self.queue_row(len);
    }

    fn queue_selection(&self) -> BTreeSet<usize> {
        if self.queue_marks.is_empty() {
            BTreeSet::from([self.queue_cursor])
        } else {
            self.queue_marks.clone()
        }
    }

    fn mark(&mut self, key: KeyCode, count: usize) {
        let queue = self.queue_active();
        let panel = &mut self.panels[self.active];
        let last = if queue {
            count.saturating_sub(1)
        } else {
            panel.last()
        };
        let row = if queue {
            self.queue_cursor
        } else {
            panel.cursor
        };
        let single = matches!(key, KeyCode::Insert | KeyCode::Char(' '));
        let range = if single { row..=row } else { 0..=last };
        for index in range {
            if (queue && index >= count) || (!queue && panel.choose_at(index).is_err()) {
                continue;
            }
            let marks = if queue {
                &mut self.queue_marks
            } else {
                &mut panel.marks
            };
            match key {
                KeyCode::Char('+') => {
                    marks.insert(index);
                }
                KeyCode::Char('-') => {
                    marks.remove(&index);
                }
                _ => {
                    if !marks.insert(index) {
                        marks.remove(&index);
                    }
                }
            }
        }
        if key == KeyCode::Insert {
            let cursor = if queue {
                &mut self.queue_cursor
            } else {
                &mut panel.cursor
            };
            *cursor = (row + 1).min(last);
        }
    }

    fn request(&mut self, machine: &Machine, op: Operation, out: &mut ClientShellInput) -> Pending {
        self.next_id += 1;
        let id = self.next_id;
        out.actions.push(ClientShellAction::FileRequest {
            endpoint_id: machine.id.clone(),
            generation: machine.generation,
            request: Box::new(Request { id, op }),
        });
        Pending {
            id,
            since: Instant::now(),
            machine: machine.clone(),
        }
    }

    fn load(&mut self, side: usize, path: Option<String>, out: &mut ClientShellInput) {
        let panel = &mut self.panels[side];
        panel.marks.clear();
        panel.listing = None;
        panel.cursor = 0;
        panel.pending = None;
        panel.error = None;
        let Some(machine) = panel.machine.clone() else {
            panel.error = Some("Offline · F7 to switch machine".into());
            return;
        };
        let op = Operation::List {
            path,
            after: panel.pages.last().cloned(),
            hidden: panel.hidden,
        };
        self.panels[side].pending = Some(self.request(&machine, op, out));
    }

    fn navigate(&mut self, path: Option<String>, out: &mut ClientShellInput) {
        self.panels[self.active].pages.clear();
        self.load(self.active, path, out);
    }

    fn remember(&mut self) {
        match self.panels[self.active].choose() {
            Err(why) => self.message = why.into(),
            Ok(item) => {
                self.message = format!("Clipboard · {}   Esc to close", item.selection.name());
                self.history.retain(|old| {
                    old.machine.id != item.machine.id || old.selection.path != item.selection.path
                });
                self.history.push_front(item);
                self.history.truncate(HISTORY);
            }
        }
    }

    fn enter(&mut self, out: &mut ClientShellInput) {
        let panel = &mut self.panels[self.active];
        let Some(listing) = &panel.listing else {
            return;
        };
        if panel.cursor == 0 {
            if panel.pages.pop().is_some() {
                let path = panel.path();
                self.load(self.active, path, out);
            } else {
                let parent = listing.path.rsplit_once('/').map_or("", |(dir, _)| dir);
                let path = if parent.is_empty() { "/" } else { parent }.to_owned();
                self.navigate(Some(path), out);
            }
        } else if let Some(entry) = listing.entries.get(panel.cursor - 1) {
            if entry.key.file {
                self.remember();
            } else {
                let path = join(&listing.path, &entry.key.name);
                self.navigate(Some(path), out);
            }
        } else if let Some(last) = listing.entries.last().filter(|_| listing.more) {
            panel.pages.push(last.key.clone());
            let path = panel.path();
            self.load(self.active, path, out);
        }
    }
}

impl ClientShellState {
    fn file_machine(&self, id: &ClientEndpointId) -> Option<Machine> {
        let endpoint = self
            .endpoints
            .iter()
            .find(|e| &e.endpoint_id == id && e.status == ClientEndpointStatus::Online)?;
        Some(Machine {
            id: id.clone(),
            generation: endpoint.snapshot_generation?,
        })
    }

    pub(super) fn file_pane(&self) -> Option<&str> {
        let owner = self.files.owner.as_ref()?;
        (self.active_endpoint_id == owner.machine.id
            && self.active_snapshot_generation == Some(owner.machine.generation)
            && self.snapshot.as_ref()?.boot_id == owner.boot)
            .then_some(owner.pane.as_str())
    }

    pub(super) fn browsing_files(&self) -> bool {
        self.file_pane().is_some_and(|pane| {
            self.mode == ClientShellMode::Terminal
                && self.overlay.is_none()
                && self.popup_terminal_id.is_none()
                && !self.popup_pending
                && self
                    .snapshot
                    .as_ref()
                    .and_then(|s| s.focused_pane_id.as_deref())
                    == Some(pane)
        })
    }

    pub(super) fn visible_file_area(&self) -> Option<Rect> {
        (self.files.owner.is_some() && !self.files.hits.bounds.is_empty())
            .then_some(self.files.hits.bounds)
    }

    /// Retire a closed pane before a later connection can reuse its ID.
    pub(super) fn reconcile_file_browser(&mut self) {
        let Some(owner) = self.files.owner.as_ref() else {
            return;
        };
        if self.active_endpoint_id == owner.machine.id
            && (self.file_pane().is_none()
                || !self
                    .snapshot
                    .as_ref()
                    .is_some_and(|s| s.panes.iter().any(|p| p.pane_id == owner.pane)))
        {
            self.files.owner = None;
            self.files.hits = Hits::default();
        }
        if !self.browsing_files() {
            self.files.picker = None;
        }
    }

    pub(super) fn reset_file_projection(&mut self) {
        self.files.hits = Hits::default();
        self.files.picker = None;
        self.files.clipboard = None;
        self.files.parent = None;
        self.files.target = None;
        if !self.files.copying() {
            self.files.transfer = None;
        }
    }

    fn focus_file_pane(&mut self, out: &mut ClientShellInput) {
        if let Some(pane_id) = self.file_pane() {
            self.push_endpoint_method(
                crate::api::schema::Method::PaneFocus(crate::api::schema::PaneTarget {
                    pane_id: pane_id.to_owned(),
                }),
                out,
            );
        }
    }

    pub(super) fn open_files(
        &mut self,
        menu: ClientContextMenuOverlay,
        clipboard: bool,
        out: &mut ClientShellInput,
    ) {
        let ClientContextMenuTarget::Pane { ref pane_id, .. } = menu.target else {
            return;
        };
        out.repaint = true;
        let target = self.file_machine(&self.active_endpoint_id);
        let cwd = self
            .snapshot
            .as_ref()
            .and_then(|s| s.panes.iter().find(|p| p.pane_id == *pane_id))
            .and_then(|p| p.foreground_cwd.as_ref().or(p.cwd.as_ref()))
            .filter(|s| safe_path(s))
            .cloned();
        if target.is_none() {
            self.set_endpoint_error("Machine unavailable");
            return;
        }
        #[cfg(unix)]
        if !clipboard && self.mc_for(pane_id).is_some() {
            self.set_endpoint_error("Exit MC with F10 first");
            return;
        }
        if self.files.copying() {
            self.set_endpoint_error("A file copy is still in progress");
            return;
        }
        if !clipboard {
            self.files.owner =
                target
                    .clone()
                    .zip(self.snapshot.as_ref())
                    .map(|(machine, snapshot)| BrowserOwner {
                        machine,
                        boot: snapshot.boot_id.clone(),
                        pane: pane_id.clone(),
                    });
            if self.focused_pane_id().as_ref() != Some(pane_id) {
                self.focus_file_pane(out);
            }
        }
        self.files.hits = Hits::default();
        self.files.picker = None;
        self.files.message.clear();
        self.files.transfer = None;
        self.files.clipboard = clipboard.then_some(0);
        self.files.parent = clipboard.then_some(menu);
        self.files.target = target.clone();
        self.overlay = clipboard.then_some(ClientShellOverlay::Files);
        if !clipboard {
            let other = if self.active_endpoint_id.is_local() {
                self.endpoints
                    .iter()
                    .find_map(|e| {
                        (!e.endpoint_id.is_local())
                            .then(|| self.file_machine(&e.endpoint_id))
                            .flatten()
                    })
                    .or_else(|| target.clone())
            } else {
                self.file_machine(&ClientEndpointId::Local)
            };
            self.files.active = 0;
            self.files.queue_side = None;
            self.files.queue_cursor = 0;
            self.files.queue_marks.clear();
            self.files.panels = [
                Panel {
                    machine: target,
                    ..Default::default()
                },
                Panel {
                    machine: other,
                    ..Default::default()
                },
            ];
            self.files.load(0, cwd, out);
            self.files.load(1, None, out);
        }
    }

    fn pick_file_machine(&mut self, side: usize) {
        let machines: Vec<_> = self
            .endpoints
            .iter()
            .filter_map(|e| self.file_machine(&e.endpoint_id))
            .collect();
        if machines.is_empty() {
            return;
        }
        self.files.active = side;
        let cursor = machines
            .iter()
            .position(|m| Some(m) == self.files.panels[side].machine.as_ref())
            .unwrap_or_default();
        self.files.picker = Some(Picker { machines, cursor });
    }

    fn machine_picker_key(&mut self, key: KeyCode, out: &mut ClientShellInput) {
        let Some(picker) = &mut self.files.picker else {
            return;
        };
        let last = picker.machines.len() - 1;
        match key {
            KeyCode::Esc => self.files.picker = None,
            KeyCode::Up => picker.cursor = picker.cursor.saturating_sub(1),
            KeyCode::Down => picker.cursor = (picker.cursor + 1).min(last),
            KeyCode::Home => picker.cursor = 0,
            KeyCode::End => picker.cursor = last,
            KeyCode::Enter => {
                let machine = picker.machines[picker.cursor].clone();
                self.files.picker = None;
                let side = self.files.active;
                if self.file_machine(&machine.id).as_ref() != Some(&machine) {
                    self.files.message = "Machine disconnected. Open the list again.".into();
                    return;
                }
                if self.files.queue_active() {
                    self.files.queue_side = None;
                }
                if self.files.panels[side].machine.as_ref() != Some(&machine) {
                    self.files.panels[side] = Panel {
                        machine: Some(machine),
                        ..Default::default()
                    };
                    self.files.load(side, None, out);
                }
            }
            _ => {}
        }
    }

    pub(super) fn files_key(
        &mut self,
        key: KeyCode,
        modifiers: KeyModifiers,
        out: &mut ClientShellInput,
    ) {
        out.repaint = true;
        if self.file_prompt_key(key, out) {
            return;
        }
        if self.files.picker.is_some() {
            self.machine_picker_key(key, out);
            return;
        }
        if key == KeyCode::Esc || (key == KeyCode::Left && self.files.clipboard.is_some()) {
            if self.files.transfer.is_some() {
                self.files.cancel(out);
                return;
            }
            self.files.hits = Hits::default();
            self.overlay = if self.files.clipboard.take().is_some() {
                self.files
                    .parent
                    .take()
                    .map(ClientShellOverlay::ContextMenu)
            } else {
                self.files.owner = None;
                None
            };
            return;
        }
        if self.files.transfer.is_some() {
            return;
        }
        self.files.message.clear();
        if let Some(current) = self.files.clipboard {
            if key == KeyCode::Char('r') && self.received.count() > 0 {
                let anchor = self.files.hits.area;
                self.files.clipboard = None;
                self.files.parent = None;
                self.files.target = None;
                self.files.hits = Hits::default();
                self.overlay = None;
                self.open_received(Rect::new(anchor.x, anchor.y, anchor.width, 1), None, false);
                return;
            }
            let last = self.files.history.len().saturating_sub(1);
            match key {
                KeyCode::Up => self.files.clipboard = Some(current.saturating_sub(1)),
                KeyCode::Down => self.files.clipboard = Some((current + 1).min(last)),
                KeyCode::Enter => self.start_file_transfer(Some(current), out),
                KeyCode::Char(n @ '1'..='5') => {
                    self.start_file_transfer(Some(n as usize - '1' as usize), out)
                }
                KeyCode::Delete => {
                    self.files.history.remove(current);
                    self.files.clipboard = Some(current.min(last.saturating_sub(1)));
                }
                _ => {}
            }
            return;
        }
        let side = self.files.active;
        let queue = self.files.queue_active();
        let count = self.received.count();
        let page = self.files.hits.rows[side].height.max(1) as usize;
        let (cursor, last) = if queue {
            self.files.queue_cursor = self.files.queue_row(count);
            (&mut self.files.queue_cursor, count.saturating_sub(1))
        } else {
            let panel = &mut self.files.panels[side];
            let last = panel.last();
            (&mut panel.cursor, last)
        };
        match key {
            KeyCode::Tab | KeyCode::BackTab => self.files.active ^= 1,
            KeyCode::Left => self.files.active = 0,
            KeyCode::Right => self.files.active = 1,
            KeyCode::Up => *cursor = cursor.saturating_sub(1),
            KeyCode::Down => *cursor = (*cursor + 1).min(last),
            KeyCode::PageUp => *cursor = cursor.saturating_sub(page),
            KeyCode::PageDown => *cursor = (*cursor + page).min(last),
            KeyCode::Home => *cursor = 0,
            KeyCode::End => *cursor = last,
            KeyCode::Insert | KeyCode::Char(' ' | '+' | '-' | '*') => self.files.mark(key, count),
            KeyCode::F(2) => self.files.queue_side = (!queue).then_some(side),
            KeyCode::F(7) => self.pick_file_machine(side),
            KeyCode::F(5 | 6) if queue => {
                let action = if key == KeyCode::F(5) {
                    QueueAction::Copy
                } else {
                    QueueAction::Move
                };
                if let Err(why) = self.transfer_received(action, out) {
                    self.files.message = why.into();
                }
            }
            KeyCode::F(8) | KeyCode::Delete if queue => {
                self.files.message = self.forget_queue_selection(self.files.queue_selection());
            }
            KeyCode::Backspace if queue => self.files.queue_side = None,
            _ if queue => {}
            KeyCode::F(6) => self.files.message = "F6 Move is available only from 📋".into(),
            KeyCode::Backspace => {
                self.files.panels[side].cursor = 0;
                self.files.enter(out);
            }
            KeyCode::Enter if !modifiers.contains(KeyModifiers::SHIFT) => self.files.enter(out),
            KeyCode::Enter => self.files.remember(),
            KeyCode::F(5) => self.start_file_transfer(None, out),
            KeyCode::Char('~') => self.files.navigate(None, out),
            KeyCode::F(4) | KeyCode::Char('.') | KeyCode::F(9) => {
                let panel = &mut self.files.panels[side];
                if key != KeyCode::F(9) {
                    panel.hidden = !panel.hidden;
                }
                let path = panel.path();
                self.files.navigate(path, out);
            }
            _ => {}
        }
    }

    /// Keep a popup modal, but leave the sidebar and tab strip interactive.
    /// A drag that began outside the browser keeps its original owner.
    pub(super) fn files_owns_mouse(&self, mouse: MouseEvent) -> bool {
        if matches!(self.overlay, Some(ClientShellOverlay::Files)) {
            return true;
        }
        if self.files.owner.is_none()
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
        contains(self.files.hits.bounds, (mouse.column, mouse.row))
    }

    pub(super) fn files_mouse(&mut self, mouse: MouseEvent, out: &mut ClientShellInput) {
        let point = (mouse.column, mouse.row);
        let left = mouse.kind == MouseEventKind::Down(MouseButton::Left);
        if self.files.clipboard.is_none() && !self.browsing_files() {
            if left {
                self.focus_file_pane(out);
            }
            return;
        }
        if self
            .files
            .transfer
            .as_ref()
            .is_some_and(|t| t.prompt.is_some())
        {
            if left {
                if let Some(&(_, choice)) = self
                    .files
                    .hits
                    .dialog
                    .iter()
                    .find(|(rect, _)| contains(*rect, point))
                {
                    self.answer_file_prompt(choice, out);
                }
            }
            return;
        }
        let scroll = match mouse.kind {
            MouseEventKind::ScrollUp => Some(KeyCode::Up),
            MouseEventKind::ScrollDown => Some(KeyCode::Down),
            _ => None,
        };
        if let Some(picker) = &mut self.files.picker {
            let rect = self.files.hits.rows[0];
            if let Some(key) = scroll {
                self.files_key(key, KeyModifiers::NONE, out);
            } else if contains(rect, point) && (left || mouse.kind == MouseEventKind::Moved) {
                let index = self.files.hits.top[0] + usize::from(point.1 - rect.y);
                if index < picker.machines.len() {
                    picker.cursor = index;
                    out.repaint = true;
                    if left {
                        self.machine_picker_key(KeyCode::Enter, out);
                    }
                }
            } else if left {
                self.files.picker = None;
                out.repaint = true;
            }
            return;
        }
        if left && self.files.transfer.is_none() {
            if let Some(side) = self
                .files
                .hits
                .headers
                .iter()
                .position(|rect| contains(*rect, point))
            {
                if self.files.queue_side == Some(side) {
                    self.files.active = side;
                    self.files.queue_side = None;
                } else {
                    self.pick_file_machine(side);
                }
                out.repaint = true;
                return;
            }
        }
        if left && !contains(self.files.hits.area, point) {
            if self.files.transfer.is_some() {
                self.files.cancel(out);
            } else {
                self.files.clipboard = None;
                self.files.hits = Hits::default();
                self.overlay = None;
            }
            out.repaint = true;
            return;
        }
        if left {
            if let Some((_, key)) = self
                .files
                .hits
                .buttons
                .iter()
                .find(|(rect, _)| contains(*rect, point))
            {
                self.files_key(*key, KeyModifiers::NONE, out);
                return;
            }
        }
        if self.files.transfer.is_some() {
            return;
        }
        let right = mouse.kind == MouseEventKind::Down(MouseButton::Right);
        for side in 0..2 {
            let rows = self.files.hits.rows[side];
            if !contains(rows, point) {
                continue;
            }
            if self.files.clipboard.is_none() && (left || right || scroll.is_some()) {
                self.files.active = side;
            }
            if let Some(key) = scroll {
                self.files_key(key, KeyModifiers::NONE, out);
                return;
            }
            let row = self.files.hits.top[side] + (point.1 - rows.y) as usize;
            if self.files.clipboard.is_some() {
                if row < self.files.history.len() && (left || mouse.kind == MouseEventKind::Moved) {
                    self.files.clipboard = Some(row);
                    out.repaint = true;
                    if left {
                        self.start_file_transfer(Some(row), out);
                    }
                }
            } else if self.files.queue_side == Some(side) {
                if left || right {
                    if row < self.received.count() {
                        self.files.queue_cursor = row;
                        if right {
                            self.files_key(KeyCode::Char(' '), KeyModifiers::NONE, out);
                        }
                    }
                    out.repaint = true;
                }
            } else if right && row <= self.files.panels[side].last() {
                self.files.panels[side].cursor = row;
                self.files_key(KeyCode::Char(' '), KeyModifiers::NONE, out);
            } else if left && row <= self.files.panels[side].last() {
                self.files.panels[side].cursor = row;
                out.repaint = true;
                if mouse.modifiers.contains(KeyModifiers::SHIFT) {
                    self.files.remember();
                } else if self.files.panels[side].choose().is_err() {
                    self.files.enter(out);
                }
            }
            return;
        }
    }
}

#[cfg(all(test, unix))]
mod tests;
