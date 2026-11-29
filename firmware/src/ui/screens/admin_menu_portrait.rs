// SPDX-License-Identifier: GPL-3.0-only
//! Admin menu — PORTRAIT (Heltec 240x320) arrangement, stacked rows (D7).
//!
//! # Why this file exists (ADR-0018 D1/D2/D7)
//!
//! The T-Deck Plus is landscape 320x240 and the Heltec V4 + TFT kit is
//! portrait 240x320. `screens/mod.rs` compiles exactly one of `admin_menu.rs`
//! (T-Deck landscape) and this file (Heltec portrait) behind the
//! `board-heltec-v4` feature, so the T-Deck binary never contains this markup
//! (ADR-0016 D6's compile-time-selection pattern). The row STRUCTURE is the
//! shared `settings_row.slint`; this screen owns the arrangement and the
//! numbers.
//!
//! # D7: stacked label/value rows, not a rotation
//!
//! The admin menu is the densest control surface in the UI, and the 240px
//! width is the binding constraint rather than the 320px height: on one line
//! a stepper row leaves roughly 80px for labels like "🔔  Visual
//! notifications" once the `− value +` cluster is placed. ADR-0018 D7 settles
//! what to do about it — **stack, do not rotate**, because rotation is a
//! product behaviour reserved for Compose ("the device turns when you write a
//! message") and making the densest settings screen the second landscape
//! composition would be a per-screen surprise.
//!
//! So every row here is `SettingsRow { stacked: true }`: the label on its own
//! line, then the control cluster right-aligned underneath it. The control
//! cluster is the component's, unchanged — a `−`/`+` stepper, a pill toggle,
//! a chevron, or a plain value — which is what keeps this screen a
//! composition rather than a second implementation.
//!
//! # The cost, stated rather than hidden
//!
//! A stacked row with a 44px control needs **72px**: 4px padding + a ~17px
//! label line + 2px gap + the 44px control row + 4px padding. That is 1.8x
//! the landscape 40px row, and the eight rows total 576px against a 276px
//! viewport (320 minus the 44px header), so **3.8 rows are visible at once
//! instead of 6.9**. Scrolling was already required (the landscape list is
//! 356px of content in 240px), but the portrait frame shows less of the list
//! and the trackball stride is now 72px, not 40px
//! (`scroll_selected_into_view`, driven from this screen's own `row_height`
//! property so the two can never disagree).
//!
//! What the extra height buys, per ADR-0018 D7's requirement:
//!
//! | Control | landscape | portrait |
//! |---|---|---|
//! | stepper `−`/`+` | 28x28 (below the floor) | **44x44** |
//! | toggle pill | 44x24 | 52x28 (the whole 72px row is the target) |
//! | nav row target | 40px tall | 72px tall |
//! | value text column | 54px | 64px |
//!
//! **Nothing on this screen is below the 44px touch floor.** The 28px
//! stepper buttons were the smallest interactive controls in the UI *and* the
//! most-tapped ones on this screen; at 240px width they would have been
//! unchanged or worse on a one-line layout. That is D7's trade: fewer rows
//! visible, every visible control comfortably tappable.
//!
//! # Behaviour is unchanged
//!
//! The `selected_index` highlight (0..=6 against the seven selectable rows,
//! with the battery row above them), all eleven callbacks, the Rust-side
//! display-string formatting (`firmware_core::ui::admin_menu::format_*`), the
//! `reveal_opacity` entry fade, and the Rust wrapper below — a verbatim copy
//! of the landscape module's.

slint::slint! {
    import { Theme } from "../theme.slint";
    import { StatusBar } from "../status_bar.slint";
    import { SettingsRow } from "../settings_row.slint";
    import { SpaceBackdrop } from "../motifs.slint";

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
        // labelled "set PIN" and refuses to enable the lock. Defaults to
        // `true` so the PIN-configured rendering is unchanged.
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
        // construction (`ui::backdrop_asset::shared_backdrop_image()`).
        in property <image>  backdrop_image;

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
            source: backdrop_image;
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
                        // Lockout fix: state the missing PIN on the row itself.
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

/// Step size (seconds) applied per +/- tap on the screen-sleep stepper.
/// Not part of the persisted `RuntimeSettings` contract — purely a UI
/// increment; `pin_menu::apply_menu_action` clamps the result to 0..=120
/// regardless of what step size the widget uses.
const SCREEN_SLEEP_STEP_S: i32 = 5;

/// Step size (seconds) applied per +/- tap on the lock-timeout stepper.
/// `LOCK_TIMEOUT_MIN_S..=LOCK_TIMEOUT_MAX_S` is 15..=3600 — 15s matches the
/// floor exactly (so tapping "-" from the default 300s lands on clean
/// multiples all the way down to the minimum) without being so fine-grained
/// that reaching 3600s takes an unreasonable number of taps.
/// `pin_menu::apply_menu_action` re-clamps the result regardless of this
/// widget-only step size, same discipline as `SCREEN_SLEEP_STEP_S`.
const LOCK_TIMEOUT_STEP_S: i32 = 15;

/// Step size (percentage points) applied per +/- tap on the
/// backlight-brightness stepper (meshcadet-power-optimization Phase 4).
/// `BACKLIGHT_BRIGHTNESS_MIN_PCT..=BACKLIGHT_BRIGHTNESS_MAX_PCT` is
/// 10..=100 — a 10-point step reaches every bound in a small, predictable
/// number of taps (9 taps end to end) without being so fine-grained that
/// dialing in a value takes an unreasonable number of taps, matching the
/// "abort if flicker at low duty" plan clause's discrete-levels fallback
/// shape even though the underlying LEDC write stays a plain 0..=100
/// percentage. `pin_menu::apply_menu_action` re-clamps the result
/// regardless of this widget-only step size, same discipline as
/// `SCREEN_SLEEP_STEP_S`/`LOCK_TIMEOUT_STEP_S`.
const BACKLIGHT_BRIGHTNESS_STEP_PCT: i32 = 10;

// `format_screen_sleep`/`format_lock_timeout`/`format_battery_display` are
// pure Rust with no Slint dependency — they now live in
// `firmware_core::ui::admin_menu` so their tests execute under `cargo test
// --workspace` (this crate is a detached, cross-compiled workspace — see
// `Cargo.toml`'s doc comment — so a `#[cfg(test)]` block written here would
// type-check but never run). Only this Slint-backed view wrapper stays.
// `pub(crate) use` preserves `format_battery_display`'s original
// crate-visible re-export (also called from
// `ui::mod::UiRuntime::set_battery_status`). See
// `docs/adr/0005-firmware-core-extraction.md`.
use firmware_core::ui::admin_menu::{
    format_backlight_brightness, format_lock_timeout, format_screen_sleep,
};
pub(crate) use firmware_core::ui::admin_menu::format_battery_display;

/// Rust-side wrapper.
pub struct AdminMenuScreen {
    component: self::AdminMenuScreenUi,
}

impl AdminMenuScreen {
    pub fn new() -> anyhow::Result<Self> {
        let component = self::AdminMenuScreenUi::new()
            .map_err(|e| anyhow::anyhow!("slint component init: {:?}", e))?;
        component.set_backdrop_image(crate::ui::backdrop_asset::shared_backdrop_image());
        component.show()
            .map_err(|e| anyhow::anyhow!("slint window show: {:?}", e))?;
        Ok(AdminMenuScreen { component })
    }

    /// Set the initial displayed state of the "visual notifications" toggle.
    pub fn set_notif_visual(&self, v: bool) {
        self.component.set_notif_visual(v);
    }

    /// Set the initial displayed state of the "audible notifications" toggle.
    pub fn set_notif_audible(&self, v: bool) {
        self.component.set_notif_audible(v);
    }

    /// Set the initial displayed screen-sleep timeout (seconds, 0..=120; 0 =
    /// "Never"). Updates both the raw value (bounds-check for +/-) and the
    /// precomputed display string.
    pub fn set_screen_sleep_timeout(&self, seconds: i32) {
        self.component.set_screen_sleep_timeout_s(seconds);
        self.component.set_screen_sleep_display(format_screen_sleep(seconds).into());
    }

    /// Set the initial displayed state of the screen-lock enable toggle
    /// (plan D6 `LOCK_SCREEN_ENABLE`, `lock_flags` bit 0).
    pub fn set_lock_enabled(&self, v: bool) {
        self.component.set_lock_enabled(v);
    }

    /// Seed the lock row's "no PIN configured" state — see the landscape
    /// `admin_menu.rs` twin's [`Self::set_lock_pin_set`] doc.
    pub fn set_lock_pin_set(&self, v: bool) {
        self.component.set_lock_pin_set(v);
    }

    /// Set the initial displayed lock idle-timeout
    /// (`LOCK_TIMEOUT_MIN_S..=LOCK_TIMEOUT_MAX_S`, 15..=3600s; plan D1).
    /// Same "raw value + precomputed display string" pair as
    /// [`Self::set_screen_sleep_timeout`].
    pub fn set_lock_timeout(&self, seconds: i32) {
        self.component.set_lock_timeout_s(seconds);
        self.component.set_lock_timeout_display(format_lock_timeout(seconds).into());
    }

    /// Set the initial displayed backlight brightness
    /// (`BACKLIGHT_BRIGHTNESS_MIN_PCT..=BACKLIGHT_BRIGHTNESS_MAX_PCT`,
    /// 10..=100%; meshcadet-power-optimization Phase 4). Same "raw value +
    /// precomputed display string" pair as [`Self::set_screen_sleep_timeout`]/
    /// [`Self::set_lock_timeout`].
    pub fn set_backlight_brightness(&self, percent: i32) {
        self.component.set_backlight_brightness(percent);
        self.component
            .set_backlight_brightness_display(format_backlight_brightness(percent).into());
    }

    /// Set the displayed battery row — the full HIL-capture state vector,
    /// precomputed Rust-side by [`format_battery_display`] (see that
    /// function's own doc for the exact layout) from the shared
    /// `battery::BatteryStatus` snapshot — the same source the host
    /// `status` command and the radio telemetry RESPONSE read (single
    /// shared source; see the firmware `battery` module docs).
    pub fn set_battery_display(&self, text: &str) {
        self.component.set_battery_display(text.into());
    }

    pub fn on_back_pressed(&self, cb: impl Fn() + 'static) {
        self.component.on_back_pressed(cb);
    }

    /// Move the trackball highlight to row `idx` (0..=5; see
    /// `AdminMenuScreenUi.selected_index`'s doc for the row mapping; `-1`
    /// clears it) and scroll it into view — same
    /// set-property-then-invoke-the-scroll-function pattern
    /// `ContactListScreen::set_selected_index` uses. The caller
    /// (`UiRuntime::handle_trackball_admin_menu`) owns clamping `idx` to the
    /// row count.
    ///
    /// Driver gating: trackball-only; the Heltec build has no trackball driver or handler
    /// (see `ui::trackball`'s gated `mod`), so the API is kept identical with an
    /// explicit `allow`.
    #[cfg_attr(feature = "board-heltec-v4", allow(dead_code))]
    pub fn set_selected_index(&self, idx: i32) {
        self.component.set_selected_index(idx);
        self.component.invoke_scroll_selected_into_view();
    }

    /// Fire `back_pressed` exactly as the header's back button would — used
    /// by the trackball's roll-Left handler.
    #[cfg_attr(feature = "board-heltec-v4", allow(dead_code))]
    pub fn invoke_back_pressed(&self) {
        self.component.invoke_back_pressed();
    }

    /// Fire `toggle_notif_visual` exactly as tapping that row would — used by
    /// the trackball's Click handler when row 0 is highlighted.
    #[cfg_attr(feature = "board-heltec-v4", allow(dead_code))]
    pub fn invoke_toggle_notif_visual(&self) {
        self.component.invoke_toggle_notif_visual();
    }

    /// Fire `toggle_notif_audible` exactly as tapping that row would — used by
    /// the trackball's Click handler when row 1 is highlighted.
    #[cfg_attr(feature = "board-heltec-v4", allow(dead_code))]
    pub fn invoke_toggle_notif_audible(&self) {
        self.component.invoke_toggle_notif_audible();
    }

    /// Fire `increment_screen_sleep_timeout` exactly as tapping the stepper's
    /// "+" would — used by the trackball's Click handler when row 2 (the
    /// screen-sleep stepper) is highlighted. See
    /// `UiRuntime::handle_trackball_admin_menu`'s doc for why Click maps to
    /// increment specifically (a bidirectional stepper has no single obvious
    /// "activate").
    #[cfg_attr(feature = "board-heltec-v4", allow(dead_code))]
    pub fn invoke_increment_screen_sleep_timeout(&self) {
        self.component.invoke_increment_screen_sleep_timeout();
    }

    /// Fire `toggle_lock_enabled` exactly as tapping that row would — used
    /// by the trackball's Click handler when row 3 (lock-enable toggle) is
    /// highlighted.
    #[cfg_attr(feature = "board-heltec-v4", allow(dead_code))]
    pub fn invoke_toggle_lock_enabled(&self) {
        self.component.invoke_toggle_lock_enabled();
    }

    /// Fire `increment_lock_timeout` exactly as tapping the lock-timeout
    /// stepper's "+" would — used by the trackball's Click handler when row
    /// 4 is highlighted. Same "Click maps to increment" convention as
    /// [`Self::invoke_increment_screen_sleep_timeout`].
    #[cfg_attr(feature = "board-heltec-v4", allow(dead_code))]
    pub fn invoke_increment_lock_timeout(&self) {
        self.component.invoke_increment_lock_timeout();
    }

    /// Fire `increment_backlight_brightness` exactly as tapping the
    /// brightness stepper's "+" would — used by the trackball's Click
    /// handler when row 5 (backlight-brightness stepper) is highlighted.
    /// Same "Click maps to increment" convention as
    /// [`Self::invoke_increment_screen_sleep_timeout`].
    #[cfg_attr(feature = "board-heltec-v4", allow(dead_code))]
    pub fn invoke_increment_backlight_brightness(&self) {
        self.component.invoke_increment_backlight_brightness();
    }

    /// Fire `open_gps_status` exactly as tapping that row would — used by the
    /// trackball's Click handler when row 6 is highlighted.
    #[cfg_attr(feature = "board-heltec-v4", allow(dead_code))]
    pub fn invoke_open_gps_status(&self) {
        self.component.invoke_open_gps_status();
    }

    /// Fires `cb(new_value)` when the user taps the visual-notifications row.
    /// The switch's displayed position is flipped here (the widget's own
    /// concern) before `cb` is invoked, so the caller only needs to apply the
    /// new value to `RuntimeSettings` and persist it.
    pub fn on_toggle_notif_visual(&self, cb: impl Fn(bool) + 'static) {
        let comp = self.component.clone_strong();
        self.component.on_toggle_notif_visual(move || {
            let new_val = !comp.get_notif_visual();
            comp.set_notif_visual(new_val);
            cb(new_val);
        });
    }

    /// Fires `cb(new_value)` when the user taps the audible-notifications row.
    /// See [`Self::on_toggle_notif_visual`] for the displayed-state contract.
    pub fn on_toggle_notif_audible(&self, cb: impl Fn(bool) + 'static) {
        let comp = self.component.clone_strong();
        self.component.on_toggle_notif_audible(move || {
            let new_val = !comp.get_notif_audible();
            comp.set_notif_audible(new_val);
            cb(new_val);
        });
    }

    /// Fires `cb(new_seconds)` when the user taps "−" on the screen-sleep row.
    /// Clamped to a floor of 0 here for the widget's own displayed-state
    /// consistency; the caller (`ui::mod::navigate_to_admin_menu`) applies
    /// `new_seconds` via `pin_menu::apply_menu_action`, which re-clamps to
    /// 0..=120 as the single source of truth for the persisted invariant.
    pub fn on_decrement_screen_sleep_timeout(&self, cb: impl Fn(i32) + 'static) {
        let comp = self.component.clone_strong();
        self.component.on_decrement_screen_sleep_timeout(move || {
            let new_val = (comp.get_screen_sleep_timeout_s() - SCREEN_SLEEP_STEP_S).max(0);
            comp.set_screen_sleep_timeout_s(new_val);
            comp.set_screen_sleep_display(format_screen_sleep(new_val).into());
            cb(new_val);
        });
    }

    /// Fires `cb(new_seconds)` when the user taps "+" on the screen-sleep row.
    /// See [`Self::on_decrement_screen_sleep_timeout`] for the clamp contract.
    pub fn on_increment_screen_sleep_timeout(&self, cb: impl Fn(i32) + 'static) {
        let comp = self.component.clone_strong();
        self.component.on_increment_screen_sleep_timeout(move || {
            let new_val = (comp.get_screen_sleep_timeout_s() + SCREEN_SLEEP_STEP_S).min(120);
            comp.set_screen_sleep_timeout_s(new_val);
            comp.set_screen_sleep_display(format_screen_sleep(new_val).into());
            cb(new_val);
        });
    }

    /// Fires `cb(new_value)` when the user taps the screen-lock enable row.
    /// See [`Self::on_toggle_notif_visual`] for the displayed-state contract.
    /// `cb` returns whether the caller ACCEPTED the value; on refusal (no
    /// lock PIN configured) the switch snaps back — see the landscape twin's
    /// [`Self::on_toggle_lock_enabled`] doc for the lockout-fix rationale.
    pub fn on_toggle_lock_enabled(&self, cb: impl Fn(bool) -> bool + 'static) {
        let comp = self.component.clone_strong();
        self.component.on_toggle_lock_enabled(move || {
            let new_val = !comp.get_lock_enabled();
            comp.set_lock_enabled(new_val);
            if !cb(new_val) {
                comp.set_lock_enabled(!new_val);
            }
        });
    }

    /// Fires `cb(new_seconds)` when the user taps "−" on the lock-timeout
    /// row. Clamped to a floor of `LOCK_TIMEOUT_MIN_S` here for the widget's
    /// own displayed-state consistency; the caller
    /// (`ui::mod::navigate_to_admin_menu`) applies `new_seconds` via
    /// `pin_menu::apply_menu_action`, which re-clamps to
    /// `LOCK_TIMEOUT_MIN_S..=LOCK_TIMEOUT_MAX_S` as the single source of
    /// truth for the persisted invariant — same division of labor as
    /// [`Self::on_decrement_screen_sleep_timeout`].
    pub fn on_decrement_lock_timeout(&self, cb: impl Fn(i32) + 'static) {
        let comp = self.component.clone_strong();
        self.component.on_decrement_lock_timeout(move || {
            let new_val =
                (comp.get_lock_timeout_s() - LOCK_TIMEOUT_STEP_S).max(protocol::provisioning::LOCK_TIMEOUT_MIN_S as i32);
            comp.set_lock_timeout_s(new_val);
            comp.set_lock_timeout_display(format_lock_timeout(new_val).into());
            cb(new_val);
        });
    }

    /// Fires `cb(new_seconds)` when the user taps "+" on the lock-timeout
    /// row. See [`Self::on_decrement_lock_timeout`] for the clamp contract.
    pub fn on_increment_lock_timeout(&self, cb: impl Fn(i32) + 'static) {
        let comp = self.component.clone_strong();
        self.component.on_increment_lock_timeout(move || {
            let new_val =
                (comp.get_lock_timeout_s() + LOCK_TIMEOUT_STEP_S).min(protocol::provisioning::LOCK_TIMEOUT_MAX_S as i32);
            comp.set_lock_timeout_s(new_val);
            comp.set_lock_timeout_display(format_lock_timeout(new_val).into());
            cb(new_val);
        });
    }

    /// Fires `cb(new_percent)` when the user taps "−" on the
    /// backlight-brightness row. Clamped to a floor of
    /// `BACKLIGHT_BRIGHTNESS_MIN_PCT` here for the widget's own
    /// displayed-state consistency; the caller
    /// (`ui::mod::navigate_to_admin_menu`) applies `new_percent` via
    /// `pin_menu::apply_menu_action`, which re-clamps to
    /// `BACKLIGHT_BRIGHTNESS_MIN_PCT..=BACKLIGHT_BRIGHTNESS_MAX_PCT` as the
    /// single source of truth for the persisted invariant — same division of
    /// labor as [`Self::on_decrement_lock_timeout`].
    pub fn on_decrement_backlight_brightness(&self, cb: impl Fn(i32) + 'static) {
        let comp = self.component.clone_strong();
        self.component.on_decrement_backlight_brightness(move || {
            let new_val = (comp.get_backlight_brightness() - BACKLIGHT_BRIGHTNESS_STEP_PCT)
                .max(firmware_core::pin_menu::BACKLIGHT_BRIGHTNESS_MIN_PCT as i32);
            comp.set_backlight_brightness(new_val);
            comp.set_backlight_brightness_display(format_backlight_brightness(new_val).into());
            cb(new_val);
        });
    }

    /// Fires `cb(new_percent)` when the user taps "+" on the
    /// backlight-brightness row. See [`Self::on_decrement_backlight_brightness`]
    /// for the clamp contract.
    pub fn on_increment_backlight_brightness(&self, cb: impl Fn(i32) + 'static) {
        let comp = self.component.clone_strong();
        self.component.on_increment_backlight_brightness(move || {
            let new_val = (comp.get_backlight_brightness() + BACKLIGHT_BRIGHTNESS_STEP_PCT)
                .min(firmware_core::pin_menu::BACKLIGHT_BRIGHTNESS_MAX_PCT as i32);
            comp.set_backlight_brightness(new_val);
            comp.set_backlight_brightness_display(format_backlight_brightness(new_val).into());
            cb(new_val);
        });
    }

    /// Fires `cb()` when the user taps the "📍 GPS status" row. The caller
    /// navigates to the read-only [`super::gps_status::GpsStatusScreen`]
    /// sub-screen — no state to flip here (this row is pure navigation).
    pub fn on_open_gps_status(&self, cb: impl Fn() + 'static) {
        self.component.on_open_gps_status(cb);
    }

    /// Re-attach this (already-constructed) component as the window's
    /// current one — see `message_view.rs`'s identical `show()` doc for the
    /// screen-lock D3 retained-overlay rationale.
    pub fn show(&self) { self.component.show().ok(); }
    pub fn hide(&self) { self.component.hide().ok(); }
}

// `format_screen_sleep`/`format_battery_display`'s tests moved to
// `firmware-core/src/ui/admin_menu.rs` alongside the functions — see this
// file's module-level move note above.
