//! One chunk in flight. Replies cannot select another endpoint, path or pane.
use super::*;
use crate::file_transfer::{
    browser::{Conflict, Stamp},
    CHUNK_BYTES,
};

mod prompt;
pub(super) use prompt::Choice;

pub(super) struct Transfer {
    item: Item,
    batch: Batch,
    destination: Machine,
    directory: Option<String>,
    transfer: String,
    index: u32,
    phase: Phase,
    pending: Option<Pending>,
    pub(super) prompt: Option<prompt::Prompt>,
    replace: Option<Stamp>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum QueueAction {
    Copy,
    Move,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Purpose {
    Path,
    Folder,
    ToQueue,
    FromQueue(QueueAction),
}

// Snapshot the ordered set once. A new arrival never joins an active transfer.
struct Batch {
    purpose: Purpose,
    source: usize,
    remaining: VecDeque<Item>,
    total: usize,
    skipped: usize,
    policy: Option<Choice>,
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
        if self.prompt.is_some() {
            return "← → select   Enter confirm   Esc cancel".into();
        }
        let size = self.item.selection.stamp.size;
        let done = u64::from(self.index) * CHUNK_BYTES as u64;
        let prefix = if self.batch.total > 1 {
            format!(
                "{}/{}  ",
                self.batch.total - self.batch.remaining.len(),
                self.batch.total
            )
        } else {
            String::new()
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
                self.pending = Some(files.request(
                    &self.destination,
                    Operation::Stage {
                        part,
                        directory: self.directory.clone(),
                        conflict: self.directory.as_ref().map(|_| {
                            self.replace
                                .clone()
                                .map_or(Conflict::Ask, Conflict::Replace)
                        }),
                    },
                    out,
                ));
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
                if self.batch.purpose != Purpose::ToQueue {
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
                self.pending = Some(files.request(
                    &self.destination,
                    Operation::List {
                        path: Some(parent),
                        after: None,
                        hidden: false,
                    },
                    out,
                ));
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
                self.pending = Some(files.request(
                    &self.item.machine,
                    Operation::Read {
                        selection: selection.clone(),
                        transfer: self.transfer.clone(),
                        index: self.index,
                    },
                    out,
                ));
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
            .is_some_and(|t| matches!(t.batch.purpose, Purpose::FromQueue(_) | Purpose::ToQueue))
    }

    pub(super) fn copying(&self) -> bool {
        self.transfer
            .as_ref()
            .is_some_and(|t| t.batch.purpose != Purpose::Path)
    }

    pub(super) fn cancel(&mut self, out: &mut ClientShellInput) {
        if let Some(t) = self.transfer.take() {
            if t.prompt.as_ref().is_some_and(|p| p.existing.is_none()) {
                self.message = "Cancelled".into();
                return;
            }
            for machine in [&t.item.machine, &t.destination] {
                self.request(machine, Operation::Cancel(t.transfer.clone()), out);
            }
            // Preserve a folder's listing on the first failure so retry is immediate.
            if t.directory.is_some()
                && (matches!(t.batch.purpose, Purpose::FromQueue(_))
                    || t.batch.total > t.batch.remaining.len() + 1)
            {
                self.load(t.batch.source ^ 1, t.directory, out);
            }
            self.message = "Stopped waiting. A completed copy may remain.".into();
        }
    }

    fn begin_batch(
        &mut self,
        mut items: VecDeque<Item>,
        destination: Machine,
        directory: Option<String>,
        purpose: Purpose,
        out: &mut ClientShellInput,
    ) -> Result<(), &'static str> {
        let total = items.len();
        let item = items.pop_front().ok_or("Select a file first")?;
        self.begin_item(
            item,
            destination,
            directory,
            Batch {
                purpose,
                source: self.active,
                remaining: items,
                total,
                skipped: 0,
                policy: None,
            },
            out,
        );
        Ok(())
    }

    fn begin_item(
        &mut self,
        item: Item,
        destination: Machine,
        directory: Option<String>,
        batch: Batch,
        out: &mut ClientShellInput,
    ) {
        let confirm = batch.purpose != Purpose::Path && batch.remaining.len() + 1 == batch.total;
        let mut t = Transfer {
            item,
            destination,
            directory,
            batch,
            transfer: crate::client::endpoint::ProfileId::generate().to_string(),
            index: 0,
            phase: Phase::Read,
            pending: None,
            prompt: None,
            replace: None,
        };
        if confirm {
            t.prompt = Some(prompt::Prompt::confirm(&t));
            self.hits.dialog.clear();
        } else {
            t.start(self, out);
        }
        self.transfer = Some(t);
    }
}

impl Transfer {
    fn start(&mut self, files: &mut Files, out: &mut ClientShellInput) {
        let selection = self.item.selection.clone();
        let op = if self.batch.purpose == Purpose::Path && self.item.machine == self.destination {
            self.phase = Phase::Check;
            Operation::Check(selection)
        } else {
            self.phase = Phase::Read;
            Operation::Read {
                selection,
                transfer: self.transfer.clone(),
                index: 0,
            }
        };
        self.pending = Some(files.request(&self.item.machine, op, out));
    }
}

impl ClientShellState {
    fn begin_files(
        &mut self,
        clipboard: Option<usize>,
        out: &mut ClientShellInput,
    ) -> Result<(), &'static str> {
        let files = &self.files;
        if let Some(index) = clipboard {
            let item = files
                .history
                .get(index)
                .cloned()
                .ok_or("Select a file first")?;
            let target = files.target.clone().ok_or("Target offline")?;
            return self.files.begin_batch(
                VecDeque::from([item]),
                target,
                None,
                Purpose::Path,
                out,
            );
        }
        let items = files.panels[files.active].selected()?;
        if files.queue_side == Some(files.active ^ 1) {
            let local = self
                .file_machine(&ClientEndpointId::Local)
                .ok_or("Local files unavailable")?;
            return self
                .files
                .begin_batch(items, local, None, Purpose::ToQueue, out);
        }
        let to = &files.panels[files.active ^ 1];
        let dir = to.path().ok_or("Choose a destination directory")?;
        let machine = to.machine.clone().ok_or("Destination offline")?;
        if items.iter().any(|item| {
            item.machine == machine && join(&dir, item.selection.name()) == item.selection.path
        }) {
            return Err("Choose a different destination");
        }
        self.files
            .begin_batch(items, machine, Some(dir), Purpose::Folder, out)
    }

    pub(super) fn transfer_received(
        &mut self,
        action: QueueAction,
        out: &mut ClientShellInput,
    ) -> Result<(), &'static str> {
        let panel = &self.files.panels[self.files.active ^ 1];
        let directory = panel.path().ok_or("Select a destination directory first")?;
        let destination = panel.machine.clone().ok_or("Destination offline")?;
        if self.file_machine(&destination.id).as_ref() != Some(&destination) {
            return Err("Destination disconnected. Select it again.");
        }
        let machine = self
            .file_machine(&ClientEndpointId::Local)
            .ok_or("Local files unavailable")?;
        let items = self
            .received
            .selected_files(&self.files.queue_selection())?
            .into_iter()
            .map(|selection| Item {
                machine: machine.clone(),
                selection,
            })
            .collect();
        self.files.begin_batch(
            items,
            destination,
            Some(directory),
            Purpose::FromQueue(action),
            out,
        )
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
        if let Err(why) = self.begin_files(clipboard, out) {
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
            .and_then(|t| t.pending.as_ref())
            .is_some_and(|p| p.id == id)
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
                self.files
                    .transfer
                    .as_ref()
                    .and_then(|t| t.pending.as_ref())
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

    fn complete_batch_item(&mut self, t: Transfer, path: String, out: &mut ClientShellInput) {
        // Only a validated acknowledgement changes selection or consumes an entry.
        let source = t.batch.source;
        match t.batch.purpose {
            Purpose::FromQueue(action) => {
                let key = std::path::Path::new(&t.item.selection.path);
                if action == QueueAction::Move {
                    self.remove_received(key);
                } else if let Some(row) = self.received_index(key) {
                    self.files.queue_marks.remove(&row);
                }
            }
            Purpose::ToQueue | Purpose::Folder => {
                let panel = &mut self.files.panels[source];
                if let Some(i) = panel.listing.as_ref().and_then(|l| {
                    l.entries
                        .iter()
                        .position(|e| e.key.name == t.item.selection.name())
                }) {
                    panel.marks.remove(&(i + 1));
                }
                if t.batch.purpose == Purpose::ToQueue {
                    self.remember_received_file(
                        t.item.machine.id.clone(),
                        None,
                        path.clone().into(),
                        Some(t.item.selection.stamp.clone()),
                        false,
                        Instant::now(),
                    );
                    self.files.queue_cursor = self.received.count().saturating_sub(1);
                }
            }
            Purpose::Path => unreachable!("path insertion is not a Files batch"),
        }
        self.next_batch_item(t, &path, out);
    }

    fn next_batch_item(&mut self, mut t: Transfer, path: &str, out: &mut ClientShellInput) {
        if let Some(next) = t.batch.remaining.pop_front() {
            self.files
                .begin_item(next, t.destination, t.directory, t.batch, out);
            return;
        }
        let verb = if t.batch.purpose == Purpose::FromQueue(QueueAction::Move) {
            "Moved"
        } else {
            "Copied"
        };
        let target = t.directory.as_deref().map_or("Herdr clipboard", |dir| {
            if t.batch.total == 1 {
                path
            } else {
                dir
            }
        });
        self.files.message = if t.batch.skipped > 0 {
            format!(
                "{verb} {} · skipped {}",
                t.batch.total - t.batch.skipped,
                t.batch.skipped
            )
        } else if t.batch.total == 1 {
            format!("{verb} to {target}")
        } else {
            format!("{verb} {} files to {target}", t.batch.total)
        };
        if t.directory.is_some() {
            self.files.load(t.batch.source ^ 1, t.directory, out);
        }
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
            .and_then(|t| t.pending.as_ref())
            .is_some_and(|p| p.accepts(id, endpoint, generation))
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
        if let Ok(Reply::Exists(stamp)) = result {
            if t.phase == Phase::Write
                && t.index == 0
                && t.directory.is_some()
                && t.replace.is_none()
            {
                t.pending = None;
                t.prompt = Some(prompt::Prompt::conflict(stamp));
                let policy = t.batch.policy;
                self.files.transfer = Some(t);
                self.files.hits.dialog.clear();
                if let Some(choice) = policy {
                    self.answer_file_prompt(choice, &mut out);
                }
            } else {
                self.files.transfer = Some(t);
                self.files.cancel(&mut out);
                self.files.message = "Unexpected file conflict".into();
            }
            return out;
        }
        match result.and_then(|r| t.advance(&mut self.files, r, &mut out)) {
            Err(error) => {
                self.files.transfer = Some(t);
                self.files.cancel(&mut out);
                self.files.message = if error.starts_with("File exists") {
                    "File already exists. Refresh or update Herdr on the destination.".into()
                } else {
                    clean(&error)
                };
            }
            Ok(None) => {
                out.repaint = t.phase == Phase::Read;
                self.files.transfer = Some(t);
            }
            Ok(Some(path)) if t.batch.purpose != Purpose::Path => {
                self.complete_batch_item(t, path, &mut out);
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
