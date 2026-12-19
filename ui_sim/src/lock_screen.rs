// SPDX-License-Identifier: GPL-3.0-only
//! Host-native render rig for the screen-lock overlay
//! (`firmware/src/ui/screens/lock.rs`, `meshcadet-lock-firmware-ui`).
//!
//! # Why this is a separate, narrower render path from `HostSimUi` /
//! `motif_library` / `compose_send` / `gps_status_rows`
//!
//! `firmware/src/ui/screens/lock.rs` cannot itself be compiled on the host
//! — the `firmware` crate cross-compiles for `xtensa-esp32s3-espidf` only
//! (see `lib.rs`'s module doc). This rig copies `LockScreenUi`'s real
//! `PinDot`/`NumPadButton`/`LockScreenUi` markup verbatim (importing the
//! REAL `theme.slint`/`motifs.slint` by relative path — single source of
//! truth, same technique every other `ui_sim` module uses), with one
//! deliberate omission: `backdrop_image`/`SpaceBackdrop` and the
//! `reveal_opacity` one-shot fade are dropped. Both are ALREADY proven
//! elsewhere (`list_pane_backdrop.rs`/`splash_lineart.rs` for the backdrop
//! compositing; every other themed screen's identical `init =>` pattern for
//! the fade) and are irrelevant to the four states this rig exists to
//! verify — see `compose_send.rs`'s module doc for the identical
//! "deliberately not a pixel-for-pixel mirror, isolate what's actually
//! unproven" scoping rule this follows. Dropping the fade also means every
//! render below is deterministic at `opacity: 1.0` with no animation
//! settling window to wait out.
//!
//! Renders the four states this mission's acceptance criteria name:
//! **locked** (empty digit buffer, numpad visible, no badge), **wrong-PIN**
//! (`reject_trigger` — the transient dot-row recolor that replaced the
//! removed border flash, see `lock.rs`'s module doc for that hard
//! constraint), **backing-off** (D4's escalating-lockout countdown, which
//! REPLACES the numpad entirely), and **unread-badge** (D5's count-only
//! waiting-message indicator).
//!
//! Slint enforces a process-wide `Platform` singleton, so this module's
//! render entry point must never run in the same process as `lib.rs`'s,
//! `motif_library`'s, `compose_send`'s, `gps_status_rows`'s, etc. —
//! `ui_sim/tests/lock_screen.rs` is its own Cargo integration-test binary
//! (own process), same isolation technique those modules' own docs explain.
//! Unlike those single-static-frame rigs, this one renders MULTIPLE frames
//! from the SAME constructed component (setting properties between calls)
//! — the four states are mutually exclusive settings of one screen, not
//! four independent components, so this is truer to how `UiRuntime`
//! actually drives the real `LockScreen` wrapper (`set_backing_off`/
//! `trigger_reject`/`set_unread_count` mutating one live component).

use std::rc::Rc;
use std::time::{Duration, Instant};

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType, Rgb565Pixel};
use slint::platform::{Platform, PlatformError, WindowAdapter};
use slint::PhysicalSize;

pub const WIDTH: u32 = 320;
pub const HEIGHT: u32 = 240;

/// Title bar height — `y` in `[0, TITLE_HEIGHT)` is where the D5 unread
/// badge paints (or doesn't).
pub const TITLE_HEIGHT: u32 = 36;
/// Dot-row height, right below the title bar — where the wrong-PIN reject
/// cue paints (or doesn't).
pub const DOT_ROW_HEIGHT: u32 = 28;
/// Numpad-or-backoff-panel height, right below the dot row — where the
/// backing-off countdown's `Theme.warn`-colored "⏳" paints (or doesn't;
/// the ordinary numpad state never uses `Theme.warn` at all).
pub const LOWER_PANEL_HEIGHT: u32 = 166;

slint::slint! {
    import { Theme } from "../../firmware/src/ui/theme.slint";
    import { Keypad } from "../../firmware/src/ui/keypad.slint";
    import { PinDots } from "../../firmware/src/ui/pin_dots.slint";
    import { CrescentMoon } from "../../firmware/src/ui/motifs.slint";

    export component LockScreenUi inherits Window {
        // Root WindowItem size comes from the platform-set logical frame
        // (`MinimalSoftwareWindow::set_size`). Do not pin 320x240 here: a
        // Window root has no `parent`, and orientation changes must reflow.
        background: Theme.bg-space;

        // ── Height budget (mirrors pin_entry.rs's own — see that file) ──
        //   title       36
        //   dot row     28
        //   numpad OR backing-off panel   166
        //   ─────────────────────────────────────────
        //   total      230  ≤ 240  (10px headroom)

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
        // Transient wrong-PIN reject cue — see PinDot's own doc. Setting
        // this `true` starts the pulse; the sibling Timer below resets it.
        in-out property <bool> reject_trigger: false;
        // Shared full-window starfield texture — see pin_entry.rs's
        // identical property for why this isn't a SpaceBackdrop default.

        callback digit_pressed(int);   // 0-9
        callback backspace_pressed;
        callback confirm_pressed;

        // Auto-reset for reject_trigger — same trigger-property + Timer
        // idiom compose.rs's rocket_trigger uses (see that file's module
        // doc). 350ms: long enough to read as a deliberate pulse, short
        // enough that a fast re-attempt right after a wrong PIN never
        // stacks a second pulse mid-animation (the dot-fill state itself,
        // driven by digits_entered, is independent and unaffected).
        Timer {
            interval: 350ms;
            running: root.reject_trigger;
            triggered => { root.reject_trigger = false; }
        }

        // ── One-shot screen-entry reveal — see pin_entry.rs's identical block ──


        VerticalLayout {
            spacing: 0px;

            // ── Title ───────────────────────────────────────────────────────
            Rectangle {
                height: 36px;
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
                        width: 40px;
                        height: 22px;
                        border-radius: 11px;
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
            // Shared `PinDots` (`ui/pin_dots.slint`) — the same four-dot
            // progress row `pin_entry.rs` renders, plus this screen's
            // transient wrong-PIN `reject` pulse (see that component's own
            // doc for why the cue recolors all four dots together).
            PinDots {
                count: digits_entered;
                reject: reject_trigger;
            }

            // ── Numpad (hidden while backing off) ──────────────────────────
            // Shared `Keypad` (`ui/keypad.slint`) — the SAME 3x4 numeric pad
            // `pin_entry.rs` renders, extracted so a portrait frame can
            // compose it with different key geometry instead of forking this
            // markup. Every value it needs defaults to what was hard-coded
            // here, so this screen renders byte-identically; the height-budget
            // rationale that used to live on the `NumPadButton` component
            // above now lives in that file's module doc. The D4 backoff
            // REPLACEMENT below stays here: hiding the pad is this screen's
            // lockout state, not pad structure.
            if !backing_off : Keypad {
                confirm-enabled: digits_entered == 4;
                digit_pressed(d) => { root.digit_pressed(d); }
                backspace_pressed => { root.backspace_pressed(); }
                confirm_pressed => { root.confirm_pressed(); }
            }

            // ── Backoff countdown (replaces the numpad entirely — D4) ──────
            // Same 166px allocation the numpad above occupies, so the total
            // screen height budget is identical in both states.
            if backing_off : Rectangle {
                height: 166px;
                VerticalLayout {
                    alignment: center;
                    spacing: 6px;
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

struct LockScreenPlatform {
    window: Rc<MinimalSoftwareWindow>,
    start: Instant,
}

impl Platform for LockScreenPlatform {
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

/// Render harness driving ONE live `LockScreenUi` instance through
/// multiple states — see this file's module doc for why that's truer to
/// the real `LockScreen` wrapper than four independent components.
///
/// # Panics
/// Panics if a Slint platform is already installed in this process — see
/// `gps_status_rows.rs::GpsStatusRowsFrame::new`'s identical note. Callers
/// must ensure exactly one [`LockScreenFrame::new`] runs per process.
pub struct LockScreenFrame {
    window: Rc<MinimalSoftwareWindow>,
    ui: LockScreenUi,
}

impl LockScreenFrame {
    pub fn new() -> Self {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
        window.set_size(PhysicalSize::new(WIDTH, HEIGHT));
        slint::platform::set_platform(Box::new(LockScreenPlatform {
            window: window.clone(),
            start: Instant::now(),
        }))
        .expect("Slint platform already set in this process");
        crate::register_device_font(&window);

        let ui = LockScreenUi::new().expect("LockScreenUi::new");
        ui.show().expect("LockScreenUi::show");

        LockScreenFrame { window, ui }
    }

    /// **Locked** state: empty digit buffer, numpad visible, no reject cue,
    /// no waiting-message badge — the screen's resting state right after a
    /// lock trip.
    pub fn set_state_locked(&self) {
        self.ui.set_digits_entered(0);
        self.ui.set_backing_off(false);
        self.ui.set_reject_trigger(false);
        self.ui.set_unread_count(0);
        self.ui.set_lockout_text("".into());
    }

    /// **Wrong-PIN** state: the transient dot-row reject cue is active
    /// (`reject_trigger`) — NOT the removed border flash (this mission's
    /// hard constraint).
    pub fn set_state_wrong_pin(&self) {
        self.set_state_locked();
        self.ui.set_reject_trigger(true);
    }

    /// **Backing-off** state (D4): the numpad is replaced entirely by the
    /// countdown panel.
    pub fn set_state_backing_off(&self, lockout_text: &str) {
        self.set_state_locked();
        self.ui.set_backing_off(true);
        self.ui.set_lockout_text(lockout_text.into());
    }

    /// **Unread-badge** state (D5): count-only waiting-message indicator.
    pub fn set_state_unread_badge(&self, count: i32) {
        self.set_state_locked();
        self.ui.set_unread_count(count);
    }

    /// Render whatever state was last set via the `set_state_*` methods
    /// above.
    pub fn render(&self) -> Vec<Rgb565Pixel> {
        slint::platform::update_timers_and_animations();
        self.window.request_redraw();

        let mut framebuffer = vec![Rgb565Pixel(0); (WIDTH * HEIGHT) as usize];
        let rendered = self.window.draw_if_needed(|renderer| {
            renderer.render(&mut framebuffer, WIDTH as usize);
        });
        assert!(
            rendered,
            "lock-screen frame was not dirty — nothing painted"
        );
        framebuffer
    }
}

impl Default for LockScreenFrame {
    fn default() -> Self {
        Self::new()
    }
}

/// Expand a rendered RGB565 pixel back to 8-bit-per-channel for assertions
/// — same conversion every other `ui_sim` render module duplicates locally
/// (see `gps_status_rows.rs`'s identical function doc for why).
pub fn rgb8(px: Rgb565Pixel) -> (u8, u8, u8) {
    let r5 = (px.0 >> 11) & 0x1F;
    let g6 = (px.0 >> 5) & 0x3F;
    let b5 = px.0 & 0x1F;
    (
        ((r5 << 3) | (r5 >> 2)) as u8,
        ((g6 << 2) | (g6 >> 4)) as u8,
        ((b5 << 3) | (b5 >> 2)) as u8,
    )
}
