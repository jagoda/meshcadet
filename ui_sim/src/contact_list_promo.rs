// SPDX-License-Identifier: GPL-3.0-only
//! Host-native render rig producing the promotional landing-page screenshot
//! of the contact-list screen (`site/index.html`'s screenshots gallery).
//!
//! # Why this is a separate, narrower render path from `HostSimUi` / the
//! other `ui_sim` proof rigs
//!
//! `firmware/src/ui/screens/contact_list.rs` cannot itself be compiled on
//! the host — the `firmware` crate cross-compiles for
//! `xtensa-esp32s3-espidf` only (see `lib.rs`'s module doc for the full
//! explanation). Unlike this crate's other narrow, single-mechanism proof
//! rigs (`compose_send.rs`, `gps_status_rows.rs`, …), this module copies
//! `ContactListScreenUi`'s markup VERBATIM in full — the tab bar, the header
//! icon button, the header `SignalMeter` (ADR-0010), the full-window backdrop
//! — because the
//! deliverable here is a promotional screenshot of the REAL screen, not a
//! narrow proof of one previously-unproven mechanism. The individual ROWS are
//! not copied at all: this rig imports the shared `ContactRow` component from
//! `firmware/src/ui/contact_row.slint`, which is the very file
//! `contact_list.rs` imports — strictly stronger than a copy, since the two
//! cannot disagree about row structure. The header's signal/battery cluster
//! is likewise the shared `StatusIndicators` from
//! `firmware/src/ui/status_bar.slint` (the tab bar itself stays inline: it is
//! a two-tab band, not a title bar — see that file's module doc). Imports
//! the REAL
//! `theme.slint` / `motifs.slint` by relative path (not forked token values
//! or re-derived components) — single source of truth, same technique
//! every other `ui_sim` render module uses.
//!
//! Seeded with tasteful, OSS-appropriate sample contacts (space-mission
//! callsigns, no PII, no internal vernacular) — see
//! `ui_sim/src/bin/contact_list_promo_render.rs` for the actual seed data
//! and `site/README.md` for the gallery's regeneration instructions.
//!
//! Slint enforces a process-wide `Platform` singleton, so this module's
//! render entry point must never run in the same process as any other
//! `ui_sim` render rig — each lives in its own `cargo run --bin` process.

use std::rc::Rc;
use std::time::{Duration, Instant};

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType, Rgb565Pixel};
use slint::platform::{Platform, PlatformError, WindowAdapter};
use slint::{ModelRc, PhysicalSize, VecModel};

pub const WIDTH: u32 = 320;
pub const HEIGHT: u32 = 240;
/// Portrait contact-list rig size — the Heltec's boot frame (ADR-0018 D1).
pub const PORTRAIT_WIDTH: u32 = 240;
pub const PORTRAIT_HEIGHT: u32 = 320;

slint::slint! {
    import { Theme } from "../../firmware/src/ui/theme.slint";
    import { ContactRow } from "../../firmware/src/ui/contact_row.slint";
    import { Starfield, CometOnNotify, SpaceBackdrop } from "../../firmware/src/ui/motifs.slint";
    import { StatusBar, StatusIndicators } from "../../firmware/src/ui/status_bar.slint";

    // A single row in the Contacts or Groups list is `ContactRow` from
    // `ui/contact_row.slint` — extracted so a portrait frame can compose the
    // SAME row with different numbers instead of forking this markup. Every
    // dimension it needs defaults to the value that used to be hard-coded
    // here, so this screen still renders byte-identically (proven by the
    // `ui_sim` golden-framebuffer gate with no golden update).

    // A header icon button (gear / back).  Mirrors the proven ContactRow
    // touch pattern: a forwarded `clicked` callback on a TouchArea that
    // explicitly fills its parent, so the hit target is never zero-sized and
    // the click is not swallowed by header layout/z-order.  The earlier inline
    // raw TouchAreas in the header band did not complete their clicks.
    component HeaderIconButton {
        in property <string> icon;
        in property <color>  icon_color: Theme.text-secondary;
        in property <length> icon_size: Theme.size-title;
        callback clicked;

        Rectangle {
            background: touch.has-hover ? Theme.surface-raised : transparent;
            Text {
                text: icon;
                font-size: icon_size;
                color: icon_color;
                horizontal-alignment: center;
                vertical-alignment: center;
            }
            touch := TouchArea {
                width: parent.width;
                height: parent.height;
                clicked => { root.clicked(); }
            }
        }
    }

    // ── Models ───────────────────────────────────────────────────────────────

    struct ContactEntry {
        name:    string,
        initial: string,
        preview: string,
        time_str: string,
        unread:  int,
        unread_str: string,
        hash:    int,  // pub_hash (u8) stored as int
    }

    // A Groups-tab entry — either a true channel or a room server unioned
    // into the same list; `is_room` is the visual-distinction flag (see
    // `ContactRow.is_room`'s doc, in `ui/contact_row.slint`).
    struct ChannelEntry {
        name:    string,
        initial: string,
        preview: string,
        time_str: string,
        unread:  int,
        unread_str: string,
        hash:    int,
        is_room: bool,
    }

    // ── Root screen component ─────────────────────────────────────────────────

    export component ContactListScreenUi inherits Window {
        // Root WindowItem size comes from the platform-set logical frame
        // (`MinimalSoftwareWindow::set_size`). Do not pin 320x240 here: a
        // Window root has no `parent`, and orientation changes must reflow.
        background: Theme.bg-space;

        // ── One-shot screen-entry animation ──
        // `ContactListScreen::new()` (firmware/src/ui/mod.rs::navigate_to_contact_list)
        // constructs a FRESH `ContactListScreenUi` every time the user (re-)enters
        // this screen, so a per-instance `init =>` fade-in fires exactly once on
        // every visit — no Rust wiring needed (same "animate on value-change, not
        // on declared default" mechanic as `splash.rs`'s one-shot choreography, see
        // that module's doc, but self-contained here since this screen's render
        // loop is already ticking continuously by the time it is shown, unlike the
        // boot splash's deferred-start problem). Content starts hidden and fades to
        // fully opaque; `PropertyAnimation::iteration-count` defaults to 1 (not
        // infinite), so it plays once and holds its end state — never a cut-off loop.
        in-out property <float> content_opacity: 0;
        animate content_opacity { duration: 200ms; easing: ease-out; }
        init => { content_opacity = 1; }

        // ── Comet-on-notify trigger ──
        // Retriggerable one-shot, same `play`-property contract as every
        // other `motifs.slint` motion helper (see `CometOnNotify`'s own
        // doc). Rust flips this `false -> true` from `ContactListScreen::
        // maybe_fire_notify` the first time a tab's aggregate unread count
        // genuinely increases while this screen instance is showing; it is
        // deliberately never reset back to `false` from Rust within one
        // instance — `ContactListScreen::new()` builds a FRESH
        // `ContactListScreenUi` every time the user (re-)enters this screen
        // (same fact `content_opacity` above already relies on), so the
        // property's declared `false` default IS the re-arm for the next
        // visit; no explicit reset plumbing needed.
        in-out property <bool> notify_trigger: false;

        in property <[ContactEntry]>  contacts;
        in property <[ChannelEntry]>  channels;
        in-out property <bool>        show_contacts: true;  // true=Contacts (DMs), false=Groups

        // Aggregate unread badges for the tab bar — sum of the per-row `unread`
        // values in `contacts`/`channels` respectively, computed Rust-side in
        // `set_contacts`/`set_channels` so the tab reflects unread state even
        // while the other tab is showing.
        in property <int>    contacts_unread_total;
        in property <string> contacts_unread_str;
        in property <int>    channels_unread_total;
        in property <string> channels_unread_str;

        // Repeater signal-meter reading (ADR-0010): 0 = direct-only,
        // 1..=5 = bars. Pushed by `ContactListScreen::set_signal_level`; see
        // `SignalMeter`'s embedding below.
        in property <int> signal_level: 0;
        // Coarse battery-level bucket (`meshcadet-battery-soc-filtering` /
        // `meshcadet-battery-glanceable-indicator`): 0 = Unknown, 1 =
        // Charging, 2..=4 = Low/Partial/Full. Pushed by
        // `ContactListScreen::set_battery_level`; see `BatteryIndicator`'s
        // embedding below.
        in property <int> battery_level: 0;

        // Trackball-driven row highlight, index into whichever list
        // (contacts/channels) `show_contacts` currently selects. `-1` = no
        // highlight (touch taps a row directly and never sets this — see
        // `UiRuntime::contact_list_selected`'s doc).
        in property <int> selected_index: -1;

        // Row height, in one place. `ContactRow`'s own default is the same
        // 54px, but a composition that changes it MUST also change
        // `scroll_selected_into_view`'s stride, so the two are driven from
        // this single screen-level value instead of being kept in sync by
        // hand. Was a bare `54px` literal in both places before the
        // `ContactRow` extraction.
        in property <length> row_height: 54px;
        // Portrait compositions use taller, full-width rows. Kept separate from
        // `row_height` so the landscape arrangement's numbers (and its scroll
        // stride) are untouched; `scroll_selected_into_view` picks whichever
        // stride matches the live frame.
        in property <length> portrait_row_height: 56px;

        // `true` selects the portrait 240x320 arrangement; `false` keeps the
        // verified T-Deck landscape 320x240 composition byte-identical. See
        // ADR-0018 D1/D2: the frames are transposes, so this is a composition
        // switch, not a responsive branch inside the landscape markup.
        in property <bool> portrait: false;

        callback contact_selected(int);  // emits contact hash
        callback channel_selected(int);  // emits channel hash
        callback settings_pressed;       // settings / PIN-menu entry

        // Scroll `main_flick` so `selected_index`'s row is in view. Called
        // from Rust right after `set_selected_index` — same "Rust drives a
        // public function after a model/property update" pattern as
        // `MessageViewScreenUi.scroll_to_bottom()`. The stride is the row
        // height of the LIVE frame (`row_height` landscape, the taller
        // `portrait_row_height` in portrait), so a composition change cannot
        // leave the highlight scrolled to the wrong row.
        public function scroll_selected_into_view() {
            if selected_index < 0 {
                return;
            }
            main_flick.viewport-y = max(
                min(0px, main_flick.height - main_flick.viewport-height),
                -(selected_index * (root.portrait ? portrait_row_height : row_height)),
            );
        }

        // Touch-coordinate debug overlay text.
        // Empty string in production; set via set_touch_debug() in --features diagnostics builds.
        // Shows raw GT911 coords and transformed logical coords for empirical calibration.
        in property <string> touch_debug;

        // Shared full-window starfield texture, set once by Rust right after
        // construction (`ui::backdrop_asset::shared_backdrop_image()`) — see
        // that module's doc for why this isn't a `SpaceBackdrop` default.

        // Full-window dim starfield backdrop — same z-bottom placement
        // `admin_menu.rs`'s `SpaceBackdrop` doc establishes (declared first,
        // so Slint paints it before every other node below). The tab-bar
        // header already washes itself at `Theme.surface.with-alpha(0.55)`
        // and each unselected `ContactRow` already fills at
        // `Theme.nebula-violet-deep.with-alpha(0.12)` (both predate this
        // change), so no row/header alpha tuning was needed here — this
        // screen already had the translucent-row treatment the settings view
        // established; it was only missing the full-window backdrop layer
        // underneath. The Flickable itself carries no fill, so the backdrop
        // also shows through the blank area below the last row. `source`
        // comes from `backdrop_image` above, not a component default — see
        // `backdrop_asset.rs`.
        SpaceBackdrop { source: @image-url("../../firmware/assets/space/starfield_full.png"); }
        // ── Branded content (header + list) ───────────────────────────────────
        // The header is the only per-orientation composition; the row list is
        // shared and picks its stride/insets from `portrait`. This keeps the
        // landscape list markup exactly where it was (same parent layout, same
        // 36px header, same Flickable) while letting the portrait header stack
        // a 44px StatusBar over a 44px tab bar.
        VerticalLayout {
            // Screen-entry one-shot fade-in — see `content_opacity`'s doc above.
            // Scoped to the branded content only (tab bar + list), NOT the
            // touch-debug overlay below, which is a diagnostics affordance and
            // should stay immediately legible regardless of the animation.
            opacity: content_opacity;

            // ── Tab bar ─────────────────────────────────────────────────────
            // Starfield header motif: baked celestial scenery from the shared motif library,
            // sized down from its native 320x40 to this header's 36px height
            // (components expose `width`/`height` as ordinary overridable
            // defaults — see `motifs.slint`'s own doc). Declared first so it
            // paints BEHIND the tab content (Slint z-orders by declaration
            // order); the outer Rectangle's own fill is dropped to a
            // translucent wash of the same `surface` token so the stars show
            // through while tab-label contrast is unchanged from before.
            if !root.portrait : Rectangle {
                height: 36px;
                background: Theme.surface.with-alpha(0.55);

                Starfield {
                    x: 0px;
                    y: 0px;
                    width: 320px;
                    height: 36px;
                }

                HorizontalLayout {
                    Rectangle {
                        horizontal-stretch: 1.0;
                        background: show_contacts ? Theme.bg-space : transparent;

                        Text {
                            text: "Contacts";
                            font-size: Theme.size-body;
                            color: show_contacts ? Theme.brand-signal : Theme.text-secondary;
                            horizontal-alignment: center;
                            vertical-alignment: center;
                        }
                        // Tab-level unread badge — mirrors the per-row ContactRow
                        // badge styling so a nonzero DM unread count is visible
                        // without switching tabs.
                        if contacts_unread_total > 0 : Rectangle {
                            x: parent.width - 18px;
                            y: 3px;
                            width: 14px;
                            height: 14px;
                            border-radius: 7px;
                            background: Theme.brand-signal;
                            Text {
                                text: contacts_unread_str;
                                font-size: Theme.size-badge;
                                font-weight: 700;
                                color: Theme.text-primary;
                                horizontal-alignment: center;
                                vertical-alignment: center;
                            }
                        }
                        // Active-tab underline (per-side borders aren't a Slint property)
                        Rectangle {
                            y: parent.height - 2px;
                            height: show_contacts ? 2px : 0px;
                            width: parent.width;
                            background: Theme.brand-signal;
                        }
                        TouchArea { clicked => { show_contacts = true; } }
                    }
                    Rectangle {
                        horizontal-stretch: 1.0;
                        background: !show_contacts ? Theme.bg-space : transparent;

                        Text {
                            text: "Groups";
                            font-size: Theme.size-body;
                            color: !show_contacts ? Theme.brand-signal : Theme.text-secondary;
                            horizontal-alignment: center;
                            vertical-alignment: center;
                        }
                        // Tab-level unread badge — see the Contacts tab above.
                        if channels_unread_total > 0 : Rectangle {
                            x: parent.width - 18px;
                            y: 3px;
                            width: 14px;
                            height: 14px;
                            border-radius: 7px;
                            background: Theme.brand-signal;
                            Text {
                                text: channels_unread_str;
                                font-size: Theme.size-badge;
                                font-weight: 700;
                                color: Theme.text-primary;
                                horizontal-alignment: center;
                                vertical-alignment: center;
                            }
                        }
                        // Active-tab underline (per-side borders aren't a Slint property)
                        Rectangle {
                            y: parent.height - 2px;
                            height: !show_contacts ? 2px : 0px;
                            width: parent.width;
                            background: Theme.brand-signal;
                        }
                        TouchArea { clicked => { show_contacts = false; } }
                    }
                    // ── Settings / PIN-menu entry ─────────────────────────────
                    HeaderIconButton {
                        width: 44px;
                        icon: "⚙";
                        clicked => { root.settings_pressed(); }
                    }
                    // Shared `StatusIndicators` cluster (`ui/status_bar.slint`)
                    // — the SAME signal-meter + battery-indicator pair every
                    // titled screen composes inside its `StatusBar`, so this
                    // screen no longer open-codes the pair's two `x:`
                    // expressions. It is declared AFTER the gear button (it
                    // previously sat before it, which read as part of the
                    // "Groups" tab beside it) so both render as the rightmost
                    // header elements, clear of the gear's touch target. The
                    // two tabs' `horizontal-stretch: 1.0` simply divide
                    // whatever width remains after the gear + this slot
                    // evenly, so neither tab's touch target, badge, or
                    // underline position is disturbed beyond a width
                    // recompute.
                    //
                    // # Edge alignment (header-icon-edge-alignment mission)
                    //
                    // Slot widened 36px -> 38px (same "pin the true edge,
                    // extend the OTHER edge to make room" technique
                    // `message_view.rs`'s spacer already established for its
                    // battery-indicator widen): this header has no
                    // `padding-right` of its own, so this Rectangle's right
                    // edge always sits exactly at the header's right edge
                    // regardless of its declared width — widening it only
                    // extends its LEFT edge (2px) further left, at the tabs'
                    // expense (1px off each). The cluster is flush at the
                    // slot's right edge minus the 6px edge-inset every other
                    // in-scope screen uses (`slot.width - self.width - 6px`
                    // = 38 - 32 - 6 = 0 for the pair's own 32px footprint:
                    // 16 + 2 + 14), so nothing bleeds into the gear button's
                    // span to its left.
                    Rectangle {
                        width: 38px; height: 36px;
                        StatusIndicators {
                            height: parent.height;
                            x: parent.width - self.width - 6px;
                            y: (parent.height - self.height) / 2;
                            signal-level: root.signal_level;
                            battery-level: root.battery_level;
                        }
                    }
                }

                // Comet-on-notify sweep — declared last so it draws on top of the
                // tab content, sweeping across the header's bottom 14px
                // band. See `notify_trigger`'s doc above for the trigger
                // contract; `ContactListScreen::maybe_fire_notify` (Rust
                // side) flips it on a genuine new-message unread increase.
                CometOnNotify {
                    x: 0px;
                    y: parent.height - 14px;
                    play: root.notify_trigger;
                }
            }


            // ── Portrait header (240x320, ADR-0018) ─────────────────────────
            // A compact stacked header keeps every touch target at or above
            // the 44px floor: a StatusBar title band (indicators flush right)
            // over a tab bar with the settings gear.
            if root.portrait : VerticalLayout {
                StatusBar {
                    bar-height: 44px;
                    show-back: false;
                    title: "MeshCadet";
                    title-font-size: Theme.size-title;
                    trailing-width: 44px;
                    signal-level: root.signal_level;
                    battery-level: root.battery_level;
                }

                Rectangle {
                    height: 44px;
                    background: Theme.surface.with-alpha(0.55);

                    Starfield {
                        x: 0px;
                        y: 0px;
                        width: parent.width;
                        height: 44px;
                    }

                    HorizontalLayout {
                        Rectangle {
                            horizontal-stretch: 1.0;
                            background: show_contacts ? Theme.bg-space : transparent;

                            Text {
                                text: "Contacts";
                                font-size: Theme.size-body;
                                color: show_contacts ? Theme.brand-signal : Theme.text-secondary;
                                horizontal-alignment: center;
                                vertical-alignment: center;
                            }
                            if contacts_unread_total > 0 : Rectangle {
                                x: parent.width - 18px;
                                y: 6px;
                                width: 14px;
                                height: 14px;
                                border-radius: 7px;
                                background: Theme.brand-signal;
                                Text {
                                    text: contacts_unread_str;
                                    font-size: Theme.size-badge;
                                    font-weight: 700;
                                    color: Theme.text-primary;
                                    horizontal-alignment: center;
                                    vertical-alignment: center;
                                }
                            }
                            Rectangle {
                                y: parent.height - 2px;
                                height: show_contacts ? 2px : 0px;
                                width: parent.width;
                                background: Theme.brand-signal;
                            }
                            TouchArea { clicked => { show_contacts = true; } }
                        }
                        Rectangle {
                            horizontal-stretch: 1.0;
                            background: !show_contacts ? Theme.bg-space : transparent;

                            Text {
                                text: "Groups";
                                font-size: Theme.size-body;
                                color: !show_contacts ? Theme.brand-signal : Theme.text-secondary;
                                horizontal-alignment: center;
                                vertical-alignment: center;
                            }
                            if channels_unread_total > 0 : Rectangle {
                                x: parent.width - 18px;
                                y: 6px;
                                width: 14px;
                                height: 14px;
                                border-radius: 7px;
                                background: Theme.brand-signal;
                                Text {
                                    text: channels_unread_str;
                                    font-size: Theme.size-badge;
                                    font-weight: 700;
                                    color: Theme.text-primary;
                                    horizontal-alignment: center;
                                    vertical-alignment: center;
                                }
                            }
                            Rectangle {
                                y: parent.height - 2px;
                                height: !show_contacts ? 2px : 0px;
                                width: parent.width;
                                background: Theme.brand-signal;
                            }
                            TouchArea { clicked => { show_contacts = false; } }
                        }
                        HeaderIconButton {
                            width: 44px;
                            icon: "⚙";
                            clicked => { root.settings_pressed(); }
                        }
                    }

                    CometOnNotify {
                        x: 0px;
                        y: parent.height - 14px;
                        play: root.notify_trigger;
                    }
                }
            }

            // ── Contacts / Groups list ────────────────────────────────────────
            // One shared Flickable (named so `scroll_selected_into_view` can
            // drive it) with the two row sets as mutually-exclusive conditional
            // children. Landscape rows are the verified 54px T-Deck geometry;
            // portrait rows are full-width 56px rows with 10px insets and a
            // 32px avatar. Every conditional below resolves to the landscape
            // default when `portrait` is false, so the T-Deck composition is
            // unchanged.
            main_flick := Flickable {
                vertical-stretch: 1.0;
                VerticalLayout {
                    if show_contacts : VerticalLayout {
                        for c[i] in contacts : ContactRow {
                            name:       c.name;
                            initial:    c.initial;
                            preview:    c.preview;
                            time_str:   c.time_str;
                            unread:     c.unread;
                            unread_str: c.unread_str;
                            selected:   i == root.selected_index;
                            row-height: root.portrait ? root.portrait_row_height : root.row_height;
                            row-padding-left: root.portrait ? 10px : 12px;
                            row-padding-right: root.portrait ? 10px : 12px;
                            avatar-gap: root.portrait ? 10px : 8px;
                            avatar-size: root.portrait ? 32px : 36px;
                            clicked => { root.contact_selected(c.hash); }
                        }
                    }
                    if !show_contacts : VerticalLayout {
                        for ch[i] in channels : ContactRow {
                            name:       ch.name;
                            initial:    ch.initial;
                            preview:    ch.preview;
                            time_str:   ch.time_str;
                            unread:     ch.unread;
                            unread_str: ch.unread_str;
                            selected:   i == root.selected_index;
                            is_room:    ch.is_room;
                            row-height: root.portrait ? root.portrait_row_height : root.row_height;
                            row-padding-left: root.portrait ? 10px : 12px;
                            row-padding-right: root.portrait ? 10px : 12px;
                            avatar-gap: root.portrait ? 10px : 8px;
                            avatar-size: root.portrait ? 32px : 36px;
                            clicked => { root.channel_selected(ch.hash); }
                        }
                    }
                }
            }
        }

        // ── Touch-coordinate debug overlay ────────────────────────────────────
        // Visible only when touch_debug is non-empty (--features diagnostics builds).
        // Displays "raw(gx,gy) → logical(lx,ly)" in a green bar at the screen bottom.
        // Tap each display corner and verify the logical coords match the expectations
        // in platform.rs::dispatch_touch to confirm (or correct) the rotation transform.
        if touch_debug != "" : Rectangle {
            x: 0;
            y: root.height - 16px;
            width: root.width;
            height: 16px;
            // Diagnostics-only overlay; reuses the frozen `ok` semantic token
            // (success/positive) rather than a bespoke debug hex, per this
            // screen's "no stray hex literals" theming bar.
            background: Theme.ok.with-alpha(0.12);
            Text {
                x: 0;
                y: 0;
                width: root.width;
                height: 16px;
                text: touch_debug;
                font-size: Theme.size-caption;
                color: Theme.ok;
                horizontal-alignment: center;
                vertical-alignment: center;
            }
        }
    }

}

/// One seeded contact row for the promo screenshot.
pub struct PromoContact {
    pub name: &'static str,
    pub initial: &'static str,
    pub preview: &'static str,
    pub time_str: &'static str,
    pub unread: i32,
}

/// One seeded Groups-tab row — a true channel (`is_room: false`) or a
/// room-server contact (`is_room: true`), unioned into the same list and
/// rendered read-only for a room. `is_room` drives `ContactRow`'s
/// avatar-circle color (see this file's copied markup) — the "two entry
/// types visually distinct" acceptance bullet.
pub struct PromoChannel {
    pub name: &'static str,
    pub initial: &'static str,
    pub preview: &'static str,
    pub time_str: &'static str,
    pub unread: i32,
    pub is_room: bool,
}

struct ContactListPromoPlatform {
    window: Rc<MinimalSoftwareWindow>,
    start: Instant,
}

impl Platform for ContactListPromoPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.window.clone())
    }

    fn duration_since_start(&self) -> Duration {
        self.start.elapsed()
    }
}

/// Render rig for the contact-list promo screenshot.
///
/// # Panics
/// Panics if a Slint platform is already installed in this process — see
/// `compose_send.rs::ComposeSendFrame::new`'s identical note. Callers must
/// ensure exactly one [`ContactListPromoFrame::new`] runs per process.
pub struct ContactListPromoFrame {
    window: Rc<MinimalSoftwareWindow>,
    ui: ContactListScreenUi,
    width: u32,
    height: u32,
}

impl ContactListPromoFrame {
    pub fn new() -> Self {
        Self::with_frame(WIDTH, HEIGHT, false)
    }

    /// Build the portrait 240x320 arrangement. The markup is the SAME
    /// `ContactListScreenUi` the T-Deck landscape rig uses; only the
    /// `portrait` composition switch and the window size change. This is the
    /// host-side proof that the portrait composition lays out (there is no
    /// golden baseline for it — the T-Deck baselines are the gate).
    pub fn new_portrait() -> Self {
        Self::with_frame(PORTRAIT_WIDTH, PORTRAIT_HEIGHT, true)
    }

    fn with_frame(width: u32, height: u32, portrait: bool) -> Self {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
        window.set_size(PhysicalSize::new(width, height));
        slint::platform::set_platform(Box::new(ContactListPromoPlatform {
            window: window.clone(),
            start: Instant::now(),
        }))
        .expect("Slint platform already set in this process");
        crate::register_device_font(&window);

        let ui = ContactListScreenUi::new().expect("ContactListScreenUi::new");
        ui.set_portrait(portrait);
        ui.show().expect("ContactListScreenUi::show");

        ContactListPromoFrame {
            window,
            ui,
            width,
            height,
        }
    }

    /// Set the header's repeater signal-meter reading (ADR-0010): 0 =
    /// direct-only ring, 1..=5 = filled-bar count.
    pub fn set_signal_level(&self, bars: i32) {
        self.ui.set_signal_level(bars);
    }

    /// Set the header's coarse battery-level bucket
    /// (`meshcadet-battery-glanceable-indicator`): 0 = Unknown, 1 =
    /// Charging, 2..=5 = Critical/Low/Medium/High.
    pub fn set_battery_level(&self, level: i32) {
        self.ui.set_battery_level(level);
    }

    /// Seed the Contacts tab with `contacts` and compute the aggregate
    /// unread badge the same way `ContactListScreen::set_contacts` does.
    pub fn set_contacts(&self, contacts: &[PromoContact]) {
        let model: VecModel<ContactEntry> = VecModel::default();
        let mut total = 0;
        for c in contacts {
            total += c.unread;
            model.push(ContactEntry {
                name: c.name.into(),
                initial: c.initial.into(),
                preview: c.preview.into(),
                time_str: c.time_str.into(),
                unread: c.unread,
                unread_str: if c.unread > 0 {
                    c.unread.to_string().into()
                } else {
                    "".into()
                },
                hash: 0,
            });
        }
        self.ui.set_contacts(ModelRc::new(model));
        self.ui.set_contacts_unread_total(total);
        self.ui.set_contacts_unread_str(if total > 0 {
            total.to_string().into()
        } else {
            "".into()
        });
        // Empty channels model — the Contacts tab is the one shown.
        self.ui
            .set_channels(ModelRc::new(VecModel::<ChannelEntry>::default()));
        self.ui.set_show_contacts(true);
    }

    /// Seed the Groups tab with `channels` and switch to it — mirrors
    /// `set_contacts` above. A room-server contact renders here alongside
    /// true channels, visually distinguished by `is_room` (see
    /// [`PromoChannel`]'s doc).
    pub fn set_channels(&self, channels: &[PromoChannel]) {
        let model: VecModel<ChannelEntry> = VecModel::default();
        let mut total = 0;
        for c in channels {
            total += c.unread;
            model.push(ChannelEntry {
                name: c.name.into(),
                initial: c.initial.into(),
                preview: c.preview.into(),
                time_str: c.time_str.into(),
                unread: c.unread,
                unread_str: if c.unread > 0 {
                    c.unread.to_string().into()
                } else {
                    "".into()
                },
                hash: 0,
                is_room: c.is_room,
            });
        }
        self.ui.set_channels(ModelRc::new(model));
        self.ui.set_channels_unread_total(total);
        self.ui.set_channels_unread_str(if total > 0 {
            total.to_string().into()
        } else {
            "".into()
        });
        // Empty contacts model — the Groups tab is the one shown.
        self.ui
            .set_contacts(ModelRc::new(VecModel::<ContactEntry>::default()));
        self.ui.set_show_contacts(false);
    }

    /// Advance Slint's animation clock and render one frame.
    pub fn render(&self) -> Vec<Rgb565Pixel> {
        slint::platform::update_timers_and_animations();
        self.window.request_redraw();

        let mut framebuffer = vec![Rgb565Pixel(0); (self.width * self.height) as usize];
        let rendered = self.window.draw_if_needed(|renderer| {
            renderer.render(&mut framebuffer, self.width as usize);
        });
        assert!(
            rendered,
            "contact-list promo frame was not dirty — nothing painted"
        );
        framebuffer
    }
}

impl Default for ContactListPromoFrame {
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
