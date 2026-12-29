//! One chunk in flight. Replies cannot select another endpoint, path or pane.
use super::*;
use crate::file_transfer::CHUNK_BYTES;

pub(super) struct Transfer {
    item: Item,
    purpose: Purpose,
    destination: Machine,
    directory: Option<String>,
    transfer: String,
    index: u32,
    phase: Phase,
    pending: Pending,
}

pub(super) enum QueueAction {
    Copy(usize),
    Move(usize),
    PasteAll,
}

enum Purpose {
    Standard,
    ToQueue,
    FromQueue(Paste),
}

// The destination and file set are frozen on selection. Source paths belong to
// the desktop, even when the file originally came from a third machine.
struct Paste {
    action: QueueAction,
    side: usize,
    remaining: VecDeque<Selection>,
    total: usize,
}

#[derive(PartialEq)]
enum Phase {
    Check,
    Read,
    Write,
    Inspect(String),
}

impl Transfer {
    pub(super) fn progress(&self) -> String {
        let size = self.item.selection.stamp.size;
        let done = u64::from(self.index) * CHUNK_BYTES as u64;
        let prefix = match &self.purpose {
            Purpose::FromQueue(p) => format!("{}/{}  ", p.total - p.remaining.len(), p.total),
            _ => String::new(),
        };
        format!(
            "{prefix}{} · {}%   Esc cancel",
            self.item.selection.name(),
            100 * done / size.max(1)
        )
    }

    fn advance(
        &mut self,
        files: &mut Files,
        reply: Reply,
        out: &mut ClientShellInput,
    ) -> Result<Option<String>, String> {
        let selection = &self.item.selection;
        let last = (u64::from(self.index) + 1) * CHUNK_BYTES as u64 >= selection.stamp.size;
        match (&self.phase, reply) {
            (Phase::Check, Reply::Checked) => return Ok(Some(selection.path.clone())),
            (Phase::Read, Reply::Part(part)) => {
                part.validate()?;
                if part.transfer_id != self.transfer
                    || part.index != self.index
                    || part.name != selection.name()
                    || part.size != selection.stamp.size
                {
                    return Err("File response does not match the selected file".into());
                }
                self.phase = Phase::Write;
                self.pending = files.request(
                    &self.destination,
                    Operation::Stage {
                        part,
                        directory: self.directory.clone(),
                    },
                    out,
                );
            }
            (Phase::Write, Reply::Saved(Some(path))) if last => {
                if !safe_path(&path)
                    || path.rsplit('/').next() != Some(selection.name())
                    || self
                        .directory
                        .as_ref()
                        .is_some_and(|dir| join(dir, selection.name()) != path)
                {
                    return Err("Invalid destination path".into());
                }
                if !matches!(self.purpose, Purpose::ToQueue) {
                    return Ok(Some(path));
                }
                // Get the new desktop identity from the local files worker.
                // Never reuse the source machine's stamp for a staged copy.
                let parent = path
                    .rsplit_once('/')
                    .ok_or("Invalid cache path")?
                    .0
                    .to_owned();
                self.phase = Phase::Inspect(path);
                self.pending = files.request(
                    &self.destination,
                    Operation::List {
                        path: Some(parent),
                        after: None,
                        hidden: false,
                    },
                    out,
                );
            }
            (Phase::Inspect(path), Reply::Listed(listing)) => {
                let stamp = listing
                    .entries
                    .into_iter()
                    .find(|e| e.key.file && join(&listing.path, &e.key.name) == *path)
                    .and_then(|e| e.stamp)
                    .filter(|s| s.size == selection.stamp.size)
                    .ok_or("Could not verify the staged file")?;
                self.item.selection.stamp = stamp;
                return Ok(Some(path.clone()));
            }
            (Phase::Write, Reply::Saved(None)) if !last => {
                self.index += 1;
                self.phase = Phase::Read;
                self.pending = files.request(
                    &self.item.machine,
                    Operation::Read {
                        selection: selection.clone(),
                        transfer: self.transfer.clone(),
                        index: self.index,
                    },
                    out,
                );
            }
            _ => return Err("Unexpected file response".into()),
        }
        Ok(None)
    }
}

fn quote(path: &str) -> String {
    if path
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "/_-.+".contains(c))
    {
        path.to_owned()
    } else {
        format!("'{}'", path.replace('\'', "'\\''"))
    }
}

impl Files {
    pub(in crate::client::shell) fn pasting_received(&self) -> bool {
        self.transfer
            .as_ref()
            .is_some_and(|t| !matches!(t.purpose, Purpose::Standard))
    }

    pub(super) fn copying(&self) -> bool {
        self.transfer
            .as_ref()
            .is_some_and(|t| t.directory.is_some() || matches!(t.purpose, Purpose::ToQueue))
    }

    pub(super) fn cancel(&mut self, out: &mut ClientShellInput) {
        if let Some(t) = self.transfer.take() {
            for machine in [&t.item.machine, &t.destination] {
                self.request(machine, Operation::Cancel(t.transfer.clone()), out);
            }
            if let Purpose::FromQueue(paste) = t.purpose {
                self.load(paste.side, t.directory, out);
            }
            self.message = "Stopped waiting. A completed copy may remain.".into();
        }
    }

    fn begin(
        &mut self,
        clipboard: Option<usize>,
        out: &mut ClientShellInput,
    ) -> Result<(), &'static str> {
        let (item, destination, directory) = if let Some(index) = clipboard {
            let item = self
                .history
                .get(index)
                .cloned()
                .ok_or("Select a file first")?;
            (item, self.target.clone().ok_or("Target offline")?, None)
        } else {
            let to = &self.panels[self.active ^ 1];
            let item = self.panels[self.active].choose()?;
            let dir = to.path().ok_or("Choose a destination directory")?;
            let machine = to.machine.clone().ok_or("Destination offline")?;
            if item.machine == machine && join(&dir, item.selection.name()) == item.selection.path {
                return Err("Choose a different destination");
            }
            (item, machine, Some(dir))
        };
        self.begin_item(item, destination, directory, Purpose::Standard, out);
        Ok(())
    }

    fn begin_item(
        &mut self,
        item: Item,
        destination: Machine,
        directory: Option<String>,
        purpose: Purpose,
        out: &mut ClientShellInput,
    ) {
        let transfer = crate::client::endpoint::ProfileId::generate().to_string();
        let selection = item.selection.clone();
        let (phase, op) = if directory.is_none()
            && matches!(purpose, Purpose::Standard)
            && item.machine == destination
        {
            (Phase::Check, Operation::Check(selection))
        } else {
            (
                Phase::Read,
                Operation::Read {
                    selection,
                    transfer: transfer.clone(),
                    index: 0,
                },
            )
        };
        let pending = self.request(&item.machine, op, out);
        self.transfer = Some(Transfer {
            item,
            destination,
            directory,
            transfer,
            index: 0,
            phase,
            pending,
            purpose,
        });
    }
}

impl ClientShellState {
    pub(super) fn copy_to_queue(&mut self, out: &mut ClientShellInput) -> Result<(), &'static str> {
        let item = self.files.panels[self.files.active].choose()?;
        let local = self
            .file_machine(&ClientEndpointId::Local)
            .ok_or("Local files unavailable")?;
        self.files
            .begin_item(item, local, None, Purpose::ToQueue, out);
        Ok(())
    }

    pub(super) fn paste_received(
        &mut self,
        action: QueueAction,
        out: &mut ClientShellInput,
    ) -> Result<(), &'static str> {
        let side = self.files.active ^ usize::from(self.files.queue_active());
        let panel = &self.files.panels[side];
        let directory = panel.path().ok_or("Select a destination directory first")?;
        let destination = panel.machine.clone().ok_or("Destination offline")?;
        if self.file_machine(&destination.id).as_ref() != Some(&destination) {
            return Err("Destination disconnected. Select it again.");
        }
        let machine = self
            .file_machine(&ClientEndpointId::Local)
            .ok_or("Local files unavailable")?;
        let only = match action {
            QueueAction::Copy(index) | QueueAction::Move(index) => Some(index),
            QueueAction::PasteAll => None,
        };
        let mut remaining = self.received.take_paste_snapshot(only)?;
        let total = remaining.len();
        let selection = remaining.pop_front().ok_or("No files to paste")?;
        self.files.begin_item(
            Item { machine, selection },
            destination,
            Some(directory),
            Purpose::FromQueue(Paste {
                action,
                side,
                remaining,
                total,
            }),
            out,
        );
        Ok(())
    }

    pub(super) fn start_file_transfer(
        &mut self,
        clipboard: Option<usize>,
        out: &mut ClientShellInput,
    ) {
        if self.files.transfer.is_some() {
            return;
        }
        out.repaint = true;
        if let Err(why) = self.files.begin(clipboard, out) {
            self.files.message = why.into();
        }
    }

    pub(crate) fn file_request_failed(&mut self, id: u64, error: &str) -> bool {
        for panel in &mut self.files.panels {
            if panel.pending.as_ref().is_some_and(|p| p.id == id) {
                panel.pending = None;
                panel.error = Some(clean(error));
                return true;
            }
        }
        if self
            .files
            .transfer
            .as_ref()
            .is_some_and(|t| t.pending.id == id)
        {
            self.files.transfer = None;
            self.files.message = clean(error);
            return true;
        }
        false
    }

    /// Listings and F5 copies have fixed endpoints. Only a foreground
    /// clipboard action may paste input into a terminal.
    pub(crate) fn background_file_requests(&self) -> bool {
        self.files.copying() || (self.files.owner.is_some() && self.files.transfer.is_none())
    }

    pub(crate) fn tick_files(&mut self, now: Instant) -> bool {
        if !matches!(self.overlay, Some(ClientShellOverlay::Files))
            && !self.background_file_requests()
        {
            return false;
        }
        let mut repaint = false;
        for i in 0..3 {
            let pending = if i == 2 {
                self.files.transfer.as_ref().map(|t| &t.pending)
            } else {
                self.files.panels[i].pending.as_ref()
            };
            if let Some(p) = pending {
                if now.saturating_duration_since(p.since) > Duration::from_secs(30) {
                    repaint |= self
                        .file_request_failed(p.id, "File request timed out. Check the connection.");
                }
            }
        }
        repaint
    }

    pub(crate) fn receive_files_reply(
        &mut self,
        endpoint: &ClientEndpointId,
        generation: u64,
        data: &str,
        foreground: bool,
    ) -> ClientShellInput {
        // The last reply removes the menu and clears its hit map. Decide
        // whether to repaint while we still know what was on screen.
        let menu = foreground && matches!(self.overlay, Some(ClientShellOverlay::Files));
        if data.len() > LIMIT || (!menu && !self.background_file_requests()) {
            return ClientShellInput::default();
        }
        let visible =
            menu || (foreground && (self.browsing_files() || self.visible_file_area().is_some()));
        let mut out = self.apply_files_reply(endpoint, generation, data);
        out.repaint &= visible;
        out
    }

    fn apply_files_reply(
        &mut self,
        endpoint: &ClientEndpointId,
        generation: u64,
        data: &str,
    ) -> ClientShellInput {
        let mut out = ClientShellInput::default();
        let Ok(Response { id, result }) = serde_json::from_str(data) else {
            return out;
        };
        for panel in &mut self.files.panels {
            if !panel
                .pending
                .as_ref()
                .is_some_and(|p| p.accepts(id, endpoint, generation))
            {
                continue;
            }
            panel.pending = None;
            match result {
                Ok(Reply::Listed(listing))
                    if safe_path(&listing.path)
                        && listing.entries.iter().all(|e| {
                            let name = &e.key.name;
                            printable(name)
                                && !name.is_empty()
                                && !name.contains('/')
                                && !matches!(name.as_str(), "." | "..")
                        }) =>
                {
                    panel.cursor = usize::from(!listing.entries.is_empty());
                    panel.listing = Some(listing);
                }
                Err(message) => panel.error = Some(clean(&message)),
                _ => panel.error = Some("Invalid directory listing".into()),
            }
            out.repaint = true;
            return out;
        }
        if !self
            .files
            .transfer
            .as_ref()
            .is_some_and(|t| t.pending.accepts(id, endpoint, generation))
        {
            return out;
        }
        let mut t = self.files.transfer.take().expect("checked transfer");
        out.repaint = true;
        if self.file_machine(&t.destination.id).as_ref() != Some(&t.destination)
            || self.file_machine(&t.item.machine.id).as_ref() != Some(&t.item.machine)
        {
            self.files.message = "Machine disconnected. Select the file again.".into();
            return out;
        }
        match result.and_then(|r| t.advance(&mut self.files, r, &mut out)) {
            Err(error) => {
                self.files.transfer = Some(t);
                self.files.cancel(&mut out);
                self.files.message = clean(&error);
            }
            Ok(None) => {
                out.repaint = t.phase == Phase::Read;
                self.files.transfer = Some(t);
            }
            Ok(Some(path)) if matches!(t.purpose, Purpose::ToQueue) => {
                self.remember_received_file(
                    t.item.machine.id,
                    None,
                    path.into(),
                    Some(t.item.selection.stamp),
                    false,
                    Instant::now(),
                );
                self.files.queue_cursor = self.received.count().saturating_sub(1);
                self.files.message = "Copied to Herdr clipboard".into();
            }
            Ok(Some(path)) if t.directory.is_some() => {
                if let Purpose::FromQueue(mut paste) = t.purpose {
                    // advance() checked the endpoint, generation, name and directory.
                    if !matches!(paste.action, QueueAction::Copy(_)) {
                        self.remove_received(std::path::Path::new(&t.item.selection.path));
                    }
                    if let Some(selection) = paste.remaining.pop_front() {
                        self.files.begin_item(
                            Item {
                                machine: t.item.machine,
                                selection,
                            },
                            t.destination,
                            t.directory,
                            Purpose::FromQueue(paste),
                            &mut out,
                        );
                    } else {
                        self.files.message = match paste.action {
                            QueueAction::Copy(_) => format!("Copied to {path}"),
                            QueueAction::Move(_) => format!("Moved to {path}"),
                            QueueAction::PasteAll if paste.total == 1 => {
                                format!("Pasted to {path}")
                            }
                            QueueAction::PasteAll => format!(
                                "Pasted {} files into {}",
                                paste.total,
                                t.directory.as_deref().unwrap_or_default()
                            ),
                        };
                        self.files.load(paste.side, t.directory, &mut out);
                    }
                    return out;
                }
                self.files.message = format!("Copied to {path}");
                let dest = self.files.active ^ 1;
                self.files.load(dest, t.directory, &mut out);
            }
            Ok(Some(path)) => {
                let Some(ClientContextMenuOverlay {
                    target: ClientContextMenuTarget::Pane { pane_id, .. },
                    ..
                }) = &self.files.parent
                else {
                    return out;
                };
                if self.active_endpoint_id != t.destination.id
                    || !self
                        .snapshot
                        .as_ref()
                        .is_some_and(|s| s.panes.iter().any(|p| p.pane_id == *pane_id))
                {
                    self.files.message = "Target pane is no longer available".into();
                    return out;
                }
                out.requests.push(ClientMessage::ClientShellPaneInput {
                    pane_id: pane_id.clone(),
                    events: vec![ClientPaneInputEvent::Paste(quote(&path))],
                });
                self.files.clipboard = None;
                self.files.hits = Hits::default();
                self.overlay = None;
            }
        }
        out
    }
}
