//! cargo test --release --locked --bin herdr client_surface_profile -- --ignored --nocapture --test-threads=1

use super::*;
use crate::protocol::surface_scroll::{self, ScrollPatch, SurfaceScroll};
use crate::protocol::{PaneSurfacePatch, PaneSurfacePatchRow};
use std::hint::black_box;
use std::time::Instant;

const WARMUP: usize = 5;
const SAMPLES: usize = 40;

fn populated_client(width: u16, height: u16, across: u16, down: u16) -> ClientShellState {
    let mut snapshot = snapshot();
    let mut surface = surface();
    let shell_pane = snapshot.panes.pop().unwrap();
    let pane = surface.panes.pop().unwrap();
    let (w, h) = (width / across, height / down);
    for i in 0..across * down {
        let rect = SurfaceRect::from(Rect::new(i % across * w, i / across * h, w, h));
        let pane_id = format!("pane_{}", i + 1);
        snapshot.panes.push(ClientShellPane {
            pane_id: pane_id.clone(),
            focused: i == 0,
            ..shell_pane.clone()
        });
        surface.panes.push(PaneSurfacePane {
            pane_id,
            rect,
            inner_rect: rect,
            focused: i == 0,
            ..pane.clone()
        });
    }
    let lines = (0..height).map(|y| {
        char::from(b'A' + (y % 26) as u8)
            .to_string()
            .repeat(width.into())
    });
    surface.frame = FrameData::from_ratatui_buffer(&Buffer::with_lines(lines), None);
    let mut client = ClientShellState::new(ClientShellConfig::from_config(&Config::default()));
    client.set_snapshot(Box::new(snapshot));
    client.set_pane_surface(surface);
    client
}

// Each pane scrolls up one row. Build the decoded input outside the timed section.
fn next_scroll(surface: &PaneSurfaceFrame) -> ScrollPatch {
    let mut panes = surface.panes.clone();
    let mut scrolls = Vec::new();
    let mut rows = Vec::new();
    let mut cell = surface.frame.cells[0].clone();
    cell.symbol = char::from(b'a' + (surface.surface_revision % 26) as u8).to_string();
    for pane in &mut panes {
        pane.content_revision += 1;
        let rect = pane.inner_rect;
        scrolls.push(SurfaceScroll { rect, shift: 1 });
        rows.push(PaneSurfacePatchRow {
            x: rect.x,
            y: rect.y + rect.height - 1,
            cells: vec![cell.clone(); usize::from(rect.width)],
        });
    }
    ScrollPatch {
        scrolls,
        patch: PaneSurfacePatch {
            boot_id: surface.boot_id.clone(),
            projection_revision: surface.projection_revision,
            base_surface_revision: surface.surface_revision,
            surface_revision: surface.surface_revision + 1,
            panes,
            rows,
            cursor: None,
        },
    }
}

#[test]
#[ignore = "manual client surface scaling profile"]
fn client_surface_profile() {
    println!("surface  panes  stage          median_us  p95_us");
    for (width, height) in [(120, 40), (240, 70)] {
        for (across, down) in [(1, 1), (3, 5)] {
            let mut client = populated_client(width, height, across, down);
            // Add room for chrome so the same number of terminal cells is always measured.
            let layout = client.layout(width, height);
            let (cols, rows) = (width + layout.sidebar.width, height + layout.tab_bar.height);
            let area = client.layout(cols, rows).pane_surface;
            assert_eq!((area.width, area.height), (width, height));
            let mut target = client.compose(cols, rows).unwrap().frame;
            let mut grid = client.pane_surface.as_ref().unwrap().frame.cells.clone();
            let mut samples = Vec::with_capacity(SAMPLES);
            for i in 0..WARMUP + SAMPLES {
                let scroll = next_scroll(client.pane_surface.as_ref().unwrap());
                let start = Instant::now();
                let patch = surface_scroll::apply(&mut grid, width, height, scroll).unwrap();
                let expanded = Instant::now();
                let ClientPaneSurfacePatchOutcome::Applied(Some(composed)) =
                    client.apply_pane_surface_patch(patch)
                else {
                    panic!("expected retained patch fast path");
                };
                black_box(composed);
                let applied = Instant::now();

                // Standalone blit into a populated target and full composition are separate trials.
                let source = &client.pane_surface.as_ref().unwrap().frame;
                let blit_start = Instant::now();
                blit_pane_surface(&mut target, source, area);
                black_box(&target);
                let blit = blit_start.elapsed();
                let compose_start = Instant::now();
                black_box(client.compose(cols, rows).unwrap());
                let compose = compose_start.elapsed();
                if i >= WARMUP {
                    samples.push([
                        expanded - start,
                        applied - expanded,
                        applied - start,
                        blit,
                        compose,
                    ]);
                }
            }
            assert_eq!(grid, client.pane_surface.as_ref().unwrap().frame.cells);
            for (index, stage) in ["expand", "apply", "expand+apply", "blit", "compose"]
                .into_iter()
                .enumerate()
            {
                let mut times: Vec<_> = samples.iter().map(|sample| sample[index]).collect();
                times.sort_unstable();
                println!(
                    "{width}x{height}  {:>5}  {stage:<12}  {:>9.2}  {:>6.2}",
                    across * down,
                    times[SAMPLES / 2].as_secs_f64() * 1e6,
                    times[(SAMPLES - 1) * 95 / 100].as_secs_f64() * 1e6,
                );
            }
        }
    }
}
