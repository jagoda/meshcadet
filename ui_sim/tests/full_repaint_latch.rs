// SPDX-License-Identifier: GPL-3.0-only
//! Host proof for the wake full-repaint latch
//! (`firmware_core::ui::repaint::FullRepaintLatch` + the `TDeckWindowAdapter`
//! render sequence it drives).
//!
//! The firmware can't execute on the host (it is a detached, esp-toolchain
//! workspace), so this rig exercises the exact sequence the adapter uses on
//! a real `MinimalSoftwareWindow`: arm the latch on a wake, then inside the
//! `draw_if_needed` callback clear Slint's partial-render cache by toggling
//! `RepaintBufferType` through `NewBuffer` and back to `ReusedBuffer` before
//! `render_by_line`.
//!
//! Two properties this pins:
//! 1. The armed frame flushes EVERY scanline (240 on the T-Deck frame),
//!    unlike an unchanged `request_redraw()` frame, which flushes none.
//! 2. The latch is consumed by that one render: an unchanged follow-up
//!    frame is incremental again (0 lines), so the bypass really is
//!    one-shot rather than permanently disabling dirty-region optimisation.
//!
//! Own process: Slint enforces one `Platform` per process, same isolation
//! technique every `ui_sim` integration test uses.

use std::rc::Rc;
use std::time::{Duration, Instant};

use firmware_core::ui::idle_tick::{wake_forces_full_repaint, wake_requires_full_repaint, UiBoard};
use firmware_core::ui::repaint::FullRepaintLatch;
use slint::platform::software_renderer::{
    LineBufferProvider, MinimalSoftwareWindow, RepaintBufferType, Rgb565Pixel,
};
use slint::platform::{Platform, PlatformError, WindowAdapter};
use slint::PhysicalSize;

const WIDTH: u32 = 320;
const HEIGHT: u32 = 240;

slint::slint! {
    export component LatchProbeUi inherits Window {
        in-out property <int> value: 0;
        background: #102030;
        Text { text: root.value; color: white; font-size: 20px; }
    }
}

struct ProbePlatform {
    window: Rc<MinimalSoftwareWindow>,
    start: Instant,
}

impl Platform for ProbePlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.window.clone())
    }

    fn duration_since_start(&self) -> Duration {
        self.start.elapsed()
    }

    fn cursor_flash_cycle(&self) -> Duration {
        Duration::ZERO
    }
}

/// Counts the scanlines Slint actually asked to flush.
struct LineCounter {
    lines: Rc<std::cell::Cell<u32>>,
}

impl LineBufferProvider for LineCounter {
    type TargetPixel = Rgb565Pixel;

    fn process_line(
        &mut self,
        _line: usize,
        range: std::ops::Range<usize>,
        render_fn: impl FnOnce(&mut [Rgb565Pixel]),
    ) {
        let mut buf = [Rgb565Pixel(0); WIDTH as usize];
        render_fn(&mut buf[range]);
        self.lines.set(self.lines.get() + 1);
    }
}

#[test]
fn wake_latch_forces_exactly_one_full_frame() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
    window.set_size(PhysicalSize::new(WIDTH, HEIGHT));
    slint::platform::set_platform(Box::new(ProbePlatform {
        window: window.clone(),
        start: Instant::now(),
    }))
    .expect("Slint platform already set in this process");

    let ui = LatchProbeUi::new().expect("LatchProbeUi::new");
    ui.show().expect("LatchProbeUi::show");

    let lines = Rc::new(std::cell::Cell::new(0u32));
    let render = |window: &MinimalSoftwareWindow, latch: &FullRepaintLatch| {
        lines.set(0);
        window.draw_if_needed(|renderer| {
            if latch.take() {
                renderer.set_repaint_buffer_type(RepaintBufferType::NewBuffer);
                renderer.set_repaint_buffer_type(RepaintBufferType::ReusedBuffer);
            }
            renderer.render_by_line(LineCounter {
                lines: lines.clone(),
            });
        });
        lines.get()
    };

    // Cold frame: everything paints.
    window.request_redraw();
    assert_eq!(render(&window, &FullRepaintLatch::new()), HEIGHT);

    // Baseline for the bug: a plain request_redraw() on an unchanged scene
    // flushes NOTHING, so a black-filled GRAM would survive wake.
    window.request_redraw();
    assert_eq!(
        render(&window, &FullRepaintLatch::new()),
        0,
        "request_redraw alone must not be mistaken for a full repaint"
    );

    // Wake: arm through the same predicate `wake_screen` uses, then render.
    let latch = FullRepaintLatch::new();
    assert!(wake_forces_full_repaint(true));
    assert!(wake_requires_full_repaint(UiBoard::HeltecV4, true));
    latch.arm();
    window.request_redraw();
    assert_eq!(
        render(&window, &latch),
        HEIGHT,
        "the armed wake frame must flush every scanline"
    );
    assert!(!latch.is_armed(), "the render must consume the latch");

    // One-shot: the very next unchanged frame is incremental again.
    window.request_redraw();
    assert_eq!(
        render(&window, &latch),
        0,
        "the full-repaint bypass must be cleared after exactly one render"
    );

    // And ordinary property updates still repaint their dirty region.
    ui.set_value(7);
    let dirty = render(&window, &latch);
    assert!(
        dirty > 0 && dirty < HEIGHT,
        "a normal model update must stay a partial (dirty-region) render, got {dirty} lines"
    );
}
