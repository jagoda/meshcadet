// SPDX-License-Identifier: GPL-3.0-only
//! The one-shot full-frame repaint latch used by the wake path.
//!
//! Slint's `MinimalSoftwareWindow` runs in `RepaintBufferType::ReusedBuffer`
//! mode: a plain `request_redraw()` only sets a "needs redraw" flag, and the
//! software renderer still flushes just the region its partial-render cache
//! considers dirty. That is correct for ordinary model changes, but WRONG on
//! wake from screen sleep: the Heltec's sleep sequence deliberately fills GRAM
//! with black (`SleepStep::ClearToBlack`, required so the incoming-message
//! blink pulses black), so a dirty-region-only repaint leaves most of the
//! panel black after wake — the "UI comes back partially painted" regression.
//!
//! This latch marks exactly one render as "the panel's contents cannot be
//! trusted; repaint the whole frame". The window adapter arms it on a real
//! wake of a board whose sleep sequence black-fills GRAM
//! (`firmware_core::ui::idle_tick::wake_requires_full_repaint`) and consumes
//! it inside the one `draw_if_needed` callback, before calling
//! `render_by_line`. `take()` clears the latch atomically with the read, so a
//! single armed wake can force exactly one full frame — never zero (the
//! latch is only consumed by an actual render) and never two (the next
//! render sees `false`).
//!
//! The type uses `Cell` because the adapter's render/request methods take
//! `&self` (the cooperative loop owns the runtime mutably, but the window
//! handle is shared with Slint callbacks). The firmware is single-threaded
//! (`unsafe-single-threaded`), so no atomics are needed.

use core::cell::Cell;

/// A one-shot "repaint the whole frame" flag.
#[derive(Debug, Default)]
pub struct FullRepaintLatch {
    armed: Cell<bool>,
}

impl FullRepaintLatch {
    /// Create a latch in the unarmed state.
    pub const fn new() -> Self {
        Self {
            armed: Cell::new(false),
        }
    }

    /// Arm the latch. Idempotent: arming an already-armed latch still yields
    /// exactly one full repaint, not one per call.
    pub fn arm(&self) {
        self.armed.set(true);
    }

    /// `true` while a full repaint is pending.
    pub fn is_armed(&self) -> bool {
        self.armed.get()
    }

    /// Consume the latch: returns `true` if it was armed, and leaves it
    /// cleared. This is the form the render callback uses — reading and
    /// clearing in one operation makes "exactly one render" structural
    /// rather than a pair of calls that can be reordered.
    pub fn take(&self) -> bool {
        self.armed.replace(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::idle_tick::{wake_forces_full_repaint, wake_requires_full_repaint, UiBoard};

    #[test]
    fn latch_starts_clear() {
        let latch = FullRepaintLatch::new();
        assert!(!latch.is_armed());
        assert!(!latch.take(), "an unarmed latch must not force a repaint");
    }

    #[test]
    fn arming_reports_pending_without_consuming() {
        let latch = FullRepaintLatch::new();
        latch.arm();
        assert!(latch.is_armed());
        assert!(latch.is_armed(), "is_armed must not consume the latch");
    }

    /// The wake contract end to end: `wake_screen` arms exactly on a real
    /// sleep→awake transition, and the first render consumes it once.
    #[test]
    fn wake_arms_the_latch_and_one_render_consumes_it() {
        let latch = FullRepaintLatch::new();

        // A non-wake (already awake) must not arm it.
        if wake_forces_full_repaint(false) {
            latch.arm();
        }
        assert!(!latch.take(), "no wake, no full repaint");

        // A real wake arms it — on the board whose sleep sequence black-fills
        // GRAM. `wake_forces_full_repaint` alone is true on every board; the
        // narrowed predicate is what `wake_screen` uses.
        assert!(wake_forces_full_repaint(true));
        if wake_requires_full_repaint(UiBoard::HeltecV4, true) {
            latch.arm();
        }
        assert!(latch.is_armed(), "a Heltec wake must arm the latch");

        // The render callback takes it: this render is full.
        assert!(latch.take(), "the first render after a wake must be full");
        // The next render is incremental again.
        assert!(!latch.take(), "the latch must be cleared after one render");
    }

    #[test]
    fn repeated_arming_still_yields_exactly_one_full_render() {
        let latch = FullRepaintLatch::new();
        latch.arm();
        latch.arm();
        latch.arm();
        assert!(latch.take());
        assert!(!latch.take());
    }
}
