//! Each transfer belongs to a machine. Pane notifications additionally need
//! the sender's public pane ID and the server boot that issued it. Never
//! infer provenance from the foreground pane.
use super::render::{display_width, panel, put_text};
use super::*;
use crate::client::received_files::{CopyRequest, FileAction, FileOutcome, RETRY_WINDOW};
use crate::file_transfer::browser::{safe_path, Selection as FileSelection, Stamp};
use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Instant;
use unicode_segmentation::UnicodeSegmentation;

pub(super) const ICON: &str = "📋";
pub(super) const DEFAULT_HISTORY: usize = 50;
const MENU_ROWS: usize = 8;
const NAME_WIDTH: u16 = 20;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) struct PaneOrigin {
    machine: ClientEndpointId,
    boot: String,
    pane: String,
}

struct Entry {
    label: String,
    received_at: String,
    pending: bool,
    sequence: u64,
    machine: ClientEndpointId,
    origin: Option<PaneOrigin>,
    path: PathBuf,
    stamp: Option<Stamp>,
}

#[derive(Default)]
pub(super) struct Received {
    entries: VecDeque<Entry>,
    sequence: u64,
    sources: HashSet<ClientEndpointId>,
    expires: HashMap<PathBuf, Instant>,
    next_expiry: Option<Instant>,
    copying: Option<CopyRequest>,
    requested: bool,
}

// Freeze the list on open so another arrival cannot move a click target.
#[derive(Debug)]
pub(super) struct Picker {
    anchor: Rect,
    pending_only: bool,
    paths: Vec<PathBuf>,
    selected: usize,
    top: usize,
}

impl Received {
    pub(super) fn has_source(&self, id: &ClientEndpointId) -> bool {
        self.sources.contains(id)
    }

    pub(super) fn file_row(&self, index: usize) -> Option<(&str, Option<u64>, bool, &str)> {
        let Entry {
            label,
            path,
            stamp,
            received_at,
            ..
        } = self.entries.get(index)?;
        Some((
            label,
            stamp.as_ref().map(|s| s.size),
            self.expires.contains_key(path),
            received_at,
        ))
    }

    /// Freeze only marked versions, or the cursor row, at the time of transfer.
    /// Source identity is checked again by the local files service before read.
    pub(super) fn selected_files(
        &self,
        selected: &BTreeSet<usize>,
    ) -> Result<VecDeque<FileSelection>, &'static str> {
        if self.copying.is_some() {
            return Err("File action still in progress");
        }
        if self.entries.is_empty() {
            return Err("No files in Herdr clipboard");
        }
        selected
            .iter()
            .map(|&index| {
                let Entry { path: p, stamp, .. } =
                    self.entries.get(index).ok_or("Select a file first")?;
                let path = p
                    .to_str()
                    .filter(|s| safe_path(s))
                    .ok_or("Unsupported desktop path")?;
                Ok(FileSelection {
                    path: path.to_owned(),
                    stamp: stamp
                        .clone()
                        .ok_or("Missing cached file. Request it again.")?,
                })
            })
            .collect()
    }

    fn refresh(&mut self) {
        self.next_expiry = self.expires.values().copied().min();
        self.sources.clear();
        self.sources.extend(
            self.entries
                .iter()
                .filter(|e| e.pending)
                .map(|entry| entry.machine.clone()),
        );
    }

    pub(super) fn count(&self) -> usize {
        self.entries.len()
    }

    pub(super) fn buttons(
        &self,
        machine: &ClientEndpointId,
        surface: &PaneSurfaceFrame,
        chrome: &mut ClientShellLayout,
    ) -> Vec<(Rect, PaneOrigin, usize)> {
        if self.entries.is_empty() || surface.popup.is_some() || !self.has_source(machine) {
            return Vec::new();
        }
        let mut counts = HashMap::new();
        for origin in self
            .entries
            .iter()
            .filter(|entry| entry.pending)
            .filter_map(|entry| entry.origin.as_ref())
        {
            if &origin.machine == machine && origin.boot == surface.boot_id {
                let (_, count) = counts
                    .entry(origin.pane.as_str())
                    .or_insert((origin, 0usize));
                *count += 1;
            }
        }
        let mut buttons = Vec::new();
        for pane in &surface.panes {
            let Some(&(origin, count)) = counts.get(pane.pane_id.as_str()) else {
                continue;
            };
            let width = display_width(ICON) + 4 + count.ilog10() as u16;
            let outer = pane.rect;
            let area = chrome.pane_surface;
            let right = outer.x.saturating_add(outer.width);
            if pane.inner_rect.y > outer.y
                && outer.width >= width + 4
                && right <= area.width.min(surface.frame.width)
                && outer.y < area.height.min(surface.frame.height)
            {
                let x = right - width - 2;
                let start =
                    usize::from(outer.y) * usize::from(surface.frame.width) + usize::from(x);
                if surface
                    .frame
                    .cells
                    .get(start..start + usize::from(width))
                    .is_some_and(|cells| cells.iter().all(|cell| cell.symbol == "─"))
                {
                    buttons.push((
                        Rect::new(area.x + x, area.y + outer.y, width, 1),
                        origin.clone(),
                        count,
                    ));
                    continue;
                }
            }
            // Only the focused sender may use the shared fallback slot.
            let tabs = &mut chrome.tab_bar;
            if pane.focused
                && tabs.height != 0
                && tabs.width >= width + MIN_TAB_WIDTH + NEW_TAB_WIDTH
            {
                tabs.width -= width;
                buttons.push((
                    Rect::new(tabs.right(), tabs.y, width, 1),
                    origin.clone(),
                    count,
                ));
            }
        }
        buttons
    }

    pub(super) fn draw_button(
        &self,
        buffer: &mut Buffer,
        area: Rect,
        count: usize,
        palette: &Palette,
    ) {
        let color = if self.copying.is_some() {
            palette.overlay1
        } else {
            palette.yellow
        };
        put_text(
            buffer,
            area.x,
            area.y,
            area.width,
            &format!(" {ICON} {count} "),
            Style::default()
                .bg(palette.panel_bg)
                .fg(color)
                .add_modifier(Modifier::BOLD),
        );
    }
}

impl ClientShellState {
    pub(super) fn forget_queue_selection(&mut self, selected: BTreeSet<usize>) -> String {
        if self.received.copying.is_some() {
            return "File action still in progress".into();
        }
        let mut removed = 0;
        for index in selected.into_iter().rev() {
            if let Some(entry) = self.received.entries.remove(index) {
                self.files.queue_removed(index, self.received.count());
                self.received.expires.remove(&entry.path);
                removed += 1;
            }
        }
        self.received.refresh();
        if removed == 0 {
            return "Clipboard empty".into();
        }
        format!("Removed from Herdr clipboard · {removed}")
    }

    pub(super) fn received_index(&self, path: &Path) -> Option<usize> {
        self.received
            .entries
            .iter()
            .position(|entry| entry.path == path)
    }

    pub(super) fn remove_received(&mut self, path: &Path) {
        if let Some(index) = self.received_index(path) {
            self.received.entries.remove(index);
            self.files.queue_removed(index, self.received.count());
            self.received.expires.remove(path);
            self.received.refresh();
        }
    }

    pub(super) fn trim_received_history(&mut self) {
        let limit = self.clipboard_history_limit();
        let queue = &mut self.received;
        if queue.count() <= limit {
            return;
        }
        while queue.count() > limit {
            let old = queue.entries.pop_front().expect("nonempty history");
            self.files.queue_removed(0, queue.entries.len());
            queue.expires.remove(&old.path);
            // Do not change the meaning of a click in a frozen menu.
            if matches!(&self.overlay, Some(ClientShellOverlay::ReceivedFiles(menu)) if menu.paths.contains(&old.path))
            {
                self.overlay = None;
                self.hits.received_rows.clear();
                self.hits.received_batch = Default::default();
                self.hits.received_delete = Rect::default();
            }
        }
        queue.refresh();
    }

    pub(crate) fn remember_received_file(
        &mut self,
        source: ClientEndpointId,
        pane_id: Option<String>,
        path: PathBuf,
        stamp: Option<Stamp>,
        copied: bool,
        now: Instant,
    ) {
        let message = if copied {
            format!("Copied file · {}", name(&path))
        } else {
            format!("Saved file · {}", path.display())
        };
        let origin = pane_id.and_then(|pane| {
            let snapshot = self.snapshot.as_ref()?;
            (self.active_endpoint_id == source).then(|| PaneOrigin {
                machine: source.clone(),
                boot: snapshot.boot_id.clone(),
                pane,
            })
        });
        let queue = &mut self.received;
        // Preserve the receipt numbers as older versions disappear. A display
        // label never changes the basename, cache path, or transfer identity.
        queue.sequence += 1;
        let sequence = queue.sequence;
        let mut label = name(&path).to_owned();
        if let Some(earlier) = queue
            .entries
            .iter_mut()
            .find(|e| name(&e.path) == name(&path))
        {
            earlier.label = format!("#{} {}", earlier.sequence, name(&earlier.path));
            label = format!("#{sequence} {label}");
        }
        queue.sources.insert(source.clone());
        queue.entries.push_back(Entry {
            sequence,
            label,
            received_at: crate::platform::local_datetime().map_or_else(
                || "—".into(),
                |dt| {
                    format!(
                        "{} {:02}:{:02}:{:02}",
                        dt.date(),
                        dt.hour(),
                        dt.minute(),
                        dt.second()
                    )
                },
            ),
            pending: true,
            machine: source,
            origin,
            path,
            stamp,
        });
        self.trim_received_history();
        self.show_clipboard_feedback(now, message);
    }

    /// Only explicit, successful restores start a timer. Keep the selection
    /// available while an archive is being written, even at the deadline.
    pub(crate) fn tick_received(&mut self, now: Instant) -> bool {
        let queue = &mut self.received;
        if queue.copying.is_some() || queue.next_expiry.is_none_or(|t| t > now) {
            return false;
        }
        let expired = |path: &PathBuf| queue.expires.get(path).is_some_and(|t| *t <= now);
        // The retry window controls notifications, not the Files history.
        for entry in &mut queue.entries {
            if expired(&entry.path) {
                entry.pending = false;
            }
        }
        if let Some(ClientShellOverlay::ReceivedFiles(
            menu @ Picker {
                pending_only: true, ..
            },
        )) = &mut self.overlay
        {
            let selected = menu.paths[menu.selected].clone();
            menu.paths.retain(|path| !expired(path));
            if menu.paths.is_empty() {
                self.overlay = None;
            } else {
                menu.selected = menu
                    .paths
                    .iter()
                    .position(|p| p == &selected)
                    .unwrap_or_else(|| menu.selected.min(menu.paths.len() - 1));
                menu.top = menu.top.min(menu.selected);
            }
            self.hits.received_rows.clear();
            self.hits.received_batch = Default::default();
            self.hits.received_delete = Rect::default();
        }
        queue.expires.retain(|_, t| *t > now);
        queue.refresh();
        true
    }

    fn request_copy(&mut self, paths: Vec<PathBuf>, action: FileAction) {
        if self.received.copying.is_none() {
            self.received.copying = Some(CopyRequest { paths, action });
            self.received.requested = true;
        }
    }

    pub(crate) fn take_received_copy(&mut self) -> Option<CopyRequest> {
        if !std::mem::take(&mut self.received.requested) {
            return None;
        }
        self.received.copying.clone()
    }

    pub(crate) fn finish_received_copy(&mut self, result: FileOutcome, now: Instant) {
        let Some(request) = self.received.copying.take() else {
            return;
        };
        let queue = &mut self.received;
        let copied = !matches!(result, FileOutcome::Failed);
        let message = match result {
            FileOutcome::Saved(path) => format!("Saved · {}", path.display()),
            FileOutcome::Copied => match (request.action, request.paths.as_slice()) {
                (FileAction::Zip, files) => format!("Copied ZIP · {} files", files.len()),
                (_, [path]) => format!("Copied file · {}", name(path)),
                (_, files) => format!("Copied {} files", files.len()),
            },
            FileOutcome::Failed => String::new(),
        };
        for path in request.paths {
            if copied && queue.entries.iter().any(|entry| entry.path == path) {
                queue.expires.insert(path, now + RETRY_WINDOW);
            } else {
                queue.expires.remove(&path);
            }
        }
        queue.next_expiry = queue.expires.values().copied().min();
        if copied {
            self.show_clipboard_feedback(now, format!("{message} · retry for 60s"));
        } else if request.action == FileAction::Download {
            self.set_endpoint_error(
                "Save failed. Check Downloads permissions and disk space, then retry.",
            );
        } else {
            self.set_endpoint_error(
                "Copy failed. Check files, disk space and clipboard, then retry.",
            );
        }
    }

    pub(super) fn open_received(
        &mut self,
        anchor: Rect,
        source: Option<&ClientEndpointId>,
        force_menu: bool,
    ) {
        self.open_filtered_received(anchor, source, None, force_menu);
    }

    fn open_filtered_received(
        &mut self,
        anchor: Rect,
        source: Option<&ClientEndpointId>,
        origin: Option<&PaneOrigin>,
        force_menu: bool,
    ) {
        if self.received.copying.is_some() || self.files.pasting_received() {
            return;
        }
        let pending_only = source.is_some() || origin.is_some();
        let paths: Vec<_> = self
            .received
            .entries
            .iter()
            .filter(|entry| {
                (!pending_only || entry.pending)
                    && source.is_none_or(|filter| filter == &entry.machine)
                    && origin.is_none_or(|filter| Some(filter) == entry.origin.as_ref())
            })
            .map(|entry| entry.path.clone())
            .collect();
        if paths.len() == 1 && !force_menu {
            self.request_copy(paths, FileAction::Copy);
        } else if !paths.is_empty() {
            self.hits.received_rows.clear();
            self.hits.received_batch = Default::default();
            self.hits.received_delete = Rect::default();
            self.overlay = Some(ClientShellOverlay::ReceivedFiles(Picker {
                anchor,
                pending_only,
                paths,
                selected: 0,
                top: 0,
            }));
        }
    }

    pub(super) fn received_key(&mut self, key: KeyCode, outcome: &mut ClientShellInput) {
        let Some(ClientShellOverlay::ReceivedFiles(menu)) = &mut self.overlay else {
            return;
        };
        let last = menu.paths.len() - 1;
        match key {
            KeyCode::Esc => self.overlay = None,
            KeyCode::Up => menu.selected = menu.selected.saturating_sub(1),
            KeyCode::Down => menu.selected = (menu.selected + 1).min(last),
            KeyCode::Home => menu.selected = 0,
            KeyCode::End => menu.selected = last,
            KeyCode::Char(c @ ('a' | 'A' | 'z' | 'Z')) if menu.paths.len() > 1 => {
                let paths = std::mem::take(&mut menu.paths);
                self.overlay = None;
                self.request_copy(
                    paths,
                    if matches!(c, 'z' | 'Z') {
                        FileAction::Zip
                    } else {
                        FileAction::Copy
                    },
                );
            }
            KeyCode::Enter | KeyCode::Delete | KeyCode::Char('d' | 'D') => {
                let path = menu.paths.remove(menu.selected);
                self.overlay = None;
                match key {
                    KeyCode::Enter => self.request_copy(vec![path], FileAction::Copy),
                    KeyCode::Delete => self.remove_received(&path),
                    _ => self.request_copy(vec![path], FileAction::Download),
                }
            }
            _ => return,
        }
        if let Some(ClientShellOverlay::ReceivedFiles(menu)) = &mut self.overlay {
            menu.top = menu
                .top
                .min(menu.selected)
                .max((menu.selected + 1).saturating_sub(self.hits.received_rows.len().max(1)));
        }
        outcome.repaint = true;
    }

    pub(super) fn received_mouse(
        &mut self,
        mouse: MouseEvent,
        outcome: &mut ClientShellInput,
    ) -> bool {
        let point = (mouse.column, mouse.row);
        if let Some(ClientShellOverlay::ReceivedFiles(menu)) = &mut self.overlay {
            match mouse.kind {
                MouseEventKind::Down(MouseButton::Left) | MouseEventKind::Moved => {
                    if mouse.kind == MouseEventKind::Down(MouseButton::Left) {
                        if contains(self.hits.received_delete, point) {
                            self.received_key(KeyCode::Delete, outcome);
                            return true;
                        }
                        if let Some(i) = self
                            .hits
                            .received_batch
                            .iter()
                            .position(|r| contains(*r, point))
                        {
                            self.received_key(
                                KeyCode::Char(if i == 0 { 'a' } else { 'z' }),
                                outcome,
                            );
                            return true;
                        }
                    }
                    let row = self
                        .hits
                        .received_rows
                        .iter()
                        .find(|(rect, _)| contains(*rect, point));
                    if let Some((_, index)) = row.filter(|(_, i)| *i < menu.paths.len()) {
                        outcome.repaint |= menu.selected != *index;
                        menu.selected = *index;
                        menu.top = self.hits.received_rows[0].1;
                    }
                    if mouse.kind == MouseEventKind::Down(MouseButton::Left) {
                        self.received_key(
                            match row {
                                Some((rect, _))
                                    if download_button(*rect)
                                        .is_some_and(|r| contains(r, point)) =>
                                {
                                    KeyCode::Char('d')
                                }
                                Some((rect, _))
                                    if download_button(*rect)
                                        .is_some_and(|r| point.0 + 1 == r.x) =>
                                {
                                    return true
                                }
                                Some(_) => KeyCode::Enter,
                                None => KeyCode::Esc,
                            },
                            outcome,
                        );
                    }
                }
                MouseEventKind::Down(_) => self.received_key(KeyCode::Esc, outcome),
                MouseEventKind::ScrollUp => self.received_key(KeyCode::Up, outcome),
                MouseEventKind::ScrollDown => self.received_key(KeyCode::Down, outcome),
                _ => {}
            }
            return true;
        }
        if self.received.entries.is_empty()
            || !self.config.mouse_capture
            || self.mode != ClientShellMode::Terminal
            || self.overlay.is_some()
            || self.popup_pending
            || self.popup_terminal_id.is_some()
            || self.chrome_drag.is_some()
            || self.workspace_press.is_some()
            || self.tab_press.is_some()
            || self.pane_mouse_gesture.is_some()
            || !matches!(
                mouse.kind,
                MouseEventKind::Down(MouseButton::Left | MouseButton::Right)
            )
            || contains(self.hits.notification_toast, point)
        {
            return false;
        }
        let force_menu = mouse.kind == MouseEventKind::Down(MouseButton::Right);
        if let Some((rect, origin)) = self
            .hits
            .received_buttons
            .iter()
            .find(|(rect, _)| contains(*rect, point))
            .cloned()
        {
            self.open_filtered_received(rect, None, Some(&origin), force_menu);
        } else if let Some((rect, id)) = self
            .hits
            .received_machines
            .iter()
            .find(|(rect, _)| contains(*rect, point))
            .cloned()
        {
            self.open_received(rect, Some(&id), force_menu);
        } else {
            return false;
        }
        outcome.repaint = true;
        true
    }
}

fn name(path: &Path) -> &str {
    path.file_name().and_then(|s| s.to_str()).unwrap_or("file")
}

fn short_name(name: &str) -> String {
    if display_width(name) <= NAME_WIDTH {
        return name.to_owned();
    }
    let mut left = NAME_WIDTH;
    let mut label = String::new();
    for grapheme in name.graphemes(true) {
        let Some(rest) = left.checked_sub(display_width(grapheme)) else {
            break;
        };
        left = rest;
        label.push_str(grapheme);
    }
    label.push_str("..");
    label
}

fn download_button(row: Rect) -> Option<Rect> {
    (row.width >= 9).then(|| Rect::new(row.right() - 3, row.y, 3, 1))
}

impl Picker {
    pub(super) fn draw(
        &self,
        b: &mut Buffer,
        palette: &Palette,
        hits: &mut ShellHitMap,
        queue: &Received,
    ) -> Rect {
        let screen = b.area;
        let width = (NAME_WIDTH + 10).min(screen.width);
        let batch = self.paths.len() > 1 && width >= 18 && screen.height >= 6;
        let height =
            (self.paths.len().min(MENU_ROWS) as u16 + if batch { 4 } else { 2 }).min(screen.height);
        let x = self
            .anchor
            .right()
            .saturating_sub(width)
            .min(screen.right().saturating_sub(width));
        let y = if self.anchor.bottom().saturating_add(height) <= screen.bottom() {
            self.anchor.bottom()
        } else {
            self.anchor
                .y
                .saturating_sub(height)
                .min(screen.bottom().saturating_sub(height))
        };
        let area = Rect::new(x, y, width, height);
        hits.received_rows.clear();
        hits.received_batch = Default::default();
        let Some(mut inner) = panel(b, area, palette.accent, palette.panel_bg) else {
            return area;
        };
        let title = format!(" {ICON} {}/{} ", self.selected + 1, self.paths.len());
        let base = Style::default().bg(palette.panel_bg).fg(palette.text);
        put_text(
            b,
            inner.x,
            area.y,
            inner.width,
            &title,
            base.fg(palette.yellow),
        );
        hits.received_delete = Rect::default();
        if inner.width >= display_width(&title) + 6 {
            let delete = Rect::new(inner.right() - 5, area.y, 5, 1);
            hits.received_delete = delete;
            put_text(
                b,
                delete.x,
                delete.y,
                delete.width,
                " Del ",
                base.fg(palette.accent).add_modifier(Modifier::BOLD),
            );
        }
        if batch && inner.height >= 3 {
            let split = inner.width - 6;
            let all = Rect::new(inner.x, inner.y, split, 1);
            let zip = Rect::new(all.right() + 1, inner.y, 5, 1);
            hits.received_batch = [all, zip];
            let action = base.fg(palette.accent).add_modifier(Modifier::BOLD);
            put_text(
                b,
                all.x,
                all.y,
                all.width,
                &format!(" All ({})", self.paths.len()),
                action,
            );
            put_text(b, zip.x, zip.y, zip.width, " ZIP ", action);
            put_text(
                b,
                inner.x,
                inner.y + 1,
                inner.width,
                &"─".repeat(inner.width.into()),
                base.fg(palette.overlay1),
            );
            inner.y += 2;
            inner.height -= 2;
        }
        let top = self
            .top
            .min(self.paths.len().saturating_sub(inner.height.into()))
            .max((self.selected + 1).saturating_sub(usize::from(inner.height).max(1)));
        for (row, path) in self
            .paths
            .iter()
            .skip(top)
            .take(inner.height.into())
            .enumerate()
        {
            let index = row + top;
            let rect = Rect::new(inner.x, inner.y + row as u16, inner.width, 1);
            let copied = queue.expires.contains_key(path);
            let style = if index == self.selected {
                base.bg(if copied {
                    palette.green
                } else {
                    palette.accent
                })
                .fg(panel_contrast_fg(palette))
                .add_modifier(Modifier::BOLD)
            } else if copied {
                base.fg(palette.green)
            } else {
                base
            };
            let mut label = rect;
            if let Some(button) = download_button(rect) {
                label.width -= 4;
                put_text(b, button.x - 1, rect.y, 1, "│", base.fg(palette.overlay1));
                put_text(
                    b,
                    button.x,
                    rect.y,
                    button.width,
                    " ↓ ",
                    base.fg(palette.accent).add_modifier(Modifier::BOLD),
                );
            }
            b.set_style(label, style);
            put_text(
                b,
                rect.x.saturating_add(1),
                rect.y,
                label.width.saturating_sub(2),
                &short_name(
                    queue
                        .entries
                        .iter()
                        .find(|entry| &entry.path == path)
                        .map_or_else(|| name(path), |entry| entry.label.as_str()),
                ),
                style,
            );
            hits.received_rows.push((rect, index));
        }
        area
    }
}

#[cfg(unix)]
impl ClientShellState {
    pub(in crate::client) fn handle_mc(
        &mut self,
        message: crate::client::mc::Message,
        now: Instant,
    ) -> bool {
        use crate::client::mc::Message;
        use crate::platform::mc::{Action, Entry};
        match message {
            Message::Ready(id, session) => self.mc_ready(id, session),
            Message::Draw(id) => self.mc_draw(id),
            Message::Finished(id, result) => self.mc_finished(id, result),
            Message::Request(action, reply) => {
                if reply.is_closed() {
                    return false;
                }
                let result = match action {
                    Action::List => Ok(self
                        .received
                        .entries
                        .iter()
                        .filter_map(|e| {
                            Some(Entry {
                                sequence: e.sequence,
                                path: e.path.clone(),
                                stamp: e.stamp.clone()?,
                                date: e.received_at.clone(),
                            })
                        })
                        .collect()),
                    Action::Remove(_)
                        if self.files.pasting_received() || self.received.copying.is_some() =>
                    {
                        Err("Clipboard in use".into())
                    }
                    Action::Remove(path) => {
                        if self.received_index(&path).is_none() {
                            Err("This receipt is no longer available".into())
                        } else {
                            self.remove_received(&path);
                            Ok(Vec::new())
                        }
                    }
                    Action::Add(path, stamp) => {
                        self.remember_received_file(
                            ClientEndpointId::Local,
                            None,
                            path,
                            Some(stamp),
                            false,
                            now,
                        );
                        Ok(Vec::new())
                    }
                };
                let _ = reply.send(result);
                true
            }
        }
    }
}
