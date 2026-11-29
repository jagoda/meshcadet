// SPDX-License-Identifier: GPL-3.0-only
//! Admin menu screen — shown after a correct PIN is entered.
//!
//! Replaces the `TODO(admin-menu-screen)` that previously sent every
//! successful PIN unlock straight back to the contact list.  This screen
//! exposes a small set of on-device toggles (no laptop required) that map
//! directly onto `pin_menu::RuntimeSettings` fields via
//! `pin_menu::apply_menu_action`.
//!
//! # Boundary
//!
//! Mirrors the `PinEntryScreen` widget/logic split documented there:
//! - This module owns the **widget** (header, back button, toggle rows) and
//!   the purely visual "flip the switch" behaviour.
//! - The caller (`ui::mod::UiRuntime::navigate_to_admin_menu`) owns the
//!   **menu logic**: applying the toggle to `RuntimeSettings` via
//!   `pin_menu::apply_menu_action` and persisting the result to NVS.
//!
//! Each toggle callback reports the NEW boolean value it just set visually
//! (`on_toggle_notif_visual(|new_val| ...)`), so the caller does not need to
//! re-read component state to know what changed.
//!
//! # Theme tokens + one-shot animation language
//!
//! Every color/font-size literal in this screen's `slint::slint!{}` block
//! (below) now reads from the shared `Theme` global (`ui/theme.slint`,
//! imported below) at the SAME values — a pixel-identical swap, same pattern
//! as `splash.rs`'s Phase-1 pilot and `gps_status.rs`'s Phase-8 application.
//! A single one-shot screen-entry fade applies this UI's "never an
//! infinite loop, never cut off mid-cycle" animation language:
//! `AdminMenuScreen::new()` builds a fresh component on every navigation here
//! (mirrors `GpsStatusScreen`/`ComposeScreen` — reached by interactive
//! navigation, not boot), so the `init` handler below fires exactly once per
//! mount and its single write to `reveal_opacity`'s settled value is what
//! fires the `animate` transition — same self-contained deferred-write
//! mechanism as `gps_status.rs`. The toggle pill's existing `animate x`
//! (state feedback, not screen entry) is left untouched.
//!
//! # Outer-space theme (per-screen spec row 7: "console tint" /
//! "ringed planet in header")
//!
//! Two additive, presentation-only changes on top of the palette wiring
//! above — no new asset is authored here, both are reused as-is from the
//! shared `ui/motifs.slint` contract:
//!
//! - **Ringed planet in header** — `RingedPlanetCorner` sits in the header
//!   bar's top-right corner, scaled down from its 40x40 default to 28x28 and
//!   declared BEFORE the header's `HorizontalLayout` so it paints BEHIND the
//!   back button / title / balance spacer (Slint z-orders by declaration
//!   order — same convention `contact_list.rs`'s header `Starfield` and
//!   `unprovisioned.rs`'s corner-planet placement already established). It
//!   sits entirely under the balance spacer's 44px column, which carries no
//!   fill, so the motif shows through cleanly without touching the back
//!   button or the centered title's layout.
//! - **Console tint** — originally a full-bleed `Theme.nebula-violet-deep`
//!   wash at low alpha; **superseded** by the shared full-window
//!   `SpaceBackdrop` dim-starfield component instead of stacking both washes
//!   behind the content — per the "do not double-wash; pick
//!   one" design rule. `SpaceBackdrop` sits behind the whole screen, between
//!   the `bg-space` window fill and the foreground content, in the same
//!   declared-first z-bottom slot the old tint Rectangle occupied.
//!   This is a screen-wide treatment — distinct from `unprovisioned.rs`'s
//!   direct `space-deep` background swap (row 2) and `contact_list.rs`'s
//!   per-row wash (row 3) — giving the admin's settings "console" a dim
//!   starfield backdrop without touching row/header contrast (rows keep
//!   their existing `surface-raised`/`transparent` fills unchanged).

slint::slint! {
    import { Theme } from "../theme.slint";
    import { StatusBar } from "../status_bar.slint";
    import { SettingsRow } from "../settings_row.slint";
    import { SpaceBackdrop } from "../motifs.slint";

    // A single row of this settings list is `SettingsRow` from
    // `ui/settings_row.slint` — the `StepperRow`/`InfoRow`/`NavRow`/
    // `ToggleRow` components that used to be declared here were one row
    // shape with four trailing affordances, so they now live in the shared
    // component layer as one `SettingsRow` with a `kind` selector (and, for
    // the portrait frame, a `stacked` arrangement switch). Every dimension
    // defaults to the value hard-coded here before the extraction, so this
    // screen still renders byte-identically: the golden gate does not cover
    // this screen, so the proof for THIS file was a one-shot host
    // framebuffer A/B of the old and new markup (identical, see the commit
    // message).
    //
    // The one thing that did NOT move into the component: `scroll_selected_into_view`
    // below still multiplies by this screen's uniform 40px row stride, which
    // is `SettingsRow.row-height`'s default.

    export component AdminMenuScreenUi inherits Window {
        // Root WindowItem size comes from the platform-set logical frame
        // (`MinimalSoftwareWindow::set_size`). Do not pin 320x240 here: a
        // Window root has no `parent`, and orientation changes must reflow.
        background: Theme.bg-space;

        in property <bool>   notif_visual: true;
        in property <bool>   notif_audible: true;
        in property <int>    screen_sleep_timeout_s: 30;
        in property <string> screen_sleep_display: "30s";
        // Precomputed Rust-side — see `firmware_core::ui::admin_menu::
        // format_battery_display`'s doc for the current row layout (the
        // full HIL-capture state vector as of
        // `meshcadet-battery-three-state-pipeline`, 2026-08-22) — same
        // "format on the Rust side, pass a plain string" convention as
        // `screen_sleep_display` above.
        in property <string> battery_display: "—";
        // Screen-lock enable toggle + idle-timeout stepper (screen-lock
        // plan D1/D6) — same apply/persist pattern as the toggles/stepper
        // above, wired through `MenuAction::SetLockEnabled`/
        // `SetLockTimeout` (see `ui::mod::UiRuntime::navigate_to_admin_menu`).
        in property <bool>   lock_enabled: false;
        // Lockout fix (layer 2's UI signal): `false` = no screen-lock PIN is
        // configured, so this row cannot enable the lock (the lock screen
        // accepts only that PIN). The label then says "set PIN" and the
        // toggle refuses/snaps back — see `on_toggle_lock_enabled`. Defaults
        // to `true` so the common (PIN configured) rendering is unchanged.
        in property <bool>   lock_pin_set: true;
        in property <int>    lock_timeout_s: 300;
        in property <string> lock_timeout_display: "300s";
        // Backlight-brightness stepper (meshcadet-power-optimization Phase
        // 4) — same apply/persist pattern as the steppers above, wired
        // through `MenuAction::SetBacklightBrightness` (see
        // `ui::mod::UiRuntime::navigate_to_admin_menu`).
        in property <int>    backlight_brightness: 100;
        in property <string> backlight_brightness_display: "100%";
        // Trackball-driven row highlight: 0=visual toggle, 1=audible toggle,
        // 2=screen-sleep stepper, 3=lock-enable toggle, 4=lock-timeout
        // stepper, 5=backlight-brightness stepper, 6=GPS status row. `-1` =
        // no highlight yet (touch taps a row directly and never sets this).
        in property <int>    selected_index: -1;
        // Shared full-window starfield texture, set once by Rust right after
        // construction (`ui::backdrop_asset::shared_backdrop_image()`) — see
        // that module's doc for why this isn't a `SpaceBackdrop` default.
        in property <image>  backdrop_image;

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

        // Scroll `main_flick` so `selected_index`'s row is in view — same
        // "Rust drives a public function after a property update" pattern
        // `contact_list.rs`'s `scroll_selected_into_view` uses, here at this
        // screen's own uniform 40px row height (every `SettingsRow` instance
        // keeps `SettingsRow.row-height`'s 40px default) instead of
        // `ContactRow`'s 54px. `selected_index` is 0-based against the
        // SELECTABLE rows only (the battery row is a `kind: "info"`
        // `SettingsRow` and is never highlighted), so row `i`'s y-offset within
        // the Flickable is `(i + 1) * 40px` — `+1` skips over the
        // non-selectable battery row that always sits above every
        // selectable one.
        public function scroll_selected_into_view() {
            if selected_index < 0 {
                return;
            }
            main_flick.viewport-y = max(
                min(0px, main_flick.height - main_flick.viewport-height),
                -((selected_index + 1) * 40px),
            );
        }

        // ── One-shot screen-entry reveal — see module doc ───────────────────
        in-out property <float> reveal_opacity: 0;
        animate reveal_opacity { duration: 200ms; easing: ease-out; }
        init => { self.reveal_opacity = 1.0; }

        // Full-window dim starfield backdrop — replaces the flat
        // `nebula-violet-deep.with-alpha(0.08)` console-tint wash this screen
        // used to paint here (see the module doc's now-superseded "Console
        // tint" note) rather than stacking both, per the "do not
        // double-wash; pick one" design rule. Declared first, so
        // Slint paints it before the header/rows below; the ≤0.35 alpha
        // ceiling is baked into `SpaceBackdrop` itself (see `motifs.slint`).
        // `source` comes from `backdrop_image` above, not a component
        // default — see `backdrop_asset.rs`.
        SpaceBackdrop { source: backdrop_image; }

        VerticalLayout {
            spacing: 0px;
            opacity: reveal_opacity;

            // ── Header bar ──────────────────────────────────────────────────
            // Shared `StatusBar` (`ui/status_bar.slint`) — extracted so a
            // portrait frame can compose the same band with different
            // numbers instead of forking this markup. Every value below is
            // this screen's pre-extraction one, so the band renders
            // byte-identically; the band/edge-alignment rationale that used
            // to live in comments here now lives in that component's module
            // doc.
            //
            // This screen's own three choices: the 15px
            // `Theme.size-subtitle` title size (the other bands use 14px),
            // NO indicators at all (the trailing 44px slab is a pure
            // balance spacer), and the `RingedPlanetCorner` accent in that
            // otherwise-empty corner.
            StatusBar {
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
            // Eight rows at 40px each (320px) plus this screen's own 36px
            // header exceed the 320x240 panel (356px total content), so —
            // unlike the pre-screen-lock 5-row layout, which fit at
            // 236/240px with no scrolling needed — this list is wrapped in a
            // `Flickable`, the same mechanism `contact_list.rs`'s row list
            // already uses for the same reason (an unbounded/growing row
            // count on a fixed-height panel). `vertical-stretch: 1.0` lets
            // the Flickable's own viewport claim the remaining height below
            // the fixed 36px header.
            main_flick := Flickable {
                vertical-stretch: 1.0;
                VerticalLayout {
                    // ── Battery (read-only info row) ─────────────────────────
                    // `kind: "info"` + `hoverable: false` is the old
                    // `InfoRow`: label + value, no touch affordance at all
                    // (pure display, same "status/display only" contract as
                    // the GPS status screen). The value is pushed down to
                    // `Theme.size-meta` for the long HIL-capture state vector
                    // — see `firmware_core::ui::admin_menu::format_battery_display`'s
                    // doc; `SettingsRow`'s value text keeps `overflow: elide`
                    // as the defensive fallback so a still-too-long capture
                    // truncates visibly instead of clipping.
                    SettingsRow {
                        kind: "info";
                        label: "🔋  Battery";
                        value: battery_display;
                        hoverable: false;
                    }

                    // ── Toggle rows ───────────────────────────────────────────
                    // A tappable kind: the whole row is the hit target
                    // (`SettingsRow`'s own unterminated `TouchArea` reports
                    // `tapped`), so the screen — not the row — decides what a
                    // tap means.
                    SettingsRow {
                        kind: "toggle";
                        label: "🔔  Visual notifications";
                        toggle-value: notif_visual;
                        selected: selected_index == 0;
                        tapped => { root.toggle_notif_visual(); }
                    }
                    SettingsRow {
                        kind: "toggle";
                        label: "🔊  Audible notifications";
                        toggle-value: notif_audible;
                        selected: selected_index == 1;
                        tapped => { root.toggle_notif_audible(); }
                    }
                    SettingsRow {
                        kind: "stepper";
                        label: "💤  Screen sleep";
                        int-value: screen_sleep_timeout_s;
                        value: screen_sleep_display;
                        selected: selected_index == 2;
                        hoverable: false;
                        decremented => { root.decrement_screen_sleep_timeout(); }
                        incremented => { root.increment_screen_sleep_timeout(); }
                    }
                    // ── Screen lock (plan D1/D6) ─────────────────────────────
                    SettingsRow {
                        kind: "toggle";
                        // Lockout fix: with no lock PIN stored the row states
                        // the fix up front; the toggle itself is refused too.
                        label: lock_pin_set ? "🔒  Screen lock" : "🔒  Screen lock — set PIN";
                        toggle-value: lock_enabled;
                        selected: selected_index == 3;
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
                        selected: selected_index == 4;
                        hoverable: false;
                        decremented => { root.decrement_lock_timeout(); }
                        incremented => { root.increment_lock_timeout(); }
                    }
                    SettingsRow {
                        // ☀ (U+2600) — already a curated EMOJI_CPS entry
                        // (compose.rs picker's "Nature" set), rasterised at
                        // every EMOJI_SIZES size including this row's 14px
                        // (Theme.size-body-lg) — see `gen_emoji_font.c`'s
                        // frozen inventory. Deliberately NOT 🔆 (U+1F506,
                        // "high brightness symbol"): not in that inventory,
                        // which `xtask`'s glyph-coverage harness
                        // (`glyph_coverage_is_complete`) statically enforces.
                        kind: "stepper";
                        label: "☀  Brightness";
                        int-value: backlight_brightness;
                        value: backlight_brightness_display;
                        // BACKLIGHT_BRIGHTNESS_MIN_PCT..=BACKLIGHT_BRIGHTNESS_MAX_PCT
                        min-value: 10;
                        max-value: 100;
                        selected: selected_index == 5;
                        hoverable: false;
                        decremented => { root.decrement_backlight_brightness(); }
                        incremented => { root.increment_backlight_brightness(); }
                    }
                    SettingsRow {
                        kind: "nav";
                        label: "📍  GPS status";
                        selected: selected_index == 6;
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

    /// Seed the lock row's "no PIN configured" state. `false` labels the row
    /// "set PIN" and backs the refusal in [`Self::on_toggle_lock_enabled`];
    /// defaults to `true` (PIN configured) in the markup.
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
    pub fn set_selected_index(&self, idx: i32) {
        self.component.set_selected_index(idx);
        self.component.invoke_scroll_selected_into_view();
    }

    /// Fire `back_pressed` exactly as the header's back button would — used
    /// by the trackball's roll-Left handler.
    pub fn invoke_back_pressed(&self) {
        self.component.invoke_back_pressed();
    }

    /// Fire `toggle_notif_visual` exactly as tapping that row would — used by
    /// the trackball's Click handler when row 0 is highlighted.
    pub fn invoke_toggle_notif_visual(&self) {
        self.component.invoke_toggle_notif_visual();
    }

    /// Fire `toggle_notif_audible` exactly as tapping that row would — used by
    /// the trackball's Click handler when row 1 is highlighted.
    pub fn invoke_toggle_notif_audible(&self) {
        self.component.invoke_toggle_notif_audible();
    }

    /// Fire `increment_screen_sleep_timeout` exactly as tapping the stepper's
    /// "+" would — used by the trackball's Click handler when row 2 (the
    /// screen-sleep stepper) is highlighted. See
    /// `UiRuntime::handle_trackball_admin_menu`'s doc for why Click maps to
    /// increment specifically (a bidirectional stepper has no single obvious
    /// "activate").
    pub fn invoke_increment_screen_sleep_timeout(&self) {
        self.component.invoke_increment_screen_sleep_timeout();
    }

    /// Fire `toggle_lock_enabled` exactly as tapping that row would — used
    /// by the trackball's Click handler when row 3 (lock-enable toggle) is
    /// highlighted.
    pub fn invoke_toggle_lock_enabled(&self) {
        self.component.invoke_toggle_lock_enabled();
    }

    /// Fire `increment_lock_timeout` exactly as tapping the lock-timeout
    /// stepper's "+" would — used by the trackball's Click handler when row
    /// 4 is highlighted. Same "Click maps to increment" convention as
    /// [`Self::invoke_increment_screen_sleep_timeout`].
    pub fn invoke_increment_lock_timeout(&self) {
        self.component.invoke_increment_lock_timeout();
    }

    /// Fire `increment_backlight_brightness` exactly as tapping the
    /// brightness stepper's "+" would — used by the trackball's Click
    /// handler when row 5 (backlight-brightness stepper) is highlighted.
    /// Same "Click maps to increment" convention as
    /// [`Self::invoke_increment_screen_sleep_timeout`].
    pub fn invoke_increment_backlight_brightness(&self) {
        self.component.invoke_increment_backlight_brightness();
    }

    /// Fire `open_gps_status` exactly as tapping that row would — used by the
    /// trackball's Click handler when row 6 is highlighted.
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
    ///
    /// `cb` returns whether the caller ACCEPTED the new value. With no
    /// lock PIN configured the caller refuses (the lock screen could never be
    /// unlocked), and the switch is snapped back here so the row can never
    /// display an enable the device did not accept — the lockout fix's UI
    /// half, paired with the row's "set PIN" label.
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
