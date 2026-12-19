// SPDX-License-Identifier: GPL-3.0-only
//! Host-native render rig for the PORTRAIT (Heltec 240x320) PIN entry pad.
//!
//! The host half of the ADR-0018 D1/D2 split for `pin_entry`: the firmware
//! compiles exactly one of `firmware/src/ui/screens/pin_entry.rs` (T-Deck
//! landscape) and `pin_entry_portrait.rs` (Heltec portrait), selected by the
//! `board-heltec-v4` feature in `screens/mod.rs`. This rig renders the
//! portrait composition at its own frame so it can be reviewed before a
//! flash, and gives `xtask verify-screen-markup-drift` something to bind
//! `pin_entry_portrait.rs` to.
//!
//! The `slint!{}` block below is the firmware file's block with exactly two
//! documented differences — the relative import paths (`ui_sim/src` is one
//! directory deeper than `firmware/src/ui/screens`) and the backdrop binding
//! (the real screen takes a Rust-shared `Image`; this single-consumer rig
//! binds the same `starfield_full.png` asset literal).
//!
//! There is deliberately **no portrait golden baseline** yet: ADR-0018 D8
//! schedules the per-(board, orientation) golden axis as its own change, and
//! this change must leave `ui_sim/tests/golden/framebuffers.golden` (the
//! landscape T-Deck oracle) untouched. `tests/portrait_pin_entry.rs` asserts
//! the 240x320 frame and a non-collapsed composition instead.
//!
//! Slint enforces a process-wide `Platform` singleton, so this rig must run
//! in its own process (one `cargo run --bin portrait_capture pin_entry`, one
//! integration-test binary).

use std::rc::Rc;
use std::time::{Duration, Instant};

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType, Rgb565Pixel};
use slint::platform::{Platform, PlatformError, WindowAdapter};
use slint::PhysicalSize;

/// Portrait PIN-entry rig size — the Heltec boot frame (ADR-0018 D1).
pub const WIDTH: u32 = 240;
pub const HEIGHT: u32 = 320;

slint::slint! {
    import { Theme } from "../../firmware/src/ui/theme.slint";
    import { Keypad } from "../../firmware/src/ui/keypad.slint";
    import { PinDots } from "../../firmware/src/ui/pin_dots.slint";
    import { CrescentMoon, SpaceBackdrop } from "../../firmware/src/ui/motifs.slint";

    export component PinEntryScreenUi inherits Window {
        // Root WindowItem size comes from the platform-set logical frame
        // (`MinimalSoftwareWindow::set_size`). Do not pin 240x320 here: a
        // Window root has no `parent`, and orientation changes must reflow.
        background: Theme.bg-space;

        // ── Height budget — see this file's module doc ──
        //   title 44 + dot row 40 + numpad 206 (stretched to 236) = 320

        in property <string>  menu_title: "Admin Menu";
        in property <string>  subtitle: "Enter your PIN";
        // Number of digits entered so far (0–4).
        in-out property <int> digits_entered: 0;
        // Shared full-window starfield texture, set once by Rust right after

        // Callbacks
        callback digit_pressed(int);   // 0–9
        callback backspace_pressed;
        callback confirm_pressed;
        callback cancel_pressed;

        // ── One-shot screen-entry reveal — every PIN prompt constructs a
        // fresh component, so `init` fires exactly once per mount.
        in-out property <float> reveal_opacity: 0;
        animate reveal_opacity { duration: 200ms; easing: ease-out; }
        init => { self.reveal_opacity = 1.0; }

        // Full-window dim starfield backdrop, declared first so it paints
        // behind every other node. Sized to the portrait frame —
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
            // 44px band: crescent moon + 🔐 motif, the reason-dependent
            // title, and a 44x44 cancel target (the landscape 32x30 ✕ is
            // below the touch floor).
            Rectangle {
                height: 44px;
                background: Theme.surface;
                HorizontalLayout {
                    padding-left: 8px;
                    padding-right: 4px;
                    spacing: 6px;
                    alignment: center;
                    // Crescent moon + lock motif — same icon-column idiom as
                    // the landscape composition, inside the taller band.
                    Rectangle {
                        width: 18px;
                        CrescentMoon {
                            width: 18px;
                            height: 18px;
                            y: (parent.height - self.height) / 2;
                        }
                    }
                    // Amber — this screen's "security / needs-attention"
                    // semantic (`Theme.warn`).
                    Text { text: "🔐"; font-size: Theme.icon-lg; color: Theme.warn; vertical-alignment: center; }
                    Text {
                        text: menu_title;
                        font-size: Theme.size-subtitle; // 15px
                        font-weight: 600;
                        color: Theme.text-primary;
                        vertical-alignment: center;
                    }
                    Rectangle { horizontal-stretch: 1.0; }
                    // Cancel (X) — 44x44, the touch floor.
                    Rectangle {
                        width: 44px; height: 44px;
                        Text { text: "✕"; font-size: Theme.size-title; color: Theme.text-secondary;
                               horizontal-alignment: center; vertical-alignment: center; }
                        TouchArea { clicked => { root.cancel_pressed(); } }
                    }
                }
            }

            // ── Dot row ─────────────────────────────────────────────────────
            // Shared `PinDots` at portrait proportions: a 40px row with
            // 22px dots and a 20px gap (the landscape row is 28px / 18px /
            // 16px). The row is not interactive; the dots are progress
            // feedback, so they are free to grow with the frame. This screen
            // has no lockout, so `reject` is never set.
            PinDots {
                count: digits_entered;
                row-height: 40px;
                dot-size: 22px;
                dot-gap: 20px;
                row-padding-top: 9px;
                mascot-size: 30px;
                mascot-inset: 6px;
            }

            // ── Numpad ──────────────────────────────────────────────────────
            // Shared `Keypad`. 44px keys are the touch floor AND the row
            // minimum; with 240px of width the pad's three columns are
            // 72px wide each (6px pad + 6px gaps), and the leftover height
            // is divided evenly between the four rows. The confirm key's
            // "all four digits entered" gating stays here — it is this
            // screen's PIN state, not pad structure.
            Keypad {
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
        }
    }
}

struct PinEntryPortraitPlatform {
    window: Rc<MinimalSoftwareWindow>,
    start: Instant,
}

impl Platform for PinEntryPortraitPlatform {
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

/// Render rig for the portrait PIN-entry pad.
///
/// # Panics
/// Panics if a Slint platform is already installed in this process. Callers
/// must ensure exactly one [`PinEntryPortraitPromoFrame::new`] runs per
/// process.
pub struct PinEntryPortraitPromoFrame {
    window: Rc<MinimalSoftwareWindow>,
    ui: PinEntryScreenUi,
}

impl PinEntryPortraitPromoFrame {
    pub fn new() -> Self {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
        window.set_size(PhysicalSize::new(WIDTH, HEIGHT));
        slint::platform::set_platform(Box::new(PinEntryPortraitPlatform {
            window: window.clone(),
            start: Instant::now(),
        }))
        .expect("Slint platform already set in this process");
        crate::register_device_font(&window);

        let ui = PinEntryScreenUi::new().expect("PinEntryScreenUi::new");
        ui.show().expect("PinEntryScreenUi::show");

        PinEntryPortraitPromoFrame { window, ui }
    }

    /// Set the reason-dependent title (`PinEntryScreen::new` does the same
    /// from Rust).
    pub fn set_menu_title(&self, title: &str) {
        self.ui.set_menu_title(title.into());
    }

    /// Number of digits entered so far — drives the dot row and the confirm
    /// key's `digits_entered == 4` gate.
    pub fn set_digits_entered(&self, n: i32) {
        self.ui.set_digits_entered(n);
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
            "portrait PIN-entry frame was not dirty — nothing painted"
        );
        framebuffer
    }
}

impl Default for PinEntryPortraitPromoFrame {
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
