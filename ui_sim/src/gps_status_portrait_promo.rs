// SPDX-License-Identifier: GPL-3.0-only
//! Host-native render rig for the PORTRAIT (Heltec 240x320) GPS status screen.
//!
//! The host half of the ADR-0018 D1/D2 split for `gps_status`: the firmware
//! compiles exactly one of `firmware/src/ui/screens/gps_status.rs` (T-Deck
//! landscape) and `gps_status_portrait.rs` (Heltec portrait), selected by the
//! `board-heltec-v4` feature in `screens/mod.rs`. This rig renders the
//! portrait composition at its own frame so it can be reviewed before a
//! flash, and gives `xtask verify-screen-markup-drift` something to bind
//! `gps_status_portrait.rs` to.
//!
//! It composes the same two shared components the real screen does — the
//! `StatusRow` from `firmware/src/ui/status_row.slint` (the extraction whose
//! pixel identity the `gps_status_rows` golden rig proves) and the `StatusBar`
//! from `firmware/src/ui/status_bar.slint` — so the copy differs from the
//! firmware file in only the two documented ways every portrait rig differs:
//! the relative import paths and the backdrop binding.
//!
//! There is deliberately **no portrait golden baseline** yet: ADR-0018 D8
//! schedules the per-(board, orientation) golden axis as its own change, and
//! this change must leave `ui_sim/tests/golden/framebuffers.golden` (the
//! landscape T-Deck oracle) untouched. `tests/portrait_gps_status.rs` asserts
//! the 240x320 frame and a non-collapsed composition instead.
//!
//! Slint enforces a process-wide `Platform` singleton, so this rig must run
//! in its own process (one `cargo run --bin portrait_capture gps_status`, one
//! integration-test binary).

use std::rc::Rc;
use std::time::{Duration, Instant};

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType, Rgb565Pixel};
use slint::platform::{Platform, PlatformError, WindowAdapter};
use slint::PhysicalSize;

/// Portrait GPS-status rig size — the Heltec boot frame (ADR-0018 D1).
pub const WIDTH: u32 = 240;
pub const HEIGHT: u32 = 320;

slint::slint! {
    import { Theme } from "../../firmware/src/ui/theme.slint";
    import { StatusBar } from "../../firmware/src/ui/status_bar.slint";
    import { StatusRow } from "../../firmware/src/ui/status_row.slint";
    import { SpaceBackdrop } from "../../firmware/src/ui/motifs.slint";

    // Each row is the shared `StatusRow` (`ui/status_row.slint`) — the same
    // component `gps_status.rs` composes, with the portrait frame's numbers.

    export component GpsStatusScreenUi inherits Window {
        // Root WindowItem size comes from the platform-set logical frame
        // (`MinimalSoftwareWindow::set_size`). Do not pin 240x320 here: a
        // Window root has no `parent`, and orientation changes must reflow.
        background: Theme.bg-space;

        // ── Height budget (320px tall) ──
        //   header            44
        //   Fix               60
        //   Satellites        60
        //   Coordinates       60
        //   time sync         76
        //   trailing spacer   rest
        //   ───────────────────────
        //   laid out         300 + 20 of slack

        in property <string> fix_state_text: "No signal";
        in property <string> sat_count_text: "0 satellites";
        in property <string> coords_text: "\u{2014}";
        // Row 1 of the Time-sync row: the absolute wall clock (full date+time
        // incl. year, e.g. "2026-07-15 14:32:10 UTC") or "Not synced".
        in property <string> time_sync_text: "Not synced";
        // Row 2 of the Time-sync row: the relative age ("synced 5s ago"), or
        // "" (renders no second row at all) when never synced.
        in property <string> time_sync_age_text: "";
        // Time-sync row LABEL — driven by `GpsStatusScreen::set_clock_source`
        // so the row reads "GPS time" / "GPS RTC" / "Room time" / "Time sync"
        // depending on which clock source is in effect.
        in property <string> time_sync_label_text: "Time sync";
        // Repeater signal-meter reading (ADR-0010): 0 = direct-only,
        // 1..=5 = bars.
        in property <int> signal_level: 0;
        // Coarse battery-level bucket: 0 = Unknown, 1 = Charging, 2..=4 =
        // Low/Partial/Full.
        in property <int> battery_level: 0;
        // Shared full-window starfield texture, set once by Rust right after

        callback back_pressed;

        // ── One-shot screen-entry reveal — a fresh component per navigation,
        // so `init` fires exactly once per mount; the tick-driven status
        // pushes never touch `reveal_opacity`.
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

            // ── Header bar ──────────────────────────────────────────────────
            // Shared `StatusBar` at the portrait 44px band, keeping this
            // screen's own two choices: the green 📍 split title (Slint has no
            // per-run colour, so the glyph is its own element) and the
            // meter-flush-right / battery-leading indicator order with its 3px
            // gap. The 44px slabs are the back button's whole hit target.
            StatusBar {
                bar-height: 44px;
                title: "GPS Status";
                title-icon: "📍";
                title-icon-color: Theme.ok;
                back-width: 44px;
                trailing-width: 44px;
                battery-leading: true;
                indicator-gap: 3px;
                signal-level: root.signal_level;
                battery-level: root.battery_level;
                back_pressed => { root.back_pressed(); }
            }

            // ── Status rows (read-only — no controls) ────────────────────────
            // The portrait numbers: 60px rows (76 for the three-line time-sync
            // row), 10px side insets, a 20px icon column, and `value-elide` so
            // the coordinate line truncates visibly (see this file's module
            // doc).
            StatusRow {
                label: "Fix";
                value: fix_state_text;
                // Comet = signal motif — this is the row that most directly
                // reads as GPS signal state.
                icon-kind: "comet";
                row-height: 60px;
                inset-left: 10px;
                inset-right: 10px;
                inset-top: 6px;
                inset-bottom: 6px;
                spacing: 6px;
                icon-width: 20px;
                comet-width: 20px;
                comet-height: 10px;
                value-elide: true;
            }
            StatusRow {
                label: "Satellites";
                value: sat_count_text;
                row-height: 60px;
                inset-left: 10px;
                inset-right: 10px;
                inset-top: 6px;
                inset-bottom: 6px;
                spacing: 6px;
                icon-width: 20px;
                value-elide: true;
            }
            StatusRow {
                label: "Coordinates";
                value: coords_text;
                // RingedPlanetCorner = location motif — this is the row that
                // reads as *where* the device is.
                icon-kind: "planet";
                row-height: 60px;
                inset-left: 10px;
                inset-right: 10px;
                inset-top: 6px;
                inset-bottom: 6px;
                spacing: 6px;
                icon-width: 20px;
                planet-size: 20px;
                value-elide: true;
            }
            StatusRow {
                label: time_sync_label_text;
                value: time_sync_text;
                value2: time_sync_age_text;
                // Eight extra px over its siblings: three lines (label /
                // absolute date+time / relative age) instead of two.
                row-height: 76px;
                inset-left: 10px;
                inset-right: 10px;
                inset-top: 6px;
                inset-bottom: 6px;
                spacing: 6px;
                icon-width: 20px;
                value-elide: true;
            }

            Rectangle { vertical-stretch: 1.0; }
        }
    }
}

struct GpsStatusPortraitPlatform {
    window: Rc<MinimalSoftwareWindow>,
    start: Instant,
}

impl Platform for GpsStatusPortraitPlatform {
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

/// Render rig for the portrait GPS status screen.
///
/// # Panics
/// Panics if a Slint platform is already installed in this process. Callers
/// must ensure exactly one [`GpsStatusPortraitPromoFrame::new`] runs per
/// process.
pub struct GpsStatusPortraitPromoFrame {
    window: Rc<MinimalSoftwareWindow>,
    ui: GpsStatusScreenUi,
}

impl GpsStatusPortraitPromoFrame {
    pub fn new() -> Self {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
        window.set_size(PhysicalSize::new(WIDTH, HEIGHT));
        slint::platform::set_platform(Box::new(GpsStatusPortraitPlatform {
            window: window.clone(),
            start: Instant::now(),
        }))
        .expect("Slint platform already set in this process");
        crate::register_device_font(&window);

        let ui = GpsStatusScreenUi::new().expect("GpsStatusScreenUi::new");
        ui.show().expect("GpsStatusScreenUi::show");

        GpsStatusPortraitPromoFrame { window, ui }
    }

    /// Push a GPS snapshot — the same three strings `set_status` formats.
    pub fn set_status_texts(&self, fix: &str, sats: &str, coords: &str) {
        self.ui.set_fix_state_text(fix.into());
        self.ui.set_sat_count_text(sats.into());
        self.ui.set_coords_text(coords.into());
    }

    /// Push the room-clock provenance snapshot — the same three strings
    /// `set_clock_source` formats.
    pub fn set_clock_texts(&self, label: &str, date: &str, age: &str) {
        self.ui.set_time_sync_label_text(label.into());
        self.ui.set_time_sync_text(date.into());
        self.ui.set_time_sync_age_text(age.into());
    }

    /// Set the header's repeater signal-meter reading (ADR-0010).
    pub fn set_signal_level(&self, bars: i32) {
        self.ui.set_signal_level(bars);
    }

    /// Set the header's coarse battery-level bucket.
    pub fn set_battery_level(&self, level: i32) {
        self.ui.set_battery_level(level);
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
            "portrait GPS-status frame was not dirty — nothing painted"
        );
        framebuffer
    }
}

impl Default for GpsStatusPortraitPromoFrame {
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
