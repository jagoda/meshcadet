// SPDX-License-Identifier: GPL-3.0-only
//! Host-native render rig producing the promotional landing-page screenshot
//! of the compose screen (`site/index.html`'s screenshots gallery).
//!
//! Same rationale as `contact_list_promo.rs`'s module doc: `firmware/src/ui/
//! screens/compose.rs` cannot itself be compiled on the host, so this
//! module copies `ComposeScreenUi`'s markup VERBATIM in full — header,
//! draft text area, action bar, Send button + `RocketOnSend` — because the
//! deliverable is a promotional screenshot of the REAL screen. The emoji
//! picker overlay and autocomplete bar markup are copied too (referenced by
//! the root component) but are never opened for this screenshot — a clean,
//! populated draft-in-progress is the compelling shot, not the picker
//! overlay. Imports the REAL `theme.slint` / `motifs.slint` by relative
//! path (not forked token values or re-derived components), and the header
//! band is the shared `StatusBar` from `firmware/src/ui/status_bar.slint` —
//! the same file `compose.rs` composes.
//!
//! Captures the Send button ARMED (star-gold, draft populated) with the
//! rocket mid-flight — same "capture mid-flight so the render shows
//! motion, not just a settled/empty end state" choice
//! `compose_send_render.rs` makes; see that module's doc for the full
//! two-render technique this mirrors.
//!
//! Slint enforces a process-wide `Platform` singleton, so this module's
//! render entry point must never run in the same process as any other
//! `ui_sim` render rig.
//!
//! # Known, deliberate residual drift (site-screenshot-refresh audit,
//! 2026-08-23)
//!
//! `EmojiPickerGrid`'s cells still render `cell.codepoint_str` as bitmap-font
//! `Text`, whereas the real screen's cells (`meshcadet-emoji-picker-color-
//! cells`) render a decoded color `Image` (`EmojiCell.emoji_image`, built
//! from `firmware/build_emoji_color.rs`'s TTF-parse + NeuQuant-quantize
//! pipeline, `include!`-d via `firmware/src/ui/emoji_color.rs`). That
//! pipeline is firmware-build-only (ESP-IDF build script, TTF asset,
//! palette-quantization host tool) with no path onto this host-native
//! `ui_sim` crate today, and porting it is a body of work in its own right
//! — out of scope for a screenshot-fidelity pass. It does not affect this
//! rig's actual screenshot output: the picker is never opened for this
//! capture (`picker_open` stays `false` — see below), so the divergent cell
//! markup is never rendered into the PNG. Flagged here as a still-open
//! `ui_sim::contact_list_promo`-style "verbatim copy" gap for a future,
//! dedicated mission; the `read_only` (Phase B) property/banner/Send-button
//! gating below WAS reconciled this pass (was previously missing from this
//! file entirely).

use std::rc::Rc;
use std::time::{Duration, Instant};

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType, Rgb565Pixel};
use slint::platform::{Platform, PlatformError, WindowAdapter};
use slint::{ModelRc, PhysicalSize, VecModel};

pub const WIDTH: u32 = 320;
pub const HEIGHT: u32 = 240;

slint::slint! {
    import { Theme } from "../../firmware/src/ui/theme.slint";
    import { RocketOnSend, SpaceBackdrop } from "../../firmware/src/ui/motifs.slint";
    import { StatusBar } from "../../firmware/src/ui/status_bar.slint";

    // ── Emoji picker overlay ──────────────────────────────────────────────────

    struct EmojiCell {
        codepoint_str: string,  // UTF-8 char as string — inserted into the draft on tap
        label:         string,
        // Color raster for this cell (`ui/emoji_color.rs`'s build-time-
        // generated, palette-indexed picker art — see
        // `meshcadet-emoji-picker-color-cells`). Cells render this `Image`
        // now, not `codepoint_str` as `Text`; `codepoint_str` is unchanged
        // and still what gets inserted into the draft on tap — this is a
        // presentation-only swap, no wire-format change.
    }

    // ── Category tabs (meshcadet-emoji-picker-expansion) ───────────────────
    //
    // `protocol::emoji::EMOJI_TABLE` grew from 40 to 96 entries (6
    // categories x 16 — campaign D1). Rather than filter a single flat
    // array in Slint (which has no array-filter primitive that would keep
    // the GridLayout's `col`/`row` indices contiguous for a subset), Rust
    // splits `EMOJI_TABLE` into 6 fixed per-category models ONCE at
    // construction (`ComposeScreen::new`, below) and hands each its own
    // property. Which one is shown is then PURE Slint-local state
    // (`active_category`, exactly like this screen's existing
    // `picker_open` toggle) — no Rust round-trip needed on tab tap.
    component EmojiPickerGrid {
        in property <[EmojiCell]> faces_cells;
        in property <[EmojiCell]> gestures_cells;
        in property <[EmojiCell]> hearts_cells;
        in property <[EmojiCell]> nature_cells;
        in property <[EmojiCell]> fun_cells;
        in property <[EmojiCell]> objects_cells;
        // Tab labels, in the same order as the 6 properties above —
        // populated once from `protocol::emoji::EMOJI_CATEGORIES` so the
        // tab row's text never hand-duplicates that list.
        in property <[string]> category_names;
        in-out property <int> active_category: 0;
        callback emoji_selected(string);

        width:  320px;
        height: 164px;

        // One-shot reveal fade — the overlay's own "screen entry" per the
        // theme's animation language (module: `theme.slint`'s doc).
        // `reveal_opacity` is declared at its
        // hidden (0) default; `init` fires exactly once per mount (this
        // component is created/destroyed by the `if picker_open` conditional
        // in `ComposeScreenUi` below, so it re-fires — and re-fades-in — every
        // time the picker opens) and writes the settled (1.0) value, which is
        // the change that triggers `animate` below. Same deferred-write
        // mechanism as `splash.rs`'s `start_animation`, but self-contained in
        // Slint since there is no boot-bring-up gap here to defer past: the
        // dispatcher's `step()` loop is already ticking every frame by the
        // time a screen is interactively navigated to.
        in-out property <float> reveal_opacity: 0;
        animate reveal_opacity { duration: 200ms; easing: ease-out; }
        init => { self.reveal_opacity = 1.0; }
        opacity: reveal_opacity;

        // Opaque backdrop (background isn't a property of the implicit root)
        Rectangle { background: Theme.surface; }

        // The active category's cells — a ternary chain over the 6 fixed
        // properties above, keyed by `active_category` (0..=5, matching
        // `category_names`'/`EMOJI_CATEGORIES`' order).
        property <[EmojiCell]> active_cells:
            active_category == 0 ? faces_cells :
            active_category == 1 ? gestures_cells :
            active_category == 2 ? hearts_cells :
            active_category == 3 ? nature_cells :
            active_category == 4 ? fun_cells :
            objects_cells;

        // Category tab row — fixed 24px strip along the top (matching this
        // screen's other fixed-height chrome strips: autocomplete bar
        // 32px, action bar 40px). Purely local state: tapping a tab only
        // ever changes `active_category`, which `active_cells` above
        // reacts to — same "Slint owns UI-only state" pattern as
        // `picker_open`.
        Rectangle {
            x: 0px; y: 0px;
            width: parent.width;
            height: 24px;
            HorizontalLayout {
                padding: 2px;
                spacing: 2px;
                for name[i] in category_names : Rectangle {
                    horizontal-stretch: 1.0;
                    background: (i == root.active_category) ? Theme.brand-signal : Theme.surface-raised;
                    animate background { duration: 100ms; easing: ease-out; }
                    border-radius: 4px;
                    Text {
                        text: name;
                        font-size: Theme.size-meta; // 10px
                        color: (i == root.active_category) ? Theme.bg-space : Theme.text-secondary;
                        horizontal-alignment: center;
                        vertical-alignment: center;
                    }
                    tab_touch := TouchArea {
                        width: parent.width;
                        height: parent.height;
                        clicked => { root.active_category = i; }
                    }
                }
            }
        }

        // Cell grid for the active category. 5 columns; up to 16 cells (4
        // rows) per category — natural content height 4*36 + 3*2 + 2*4 =
        // 158px, taller than the 140px visible under the 24px tab strip
        // (164px - 24px), so the SAME Flickable-wrapped-GridLayout
        // technique the pre-tabs 40-cell/8-row picker used remains
        // necessary and is kept unchanged: an EXPLICIT width/height on the
        // Flickable (rather than leaving it to default-fill, which the
        // compiler's `flickable` pass would instead resolve by growing the
        // Flickable itself to the content's preferred size — see
        // i-slint-compiler's `passes/flickable.rs::fixup_geometry`, which
        // only forwards a content-driven height when the Flickable has no
        // explicit height binding of its own) keeps the *visible* viewport
        // pinned at 140px, while `viewport-height` auto-binds to the active
        // category's own full natural content height — so every one of its
        // cells stays reachable by touch-scroll, same guarantee the
        // original BUG FIX (see this file's module doc) established for
        // the flat 40-cell grid, re-verified for the 96-entry/6-tab shape
        // (not just assumed to scale) by
        // `ui_sim/tests/compose_picker_categories.rs`.
        Flickable {
            x: 0px; y: 24px;
            width: parent.width;
            height: parent.height - 24px;

            GridLayout {
                padding: 4px;
                spacing: 2px;

                for cell[i] in active_cells : Rectangle {
                    col: mod(i, 5);
                    row: floor(i / 5);
                    width: 58px;
                    height: 36px;
                    background: emoji_touch.has-hover ? Theme.select : transparent;
                    animate background { duration: 100ms; easing: ease-out; }
                    border-radius: 6px;

                    // Color raster (`meshcadet-emoji-picker-color-cells`) —
                    // replaces the mono bitmap-font `Text` this cell used to
                    // render. `width`/`height` match the font-rendered
                    // predecessor's `Theme.icon-lg` (20px) box exactly, so
                    // this is a same-footprint swap within the unchanged
                    // 58x36 cell, not a re-layout. `image-fit: contain`
                    // rather than `fill`: every source raster is generated
                    // square (`build_emoji_color.rs`'s `CELL_PX`x`CELL_PX`),
                    // so `contain` is a no-op for aspect ratio today, but
                    // guards against distortion if that ever changes.
                    Text {
                        text: cell.codepoint_str;
                        font-size: Theme.icon-lg;
                        horizontal-alignment: center;
                        vertical-alignment: center;
                    }

                    emoji_touch := TouchArea {
                        width: parent.width;
                        height: parent.height;
                        clicked => { root.emoji_selected(cell.codepoint_str); }
                    }
                }
            }
        }
    }

    // ── Shortcode autocomplete bar ─────────────────────────────────────────────

    struct AutocompleteEntry {
        shortcode: string,
        emoji_str: string,
    }

    component AutocompleteBar {
        in property <[AutocompleteEntry]> entries;
        in property <bool> visible_bar;
        callback selected(string, string);  // (shortcode, emoji_str)

        height: visible_bar ? 32px : 0px;
        // One-shot slide per the theme's animation language: this bar is
        // always mounted (only its `height` toggles), so — unlike
        // `EmojiPickerGrid`'s mount/unmount reveal above — a direct `animate`
        // on the live `visible_bar`-driven binding is enough; no deferred
        // `init` write needed.
        animate height { duration: 150ms; easing: ease-out; }

        Rectangle {
            clip: true;
            HorizontalLayout {
            spacing: 2px;
            padding: 2px;
            for e in entries : Rectangle {
                background: bar_touch.has-hover ? Theme.select : Theme.surface;
                animate background { duration: 100ms; easing: ease-out; }
                border-radius: 6px;
                min-width: 60px;
                HorizontalLayout {
                    spacing: 4px;
                    padding-left: 6px;
                    padding-right: 6px;
                    Text {
                        text: e.emoji_str;
                        font-size: Theme.size-title; // 16px
                        vertical-alignment: center;
                    }
                    Text {
                        text: ":" + e.shortcode + ":";
                        font-size: Theme.size-meta; // 10px
                        color: Theme.text-secondary;
                        vertical-alignment: center;
                    }
                }
                bar_touch := TouchArea {
                    clicked => { root.selected(e.shortcode, e.emoji_str); }
                }
            }
            }
        }
    }

    // ── Main compose screen ───────────────────────────────────────────────────

    export component ComposeScreenUi inherits Window {
        // Root WindowItem size comes from the platform-set logical frame
        // (`MinimalSoftwareWindow::set_size`). Do not pin 320x240 here: a
        // Window root has no `parent`, and orientation changes must reflow.
        background: Theme.bg-space;

        // Physical keyboard is the only text-entry path (no on-screen keyboard).
        // Forward window focus to the draft input so key events injected via
        // `dispatch_key` land in the TextInput as soon as the screen is shown.
        forward-focus: draft_input;

        in property <string>            to_name;
        in property <[EmojiCell]>       faces_cells;
        in property <[EmojiCell]>       gestures_cells;
        in property <[EmojiCell]>       hearts_cells;
        in property <[EmojiCell]>       nature_cells;
        in property <[EmojiCell]>       fun_cells;
        in property <[EmojiCell]>       objects_cells;
        in property <[string]>          category_names;
        in property <[AutocompleteEntry]> completions;
        in-out property <string>        draft;         // two-way bound to TextInput
        in-out property <bool>          picker_open: false;
        in-out property <bool>          show_completions: false;
        // Repeater signal-meter reading (ADR-0010): 0 = direct-only,
        // 1..=5 = bars. Pushed by `ComposeScreen::set_signal_level`; see
        // `SignalMeter`'s embedding below.
        in property <int>               signal_level: 0;
        // Coarse battery-level bucket (`meshcadet-battery-soc-filtering` /
        // `meshcadet-battery-glanceable-indicator`): 0 = Unknown, 1 =
        // Charging, 2..=4 = Low/Partial/Full. Pushed by
        // `ComposeScreen::set_battery_level`; see `BatteryIndicator`'s
        // embedding below.
        in property <int>               battery_level: 0;
        // Shared full-window starfield texture, set once by Rust right after
        // construction (`ui::backdrop_asset::shared_backdrop_image()`) — see
        // that module's doc for why this isn't a `SpaceBackdrop` default.

        // Phase B (`meshcadet-room-firmware-post-and-notify`): a room this
        // session can't post to (GUEST/READ_ONLY permission) sets this and
        // gets BOTH a disabled Send button AND a read-only draft area — the
        // server silently drops a sub-ReadWrite post (no ACK, no error), so
        // this screen must never let the user believe a tap here does
        // anything. `false` for every non-room conversation (DM/channel),
        // set by `ComposeScreen::set_read_only` from `navigate_to_compose`.
        in property <bool>              read_only: false;

        // Drives the Send button's `RocketOnSend` one-shot (see module doc's
        // "Outer-space theme" section) — flipped `true` in the Send button's
        // own `clicked` handler below, and auto-reset back to `false` by the
        // sibling `Timer` once the fired-state animation has settled.
        in-out property <bool>          rocket_trigger: false;

        // BUG FIX:
        // `ui/mod.rs` now defers the Compose → MessageView navigation ~450ms
        // past the Send tap so `RocketOnSend`'s one-shot has time to render
        // before this screen is torn down (see that file's
        // `deferred_message_view_nav_at_ms` doc). That means this screen —
        // and its Send button — stays live and (absent this flag) still
        // tappable for the whole deferred window; without a guard a second
        // tap in that window would re-fire `send_pressed` and queue a
        // duplicate send of the same draft. `sent` latches `true` on the
        // first tap and gates both the button's `enabled` state and the
        // `clicked` handler below; never reset back to `false` because this
        // screen is always freshly constructed on the next
        // `navigate_to_compose` (see the `ComposeScreen` NOTE below on why
        // there's no `clear_draft`), so a fresh instance already starts with
        // `sent: false`.
        in-out property <bool>          sent: false;

        callback back_pressed;
        callback send_pressed(string);      // sends the draft text
        callback emoji_chosen(string);      // inserts a codepoint into draft
        callback draft_changed(string);     // notifies Rust of text change (for autocomplete)

        // Move the text cursor to the end of whatever `draft` currently holds.
        // Called from Rust right after `set_draft` seeds a keypress-to-write
        // character (see `navigate_to_compose` in `ui/mod.rs`) — assigning
        // `draft`/`text` programmatically does not itself move the TextInput's
        // cursor, so without this the seeded character is left BEFORE the
        // cursor and continued typing prepends ahead of it instead of
        // appending after it. `set-selection-offsets` clamps any out-of-range
        // byte offset to the text's length (see Slint's `safe_byte_offset`),
        // so an oversized sentinel always lands exactly at the end regardless
        // of the seeded text's byte length. Same "Rust drives a public
        // function after a property update" pattern as
        // `ContactListScreenUi.scroll_selected_into_view()`.
        public function move_cursor_to_end() {
            draft_input.set-selection-offsets(2147483647, 2147483647);
        }

        // Auto-reset for `rocket_trigger` (see module doc + Send button
        // below). `running` is bound to the trigger itself: arming the
        // trigger starts the timer, and the instant it fires and clears the
        // trigger back to `false`, `running` follows it back to `false` too
        // — a self-disabling one-shot, no separate "armed" bookkeeping
        // needed. 500ms comfortably clears `RocketOnSend`'s 400ms
        // arc-up+fade duration before quietly resetting the rocket back to
        // its rest position, off the user's attention by the time the
        // reverse transition plays.
        Timer {
            interval: 500ms;
            running: root.rocket_trigger;
            triggered => { root.rocket_trigger = false; }
        }

        // Full-window dim starfield backdrop — same z-bottom placement
        // `admin_menu.rs`'s `SpaceBackdrop` doc establishes, declared first
        // so it paints behind the header, the draft text area, and the
        // action bar (Send button) below. The draft area's own background
        // is switched to `transparent` and the action bar's to a
        // translucent wash (see those Rectangles below) so the backdrop
        // shows behind AND below the Send button too, by deliberate design
        // — matching the settings view's reference
        // treatment of transparent content over this shared backdrop.
        // `source` comes from `backdrop_image` above, not a component
        // default — see `backdrop_asset.rs`.
        SpaceBackdrop { source: @image-url("../../firmware/assets/space/starfield_full.png"); }

        VerticalLayout {
            // ── Header bar ─────────────────────────────────────────────────
            // Shared `StatusBar` (`ui/status_bar.slint`) — extracted so a
            // portrait frame can compose the same band with different
            // numbers instead of forking this markup. Every value below is
            // this screen's pre-extraction one, so the band renders
            // byte-identically; the band/edge-alignment rationale that used
            // to live in comments here now lives in that component's module
            // doc.
            //
            // This screen's own choices: the "To: <name>" line is a
            // label+value header rather than a page title, so it reads
            // left-aligned (`title-centered: false`) at `Theme.size-body` /
            // weight 400 instead of the title convention's 14px/600; and its
            // trailing 36px slot is sized for the indicator pair alone —
            // there is no centred title here for a wider spacer to balance.
            StatusBar {
                title: "To: " + to_name;
                title-centered: false;
                title-font-size: Theme.size-body;
                title-font-weight: 400;
                back-width: 44px;
                trailing-width: 36px;
                signal-level: root.signal_level;
                battery-level: root.battery_level;
                back_pressed => { root.back_pressed(); }
            }

            // ── Autocomplete bar (appears when typing :shortcode) ───────────
            AutocompleteBar {
                entries: completions;
                visible_bar: show_completions;
                selected(sc, em) => {
                    root.draft += em;
                }
            }

            // ── Draft text area ─────────────────────────────────────────────
            // Fill switched from opaque `Theme.bg-space` to `transparent` —
            // same bare `transparent` fill the settings view's `ToggleRow`/
            // `NavRow` rest-state uses over their shared `SpaceBackdrop`, so
            // the starfield shows directly behind the typed draft text.
            Rectangle {
                background: transparent;
                vertical-stretch: 1.0;

                // `padding` has no effect on a plain `Rectangle` (it's not a
                // layout element) — the 8px inset needs an actual layout
                // wrapper around the single child to take effect.
                VerticalLayout {
                    padding: 8px;
                    spacing: 4px;

                    // Read-only indicator (Phase B) — a plain, always-in-
                    // flow banner (not an overlay) so it never obscures the
                    // draft/emoji-picker geometry below; `warn` is this
                    // theme's own "caution / needs-attention state" token,
                    // an exact fit for "you can look, you can't post here".
                    // `size-preview` (11px), not `size-meta` (10px): 11px is
                    // one of `gen_emoji_font.c`'s curated `EMOJI_SIZES`, so
                    // the leading 🔒 glyph actually rasterises here — 10px is
                    // NOT in that set, which would silently ship a BLANK lock
                    // glyph on real hardware (the exact failure mode
                    // `gen_emoji_font.c`'s own module doc calls out; the host
                    // glyph-coverage harness can't catch a Theme-token
                    // font-size indirection like this one, so this is a
                    // by-inspection fix, not a harness-driven one).
                    if read_only : Text {
                        text: "🔒 Read-only — you can't post in this room";
                        font-size: Theme.size-preview;
                        color: Theme.warn;
                        wrap: word-wrap;
                    }

                    // `single-line: false` + `wrap: word-wrap` keep long typed text
                    // auto-wrapping across multiple visual lines, but this TextInput
                    // never sees a Return/Enter key at all: `UiRuntime::step()`
                    // (firmware/src/ui/mod.rs) intercepts the Return byte from the
                    // physical keyboard BEFORE dispatching into Slint and triggers
                    // Send instead (this mesh
                    // device's short messages don't need literal multi-line entry,
                    // so Return-inserts-newline is superseded outright rather than
                    // left reachable through some other path). Nothing here needs
                    // to special-case Return; the interception happens upstream.
                    //
                    // `read-only: root.read_only` (Phase B) uses Slint's own
                    // built-in `TextInput.read-only` property — a read-only
                    // room's draft area rejects edits outright, on top of
                    // the Send button's own `enabled` gate below.
                    draft_input := TextInput {
                        text <=> draft;
                        font-size: Theme.size-body-lg;
                        color: Theme.text-primary;
                        wrap: word-wrap;
                        single-line: false;
                        read-only: root.read_only;
                        init => { self.focus(); }
                        edited => { root.draft_changed(self.text); }
                    }
                }
            }

            // ── Action bar ──────────────────────────────────────────────────
            // Fill switched from opaque `Theme.surface` to the same
            // translucent wash `contact_list.rs`'s header uses — so the
            // backdrop shows behind AND below the Send button, by deliberate
            // design. Both child buttons (emoji
            // picker toggle, Send) keep their own opaque pill fills,
            // unchanged, so tap-target contrast is unaffected.
            Rectangle {
                height: 40px;
                background: Theme.surface.with-alpha(0.55);
                HorizontalLayout {
                    padding: 6px;
                    spacing: 8px;
                    alignment: center;

                    // Emoji picker toggle
                    Rectangle {
                        width: 36px; height: 28px;
                        background: picker_open ? Theme.brand-signal : Theme.surface-raised;
                        // Subtle one-shot feedback transition on toggle — the
                        // theme's animation language applied to interactive
                        // state, not a screen entry (see EmojiPickerGrid above
                        // for that case).
                        animate background { duration: 120ms; easing: ease-out; }
                        border-radius: 8px;
                        Text {
                            text: "😀";
                            font-size: Theme.icon-sm; // 18px
                            // `star-gold` — a warm accent distinct from this
                            // bar's cyan (`brand-signal`) toggle-state fill,
                            // giving the picker-toggle glyph its own intended
                            // color now that the emoji face rasterises solid
                            // ink instead of washed-out gray (mono-glyph-
                            // legibility mission). Isolated in its own Text
                            // already — no split needed.
                            color: Theme.star-gold;
                            horizontal-alignment: center;
                            vertical-alignment: center;
                        }
                        TouchArea {
                            width: parent.width;
                            height: parent.height;
                            clicked => { picker_open = !picker_open; }
                        }
                    }

                    // Spacer
                    Rectangle { horizontal-stretch: 1.0; }

                    // Send button — `star-gold` affordance + rocket-on-send
                    // (see module doc's "Outer-space theme" section). Phase
                    // B: `read_only` forces the idle (`surface-raised`)
                    // look regardless of draft content — same visual as "no
                    // draft yet", so a read-only room never shows the
                    // "armed" affordance for a send that can't happen.
                    Rectangle {
                        width: 80px; height: 28px;
                        background: (draft != "" && !read_only) ? Theme.star-gold : Theme.surface-raised;
                        animate background { duration: 120ms; easing: ease-out; }
                        border-radius: 14px;
                        Text {
                            text: "📤 Send";
                            font-size: Theme.size-body; font-weight: 600;
                            color: (draft != "" && !read_only) ? Theme.bg-space : Theme.text-secondary;
                            animate color { duration: 120ms; easing: ease-out; }
                            horizontal-alignment: center;
                            vertical-alignment: center;
                        }
                        TouchArea {
                            width: parent.width;
                            height: parent.height;
                            // `!root.sent` — see that property's doc above:
                            // this screen now outlives the send tap by the
                            // deferred nav window, so the button must stop
                            // reacting after the first tap or a second tap
                            // would queue a duplicate send. `!root.read_only`
                            // is Phase B's gate — never send from a room the
                            // server would silently drop the post from.
                            enabled: draft != "" && !root.sent && !root.read_only;
                            clicked => {
                                root.sent = true;
                                root.send_pressed(draft);
                                root.rocket_trigger = true;
                            }
                        }

                        // Floats above the button on its own explicit x/y —
                        // does not perturb this Rectangle's fixed 80x28 size
                        // or the action bar's HorizontalLayout flow.
                        RocketOnSend {
                            x: parent.width / 2 - self.width / 2;
                            y: -20px;
                            play: root.rocket_trigger;
                        }
                    }
                }
            }

            // ── Emoji picker overlay (overlays rest of screen when open) ────
            if picker_open : EmojiPickerGrid {
                faces_cells: faces_cells;
                gestures_cells: gestures_cells;
                hearts_cells: hearts_cells;
                nature_cells: nature_cells;
                fun_cells: fun_cells;
                objects_cells: objects_cells;
                category_names: category_names;
                height: 164px;
                emoji_selected(cp) => {
                    // `root.draft += cp` assigns `draft`/the two-way-bound
                    // `draft_input.text` programmatically — same mechanism as
                    // `set_draft` in `navigate_to_compose` (see the module-doc
                    // BUG FIXes section) — which does NOT move the
                    // `TextInput`'s cursor. Left alone, the cursor stays at
                    // wherever it was before the insert (typically right
                    // before the newly appended codepoint), so continued
                    // typing would land ahead of the just-picked emoji instead
                    // of after it. The `+=` always appends at the very end of
                    // `draft` (there is no mid-draft insertion path here), so
                    // "after the inserted emoji" and "end of draft" coincide —
                    // `move_cursor_to_end()` is exactly the fix, mirroring the
                    // keypress-seeded-draft precedent.
                    root.draft += cp;
                    root.move_cursor_to_end();
                    root.picker_open = false;
                }
            }
        }
    }
}

struct ComposePromoPlatform {
    window: Rc<MinimalSoftwareWindow>,
    start: Instant,
}

impl Platform for ComposePromoPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.window.clone())
    }

    fn duration_since_start(&self) -> Duration {
        self.start.elapsed()
    }
}

/// Render rig for the compose promo screenshot.
///
/// # Panics
/// Panics if a Slint platform is already installed in this process — see
/// `compose_send.rs::ComposeSendFrame::new`'s identical note. Callers must
/// ensure exactly one [`ComposePromoFrame::new`] runs per process.
pub struct ComposePromoFrame {
    window: Rc<MinimalSoftwareWindow>,
    ui: ComposeScreenUi,
}

impl ComposePromoFrame {
    pub fn new() -> Self {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        window.set_size(PhysicalSize::new(WIDTH, HEIGHT));
        slint::platform::set_platform(Box::new(ComposePromoPlatform {
            window: window.clone(),
            start: Instant::now(),
        }))
        .expect("Slint platform already set in this process");
        crate::register_device_font(&window);

        let ui = ComposeScreenUi::new().expect("ComposeScreenUi::new");
        ui.show().expect("ComposeScreenUi::show");
        // Empty models — the picker/autocomplete overlays are never opened
        // for this screenshot (see module doc), but the properties are
        // still `in property` on the root and must be given a model.
        ui.set_faces_cells(ModelRc::new(VecModel::<EmojiCell>::default()));
        ui.set_gestures_cells(ModelRc::new(VecModel::<EmojiCell>::default()));
        ui.set_hearts_cells(ModelRc::new(VecModel::<EmojiCell>::default()));
        ui.set_nature_cells(ModelRc::new(VecModel::<EmojiCell>::default()));
        ui.set_fun_cells(ModelRc::new(VecModel::<EmojiCell>::default()));
        ui.set_objects_cells(ModelRc::new(VecModel::<EmojiCell>::default()));
        ui.set_category_names(ModelRc::new(VecModel::<slint::SharedString>::default()));
        ui.set_completions(ModelRc::new(VecModel::<AutocompleteEntry>::default()));

        ComposePromoFrame { window, ui }
    }

    pub fn set_to_name(&self, name: &str) {
        self.ui.set_to_name(name.into());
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

    pub fn set_draft(&self, text: &str) {
        self.ui.set_draft(text.into());
    }

    pub fn set_rocket_trigger(&self, v: bool) {
        self.ui.set_rocket_trigger(v);
    }

    /// Advance Slint's animation clock and render one frame.
    pub fn render(&self) -> Vec<Rgb565Pixel> {
        slint::platform::update_timers_and_animations();
        self.window.request_redraw();

        let mut framebuffer = vec![Rgb565Pixel(0); (WIDTH * HEIGHT) as usize];
        let rendered = self.window.draw_if_needed(|renderer| {
            renderer.render(&mut framebuffer, WIDTH as usize);
        });
        assert!(
            rendered,
            "compose promo frame was not dirty — nothing painted"
        );
        framebuffer
    }
}

impl Default for ComposePromoFrame {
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
