// SPDX-License-Identifier: GPL-3.0-only
//! Message compose screen for the Heltec V4 + touch kit — draft + on-screen
//! QWERTY.
//!
//! # Why this is a second composition, not a branch in `compose.rs`
//!
//! The T-Deck Plus types on a physical QWERTY co-processor; the Heltec has
//! no keyboard at all. ADR-0016 D6 makes that a **compile-time** split
//! (`TextEntry::PhysicalKeyboard` vs `TextEntry::OnScreen`) and ADR-0018 D1
//! makes Compose the one landscape screen on this portrait device. This file
//! is the Heltec's arrangement of the same screen; `compose.rs` stays the
//! T-Deck's, byte for byte, and its golden framebuffers are the proof. The
//! two frames are different compositions, not different sizes (ADR-0018 D2),
//! so the numbers are chosen twice and the structure is shared where it can
//! be (`StatusBar`, `SpaceBackdrop`, `OnScreenKeyboard`, and now the
//! `EmojiPickerGrid` in `ui/emoji_picker.slint`).
//!
//! `screens/mod.rs` selects this module only for
//! `feature = "board-heltec-v4"`; a default (T-Deck) build never hands this
//! `slint!{}` block to the macro, so neither this screen nor
//! `ui/osk.slint` exists in the T-Deck binary.
//!
//! # Layout — 320x240, every pixel accounted for
//!
//! ```text
//! y    0 ┌──────────────────────────────────────┐
//!         │ ‹  To: Alice              ▂▄▆ 🔋  │  StatusBar (shared)  36 px
//!     36 ├──────────────────────────────────────┤
//!         │  draft (2 lines, caret-following) 😀 │  draft strip         48 px
//!     84 ├──────────────────────────────────────┤
//!         │ [q][w][e][r][t][y][u][i][o][p]       │  row 1 (39 px)
//!         │  [a][s][d][f][g][h][j][k][l]        │  row 2 (39 px)
//!         │ [SH][z][x][c][v][b][n][m][DEL]      │  row 3 (39 px)
//!         │ [123]     [  space  ]      [ GO ]   │  row 4 (39 px)
//!    240 └──────────────────────────────────────┘
//! ```
//!
//! The 156 px band below y = 84 is swapped, not stacked: it is the
//! on-screen keyboard at rest and the emoji picker while `picker_open` is
//! set. Both are exactly 156 px, so opening the picker moves nothing above
//! it — the draft strip keeps its 48 px and the draft text stays visible.
//! The 😀 toggle sits at the strip's trailing edge (its own 36 px lane,
//! carved out of the draft's right padding): on the T-Deck the toggle lives
//! in the action bar above the picker, and this is that same relationship
//! with no action bar to hold it.
//!
//! **The arithmetic.** 320 px / 10 columns = 32 px of column pitch; the key
//! face is inset 1 px each side inside that pitch, so the drawn face is
//! 30 px and the touch cell is the full 32 px. That is under the 44 px
//! target this UI uses elsewhere and is recorded as the accepted cost of a
//! standard key map (ADR-0018 D6) — not silently rounded up. Rows are 39 px
//! (above the 36–40 px comfort band the brief asks for): 4 × 39 = 156 px of
//! sheet, 36 px of header, and 240 − 36 − 156 = **48 px** of draft strip =
//! 6 px padding + two 18 px caret lines. The draft is a *reserved strip*,
//! not something the sheet covers: the draft stays fully visible while
//! typing, which is the one thing a keyboard this dense must not trade away.
//!
//! The measured "bottom sheet at 45–50% of the frame" note is a 320 px
//! *portrait* ratio (157 / 320). Applied here it would buy 108–120 px, i.e.
//! three 36 px letter rows with no space/delete/return row. Four comfortable
//! rows plus a visible draft is the better trade at 240 px tall, and the
//! 65% figure is stated rather than hidden.
//!
//! The read-only banner replaces the sheet's space: a room this session
//! cannot post to hides the keyboard (there is nothing to type) and gives
//! the draft the full 204 px under the banner.
//!
//! # Text routing — the physical path, not a second convention
//!
//! The keyboard component (`ui/osk.slint`) never edits the `TextInput`
//! itself. It emits `key(string)` / `backspace` / `enter`; this screen's
//! callbacks forward them to Rust (`UiRuntime::handle_osk_key`), which routes
//! each one through the *same* code the physical T-Deck keyboard runs:
//!
//! * printable text and space → `window.dispatch_key(text)`, i.e. the exact
//!   `WindowEvent::KeyPressed`/`KeyReleased` pair
//!   `keyboard::key_text` produces for a physical byte. The `TextInput`'s
//!   own caret and selection handling therefore decides where the character
//!   lands — no re-implementation, no cursor bookkeeping here.
//! * delete → the same `Key::Backspace` payload a physical backspace sends
//!   (`"\u{8}"`). Slint's `TextInput` deletes the *selection* when there is
//!   one and the previous character otherwise
//!   (`i-slint-core-1.16.1/src/items/text.rs`,
//!   `TextInput::select_and_delete` → `delete_selection`), which is exactly
//!   the measured "backspace deletes the selection" note.
//! * return → the intercepted-Return send convention in
//!   `UiRuntime::step`'s physical-keyboard block: gate on
//!   `firmware_core::ui::compose::compose_return_should_send` (non-empty
//!   after trim), stash the draft, signal nav code 6. It is *not* the Send
//!   button's `send_pressed` path, and it does not originate a second
//!   convention: the same Rust arm handles both boards' Return.
//!
//! # Deliberate differences from `compose.rs`
//!
//! * **No `:shortcode:` autocomplete strip.** 36 px of header + 156 px of
//!   sheet leave 48 px of draft; a 32 px suggestions bar would leave 16 px,
//!   less than one caret line — the "keyboard that hides what you write"
//!   failure this layout exists to avoid. The shortcode *text* still works
//!   (it expands on send); only the suggestion strip is not ported.
//!   `refresh_completions` is a documented no-op for the shared wrapper API.
//! * **The emoji picker is the shared component**, not a second copy:
//!   `ui/emoji_picker.slint`'s `EmojiPickerGrid` (extracted out of
//!   `compose.rs` under ADR-0018 D4) is mounted here in the OSK's 156 px
//!   band with `picker-height: 156px`. Cells render in full colour
//!   (`color-cells: true`) — the `board-heltec-v4` build now feeds
//!   `EmojiCell.emoji_image` from `ui/emoji_color.rs`, the same generated
//!   atlas the T-Deck uses, so the two boards have real picker parity
//!   rather than a mono-text fallback. Tapping a cell appends its codepoint
//!   and closes the picker (`root.draft += cp; field.move-cursor-to-end();
//!   root.picker_open = false;`); tapping the 😀 toggle closes it again
//!   without touching the draft. The `:shortcode:` completion strip is
//!   still not ported (reason above) — the picker is a separate entry path.
//! * **No `RocketOnSend`.** There is no Send pill to launch from; the GO key
//!   is the send affordance and the screen swap is the confirmation.
//!   `trigger_rocket` stays as a documented no-op for the shared API.
//!
//! What *is* carried over from `compose.rs`: the read-only gate (banner +
//! non-editable draft + no sending), `move_cursor_to_end` for keypress-seeded
//! drafts, the full-window starfield backdrop, the shared `StatusBar`, and
//! now the shared emoji picker.
//!
//! # The send affordance: one shared convention, no second latch
//!
//! GO is the touch form of the physical Return key, so it sends through the
//! *same* Rust arm (`UiRuntime::handle_osk_key`'s Return branch, gated by
//! `compose_return_should_send`). Two of that arm's rules are visible here:
//!
//! * **Empty draft means no send affordance.** `send-armed: draft != ""` is
//!   the GO key's entire enabled/visual state (gold + live touch target vs
//!   flat `surface-raised` + secondary label + no touch target), byte-for-byte
//!   the T-Deck Send pill's `enabled: draft != ""` convention. The key does
//!   not exist as a hit target when the draft is empty, so an empty GO tap
//!   cannot reach the runtime at all.
//! * **One send per Compose instance.** The `sent` latch that stops a second
//!   send inside the ~450 ms deferred-navigation window is NOT a property of
//!   this markup (see below) — it is `firmware_core::ui::compose::
//!   ComposeSendLatch`, spent by `UiRuntime::handle_osk_key` only when a send
//!   is actually accepted, and re-armed by `navigate_to_compose` for each new
//!   screen instance (the exact lifecycle of `compose.rs`'s `sent: false`).
//!
//! # Why the latch is not a Slint property here (the GO-latch bug)
//!
//! This composition used to declare `sent` and set it inside the GO `enter`
//! handler, *before* Rust's empty-draft gate ran, mirroring `compose.rs`'s
//! `clicked` handler. That is safe on the T-Deck only because its pill is
//! already `enabled: draft != ""` — a tap on an empty draft is impossible
//! there. GO is a shared `OnScreenKeyboard` key and had no such gate, so an
//! empty or whitespace-only GO tap latched `sent` for the life of the Compose
//! instance, and `if (!root.sent)` then suppressed every later GO: typing a
//! real message could never send it. Nothing could clear it (the wrapper
//! exposes no `set_sent`/reset).
//!
//! The fix moves the decision to the only place that can evaluate it: the trim
//! gate in Rust, which knows whether a send happened. The invariant enforced
//! on both sides is that **the send affordance's enabled state is a pure
//! function of the draft, not of interaction history** — here
//! `send-armed: draft != ""`, and in Rust the sole history input is a budget
//! only an accepted send spends.

/// ADR-0016 D6: the text-entry method this composition implements. The
/// compile-time check in `screens/mod.rs` requires it to equal the selected
/// board's [`firmware_core::board::BoardVariant::text_entry`].
pub const TEXT_ENTRY: firmware_core::board::TextEntry = firmware_core::board::TextEntry::OnScreen;

slint::slint! {
    import { Theme } from "../theme.slint";
    import { EmojiCell, EmojiPickerGrid } from "../emoji_picker.slint";
    import { SpaceBackdrop } from "../motifs.slint";
    import { StatusBar } from "../status_bar.slint";
    import { OnScreenKeyboard } from "../osk.slint";

    // ── Draft field: clipped viewport with caret-following scroll ─────────
    //
    // The draft strip is 48 px tall (36 px of field inside 6 px padding),
    // i.e. two 18 px lines. A longer draft has to scroll, and it has to
    // scroll itself to wherever the caret is — the user cannot be expected
    // to drag the text to see what they are typing.
    //
    // This is the same mechanism `std-widgets`' `TextEditBase` uses (see
    // `i-slint-compiler-1.16.1/widgets/common/textedit-base.slint`): the
    // input is laid out at its full preferred height and offset by
    // `scroll-y` inside a clipping parent, and `cursor-position-changed`
    // nudges that offset whenever the caret would otherwise leave the
    // viewport. It is deliberately NOT a `Flickable`: a drag inside a
    // `TextInput` is how touch selection is made, and a Flickable above it
    // would compete for the same gesture.
    component DraftField inherits Rectangle {
        in-out property <string> text;
        in property <bool> read-only: false;
        // Current vertical scroll offset (0 = top), exposed so the screen can
        // forward it as a diagnostic/rig-visible property.
        out property <length> scroll-y: 0px;
        // The bitmap font's line advance at `Theme.size-body-lg` (14 px) is
        // ~18 px; keeping a whole line of headroom below the caret is enough
        // to avoid a partially clipped line at the bottom edge.
        property <length> caret-line: 18px;

        clip: true;

        public function take-focus() {
            input.focus();
        }

        // Same `set-selection-offsets` sentinel the T-Deck composition uses:
        // Slint clamps an out-of-range byte offset to the text length, so
        // this always lands exactly at the end.
        public function move-cursor-to-end() {
            input.set-selection-offsets(2147483647, 2147483647);
        }

        public function select-all() {
            input.select-all();
        }

        input := TextInput {
            x: 0px;
            y: 0px - root.scroll-y;
            width: root.width;
            // Laid out at full content height (like the std-widget TextEdit's
            // viewport-height) so wrapping and the caret's reported position
            // are those of the whole draft, not of the visible two lines.
            height: max(root.height, self.preferred-height);
            text <=> root.text;
            font-size: Theme.size-body-lg;
            color: Theme.text-primary;
            wrap: word-wrap;
            single-line: false;
            read-only: root.read-only;
            init => { self.focus(); }

            cursor-position-changed(cpos) => {
                // `cpos` is in the input's own (scrolled-content)
                // coordinates, so its on-screen y is `cpos.y - scroll-y`.
                if (cpos.y - root.scroll-y > root.height - root.caret-line) {
                    root.scroll-y = cpos.y - root.height + root.caret-line;
                } else if (cpos.y - root.scroll-y < 0px) {
                    root.scroll-y = cpos.y;
                }
                // Never scroll past either end of the content.
                root.scroll-y = min(
                    max(0px, root.scroll-y),
                    max(0px, self.preferred-height - root.height),
                );
            }
        }
    }

    export component ComposeScreenUi inherits Window {
        // Root window size comes from the platform-set logical frame. Do not
        // pin 320x240 on a Window root: it has no parent, and Compose is
        // re-laid-out when the Heltec rotates into this frame (ADR-0018 D5).
        background: Theme.bg-space;

        in property <string> to_name;
        in property <int> signal_level: 0;
        in property <int> battery_level: 0;
        // ── Emoji picker data (shared `EmojiPickerGrid`) ────────────────
        // The same six per-category models and tab labels the T-Deck's
        // composition carries, built by `ui/emoji_picker.rs::picker_models`
        // in `ComposeScreen::new` below. `emoji_image` is the generated
        // colour atlas (`ui/emoji_color.rs`) on both boards.
        in property <[EmojiCell]> faces_cells;
        in property <[EmojiCell]> gestures_cells;
        in property <[EmojiCell]> hearts_cells;
        in property <[EmojiCell]> nature_cells;
        in property <[EmojiCell]> fun_cells;
        in property <[EmojiCell]> objects_cells;
        in property <[string]> category_names;
        // The picker's open/closed state. Purely Slint-local, like the
        // T-Deck's: opening or closing swaps the 156 px child in the
        // `VerticalLayout` below and touches nothing else — the draft is an
        // `in-out` property bound to the field, so it survives the swap.
        in-out property <bool> picker_open: false;
        // Shared full-window starfield texture, set once by Rust right after
        // construction (`ui::backdrop_asset::shared_backdrop_image()`).
        in property <image> backdrop_image;
        // Phase B: a room this session cannot post to renders a banner, a
        // non-editable draft and no keyboard (nothing could be typed or sent).
        in property <bool> read_only: false;

        in-out property <string> draft;   // two-way bound to the draft field

        // The T-Deck Send pill's `sent` latch has no sibling here. The one
        // send per Compose instance is enforced at the point where a send is
        // ACCEPTED (`firmware_core::ui::compose::ComposeSendLatch`, called by
        // `UiRuntime::handle_osk_key`), not at tap time: see this module's
        // "The send affordance" section for why a markup-side latch is the
        // unusable-without-the-trim-gate shape of the original GO bug.

        // Exposed for the host rig: the draft viewport's scroll offset must
        // move when a long draft's caret is moved (see `DraftField`).
        out property <length> draft-scroll-y: field.scroll-y;

        callback back_pressed;
        // Declared for `screens::ComposeScreen`'s shared wrapper API (the
        // runtime wires it unconditionally). This composition has no Send
        // button — GO routes through the Return path in `ui/mod.rs` — so
        // nothing invokes it here.
        callback send_pressed(string);
        callback osk_key(string);
        callback osk_delete;
        callback osk_return;

        public function move_cursor_to_end() {
            field.move-cursor-to-end();
        }

        // Host-rig hook (and the capability a future select-all affordance
        // would use): makes a selection so the caret/selection semantics of
        // the delete path can be proven end-to-end on the host. Nothing in
        // the firmware's own input routing calls it.
        public function select_all() {
            field.select-all();
        }

        SpaceBackdrop { source: backdrop_image; }

        VerticalLayout {
            // ── Header bar ─────────────────────────────────────────────────
            // Shared `StatusBar`, same per-screen choices as the T-Deck
            // composition: "To: <name>" is a label+value line, so
            // left-reading at `Theme.size-body`/400, with a 44 px back slab
            // and a 36 px trailing slot for the indicator pair.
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

            // ── Draft strip (48 px, stretches only when the sheet is gone)
            Rectangle {
                vertical-stretch: 1.0;
                background: Theme.surface.with-alpha(0.55);

                VerticalLayout {
                    // The right padding is the emoji toggle's lane (36 px +
                    // 4 px gap, on top of the strip's 6 px edge padding), so
                    // a wrapped draft line can never run under the button.
                    // A read-only room has no toggle, so it keeps the
                    // pre-picker full-width draft.
                    padding-left: 6px;
                    padding-top: 6px;
                    padding-bottom: 6px;
                    padding-right: read_only ? 6px : 46px;
                    spacing: 2px;

                    // Read-only indicator — same 11 px/warn token as
                    // `compose.rs` (11 px is a registered emoji size, so the
                    // lock glyph rasterises).
                    if read_only : Text {
                        text: "🔒 Read-only — you can't post in this room";
                        font-size: Theme.size-preview;
                        color: Theme.warn;
                        wrap: word-wrap;
                    }

                    field := DraftField {
                        text <=> draft;
                        read-only: root.read_only;
                    }
                }

                // ── Emoji picker toggle ────────────────────────────────
                // The T-Deck's action-bar 😀 button, re-seated for this
                // frame: there is no action bar here (GO is the send
                // affordance), so the toggle sits at the draft strip's
                // trailing edge and the picker swaps the 156 px band BELOW
                // it — the same "toggle above the picker" relation the
                // T-Deck's action bar has to its overlay. Same 36x28 px
                // pill, same fills, same 18 px `Theme.icon-sm` glyph and
                // `star-gold` ink as `compose.rs`, so the affordance reads
                // identically on both devices. Hidden for read-only rooms,
                // like the keyboard: there is nothing that could be inserted
                // or sent, and the draft keeps its full 204 px.
                if !read_only : Rectangle {
                    x: parent.width - 6px - 36px;
                    y: (parent.height - 28px) / 2;
                    width: 36px; height: 28px;
                    background: picker_open ? Theme.brand-signal : Theme.surface-raised;
                    animate background { duration: 120ms; easing: ease-out; }
                    border-radius: 8px;
                    Text {
                        text: "😀";
                        font-size: Theme.icon-sm; // 18px
                        color: Theme.star-gold;
                        horizontal-alignment: center;
                        vertical-alignment: center;
                    }
                    picker_touch := TouchArea {
                        width: parent.width;
                        height: parent.height;
                        clicked => { root.picker_open = !root.picker_open; }
                    }
                }
            }

            // ── Swapped 156 px band: emoji picker OR on-screen keyboard ────
            // Both children are exactly 156 px, so the draft strip above is
            // 48 px in both states (240 − 36 − 156) and the swap never
            // reflows the draft. The picker is the shared component from
            // `ui/emoji_picker.slint` (ADR-0018 D4) at this composition's
            // own height; `color-cells: true` because the `board-heltec-v4`
            // build carries the same generated colour atlas the T-Deck does.
            if !read_only && picker_open : EmojiPickerGrid {
                faces_cells: faces_cells;
                gestures_cells: gestures_cells;
                hearts_cells: hearts_cells;
                nature_cells: nature_cells;
                fun_cells: fun_cells;
                objects_cells: objects_cells;
                category_names: category_names;
                picker-height: 156px;
                color-cells: true;
                emoji_selected(cp) => {
                    // Same insert-then-close contract as `compose.rs`:
                    // `+=` always appends at the end of the draft (there is
                    // no mid-draft insertion path here), and assigning
                    // `draft` programmatically does not move the
                    // `TextInput`'s caret, so the field is told explicitly
                    // to put it after the inserted codepoint.
                    root.draft += cp;
                    field.move-cursor-to-end();
                    root.picker_open = false;
                }
            }

            // ── On-screen keyboard (156 px = 4 x 39 px rows) ───────────────
            // Hidden for read-only rooms (nothing can be typed and there is
            // no way to send, so the draft gets the full remaining height)
            // and swapped out while the picker is open.
            if !read_only && !picker_open : OnScreenKeyboard {
                height: 156px;
                // The GO key's entire enabled/visual state, and nothing else:
                // the T-Deck Send pill's `draft != ""` convention, so the key
                // has no touch target (and no gold face) until there is
                // something to send. Purely draft-derived — no latch, no
                // interaction history. (`read_only` needs no term here: it
                // removes the whole sheet above.)
                send-armed: draft != "";

                key(text) => {
                    // Re-focus after the tap: the OSK's cells are not
                    // focusable, but making the draft's focus explicit is
                    // what guarantees the queued `dispatch_key` lands in it.
                    field.take-focus();
                    root.osk_key(text);
                }
                backspace => {
                    field.take-focus();
                    root.osk_delete();
                }
                enter => {
                    // No latch here: `send-armed` already guarantees a
                    // non-empty draft (the key is disabled otherwise), and
                    // the whitespace trim gate plus the one-send-per-instance
                    // budget are decided where they can be decided — in
                    // `UiRuntime::handle_osk_key`. Latching on the tap is
                    // exactly the bug: it spends the instance's send before
                    // anyone knows whether this tap was one.
                    field.take-focus();
                    root.osk_return();
                }
            }
        }
    }
}

/// Rust-side wrapper — the same API surface as the T-Deck `ComposeScreen`.
///
/// `ui/mod.rs` compiles one `screens::ComposeScreen` type per board
/// (`screens/mod.rs`'s `#[path]` selection) and drives both through these
/// methods, so the runtime keeps its single navigation path.
pub struct ComposeScreen {
    component: self::ComposeScreenUi,
}

impl ComposeScreen {
    pub fn new() -> anyhow::Result<Self> {
        let component = self::ComposeScreenUi::new()
            .map_err(|e| anyhow::anyhow!("slint component init: {:?}", e))?;
        component.set_backdrop_image(crate::ui::backdrop_asset::shared_backdrop_image());

        // Populate the shared emoji picker exactly as the T-Deck composition
        // does — one fixed model per category plus the tab labels, through
        // `ui/emoji_picker.rs`'s table walk so the category ordering cannot
        // drift between the two boards. `image_for_codepoint` is what makes
        // the `board-heltec-v4` image carry the generated colour atlas: before
        // this screen referenced it, `EMOJI_COLOR_GLYPHS` was unreferenced
        // data on this board and the linker dropped it (see
        // `ui/emoji_color.rs`'s module doc).
        let models = crate::ui::emoji_picker::picker_models(|entry| EmojiCell {
            codepoint_str: entry.codepoint.to_string().into(),
            label: entry.label.into(),
            emoji_image: crate::ui::emoji_color::image_for_codepoint(entry.codepoint),
        });
        component.set_faces_cells(models.faces);
        component.set_gestures_cells(models.gestures);
        component.set_hearts_cells(models.hearts);
        component.set_nature_cells(models.nature);
        component.set_fun_cells(models.fun);
        component.set_objects_cells(models.objects);
        component.set_category_names(models.category_names);

        component
            .show()
            .map_err(|e| anyhow::anyhow!("slint window show: {:?}", e))?;
        Ok(ComposeScreen { component })
    }

    pub fn set_to_name(&self, name: &str) {
        self.component.set_to_name(name.into());
    }

    pub fn set_signal_level(&self, bars: i32) {
        self.component.set_signal_level(bars);
    }

    pub fn set_battery_level(&self, level: i32) {
        self.component.set_battery_level(level);
    }

    pub fn set_read_only(&self, read_only: bool) {
        self.component.set_read_only(read_only);
    }

    pub fn get_draft(&self) -> String {
        self.component.get_draft().to_string()
    }

    pub fn set_draft(&self, text: &str) {
        self.component.set_draft(text.into());
    }

    pub fn move_cursor_to_end(&self) {
        self.component.invoke_move_cursor_to_end();
    }

    /// No-op, kept for the shared `screens::ComposeScreen` API: this
    /// composition has no `:shortcode:` autocomplete strip (see the module
    /// doc's "Deliberate differences"). The physical-keyboard block in
    /// `UiRuntime::step` calls this after a keystroke; with no keyboard on
    /// this board that arm never runs, but the method must exist for the
    /// runtime to compile against one screen type.
    pub fn refresh_completions(&self) {}

    /// No-op, kept for the shared API: there is no Send pill for a rocket to
    /// launch from on this frame. The physical Return arm in `UiRuntime::step`
    /// calls it for both boards' Return key; the OSK's GO path deliberately
    /// mirrors that arm (see `handle_osk_key`).
    ///
    /// Driver gating: only ever called from that T-Deck-only Return arm, so it is dead
    /// code on this board by construction — the no-op is still kept so both
    /// screens expose the same API.
    #[cfg_attr(feature = "board-heltec-v4", allow(dead_code))]
    pub fn trigger_rocket(&self) {}

    pub fn on_back_pressed(&self, cb: impl Fn() + 'static) {
        self.component.on_back_pressed(cb);
    }

    pub fn on_send_pressed(&self, cb: impl Fn(String) + 'static) {
        self.component.on_send_pressed(move |s| cb(s.to_string()));
    }

    /// Printable text from an on-screen key (one character or a space).
    pub fn on_osk_key(&self, cb: impl Fn(String) + 'static) {
        self.component.on_osk_key(move |s| cb(s.to_string()));
    }

    /// The on-screen Delete key.
    pub fn on_osk_delete(&self, cb: impl Fn() + 'static) {
        self.component.on_osk_delete(cb);
    }

    /// The on-screen GO (Return) key.
    pub fn on_osk_return(&self, cb: impl Fn() + 'static) {
        self.component.on_osk_return(cb);
    }

    pub fn show(&self) {
        self.component.show().ok();
    }
    pub fn hide(&self) {
        self.component.hide().ok();
    }
}
