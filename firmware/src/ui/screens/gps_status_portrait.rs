// SPDX-License-Identifier: GPL-3.0-only
//! GPS status screen — PORTRAIT (Heltec 240x320) arrangement.
//!
//! # Why this file exists (ADR-0018 D1/D2)
//!
//! The T-Deck Plus is landscape 320x240 and the Heltec V4 + TFT kit is
//! portrait 240x320. The frames are TRANSPOSES rather than scales, so the
//! arrangement is written per frame while the STRUCTURE stays shared:
//! `status_bar.slint` (the header band) and `status_row.slint` (the
//! label-over-value row, extracted in this change) are the same components
//! both frames compose; `screens/mod.rs` compiles exactly one of
//! `gps_status.rs` (T-Deck landscape) and this file (Heltec portrait) behind
//! the `board-heltec-v4` feature, so the T-Deck binary never contains this
//! markup (ADR-0016 D6's compile-time-selection pattern).
//!
//! The `screen`'s content is read-only (`charter` scope: status/display only,
//! no controls), and the row was *already* a label-over-value stack — so
//! unlike `admin_menu` there is no arrangement problem here, only a width
//! problem:
//!
//! | | landscape 320x240 | portrait 240x320 |
//! |---|---|---|
//! | header band | a 36px `StatusBar` | 44px `StatusBar` (touch floor) |
//! | row height | 48 / 48 / 48 / 60px | 60 / 60 / 60 / 76px |
//! | value column | ~266px (icon rows) | ~194px (icon rows) |
//! | rows visible | 4 of 4 | 4 of 4 |
//!
//! **What the 240px width costs.** The portrait frame keeps all four rows —
//! the height is the transposed advantage — but the coordinate value is the
//! one string that cannot fit: `"48.117300, 11.516667 (age 42s)"` needs
//! ~250px at `Theme.size-subtitle` and the row leaves ~194px beside the icon
//! column. The composition therefore sets `value-elide: true` on the rows,
//! so a stale-fix coordinate line ends in an ellipsis instead of being
//! clipped mid-glyph with no indication. A fresh fix (`"48.117300,
//! 11.516667"`, 23 characters) still fits. That is data truncation, not a
//! touch problem — nothing on this screen is interactive, so there is no
//! target below the 44px floor to report; the whole screen is read-only.
//!
//! Everything else is behaviour and is unchanged: the tick-driven status
//! pushes (`set_status`), the room-clock provenance label and two-line
//! time-sync row (`set_clock_source`), the meter/battery header, the
//! `reveal_opacity` entry fade, and the Rust wrapper below, which is a
//! verbatim copy of the landscape module's.

slint::slint! {
    import { Theme } from "../theme.slint";
    import { StatusBar } from "../status_bar.slint";
    import { StatusRow } from "../status_row.slint";
    import { SpaceBackdrop } from "../motifs.slint";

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
        // construction (`ui::backdrop_asset::shared_backdrop_image()`).
        in property <image> backdrop_image;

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
            source: backdrop_image;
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

// Display-string formatting (`format_fix_state`/`format_sat_count`/
// `format_coords`/`format_time_sync_date`/`format_time_sync_age`) is pure
// Rust with no Slint dependency — it now lives in `firmware_core::ui::
// gps_status` so its tests execute under `cargo test --workspace` (this
// crate is a detached, cross-compiled workspace — see `Cargo.toml`'s doc
// comment — so a `#[cfg(test)]` block written here would type-check but
// never run). Only this Slint-backed view wrapper stays. See
// `docs/adr/0005-firmware-core-extraction.md`.
use firmware_core::ui::gps_status::{
    format_clock_source_label, format_coords, format_fix_state, format_sat_count,
    format_time_sync_age, format_time_sync_date,
};

/// Rust-side wrapper.
pub struct GpsStatusScreen {
    component: self::GpsStatusScreenUi,
}

impl GpsStatusScreen {
    pub fn new() -> anyhow::Result<Self> {
        let component = self::GpsStatusScreenUi::new()
            .map_err(|e| anyhow::anyhow!("slint component init: {:?}", e))?;
        component.set_backdrop_image(crate::ui::backdrop_asset::shared_backdrop_image());
        component.show()
            .map_err(|e| anyhow::anyhow!("slint window show: {:?}", e))?;
        Ok(GpsStatusScreen { component })
    }

    /// Push a fresh GPS status snapshot into the Fix/Satellites/Coordinates
    /// rows. Safe to call repeatedly while the screen is open (e.g. every
    /// `step()`) so the fix age ticks upward live rather than freezing at
    /// nav-open time.
    ///
    /// Does NOT touch the Time-sync row — see [`Self::set_clock_source`].
    /// Before `meshcadet-room-clock-ux` this method also drove that row
    /// directly off `status.clock_unix_secs`/`clock_sync_age_secs`, which
    /// is GPS-only and so stayed "Not synced" forever on a GPS-denied
    /// device even once a room server's clock had been adopted — exactly
    /// the "why does this say no fix but the time is right?" gap that
    /// split call now closes.
    pub fn set_status(&self, status: &crate::gps::GpsStatus) {
        self.component.set_fix_state_text(format_fix_state(status.fix_state).into());
        self.component.set_sat_count_text(format_sat_count(status.sat_count).into());
        self.component.set_coords_text(
            format_coords(status.has_fix, status.lat_e7, status.lon_e7, status.fix_age_secs).into(),
        );
    }

    /// Push a fresh room-clock-provenance snapshot into the Time-sync row —
    /// `meshcadet-room-clock-ux`'s Objective item 3. `source` picks the
    /// row's label (`format_clock_source_label`: "GPS time" / "GPS RTC" /
    /// "Room time" / "Time sync" — the `GpsUnverified` variant added by
    /// `meshcadet-clock-source-provenance-and-sync-age`); `unix_secs`/
    /// `age_secs` are the SAME combined "whichever clock is trusted right
    /// now" reading `room_session::trusted_wall_clock_secs` produces
    /// (verified GPS first, then an adopted room-server clock, then an
    /// unverified GPS sync, else `None` — see that function's doc for the
    /// full priority order) — not raw `GpsStatus` fields, so the row stays
    /// populated on a GPS-denied device once a room server's clock has been
    /// adopted.
    ///
    /// Safe to call repeatedly while the screen is open, same "cheap no-op
    /// on an unchanged reading" caller discipline `UiRuntime::set_room_
    /// clock_source` applies before ever reaching here.
    pub fn set_clock_source(
        &self,
        source: crate::room_session::ClockSource,
        unix_secs: Option<u32>,
        age_secs: u32,
    ) {
        self.component
            .set_time_sync_label_text(format_clock_source_label(source).into());
        self.component
            .set_time_sync_text(format_time_sync_date(unix_secs).into());
        self.component
            .set_time_sync_age_text(format_time_sync_age(unix_secs, age_secs).into());
    }

    /// Push a fresh repeater signal-meter reading (ADR-0010) into the
    /// header's `SignalMeter`. `bars` is `0` (direct-only) or `1..=5`
    /// (`firmware_core::ui::signal_meter::level_to_bars`'s output) — the
    /// caller (`UiRuntime::set_signal_level`) owns the `SignalLevel` ->
    /// `int` conversion so every screen's wrapper takes the same plain type.
    pub fn set_signal_level(&self, bars: i32) {
        self.component.set_signal_level(bars);
    }

    /// Push a fresh coarse battery-level bucket into the header's
    /// `BatteryIndicator` (`meshcadet-battery-soc-filtering` /
    /// `meshcadet-battery-glanceable-indicator`). `level` is `0` (Unknown),
    /// `1` (Charging), or `2..=4` (Low/Partial/Full —
    /// `firmware_core::ui::battery_indicator::level_to_indicator_level`'s
    /// output) — the caller (`UiRuntime::set_battery_level`) owns the
    /// `BatteryLevel` -> `int` conversion so every screen's wrapper takes the
    /// same plain type, mirroring `set_signal_level`'s identical contract
    /// above.
    pub fn set_battery_level(&self, level: i32) {
        self.component.set_battery_level(level);
    }

    pub fn on_back_pressed(&self, cb: impl Fn() + 'static) {
        self.component.on_back_pressed(cb);
    }

    /// Fire `back_pressed` exactly as the header's back button would — used
    /// by the trackball's roll-Left handler (this read-only screen has no
    /// other trackball job — see `UiRuntime::handle_trackball_event`).
    #[cfg_attr(feature = "board-heltec-v4", allow(dead_code))]
    pub fn invoke_back_pressed(&self) {
        self.component.invoke_back_pressed();
    }

    /// Re-attach this (already-constructed) component as the window's
    /// current one — see `message_view.rs`'s identical `show()` doc for the
    /// screen-lock D3 retained-overlay rationale.
    pub fn show(&self) { self.component.show().ok(); }
    pub fn hide(&self) { self.component.hide().ok(); }
}
