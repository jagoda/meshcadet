// SPDX-License-Identifier: GPL-3.0-only
//! Host-native render rig for the PORTRAIT (Heltec 240x320) lock overlay.
//!
//! The host half of the ADR-0018 D1/D2 split for `lock`: the firmware
//! compiles exactly one of `firmware/src/ui/screens/lock.rs` (T-Deck
//! landscape) and `lock_portrait.rs` (Heltec portrait), selected by the
//! `board-heltec-v4` feature in `screens/mod.rs`. This rig renders the
//! portrait composition at its own frame so it can be reviewed before a
//! flash, and gives `xtask verify-screen-markup-drift` something to bind
//! `lock_portrait.rs` to.
//!
//! Unlike the landscape `lock_screen` rig this one keeps the screen's
//! `SpaceBackdrop` and `reveal_opacity` layers, so the copy differs from the
//! firmware file in only the two documented ways every portrait rig differs:
//! the relative import paths and the backdrop binding (the real screen takes
//! a Rust-shared `Image`; this single-consumer rig binds the same asset
//! literal). The capture settles the 200ms entry fade before rendering.
//!
//! There is deliberately **no portrait golden baseline** yet: ADR-0018 D8
//! schedules the per-(board, orientation) golden axis as its own change, and
//! this change must leave `ui_sim/tests/golden/framebuffers.golden` (the
//! landscape T-Deck oracle) untouched. `tests/portrait_lock.rs` asserts the
//! 240x320 frame and a non-collapsed composition instead.
//!
//! Slint enforces a process-wide `Platform` singleton, so this rig must run
//! in its own process (one `cargo run --bin portrait_capture lock`, one
//! integration-test binary).

use std::rc::Rc;
use std::time::{Duration, Instant};

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType, Rgb565Pixel};
use slint::platform::{Platform, PlatformError, WindowAdapter};
use slint::PhysicalSize;

/// Portrait lock-overlay rig size — the Heltec boot frame (ADR-0018 D1).
pub const WIDTH: u32 = 240;
pub const HEIGHT: u32 = 320;

slint::slint! {
    import { Theme } from "../../firmware/src/ui/theme.slint";
    import { Keypad } from "../../firmware/src/ui/keypad.slint";
    import { PinDots } from "../../firmware/src/ui/pin_dots.slint";
    import { CrescentMoon, SpaceBackdrop } from "../../firmware/src/ui/motifs.slint";

    export component LockScreenUi inherits Window {
        // Root WindowItem size comes from the platform-set logical frame
        // (`MinimalSoftwareWindow::set_size`). Do not pin 240x320 here: a
        // Window root has no `parent`, and orientation changes must reflow.
        background: Theme.bg-space;

        // ── Height budget — see this file's module doc ──
        //   title 44 + dot row 40 + numpad 206 (stretched to 236) = 320

        // Waiting-message count only (D5) — no sender, no preview. `<= 0`
        // hides the badge entirely (nothing waiting).
        in property <int>    unread_count: 0;
        // Number of digits entered so far (0-4).
        in-out property <int> digits_entered: 0;
        // Escalating-backoff state (firmware_core::ui::lock D4): while
        // `backing_off`, the numpad is replaced by `lockout_text`
        // ("Try again in Ns") entirely — no attempt can be made at all,
        // so there is nothing to disable/re-enable per-key.
        in property <bool>   backing_off: false;
        in property <string> lockout_text: "";
        // Transient wrong-PIN reject cue — setting this `true` starts the
        // pulse; the sibling Timer below resets it.
        in-out property <bool> reject_trigger: false;
        // Shared full-window starfield texture — see pin_entry's identical

        callback digit_pressed(int);   // 0-9
        callback backspace_pressed;
        callback confirm_pressed;

        // Auto-reset for reject_trigger — same trigger-property + Timer
        // idiom (and 350ms duration) the landscape composition uses.
        Timer {
            interval: 350ms;
            running: root.reject_trigger;
            triggered => { root.reject_trigger = false; }
        }

        // ── One-shot screen-entry reveal — a fresh `LockScreen` is
        // constructed each time the lock trips, so `init` fires exactly once
        // per mount.
        in-out property <float> reveal_opacity: 0;
        animate reveal_opacity { duration: 200ms; easing: ease-out; }
        init => { self.reveal_opacity = 1.0; }

        // Full-window dim starfield backdrop, sized to the portrait frame —
        // `SpaceBackdrop`'s own default is the landscape 320x240.
        SpaceBackdrop {
            source: @image-url("../../firmware/assets/space/starfield_full.png");
            width: parent.width;
            height: parent.height;
        }

        VerticalLayout {
            spacing: 0px;
            opacity: reveal_opacity;

            // ── Title ───────────────────────────────────────────────────────
            // 44px band: crescent moon + 🔒 motif, the word the user needs
            // ("Locked"), and the count-only waiting-message badge. There is
            // no cancel affordance by design (D7).
            Rectangle {
                height: 44px;
                background: Theme.surface;
                HorizontalLayout {
                    padding-left: 8px;
                    padding-right: 8px;
                    spacing: 6px;
                    alignment: center;
                    Rectangle {
                        width: 18px;
                        CrescentMoon {
                            width: 18px;
                            height: 18px;
                            y: (parent.height - self.height) / 2;
                        }
                    }
                    Text { text: "🔒"; font-size: Theme.icon-lg; color: Theme.warn; vertical-alignment: center; }
                    Text {
                        text: "Locked";
                        font-size: Theme.size-subtitle; // 15px
                        font-weight: 600;
                        color: Theme.text-primary;
                        vertical-alignment: center;
                    }
                    Rectangle { horizontal-stretch: 1.0; }
                    // ── D5: count-only waiting-message badge ──────────────────
                    // No sender, no preview — see module doc. Hidden entirely
                    // at zero rather than showing "0".
                    if unread_count > 0 : Rectangle {
                        width: 44px;
                        height: 24px;
                        border-radius: 12px;
                        background: Theme.surface-raised;
                        HorizontalLayout {
                            alignment: center;
                            spacing: 3px;
                            Text { text: "✉"; font-size: Theme.size-meta; color: Theme.text-secondary; vertical-alignment: center; }
                            Text { text: unread_count; font-size: Theme.size-meta; color: Theme.text-primary; vertical-alignment: center; }
                        }
                    }
                }
            }

            // ── Dot row ─────────────────────────────────────────────────────
            // Shared `PinDots` at portrait proportions (40px row, 22px dots,
            // 20px gap), including this screen's transient wrong-PIN
            // `reject` pulse.
            PinDots {
                count: digits_entered;
                reject: reject_trigger;
                row-height: 40px;
                dot-size: 22px;
                dot-gap: 20px;
                row-padding-top: 9px;
                mascot-size: 30px;
                mascot-inset: 6px;
            }

            // ── Numpad (hidden while backing off) ──────────────────────────
            // Shared `Keypad` — same portrait key box as `pin_entry`'s
            // composition (44px rows minimum, 6px gaps/pad, ~51px rows laid
            // out). Hiding the pad while backing off is this screen's lockout
            // state, not pad structure.
            if !backing_off : Keypad {
                confirm-enabled: digits_entered == 4;
                key-height: 44px;
                key-gap: 6px;
                pad-padding: 6px;
                key-radius: 10px;
                key-font-size: Theme.size-display;
                digit_pressed(d) => { root.digit_pressed(d); }
                backspace_pressed => { root.backspace_pressed(); }
                confirm_pressed => { root.confirm_pressed(); }
            }

            // ── Backoff countdown (replaces the numpad entirely — D4) ──────
            // Fills the same stretched allocation the pad occupies, so the
            // two states paint the same frame with nothing to touch in either
            // direction that could move the title or dot row.
            if backing_off : Rectangle {
                vertical-stretch: 1.0;
                background: Theme.bg-space;
                VerticalLayout {
                    alignment: center;
                    spacing: 8px;
                    Text {
                        text: "⏳";
                        font-size: Theme.size-hero; // 28px
                        color: Theme.warn;
                        horizontal-alignment: center;
                    }
                    Text {
                        text: lockout_text;
                        font-size: Theme.size-body-lg;
                        color: Theme.text-secondary;
                        horizontal-alignment: center;
                    }
                }
            }
        }
    }
}

struct LockPortraitPlatform {
    window: Rc<MinimalSoftwareWindow>,
    start: Instant,
}

impl Platform for LockPortraitPlatform {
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

/// Render rig for the portrait lock overlay.
///
/// # Panics
/// Panics if a Slint platform is already installed in this process. Callers
/// must ensure exactly one [`LockPortraitPromoFrame::new`] runs per process.
pub struct LockPortraitPromoFrame {
    window: Rc<MinimalSoftwareWindow>,
    ui: LockScreenUi,
}

impl LockPortraitPromoFrame {
    pub fn new() -> Self {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
        window.set_size(PhysicalSize::new(WIDTH, HEIGHT));
        slint::platform::set_platform(Box::new(LockPortraitPlatform {
            window: window.clone(),
            start: Instant::now(),
        }))
        .expect("Slint platform already set in this process");
        crate::register_device_font(&window);

        let ui = LockScreenUi::new().expect("LockScreenUi::new");
        ui.show().expect("LockScreenUi::show");

        LockPortraitPromoFrame { window, ui }
    }

    /// Set the D5 count-only waiting-message badge. `<= 0` hides it entirely.
    pub fn set_unread_count(&self, n: i32) {
        self.ui.set_unread_count(n);
    }

    /// Number of digits entered so far — drives the dot row and the confirm
    /// key's `digits_entered == 4` gate.
    pub fn set_digits_entered(&self, n: i32) {
        self.ui.set_digits_entered(n);
    }

    /// Enter the backoff-countdown state, replacing the numpad with
    /// `lockout_text` — the same shape `LockScreen::set_backing_off` has.
    pub fn set_backing_off(&self, lockout_text: &str) {
        self.ui.set_backing_off(true);
        self.ui.set_lockout_text(lockout_text.into());
    }

    /// Fire the transient wrong-PIN reject cue (`LockScreen::trigger_reject`).
    pub fn trigger_reject(&self) {
        self.ui.set_reject_trigger(true);
    }

    /// Advance Slint's animation clock and render one frame at 240x320.
    pub fn render(&self) -> Vec<Rgb565Pixel> {
        slint::platform::update_timers_and_animations();
        self.window.request_redraw();

        let mut framebuffer = vec![Rgb565Pixel(0); (WIDTH * HEIGHT) as usize];
        let rendered = self.window.draw_if_needed(|renderer| {
            renderer.render(&mut framebuffer, WIDTH as usize);
        });
        assert!(
            rendered,
            "portrait lock frame was not dirty — nothing painted"
        );
        framebuffer
    }
}

impl Default for LockPortraitPromoFrame {
    fn default() -> Self {
        Self::new()
    }
}

/// Convert a rendered RGB565 framebuffer to an `image::RgbImage` (RGB8) for
/// PNG export — same conversion every other `ui_sim` render module
/// duplicates locally.
pub fn framebuffer_to_rgb_image(
    framebuffer: &[Rgb565Pixel],
    width: u32,
    height: u32,
) -> image::RgbImage {
    let mut img = image::RgbImage::new(width, height);
    for (i, px) in framebuffer.iter().enumerate() {
        let r5 = (px.0 >> 11) & 0x1F;
        let g6 = (px.0 >> 5) & 0x3F;
        let b5 = px.0 & 0x1F;
        let r8 = ((r5 << 3) | (r5 >> 2)) as u8;
        let g8 = ((g6 << 2) | (g6 >> 4)) as u8;
        let b8 = ((b5 << 3) | (b5 >> 2)) as u8;
        let x = (i as u32) % width;
        let y = (i as u32) / width;
        img.put_pixel(x, y, image::Rgb([r8, g8, b8]));
    }
    img
}
