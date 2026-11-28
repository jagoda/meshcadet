// SPDX-License-Identifier: GPL-3.0-only
//! Contacts / Groups list screen.
//!
//! The primary home screen after provisioning.  Shows two tabs:
//! - **Contacts** — direct message peers (admin-provisioned, sorted by
//!   last-message recency). A role=`room` contact is filtered OUT of this
//!   tab — see [`firmware_core::ui::contact_list::route_contact`].
//! - **Groups** — a UNION of two data stores: provisioned `Channel`s and
//!   role=`room` contacts, rendered as one list. The two kinds are visually
//!   distinct (see `contact_row.slint`'s `is_room` styling) but share
//!   identical unread-badge / new-message notification semantics —
//!   [`ChannelItem::is_room`] is a rendering hint only, never a wire or
//!   provisioning-API identifier.
//!
//! Tapping a contact, channel, or room navigates to [`MessageViewScreen`].
//!
//! Each contact row shows:
//! - Contact display name (provisioned)
//! - Unread badge (count of unread messages)
//! - Last message preview (truncated to ~30 chars)
//! - Relative timestamp ("2m ago", "1h ago")
//!
//! # Full-window starfield backdrop
//!
//! `SpaceBackdrop` (`ui/motifs.slint`) is now the `Window`'s first
//! (z-bottom) child, reversing the earlier "scrolling-content screens
//! excluded from backdrop" call — the same
//! full-window dim starfield `admin_menu.rs` already carries. No row/header
//! alpha tuning was needed here: this screen's tab-bar header
//! (`Theme.surface.with-alpha(0.55)`) and unselected `ContactRow` fill
//! (`Theme.nebula-violet-deep.with-alpha(0.12)`) already predate this
//! change and are already translucent, so the backdrop shows through both
//! without further changes — this screen was only missing the shared
//! full-window layer underneath.
//!
//! # Shared `ContactRow` component
//!
//! The row markup used to be declared inline in this file's `slint!{}` block.
//! It now lives in `ui/contact_row.slint` as an exported component, because a
//! second (PORTRAIT) device frame is being added and the two frames are
//! TRANSPOSES rather than scales — see that file's module doc for the full
//! argument. This screen still owns the composition (tab bar, header, list,
//! debug overlay); it only instantiates `ContactRow` and picks its numbers.
//! Every dimension the component needs defaults to the value hard-coded here
//! before the extraction, so this screen renders byte-identically: the
//! `ui_sim` golden-framebuffer gate passed with NO golden update, and
//! `xtask`'s `verify-screen-markup-drift` guard still binds
//! `ui_sim/src/contact_list_promo.rs`'s markup to this file's. The one
//! number this screen overrides is `row-height` — it is now driven from this
//! screen's own `row_height` property, which is also
//! `scroll_selected_into_view()`'s stride, closing a hand-synced `54px`
//! duplication that predates the extraction.

slint::slint! {
    import { Theme } from "../theme.slint";
    import { ContactRow } from "../contact_row.slint";
    import { Starfield, CometOnNotify, SpaceBackdrop } from "../motifs.slint";
    import { StatusBar, StatusIndicators } from "../status_bar.slint";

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
        in property <image> backdrop_image;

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
        SpaceBackdrop { source: backdrop_image; }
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

// `format_unread_badge`/`unread_total_increased` are pure Rust with no Slint
// dependency — they now live in `firmware_core::ui::contact_list` so their
// tests execute under `cargo test --workspace` (this crate is a detached,
// cross-compiled workspace — see `Cargo.toml`'s doc comment — so a
// `#[cfg(test)]` block written here would type-check but never run).
// `ChannelItem`/`ContactItem` (plain data, no Slint dependency) moved
// alongside them, together with `build_contact_items`/`build_channel_items`
// (the `UiRuntime` list-builders that construct them — see
// `firmware/src/ui/mod.rs`'s `register_contact`/`set_channels`/
// `handle_event`/`handle_trackball_contact_list` call sites); only this
// Slint-backed view wrapper stays. See
// `docs/adr/0005-firmware-core-extraction.md`.
use firmware_core::ui::contact_list::{format_unread_badge, unread_total_increased};
pub use firmware_core::ui::contact_list::{
    build_channel_items, build_contact_items, route_contact, ChannelItem, ContactItem,
    ContactRoute,
};

/// Rust-side wrapper.
pub struct ContactListScreen {
    component: self::ContactListScreenUi,
    // Baselines for the comet-on-notify trigger (see `unread_total_increased`
    // and `maybe_fire_notify` below) — `None` until the first
    // `set_contacts`/`set_channels` call on THIS instance records one.
    // `Cell`, not a plain field, because every method here takes `&self`
    // (the Slint component handle itself is shared this way throughout this
    // file) — interior mutability is required to update it.
    prev_contacts_unread: std::cell::Cell<Option<i32>>,
    prev_channels_unread: std::cell::Cell<Option<i32>>,
}

impl ContactListScreen {
    pub fn new() -> anyhow::Result<Self> {
        let component = self::ContactListScreenUi::new()
            .map_err(|e| anyhow::anyhow!("slint component init: {:?}", e))?;
        component.set_backdrop_image(crate::ui::backdrop_asset::shared_backdrop_image());
        component.show()
            .map_err(|e| anyhow::anyhow!("slint window show: {:?}", e))?;
        Ok(ContactListScreen {
            component,
            prev_contacts_unread: std::cell::Cell::new(None),
            prev_channels_unread: std::cell::Cell::new(None),
        })
    }

    /// Fire the shared header `CometOnNotify` one-shot (see
    /// `notify_trigger`'s doc in the markup above) iff `total` is a genuine
    /// increase over `baseline`'s last-observed value, then update the
    /// baseline unconditionally. `motifs.slint`'s `CometOnNotify` only
    /// animates on a `false -> true` VALUE CHANGE — since `notify_trigger`
    /// starts `false` and this method only ever writes `true`, calling it
    /// again while already `true` (a second increase before the screen is
    /// next re-mounted) is a harmless no-op write, not a re-fire; the next
    /// visible sweep waits for a fresh screen instance (see
    /// `ContactListScreen::new`'s doc note on `content_opacity`).
    fn maybe_fire_notify(&self, baseline: &std::cell::Cell<Option<i32>>, total: i32) {
        if unread_total_increased(baseline.get(), total) {
            self.component.set_notify_trigger(true);
        }
        baseline.set(Some(total));
    }

    /// Select the portrait 240x320 composition (`true`) or the T-Deck's
    /// landscape 320x240 composition (`false`). See `portrait`'s property doc
    /// in the markup above and `firmware_core::ui::orientation` for the board
    /// policy that decides it.
    pub fn set_portrait(&self, portrait: bool) {
        self.component.set_portrait(portrait);
    }

    /// Push a fresh repeater signal-meter reading (ADR-0010) into the
    /// header's `SignalMeter` — see `GpsStatusScreen::set_signal_level`'s
    /// identical doc for the `bars` contract.
    pub fn set_signal_level(&self, bars: i32) {
        self.component.set_signal_level(bars);
    }

    /// Push a fresh coarse battery-level bucket into the header's
    /// `BatteryIndicator` — see `GpsStatusScreen::set_battery_level`'s
    /// identical doc for the `level` contract.
    pub fn set_battery_level(&self, level: i32) {
        self.component.set_battery_level(level);
    }

    /// Replace the full contact list model.
    pub fn set_contacts(&self, contacts: &[ContactItem]) {
        let model: slint::VecModel<ContactEntry> = slint::VecModel::default();
        let mut total: i32 = 0;
        for c in contacts {
            let initial = c.name.chars().next()
                .map(|ch| ch.to_uppercase().to_string())
                .unwrap_or_default();
            let unread_str = format_unread_badge(c.unread);
            total += c.unread;
            model.push(ContactEntry {
                name:       c.name.clone().into(),
                initial:    initial.into(),
                preview:    c.preview.clone().into(),
                time_str:   c.time_str.clone().into(),
                unread:     c.unread,
                unread_str: unread_str.into(),
                hash:       c.hash as i32,
            });
        }
        self.component.set_contacts(slint::ModelRc::new(model));
        // Aggregate badge for the "Contacts" tab.
        self.component.set_contacts_unread_total(total);
        self.component.set_contacts_unread_str(format_unread_badge(total).into());
        // Comet-on-notify — see `maybe_fire_notify`'s doc.
        self.maybe_fire_notify(&self.prev_contacts_unread, total);
    }

    /// Replace the full Groups list model — the union of true channels and
    /// role=`room` contacts (see [`ChannelItem::is_room`]'s doc).
    pub fn set_channels(&self, channels: &[ChannelItem]) {
        let model: slint::VecModel<ChannelEntry> = slint::VecModel::default();
        let mut total: i32 = 0;
        for ch in channels {
            let initial = ch.name.chars().next()
                .map(|c| c.to_uppercase().to_string())
                .unwrap_or_default();
            let unread_str = format_unread_badge(ch.unread);
            total += ch.unread;
            model.push(ChannelEntry {
                name:       ch.name.clone().into(),
                initial:    initial.into(),
                preview:    ch.preview.clone().into(),
                time_str:   ch.time_str.clone().into(),
                unread:     ch.unread,
                unread_str: unread_str.into(),
                hash:       ch.hash as i32,
                is_room:    ch.is_room,
            });
        }
        self.component.set_channels(slint::ModelRc::new(model));
        // Aggregate badge for the "Groups" tab.
        self.component.set_channels_unread_total(total);
        self.component.set_channels_unread_str(format_unread_badge(total).into());
        // Comet-on-notify — see `maybe_fire_notify`'s doc.
        self.maybe_fire_notify(&self.prev_channels_unread, total);
    }

    /// Move the trackball highlight to `idx` (row index within whichever tab
    /// — contacts or channels — is currently visible; `-1` clears it) and
    /// scroll it into view. The caller (`UiRuntime::handle_trackball_contact_list`)
    /// owns clamping `idx` to the current list length.
    pub fn set_selected_index(&self, idx: i32) {
        self.component.set_selected_index(idx);
        self.component.invoke_scroll_selected_into_view();
    }

    /// Which tab is currently visible: `true` = Contacts (DMs), `false` =
    /// Groups. Read by the trackball handler to know which list
    /// `selected_index` indexes into.
    pub fn show_contacts(&self) -> bool {
        self.component.get_show_contacts()
    }

    /// Fire the `contact_selected` callback exactly as a tap on row `hash`
    /// would — used by the trackball Click handler so both input paths funnel
    /// through the same navigation logic.
    pub fn invoke_contact_selected(&self, hash: u8) {
        self.component.invoke_contact_selected(hash as i32);
    }

    /// Fire the `channel_selected` callback exactly as a tap on row `hash`
    /// would — see [`Self::invoke_contact_selected`].
    pub fn invoke_channel_selected(&self, hash: u8) {
        self.component.invoke_channel_selected(hash as i32);
    }

    /// Set callback for when a contact row is tapped.
    pub fn on_contact_selected(&self, cb: impl Fn(u8) + 'static) {
        self.component.on_contact_selected(move |hash| cb(hash as u8));
    }

    /// Set callback for when a channel row is tapped.
    pub fn on_channel_selected(&self, cb: impl Fn(u8) + 'static) {
        self.component.on_channel_selected(move |hash| cb(hash as u8));
    }

    /// Set callback for when the settings gear icon is tapped.
    ///
    /// The UI runtime uses this to navigate to the PIN-entry screen
    /// (`pin_menu::verify_pin` → admin settings menu).
    pub fn on_settings_pressed(&self, cb: impl Fn() + 'static) {
        self.component.on_settings_pressed(cb);
    }

    /// Update the touch-coordinate debug overlay.
    ///
    /// Formats both raw GT911 coords and transformed Slint logical coords into a
    /// one-line string shown in the green bar at the screen bottom.
    ///
    /// Only available with `--features diagnostics`; compiled out of production.
    #[cfg(feature = "diagnostics")]
    pub fn set_touch_debug(&self, raw: (u16, u16), logical: (i32, i32)) {
        let s = format!(
            "raw({},{}) \u{2192} logical({},{})",
            raw.0, raw.1, logical.0, logical.1,
        );
        self.component.set_touch_debug(s.into());
    }

    /// Re-attach this (already-constructed) component as the window's
    /// current one — see `message_view.rs`'s identical `show()` doc for the
    /// screen-lock D3 retained-overlay rationale.
    pub fn show(&self) { self.component.show().ok(); }
    pub fn hide(&self) { self.component.hide().ok(); }
}

// `format_unread_badge`/`unread_total_increased`'s tests moved to
// `firmware-core/src/ui/contact_list.rs` alongside the functions — see this
// file's module-level move note above.
