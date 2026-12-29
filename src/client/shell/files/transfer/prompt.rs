//! Prompts belong to the browser, never to the terminal or its current focus.
use super::super::view::{line, row, tail};
use super::*;
use crate::client::shell::render::{display_width, panel};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(in crate::client::shell::files) enum Choice {
    Proceed,
    Replace,
    Skip,
    ReplaceAll,
    SkipAll,
    Abort,
}

impl Choice {
    fn label(self) -> &'static str {
        match self {
            Self::Proceed => "[ OK ]",
            Self::Replace => "[ Yes ]",
            Self::Skip => "[ No ]",
            Self::ReplaceAll => "[ All ]",
            Self::SkipAll => "[ None ]",
            Self::Abort => "[ Abort ]",
        }
    }
}

pub(in crate::client::shell::files) struct Prompt {
    pub(super) existing: Option<Stamp>,
    bytes: u64,
    selected: usize,
}

impl Prompt {
    pub(super) fn confirm(t: &Transfer) -> Self {
        Self {
            existing: None,
            bytes: t
                .batch
                .remaining
                .iter()
                .chain([&t.item])
                .map(|i| i.selection.stamp.size)
                .sum(),
            selected: 0,
        }
    }
    pub(super) fn conflict(stamp: Stamp) -> Self {
        Self {
            existing: Some(stamp),
            bytes: 0,
            selected: 1,
        }
    }
    fn choices(&self) -> &'static [Choice] {
        use Choice::*;
        if self.existing.is_some() {
            &[Replace, Skip, ReplaceAll, SkipAll, Abort]
        } else {
            &[Proceed, Abort]
        }
    }
    fn key(&mut self, key: KeyCode) -> Option<Choice> {
        let options = self.choices();
        let choice = match key {
            KeyCode::Esc => Choice::Abort,
            KeyCode::Left | KeyCode::Up | KeyCode::BackTab => {
                self.selected = (self.selected + options.len() - 1) % options.len();
                return None;
            }
            KeyCode::Right | KeyCode::Down | KeyCode::Tab => {
                self.selected = (self.selected + 1) % options.len();
                return None;
            }
            KeyCode::Enter => options[self.selected],
            KeyCode::Char('y' | 'Y') if self.existing.is_none() => Choice::Proceed,
            KeyCode::Char('n' | 'N') if self.existing.is_none() => Choice::Abort,
            KeyCode::Char('y' | 'Y') => Choice::Replace,
            KeyCode::Char('n' | 'N') => Choice::Skip,
            KeyCode::Char('a' | 'A') => Choice::ReplaceAll,
            KeyCode::Char('s' | 'S') => Choice::SkipAll,
            _ => return None,
        };
        options.contains(&choice).then_some(choice)
    }
}

fn details(stamp: &Stamp) -> String {
    let mut details = format!("{} B", stamp.size);
    if let Some(date) = stamp
        .modified
        .and_then(|v| v.duration_since(std::time::UNIX_EPOCH).ok())
        .and_then(|d| i64::try_from(d.as_secs()).ok())
        .and_then(|s| time::OffsetDateTime::from_unix_timestamp(s).ok())
    {
        details.push_str(&format!("  {} {} UTC", date.date(), date.time()));
    }
    details
}

impl ClientShellState {
    pub(in crate::client::shell::files) fn file_prompt_key(
        &mut self,
        key: KeyCode,
        out: &mut ClientShellInput,
    ) -> bool {
        let Some(prompt) = self.files.transfer.as_mut().and_then(|t| t.prompt.as_mut()) else {
            return false;
        };
        // A clipped dialog must never accept an invisible destructive choice.
        if key != KeyCode::Esc && self.files.hits.dialog.is_empty() {
            return true;
        }
        if let Some(choice) = prompt.key(key) {
            self.answer_file_prompt(choice, out);
        }
        true
    }

    pub(in crate::client::shell::files) fn answer_file_prompt(
        &mut self,
        choice: Choice,
        out: &mut ClientShellInput,
    ) {
        let Some(prompt) = self.files.transfer.as_ref().and_then(|t| t.prompt.as_ref()) else {
            return;
        };
        if !prompt.choices().contains(&choice) {
            return;
        }
        out.repaint = true;
        self.files.hits.dialog.clear();
        if choice == Choice::Abort {
            self.files.cancel(out);
            self.files.message = "Cancelled".into();
            return;
        }
        let mut t = self.files.transfer.take().expect("checked dialog");
        if self.file_machine(&t.destination.id).as_ref() != Some(&t.destination)
            || self.file_machine(&t.item.machine.id).as_ref() != Some(&t.item.machine)
        {
            self.files.message = "Machine disconnected. Select the file again.".into();
            return;
        }
        let prompt = t.prompt.take().expect("checked dialog");
        if matches!(choice, Choice::ReplaceAll | Choice::SkipAll) {
            t.batch.policy = Some(choice);
        }
        if matches!(choice, Choice::Skip | Choice::SkipAll) {
            if t.item.selection.stamp.size > CHUNK_BYTES as u64 {
                self.files
                    .request(&t.item.machine, Operation::Cancel(t.transfer.clone()), out);
            }
            t.batch.skipped += 1;
            self.next_batch_item(t, "", out);
            return;
        }
        t.replace = prompt.existing;
        t.start(&mut self.files, out);
        self.files.transfer = Some(t);
    }

    pub(in crate::client::shell::files) fn render_file_prompt(
        &self,
        b: &mut Buffer,
        screen: Rect,
        hits: &mut Hits,
    ) {
        let Some(t) = self.files.transfer.as_ref() else {
            return;
        };
        let Some(prompt) = &t.prompt else {
            return;
        };
        let palette = &self.config.palette;
        let color = if prompt.existing.is_some() {
            palette.red
        } else {
            palette.accent
        };
        let base = Style::default().fg(palette.text).bg(palette.panel_bg);
        let title = base.fg(color).add_modifier(Modifier::BOLD);
        let highlight = base
            .bg(palette.accent)
            .fg(panel_contrast_fg(palette))
            .add_modifier(Modifier::BOLD);
        let conflict = prompt.existing.is_some();
        let width = screen.width.min(80);
        let wrap = conflict && width < 45;
        let height = if conflict { 10 + u16::from(wrap) } else { 8 };
        if screen.height < height || (wrap && width < 29) {
            line(b, row(screen, 0), "Enlarge pane · Esc cancel", highlight);
            return;
        }
        let rect = Rect::new(
            screen.x + (screen.width - width) / 2,
            screen.y + (screen.height - height) / 2,
            width,
            height,
        );
        let Some(inner) = panel(b, rect, color, palette.panel_bg) else {
            return;
        };
        let source = &t.item.selection;
        let from = if matches!(t.batch.purpose, Purpose::FromQueue(_)) {
            let label = self
                .received_index(std::path::Path::new(&source.path))
                .and_then(|i| self.received.file_row(i))
                .map_or_else(|| source.name(), |row| row.0);
            format!("📋 {label}")
        } else {
            format!(
                "{}  {}",
                clean(self.endpoint_label(&t.item.machine.id)),
                source.path
            )
        };
        let to = t.directory.as_ref().map_or_else(
            || "📋 Herdr clipboard".into(),
            |dir| {
                let path = if conflict {
                    join(dir, source.name())
                } else {
                    dir.clone()
                };
                format!("{}  {path}", clean(self.endpoint_label(&t.destination.id)))
            },
        );
        let info = |b: &mut Buffer, n: u16, label: &str, path: &str| {
            let path = tail(path, inner.width.saturating_sub(display_width(label) + 2));
            line(b, row(inner, n), &format!(" {label} {path}"), base);
        };
        if let Some(stamp) = &prompt.existing {
            line(b, row(inner, 0), " File exists", title);
            info(b, 1, "New", &from);
            info(b, 2, "   ", &details(&source.stamp));
            info(b, 3, "Existing", &to);
            info(b, 4, "   ", &details(stamp));
            line(b, row(inner, 5), " Overwrite this file?", title);
        } else {
            let verb = if t.batch.purpose == Purpose::FromQueue(QueueAction::Move) {
                "Move"
            } else {
                "Copy"
            };
            let count = t.batch.total;
            let name = if count == 1 { "file" } else { "files" };
            line(
                b,
                row(inner, 0),
                &format!(" {verb} {count} {name} · {} B", prompt.bytes),
                title,
            );
            info(b, 1, if count > 1 { "First" } else { "From" }, &from);
            info(b, 2, "To", &to);
            if verb == "Move" {
                line(
                    b,
                    row(inner, 3),
                    " Remove saved entries from 📋",
                    base.fg(palette.yellow),
                );
            }
        }
        let mut x = inner.x + 1;
        let mut y = inner.bottom() - 1 - u16::from(wrap);
        for (i, &choice) in prompt.choices().iter().enumerate() {
            if wrap && i == 2 {
                x = inner.x + 1;
                y += 1;
            }
            let label = choice.label();
            let button = Rect::new(x, y, display_width(label), 1);
            line(
                b,
                button,
                label,
                if i == prompt.selected {
                    highlight
                } else {
                    base
                },
            );
            hits.dialog.push((button, choice));
            x = button.right() + 1;
        }
    }
}
