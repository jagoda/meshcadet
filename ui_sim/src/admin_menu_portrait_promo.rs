// SPDX-License-Identifier: GPL-3.0-only
//! Host-native render rig for the PORTRAIT (Heltec 240x320) admin menu.
//!
//! The host half of the ADR-0018 D1/D2/D7 split for `admin_menu`: the
//! firmware compiles exactly one of `firmware/src/ui/screens/admin_menu.rs`
//! (T-Deck landscape) and `admin_menu_portrait.rs` (Heltec portrait, stacked
//! rows), selected by the `board-heltec-v4` feature in `screens/mod.rs`. This
//! rig renders the portrait composition at its own frame so the D7 trade —
//! fewer rows visible, 44px steppers — can be reviewed before a flash, and so
//! `xtask verify-screen-markup-drift` has something to bind
//! `admin_menu_portrait.rs` to.
//!
//! The rows are the shared `SettingsRow` from
//! `firmware/src/ui/settings_row.slint` with `stacked: true`; the header band
//! is the shared `StatusBar`. The copy therefore differs from the firmware
//! file in only the two documented ways every portrait rig differs: the
//! relative import paths and the backdrop binding.
//!
//! There is deliberately **no portrait golden baseline** yet: ADR-0018 D8
//! schedules the per-(board, orientation) golden axis as its own change, and
//! this change must leave `ui_sim/tests/golden/framebuffers.golden` (the
//! landscape T-Deck oracle) untouched. `tests/portrait_admin_menu.rs` asserts
//! the 240x320 frame, a non-collapsed composition, and that the D7 row
//! arithmetic still holds at this height.
//!
//! Slint enforces a process-wide `Platform` singleton, so this rig must run
//! in its own process (one `cargo run --bin portrait_capture admin_menu`, one
//! integration-test binary).

use std::rc::Rc;
use std::time::{Duration, Instant};

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType, Rgb565Pixel};
use slint::platform::{Platform, PlatformError, WindowAdapter};
use slint::PhysicalSize;

/// Portrait admin-menu rig size — the Heltec boot frame (ADR-0018 D1).
pub const WIDTH: u32 = 240;
pub const HEIGHT: u32 = 320;

/// The composition's uniform stacked-row height (`AdminMenuScreenUi.row_height`)
/// — 4px padding + a ~17px label line + 2px gap + the 44px control row + 4px
/// padding.
pub const ROW_HEIGHT: u32 = 72;

/// Header band height (`StatusBar.bar-height` on this frame).
pub const HEADER_HEIGHT: u32 = 44;

slint::slint! {
    import { Theme } from "../../firmware/src/ui/theme.slint";
    import { StatusBar } from "../../firmware/src/ui/status_bar.slint";
    import { SettingsRow } from "../../firmware/src/ui/settings_row.slint";
    import { SpaceBackdrop } from "../../firmware/src/ui/motifs.slint";

    export component AdminMenuScreenUi inherits Window {
        // Root WindowItem size comes from the platform-set logical frame
        // (`MinimalSoftwareWindow::set_size`). Do not pin 240x320 here: a
        // Window root has no `parent`, and orientation changes must reflow.
        background: Theme.bg-space;

        in property <bool>   notif_visual: true;
        in property <bool>   notif_audible: true;
        in property <int>    screen_sleep_timeout_s: 30;
        in property <string> screen_sleep_display: "30s";
        // Precomputed Rust-side — see `firmware_core::ui::admin_menu::
        // format_battery_display`'s doc.
        in property <string> battery_display: "—";
        // Screen-lock enable toggle + idle-timeout stepper (screen-lock
        // plan D1/D6).
        in property <bool>   lock_enabled: false;
        // Lockout fix: `false` = no screen-lock PIN configured → the row is
        // labelled "set PIN" and refuses to enable the lock (mirrors
        // `firmware/src/ui/screens/admin_menu_portrait.rs`).
        in property <bool>   lock_pin_set: true;
        in property <int>    lock_timeout_s: 300;
        in property <string> lock_timeout_display: "300s";
        // Backlight-brightness stepper (meshcadet-power-optimization Phase 4).
        in property <int>    backlight_brightness: 100;
        in property <string> backlight_brightness_display: "100%";
        // Trackball-driven row highlight: 0=visual toggle, 1=audible toggle,
        // 2=screen-sleep stepper, 3=lock-enable toggle, 4=lock-timeout
        // stepper, 5=backlight-brightness stepper, 6=GPS status row. `-1` =
        // no highlight yet (touch taps a row directly and never sets this).
        in property <int>    selected_index: -1;
        // Shared full-window starfield texture, set once by Rust right after

        // This frame's uniform stacked-row height. Every row binds
        // `row-height` from it, and `scroll_selected_into_view` uses the same
        // value as its stride — one number, so the highlight and the scroll
        // cannot disagree (the landscape arrangement hard-codes 40px in both
        // places instead, which is safe only while the row height is fixed).
        in property <length> row_height: 72px;

        callback back_pressed;
        callback toggle_notif_visual;
        callback toggle_notif_audible;
        callback decrement_screen_sleep_timeout;
        callback increment_screen_sleep_timeout;
        callback toggle_lock_enabled;
        callback decrement_lock_timeout;
        callback increment_lock_timeout;
        callback decrement_backlight_brightness;
        callback increment_backlight_brightness;
        callback open_gps_status;

        // Scroll `main_flick` so `selected_index`'s row is in view. The
        // `+ 1` skips the non-selectable battery row that always sits above
        // every selectable one; the stride is this frame's `row_height`.
        public function scroll_selected_into_view() {
            if selected_index < 0 {
                return;
            }
            main_flick.viewport-y = max(
                min(0px, main_flick.height - main_flick.viewport-height),
                -((selected_index + 1) * row_height),
            );
        }

        // ── One-shot screen-entry reveal — a fresh component per navigation,
        // so `init` fires exactly once per mount.
        in-out property <float> reveal_opacity: 0;
        animate reveal_opacity { duration: 200ms; easing: ease-out; }
        init => { self.reveal_opacity = 1.0; }

        // Full-window dim starfield backdrop, declared first so it paints
        // before the header/rows below. Sized to the portrait frame —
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
            // screen's own choices: the 15px title, no indicators at all (the
            // trailing slab is a pure balance spacer, exactly as in
            // landscape), and the `RingedPlanetCorner` accent in that corner.
            StatusBar {
                bar-height: 44px;
                title: "⚙ Admin Menu";
                title-font-size: Theme.size-subtitle;
                back-width: 44px;
                trailing-width: 44px;
                show-signal: false;
                show-battery: false;
                corner-motif: "planet";
                back_pressed => { root.back_pressed(); }
            }

            // ── Rows (scrollable — see `scroll_selected_into_view`'s doc) ────
            // Eight stacked rows at 72px each (576px) in a 276px viewport:
            // fewer rows visible than landscape, every control at or above the
            // 44px floor (see this file's module doc).
            main_flick := Flickable {
                vertical-stretch: 1.0;
                VerticalLayout {
                    // ── Battery (read-only info row) ─────────────────────────
                    // `kind: "info"` + `hoverable: false`: label over value, no
                    // touch affordance at all (pure display, same
                    // "status/display only" contract as the GPS status screen).
                    // The value stays at `Theme.size-meta` for the long
                    // HIL-capture state vector, and `SettingsRow`'s value text
                    // keeps `overflow: elide` as the defensive fallback so a
                    // still-too-long capture truncates visibly.
                    SettingsRow {
                        kind: "info";
                        label: "🔋  Battery";
                        value: battery_display;
                        hoverable: false;
                        stacked: true;
                        row-height: root.row_height;
                        row-padding-left: 10px;
                        row-padding-right: 10px;
                    }

                    // ── Toggle rows ───────────────────────────────────────────
                    // A tappable kind: the whole 72px row is the hit target
                    // (`SettingsRow`'s own unterminated `TouchArea` reports
                    // `tapped`), so the 28px-tall pill is a visual, not a
                    // target. The screen decides what a tap means.
                    SettingsRow {
                        kind: "toggle";
                        label: "🔔  Visual notifications";
                        toggle-value: notif_visual;
                        toggle-width: 52px;
                        toggle-height: 28px;
                        toggle-knob-size: 20px;
                        toggle-knob-inset: 4px;
                        selected: selected_index == 0;
                        stacked: true;
                        row-height: root.row_height;
                        row-padding-left: 10px;
                        row-padding-right: 10px;
                        tapped => { root.toggle_notif_visual(); }
                    }
                    SettingsRow {
                        kind: "toggle";
                        label: "🔊  Audible notifications";
                        toggle-value: notif_audible;
                        toggle-width: 52px;
                        toggle-height: 28px;
                        toggle-knob-size: 20px;
                        toggle-knob-inset: 4px;
                        selected: selected_index == 1;
                        stacked: true;
                        row-height: root.row_height;
                        row-padding-left: 10px;
                        row-padding-right: 10px;
                        tapped => { root.toggle_notif_audible(); }
                    }
                    SettingsRow {
                        kind: "stepper";
                        label: "💤  Screen sleep";
                        int-value: screen_sleep_timeout_s;
                        value: screen_sleep_display;
                        // 44x44 buttons: the touch floor, which the landscape
                        // 28px buttons are under (see this file's module doc).
                        stepper-button-size: 44px;
                        stepper-value-width: 64px;
                        selected: selected_index == 2;
                        hoverable: false;
                        stacked: true;
                        row-height: root.row_height;
                        row-padding-left: 10px;
                        row-padding-right: 10px;
                        decremented => { root.decrement_screen_sleep_timeout(); }
                        incremented => { root.increment_screen_sleep_timeout(); }
                    }
                    // ── Screen lock (plan D1/D6) ─────────────────────────────
                    SettingsRow {
                        kind: "toggle";
                        label: lock_pin_set ? "🔒  Screen lock" : "🔒  Screen lock — set PIN";
                        toggle-value: lock_enabled;
                        toggle-width: 52px;
                        toggle-height: 28px;
                        toggle-knob-size: 20px;
                        toggle-knob-inset: 4px;
                        selected: selected_index == 3;
                        stacked: true;
                        row-height: root.row_height;
                        row-padding-left: 10px;
                        row-padding-right: 10px;
                        tapped => { root.toggle_lock_enabled(); }
                    }
                    SettingsRow {
                        kind: "stepper";
                        label: "⏱  Lock timeout";
                        int-value: lock_timeout_s;
                        value: lock_timeout_display;
                        // LOCK_TIMEOUT_MIN_S..=LOCK_TIMEOUT_MAX_S
                        min-value: 15;
                        max-value: 3600;
                        stepper-button-size: 44px;
                        stepper-value-width: 64px;
                        selected: selected_index == 4;
                        hoverable: false;
                        stacked: true;
                        row-height: root.row_height;
                        row-padding-left: 10px;
                        row-padding-right: 10px;
                        decremented => { root.decrement_lock_timeout(); }
                        incremented => { root.increment_lock_timeout(); }
                    }
                    SettingsRow {
                        // ☀ (U+2600) — already a curated EMOJI_CPS entry
                        // (compose.rs picker's "Nature" set), rasterised at
                        // every EMOJI_SIZES size including this row's 14px.
                        // Deliberately NOT 🔆 (U+1F506): not in that inventory,
                        // which `xtask`'s glyph-coverage harness statically
                        // enforces.
                        kind: "stepper";
                        label: "☀  Brightness";
                        int-value: backlight_brightness;
                        value: backlight_brightness_display;
                        // BACKLIGHT_BRIGHTNESS_MIN_PCT..=BACKLIGHT_BRIGHTNESS_MAX_PCT
                        min-value: 10;
                        max-value: 100;
                        stepper-button-size: 44px;
                        stepper-value-width: 64px;
                        selected: selected_index == 5;
                        hoverable: false;
                        stacked: true;
                        row-height: root.row_height;
                        row-padding-left: 10px;
                        row-padding-right: 10px;
                        decremented => { root.decrement_backlight_brightness(); }
                        incremented => { root.increment_backlight_brightness(); }
                    }
                    SettingsRow {
                        kind: "nav";
                        label: "📍  GPS status";
                        selected: selected_index == 6;
                        stacked: true;
                        row-height: root.row_height;
                        row-padding-left: 10px;
                        row-padding-right: 10px;
                        tapped => { root.open_gps_status(); }
                    }
                }
            }
        }
    }
}

/// The settings state a rendered portrait admin menu shows — the same fields
/// `UiRuntime::navigate_to_admin_menu` pushes into the real screen, with the
/// display strings the Rust-side `format_*` helpers produce.
pub struct PromoAdminState {
    pub notif_visual: bool,
    pub notif_audible: bool,
    pub screen_sleep_s: i32,
    pub screen_sleep_display: &'static str,
    pub lock_enabled: bool,
    pub lock_timeout_s: i32,
    pub lock_timeout_display: &'static str,
    pub backlight_brightness: i32,
    pub backlight_brightness_display: &'static str,
    pub battery_display: &'static str,
}

struct AdminMenuPortraitPlatform {
    window: Rc<MinimalSoftwareWindow>,
    start: Instant,
}

impl Platform for AdminMenuPortraitPlatform {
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

/// Render rig for the portrait admin menu.
///
/// # Panics
/// Panics if a Slint platform is already installed in this process. Callers
/// must ensure exactly one [`AdminMenuPortraitPromoFrame::new`] runs per
/// process.
pub struct AdminMenuPortraitPromoFrame {
    window: Rc<MinimalSoftwareWindow>,
    ui: AdminMenuScreenUi,
}

impl AdminMenuPortraitPromoFrame {
    pub fn new() -> Self {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
        window.set_size(PhysicalSize::new(WIDTH, HEIGHT));
        slint::platform::set_platform(Box::new(AdminMenuPortraitPlatform {
            window: window.clone(),
            start: Instant::now(),
        }))
        .expect("Slint platform already set in this process");
        crate::register_device_font(&window);

        let ui = AdminMenuScreenUi::new().expect("AdminMenuScreenUi::new");
        ui.show().expect("AdminMenuScreenUi::show");

        AdminMenuPortraitPromoFrame { window, ui }
    }

    /// Seed the toggles/steppers the way `UiRuntime::navigate_to_admin_menu`
    /// does (raw value + preformatted display string for each stepper).
    ///
    /// Takes a [`PromoAdminState`] rather than eleven positional parameters:
    /// the two booleans, four steppers and their display strings are easy to
    /// transpose at a call site, and the struct names each one.
    pub fn set_state(&self, state: &PromoAdminState) {
        self.ui.set_notif_visual(state.notif_visual);
        self.ui.set_notif_audible(state.notif_audible);
        self.ui.set_screen_sleep_timeout_s(state.screen_sleep_s);
        self.ui
            .set_screen_sleep_display(state.screen_sleep_display.into());
        self.ui.set_lock_enabled(state.lock_enabled);
        self.ui.set_lock_timeout_s(state.lock_timeout_s);
        self.ui
            .set_lock_timeout_display(state.lock_timeout_display.into());
        self.ui.set_backlight_brightness(state.backlight_brightness);
        self.ui
            .set_backlight_brightness_display(state.backlight_brightness_display.into());
        self.ui.set_battery_display(state.battery_display.into());
    }

    /// Move the trackball highlight, the same property the screen drives.
    pub fn set_selected_index(&self, idx: i32) {
        self.ui.set_selected_index(idx);
    }

    /// Scroll the highlight into view — the screen's own public function.
    pub fn scroll_selected_into_view(&self) {
        self.ui.invoke_scroll_selected_into_view();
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
            "portrait admin-menu frame was not dirty — nothing painted"
        );
        framebuffer
    }
}

impl Default for AdminMenuPortraitPromoFrame {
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
