use super::super::render::{display_width, panel, put_text};
use super::*;
use ratatui::widgets::{Block, Borders, Widget};

#[derive(Default)]
pub(in crate::client::shell) struct Hits {
    pub(in crate::client::shell) area: Rect,
    pub(in crate::client::shell) bounds: Rect,
    pub(super) rows: [Rect; 2],
    pub(super) headers: [Rect; 2],
    pub(super) top: [usize; 2],
    pub(super) buttons: Vec<(Rect, KeyCode)>,
    pub(super) dialog: Vec<(Rect, transfer::Choice)>,
}

pub(super) fn line(buffer: &mut Buffer, rect: Rect, text: &str, style: Style) {
    buffer.set_style(rect, style);
    put_text(buffer, rect.x, rect.y, rect.width, text, style);
}

fn file_line(b: &mut Buffer, r: Rect, name: &str, extra: &str, style: Style) {
    let right = if r.width > 22 {
        display_width(extra).min(r.width / 2)
    } else {
        0
    };
    b.set_style(r, style);
    put_text(
        b,
        r.x + 1,
        r.y,
        r.width.saturating_sub(right + 2),
        name,
        style,
    );
    put_text(b, r.right() - right, r.y, right, extra, style);
}

fn size(bytes: u64) -> String {
    if bytes >= 1 << 20 {
        format!("{:.1} MiB", bytes as f64 / 1048576.)
    } else if bytes >= 1024 {
        format!("{} KiB", bytes.div_ceil(1024))
    } else {
        format!("{bytes} B")
    }
}

pub(super) fn tail(text: &str, width: u16) -> String {
    if display_width(text) <= width {
        return text.to_owned();
    }
    let mut start = text.len();
    let mut left = width.saturating_sub(1);
    for (i, c) in text.char_indices().rev() {
        let w = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0) as u16;
        if w > left {
            break;
        }
        left -= w;
        start = i;
    }
    format!("…{}", &text[start..])
}

pub(super) fn row(rect: Rect, n: u16) -> Rect {
    Rect::new(rect.x, rect.y + n, rect.width, 1)
}

// Compare uncut pane rectangles so clipping on resize cannot create borders.
// A neighbor can own a shared edge when the user turns off pane gaps.
fn missing_borders(pane: &PaneHit, surface: Rect, panes: &[PaneHit]) -> Borders {
    let outer = pane.rect;
    let inner = pane.inner_rect;
    let mut borders = Borders::NONE;
    borders.set(Borders::LEFT, inner.x == outer.x);
    borders.set(Borders::TOP, inner.y == outer.y);
    if inner.bottom() == outer.bottom()
        && !panes.iter().any(|next| {
            next.rect.y == outer.bottom()
                && next.inner_rect.y > next.rect.y
                && next.rect.x < outer.right()
                && next.rect.right() > outer.x
        })
    {
        borders |= Borders::BOTTOM;
    }

    // A one-column inset on the right can be a reserved scrollbar gutter
    // even when the scrollbar is hidden. Outer borders are symmetric.
    let right_inset = outer.right().saturating_sub(inner.right());
    let gutter_only = right_inset == 1
        && (pane.scrollbar_rect.is_some()
            || if outer.right() == surface.right() {
                panes
                    .iter()
                    .any(|p| p.rect.x == surface.x && p.inner_rect.x == p.rect.x)
            } else {
                panes.iter().all(|p| p.rect.x == p.inner_rect.x)
            });
    if (right_inset == 0 || gutter_only)
        && !panes.iter().any(|next| {
            next.rect.x == outer.right()
                && next.inner_rect.x > next.rect.x
                && next.rect.y < outer.bottom()
                && next.rect.bottom() > outer.y
        })
    {
        borders |= Borders::RIGHT;
    }
    borders
}

impl ClientShellState {
    pub(in crate::client::shell) fn render_file_pane(
        &self,
        b: &mut Buffer,
        surface: Rect,
    ) -> Option<Hits> {
        let id = self.file_pane()?;
        let pane = self.hits.panes.iter().find(|h| h.pane_id == id)?;
        let bounds = pane.inner_rect.intersection(surface).intersection(b.area);
        if bounds.is_empty() {
            return None;
        }

        let borders = missing_borders(pane, surface, &self.hits.panes);
        let content = if borders.is_empty() || bounds.width < 3 || bounds.height < 3 {
            bounds
        } else {
            let p = &self.config.palette;
            let color = if self.browsing_files() {
                p.accent
            } else {
                p.overlay0
            };
            let block = Block::default()
                .borders(borders)
                .border_style(Style::default().fg(color).bg(p.panel_bg));
            let content = block.inner(bounds);
            block.render(bounds, b);
            content
        };
        let mut hits = self.render_files(b, content, false);
        // Keep terminal patches and clicks off the whole frame. The rows and
        // buttons remain expressed in the inset content coordinates.
        hits.bounds = bounds;
        if self.files.picker.is_none() {
            hits.area = bounds;
        }
        Some(hits)
    }

    pub(in crate::client::shell) fn render_files(
        &self,
        b: &mut Buffer,
        bounds: Rect,
        clipboard: bool,
    ) -> Hits {
        let p = &self.config.palette;
        let f = &self.files;
        let base = Style::default().fg(p.text).bg(p.panel_bg);
        let title = base.fg(p.accent).add_modifier(Modifier::BOLD);
        let highlight = base
            .bg(p.accent)
            .fg(panel_contrast_fg(p))
            .add_modifier(Modifier::BOLD);
        let marked_style = |current: bool| {
            let style = base
                .fg(p.yellow)
                .bg(p.surface0)
                .add_modifier(Modifier::BOLD);
            if current {
                style.bg(p.surface1).add_modifier(Modifier::UNDERLINED)
            } else {
                style
            }
        };
        // Surfaces can retain their previous dimensions during a resize.
        let screen = bounds.intersection(b.area);
        let mut hits = Hits {
            bounds: screen,
            ..Hits::default()
        };
        if !clipboard {
            ratatui::widgets::Widget::render(ratatui::widgets::Clear, screen, b);
            b.set_style(screen, base);
        }
        if screen.width < 24 || screen.height < 7 {
            hits.area = screen;
            if !screen.is_empty() {
                line(b, row(screen, 0), "Enlarge pane · Esc", highlight);
            }
            return hits;
        }
        let status = f
            .transfer
            .as_ref()
            .map(Transfer::progress)
            .unwrap_or_else(|| f.message.clone());
        if let Some(picker) = &f.picker {
            let width = screen.width.min(54);
            let height = screen.height.min(4 + picker.machines.len() as u16);
            hits.area = Rect::new(
                screen.x + (screen.width - width) / 2,
                screen.y + (screen.height - height) / 2,
                width,
                height,
            );
            let inner = hits.area;
            let count = inner.height - 2;
            let top = (picker.cursor + 1).saturating_sub(count as usize);
            hits.rows[0] = Rect::new(inner.x, inner.y + 1, inner.width, count);
            hits.top[0] = top;
            line(
                b,
                row(inner, 0),
                if f.active == 0 {
                    " Left panel · machine"
                } else {
                    " Right panel · machine"
                },
                title,
            );
            for (i, machine) in picker
                .machines
                .iter()
                .enumerate()
                .skip(top)
                .take(count as usize)
            {
                let name = clean(self.endpoint_label(&machine.id));
                line(
                    b,
                    row(inner, 1 + (i - top) as u16),
                    &format!(" {name}"),
                    if i == picker.cursor { highlight } else { base },
                );
            }
            line(
                b,
                row(inner, inner.height - 1),
                " ↑↓ choose   Enter select   Esc back",
                title,
            );
            return hits;
        }
        if let Some(selected) = f.clipboard.filter(|_| clipboard) {
            let width = screen.width.min(72);
            let height = screen.height.min(5 + f.history.len().max(1) as u16);
            let (x, y) = f
                .parent
                .as_ref()
                .map_or((screen.x, screen.y), |menu| (menu.x, menu.y));
            hits.area = Rect::new(
                x.clamp(screen.x, screen.right() - width),
                y.clamp(screen.y, screen.bottom() - height),
                width,
                height,
            );
            let Some(inner) = panel(b, hits.area, p.accent, p.panel_bg) else {
                return hits;
            };
            let header = row(inner, 0);
            let mut label = header;
            if self.received.count() > 0 && f.transfer.is_none() {
                let text = format!(
                    " r {} {} ",
                    super::super::received::ICON,
                    self.received.count()
                );
                let width = display_width(&text);
                label.width = label.width.saturating_sub(width);
                let button = Rect::new(label.right(), label.y, width, 1);
                line(b, button, &text, highlight);
                hits.buttons.push((button, KeyCode::Char('r')));
            }
            line(b, label, " Clipboard   ›   Paste file path", title);
            let count = inner.height - 3;
            let top = (selected + 1).saturating_sub(count as usize);
            hits.rows[0] = Rect::new(inner.x, inner.y + 1, inner.width, count);
            hits.top[0] = top;
            if f.history.is_empty() {
                line(
                    b,
                    row(inner, 1),
                    " Empty · open Files and press Shift+Enter",
                    base,
                );
            }
            for (i, item) in f.history.iter().enumerate().skip(top).take(count as usize) {
                let machine = clean(self.endpoint_label(&item.machine.id));
                let label = format!(
                    " {}  {}   ·   {}   {}",
                    i + 1,
                    item.selection.name(),
                    machine,
                    size(item.selection.stamp.size)
                );
                line(
                    b,
                    row(inner, 1 + (i - top) as u16),
                    &label,
                    if i == selected { highlight } else { base },
                );
            }
            let detail = if !status.is_empty() {
                status
            } else {
                f.history
                    .get(selected)
                    .map_or_else(String::new, |item| tail(&item.selection.path, inner.width))
            };
            line(
                b,
                row(inner, inner.height - 2),
                &detail,
                base.fg(p.overlay1),
            );
            line(
                b,
                row(inner, inner.height - 1),
                " 1–5 paste   Del forget   ← back   Esc cancel",
                title,
            );
            return hits;
        }

        hits.area = screen;
        let mid = (screen.width - 1) / 2;
        for y in screen.y..screen.bottom() - 2 {
            b[(screen.x + mid, y)]
                .set_symbol("│")
                .set_style(base.fg(p.overlay0));
        }
        for (i, side) in f.panels.iter().enumerate() {
            let inner = Rect::new(
                if i == 0 { screen.x } else { screen.x + mid + 1 },
                screen.y,
                if i == 0 { mid } else { screen.width - mid - 1 },
                screen.height - 2,
            );
            let active = i == f.active && self.browsing_files();
            let head = if active { highlight } else { title };
            hits.headers[i] = row(inner, 0);
            let rows = Rect::new(inner.x, inner.y + 2, inner.width, inner.height - 2);
            if f.queue_side == Some(i) {
                let count = self.received.count();
                let label = if f.queue_marks.is_empty() {
                    format!(" 📋 Clipboard ({count})")
                } else {
                    format!(" 📋 Clipboard ({}/{count} marked)", f.queue_marks.len())
                };
                line(b, hits.headers[i], &label, head);
                if rows.width >= 38 && count > 0 {
                    file_line(
                        b,
                        row(inner, 1),
                        "Name",
                        if rows.width >= 60 {
                            "Size  Received           "
                        } else {
                            "Received           "
                        },
                        title,
                    );
                } else {
                    line(
                        b,
                        row(inner, 1),
                        if count == 0 {
                            " Empty · F2 folder"
                        } else {
                            " Herdr · F2 folder"
                        },
                        title,
                    );
                }
                let current = f.queue_row(count);
                let top = (current + 1).saturating_sub(rows.height as usize);
                hits.rows[i] = rows;
                hits.top[i] = top;
                for delta in 0..rows.height {
                    let index = top + usize::from(delta);
                    let Some((name, bytes, copied, received_at)) = self.received.file_row(index)
                    else {
                        break;
                    };
                    let mut style = if copied { base.fg(p.green) } else { base };
                    if current == index {
                        style = if active {
                            if copied {
                                highlight.bg(p.green)
                            } else {
                                highlight
                            }
                        } else {
                            style.add_modifier(Modifier::UNDERLINED)
                        };
                    }
                    if f.queue_marks.contains(&index) {
                        style = marked_style(current == index && active);
                    }
                    let extra = if rows.width >= 60 {
                        format!("{}  {received_at}", bytes.map_or_else(|| "—".into(), size))
                    } else if rows.width >= 38 {
                        received_at.to_owned()
                    } else {
                        bytes.map_or_else(|| "—".into(), size)
                    };
                    file_line(b, row(rows, delta), name, &extra, style);
                }
                continue;
            }
            let machine = side
                .machine
                .as_ref()
                .map_or_else(|| "Offline".into(), |m| clean(self.endpoint_label(&m.id)));
            line(b, hits.headers[i], &format!(" {machine}  ▾"), head);
            let Some(listing) = &side.listing else {
                line(
                    b,
                    row(inner, 1),
                    side.error.as_deref().unwrap_or("Loading…"),
                    base,
                );
                continue;
            };
            line(b, row(inner, 1), &tail(&listing.path, inner.width), title);
            let top = (side.cursor + 1).saturating_sub(rows.height as usize);
            hits.rows[i] = rows;
            hits.top[i] = top;
            for delta in 0..rows.height {
                let index = top + delta as usize;
                if index > side.last() {
                    break;
                }
                let r = row(rows, delta);
                let mut style = if side.cursor == index {
                    if active {
                        highlight
                    } else {
                        base.add_modifier(Modifier::UNDERLINED)
                    }
                } else {
                    base
                };
                if index == 0 {
                    line(
                        b,
                        r,
                        if side.pages.is_empty() {
                            " ↰  .."
                        } else {
                            " ‹  Previous page"
                        },
                        style,
                    );
                } else if let Some(entry) = listing.entries.get(index - 1) {
                    if !entry.key.file && index != side.cursor {
                        style = title;
                    }
                    let extra = if !entry.key.file {
                        "<DIR>".into()
                    } else {
                        entry
                            .stamp
                            .as_ref()
                            .map_or_else(|| "—".into(), |s| size(s.size))
                    };
                    if side.marks.contains(&index) {
                        style = marked_style(side.cursor == index && active);
                    }
                    file_line(b, r, &entry.key.name, &extra, style);
                } else {
                    line(b, r, " ›  Next page", style);
                }
            }
        }
        let text = if !status.is_empty() {
            status
        } else if f.queue_active() {
            let received = self
                .received
                .file_row(f.queue_cursor)
                .map_or("—", |row| row.3);
            format!(" Received {received}   Ins mark   F5 copy   F6 move   F8/Del forget from 📋")
        } else if !f.panels[f.active].marks.is_empty() {
            format!(
                " {} marked   Ins toggle   + all   - clear   * invert",
                f.panels[f.active].marks.len()
            )
        } else if let Ok(item) = f.panels[f.active].choose() {
            format!(
                " Ins mark   Shift+Enter → Path history   {}",
                item.selection.path
            )
        } else {
            " Tab switch panel   Enter open   Backspace up   ~ home".into()
        };
        line(b, row(screen, screen.height - 2), &text, base);
        let mut x = screen.x;
        let count = self.received.count();
        let compact = screen.width < 102;
        let small = screen.width < 60;
        let queue = f.queue_active();
        let buttons = [
            (
                KeyCode::F(2),
                if queue {
                    " F2 Folder "
                } else {
                    " F2 Clipboard "
                },
                if queue { "F2 Back" } else { "F2 Clip" },
            ),
            (
                KeyCode::F(5),
                if f.active == 0 {
                    " F5 Copy → "
                } else {
                    " F5 Copy ← "
                },
                if f.active == 0 { "F5 →" } else { "F5 ←" },
            ),
            (KeyCode::F(6), " F6 Move ", "F6 Move"),
            (KeyCode::F(7), " F7 Machine ", "F7 Host"),
            (KeyCode::F(8), " F8 Delete ", "F8 Del"),
            (KeyCode::Insert, " Ins Mark ", "Ins"),
            (KeyCode::F(4), " F4 Hidden ", "F4 Hidden"),
            (KeyCode::F(9), " F9 Reload ", "F9 Reload"),
            (KeyCode::Esc, " Esc Close ", "Esc"),
        ];
        for (key, full, short) in buttons {
            if (key == KeyCode::F(8) && !queue) || (queue && matches!(key, KeyCode::F(4 | 9))) {
                continue;
            }
            let label = if screen.width < 40 {
                short.split_once(' ').map_or(short, |(key, _)| key)
            } else if small || (queue && screen.width < 71) {
                short
            } else if compact {
                full.trim()
            } else {
                full
            };
            let w = display_width(label);
            if w > screen.right().saturating_sub(x) {
                break;
            }
            let r = Rect::new(x, screen.bottom() - 1, w, 1);
            let style = if (key == KeyCode::F(8) && count == 0)
                || (key == KeyCode::F(6) && (!queue || count == 0))
            {
                base.fg(p.overlay1)
            } else {
                highlight
            };
            line(b, r, label, style);
            hits.buttons.push((r, key));
            x = x.saturating_add(w + 1);
        }
        self.render_file_prompt(b, screen, &mut hits);
        hits
    }
}
