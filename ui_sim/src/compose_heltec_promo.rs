// SPDX-License-Identifier: GPL-3.0-only
//! Host-native render rig for the Heltec V4 compose screen **with its
//! on-screen keyboard** (`firmware/src/ui/screens/compose_heltec.rs` +
//! `firmware/src/ui/osk.slint`).
//!
//! # Why this rig exists, and how it relates to the golden gate
//!
//! The firmware crate cannot be executed on the host (see `ui_sim/src/lib.rs`'s
//! module doc), so the only way to *see* this composition before flashing is a
//! rig that compiles the same markup against plain `slint`. The `slint!{}`
//! block below is a copy of the firmware screen's, and `xtask`'s
//! `verify-screen-markup-drift` guard binds the two: the copy is compared line
//! for line (comments/whitespace normalised) against the firmware block, with
//! exactly two documented substitutions — the backdrop `Image` property and
//! its `@image-url` literal binding — the same two every full-copy rig makes.
//! `OnScreenKeyboard` is `import`ed from the real `firmware/src/ui/osk.slint`,
//! not copied, so the key grid has no second implementation to rot.
//!
//! **This rig is deliberately NOT one of the golden gate's `RIGS`.** The
//! committed `ui_sim/tests/golden/framebuffers.golden` is the T-Deck's
//! pixel-identity oracle (ADR-0016 D4 / ADR-0018 D3) and this change's hard
//! constraint is that it stays untouched; ADR-0018 D8 schedules the
//! per-(board, orientation) golden axis — a committed-file format change — as
//! its own decision. Adding a Heltec hash to that file here would fold an
//! unreviewed second baseline into the T-Deck's oracle. The gate therefore
//! stays *meaningful* in two ways: (a) it still runs the twelve T-Deck rigs
//! unchanged (the proof that this change is invisible on the T-Deck), and
//! (b) this rig is still tied to the firmware by the drift guard, so the
//! pixels the owner reviews cannot be stale copies. Its own assertions live in
//! `ui_sim/tests/compose_heltec_osk.rs` (frame size, key-cell geometry, pressed
//! colour, draft painted in its strip, caret-following scroll) and
//! `ui_sim/tests/compose_heltec_go.rs` (the GO key's enabled state and send
//! sequencing) rather than in a whole-frame hash.
//!
//! # The emulated runtime, and why it uses the real pure decisions
//!
//! A tap's payload does not act on the markup directly: on the device it is
//! queued (`UiRuntime::pending_osk_key`) and drained by `UiRuntime::step()` into
//! `handle_osk_key`. [`ComposeHeltecPromoFrame`] reproduces that hand-off
//! (queue on the callback, drain after the release) and deliberately calls the
//! SAME pure code the runtime does — `firmware_core::ui::compose::osk_key_action`
//! to classify the payload and `firmware_core::ui::compose::ComposeSendLatch`
//! for the Return arm's trim gate + one-send-per-instance budget. So the
//! `empty GO -> type -> GO` retry sequence and the deferred-navigation
//! duplicate guard tested here are the firmware's transitions, not the rig's
//! paraphrase of them. (The Slint half is bound to the firmware by the drift
//! guard; the pure half is literally the same crate.)
//!
//! # Geometry (the numbers the tests and the PNG rely on)
//!
//! 320x240 landscape (ADR-0018 D1). Header 36 px, draft strip 48 px, keyboard
//! sheet 4 x 39 = 156 px, sheet top at y = 84. Key column pitch 32 px
//! (10 columns x 32 = 320), key cell 32 x 39 with a 1 px inset face. Row 2 of
//! the letters layer is 9 keys centred at x = 16; row 3 is shift (48 px) +
//! 7 letters + delete (48 px); the bottom row is layer (48) + space (208) +
//! return (64).
//!
//! # Generating the committed PNG
//!
//! ```sh
//! MESHCADET_WRITE_RENDER=1 cargo test -p ui_sim --test compose_heltec_osk
//! ```
//!
//! writes `docs/renders/compose-heltec-osk.png` (320x240, the screen at rest
//! with a typed draft). A plain `cargo test` run never writes it.
//!
//! Runs in its own process (one Slint `Platform` per process — see the other
//! render modules' docs).

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Instant;

use firmware_core::ui::compose::{osk_key_action, ComposeSendLatch, OskKeyAction};
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType, Rgb565Pixel};
use slint::platform::{Platform, PlatformError, PointerEventButton, WindowAdapter, WindowEvent};
use slint::{LogicalPosition, PhysicalSize};

use crate::register_device_font;

pub const WIDTH: u32 = 320;
pub const HEIGHT: u32 = 240;

/// The keyboard sheet's top edge (36 px header + 48 px draft strip).
pub const KEYBOARD_TOP: f32 = 84.0;
/// One keyboard row's height (4 rows x 39 px = 156 px).
pub const ROW_HEIGHT: f32 = 39.0;
/// Column pitch: 320 px / 10 columns.
pub const KEY_PITCH: f32 = 32.0;

/// Centre-x of a key in a full-width 10-key row (letters row 1, digits,
/// symbols).
pub fn cell_x(col: i32) -> f32 {
    col as f32 * KEY_PITCH + KEY_PITCH / 2.0
}

/// Centre-x of the 9-key letters row 2, which starts at x = 16.
pub fn cell_x_row2(col: i32) -> f32 {
    16.0 + col as f32 * KEY_PITCH + KEY_PITCH / 2.0
}

/// Centre-y of a keyboard row (0 = letters, 1 = home, 2 = shift/letters/delete,
/// 3 = layer/space/return).
pub fn row_y(row: i32) -> f32 {
    KEYBOARD_TOP + row as f32 * ROW_HEIGHT + ROW_HEIGHT / 2.0
}

/// Centre of a 48 px modifier key at `x` (shift, delete, layer).
pub fn modifier_x(x: f32) -> f32 {
    x + 24.0
}

/// Centre of the 64 px return key.
pub fn return_x() -> f32 {
    320.0 - 64.0 + 32.0
}

/// Centre of the 208 px space bar.
pub fn space_x() -> f32 {
    48.0 + 208.0 / 2.0
}

struct ComposeHeltecPromoPlatform {
    window: Rc<MinimalSoftwareWindow>,
    start: Instant,
}

impl Platform for ComposeHeltecPromoPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.window.clone())
    }

    fn duration_since_start(&self) -> std::time::Duration {
        self.start.elapsed()
    }
}

slint::slint! {
    import { Theme } from "../../firmware/src/ui/theme.slint";
    import { SpaceBackdrop } from "../../firmware/src/ui/motifs.slint";
    import { StatusBar } from "../../firmware/src/ui/status_bar.slint";
    import { OnScreenKeyboard } from "../../firmware/src/ui/osk.slint";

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
        // Shared full-window starfield texture, set once by Rust right after
        // construction (`ui::backdrop_asset::shared_backdrop_image()`).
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

        SpaceBackdrop { source: @image-url("../../firmware/assets/space/starfield_full.png"); }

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

            // ── Draft strip (48 px, stretches only when the keyboard is gone)
            Rectangle {
                vertical-stretch: 1.0;
                background: Theme.surface.with-alpha(0.55);

                VerticalLayout {
                    padding: 6px;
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
            }

            // ── On-screen keyboard (156 px = 4 x 39 px rows) ───────────────
            // Hidden for read-only rooms: there is nothing that can be typed
            // and no way to send, so the draft gets the full remaining
            // height instead.
            if !read_only : OnScreenKeyboard {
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

/// One rendered compose-with-keyboard frame plus the hooks the integration
/// test drives it through.
pub struct ComposeHeltecPromoFrame {
    window: Rc<MinimalSoftwareWindow>,
    ui: ComposeScreenUi,
    /// Queue-of-one, exactly like `UiRuntime::pending_osk_key`: the Slint
    /// callbacks fire inside the pointer event (where the runtime cannot
    /// borrow itself), so they only stash the payload; [`Self::drain_osk_key`]
    /// then routes it the way `UiRuntime::step()` does.
    pending_osk_key: Rc<RefCell<Option<String>>>,
    /// The real `UiRuntime::osk_send_latch` state machine
    /// (`firmware_core::ui::compose::ComposeSendLatch`), so the
    /// deferred-navigation duplicate guard under test is the firmware's code
    /// and not a paraphrase of it. Reset by [`Self::new_compose_instance`],
    /// exactly as `UiRuntime::navigate_to_compose` resets it.
    send_latch: Rc<RefCell<ComposeSendLatch>>,
    /// Drafts the emulated runtime accepted for sending — the count a real
    /// `handle_osk_key` Return arm would have stashed for nav code `6`.
    sends: Rc<Cell<u32>>,
    /// How many times the OSK's GO key emitted `osk_return` at all, i.e. how
    /// often the touch target was LIVE. Distinct from [`Self::sends`] on
    /// purpose: a disabled GO key never emits (no callback, no pressed
    /// feedback), while an armed-but-whitespace GO emits and is then refused by
    /// the trim gate. Collapsing the two is exactly what let the old test pass
    /// over the GO-latch bug.
    go_emissions: Rc<Cell<u32>>,
}

impl ComposeHeltecPromoFrame {
    pub fn new() -> Self {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        window.set_size(PhysicalSize::new(WIDTH, HEIGHT));
        slint::platform::set_platform(Box::new(ComposeHeltecPromoPlatform {
            window: window.clone(),
            start: Instant::now(),
        }))
        .expect("Slint platform already set in this process");
        register_device_font(&window);

        let ui = ComposeScreenUi::new().expect("ComposeScreenUi::new");
        ui.show().expect("ComposeScreenUi::show");

        // Emulate the firmware's routing (`UiRuntime::handle_osk_key`) so the
        // test exercises the real `TextInput` editing semantics rather than a
        // rig-only stub: each OSK callback queues its payload exactly as the
        // firmware's `'static` closures do, and `drain_osk_key` classifies it
        // with the SAME `osk_key_action` the runtime uses.
        let pending_osk_key: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
        // Taps on the GO cell, so a test can tell "the key is disabled" (no
        // emission at all) from "the key is armed but the draft is refused".
        // Counted in the same handler that queues the payload: a second
        // `on_osk_return` registration would replace this one, not stack.
        let go_emissions = Rc::new(Cell::new(0));
        let slot = pending_osk_key.clone();
        ui.on_osk_key(move |text| *slot.borrow_mut() = Some(text.to_string()));
        let slot = pending_osk_key.clone();
        ui.on_osk_delete(move || *slot.borrow_mut() = Some(String::from('\u{8}')));
        let slot = pending_osk_key.clone();
        let count = go_emissions.clone();
        ui.on_osk_return(move || {
            count.set(count.get() + 1);
            *slot.borrow_mut() = Some(String::from('\n'));
        });

        ComposeHeltecPromoFrame {
            window,
            ui,
            pending_osk_key,
            send_latch: Rc::new(RefCell::new(ComposeSendLatch::new())),
            sends: Rc::new(Cell::new(0)),
            go_emissions,
        }
    }

    pub fn set_to_name(&self, name: &str) {
        self.ui.set_to_name(name.into());
    }

    pub fn set_draft(&self, text: &str) {
        self.ui.set_draft(text.into());
    }

    pub fn get_draft(&self) -> String {
        self.ui.get_draft().to_string()
    }

    pub fn move_cursor_to_end(&self) {
        self.ui.invoke_move_cursor_to_end();
    }

    pub fn select_all(&self) {
        self.ui.invoke_select_all();
    }

    /// Current draft-viewport scroll offset in logical px.
    pub fn draft_scroll_y(&self) -> f32 {
        self.ui.get_draft_scroll_y()
    }

    /// Number of drafts the emulated runtime accepted for sending — i.e. how
    /// many times `UiRuntime::handle_osk_key`'s Return arm would have stashed
    /// a draft and signalled nav code `6`.
    pub fn sends(&self) -> u32 {
        self.sends.get()
    }

    /// How many times the GO key emitted `osk_return`, whether or not the
    /// draft was accepted. `0` after a tap on an empty draft means the key
    /// really was disabled (no touch target), not merely gated downstream.
    pub fn go_emissions(&self) -> u32 {
        self.go_emissions.get()
    }

    /// Is this Compose instance's single send spent? Mirrors
    /// `UiRuntime::osk_send_latch.is_spent()`.
    pub fn send_latch_spent(&self) -> bool {
        self.send_latch.borrow().is_spent()
    }

    /// Emulate `UiRuntime::navigate_to_compose` opening a FRESH Compose
    /// screen: a new instance starts with an unspent send budget and an empty
    /// OSK payload queue (the real one constructs a new `ComposeScreenUi` and
    /// resets both). The rig cannot construct a second `ComposeScreenUi` — one
    /// Slint `Platform` per process — so it reuses the markup and resets only
    /// the per-instance runtime state, which is what the firmware's reset
    /// does too.
    pub fn new_compose_instance(&self) {
        self.send_latch.borrow_mut().reset();
        *self.pending_osk_key.borrow_mut() = None;
    }

    /// Simulate a real touch tap (press + release at one point) at logical
    /// window coordinates — the same event pair `firmware/src/ui/platform.rs`
    /// dispatches for a physical tap.
    pub fn tap(&self, x: f32, y: f32) {
        self.press(x, y);
        self.release(x, y);
    }

    /// Press only, so a test can observe the held-down pressed state.
    pub fn press(&self, x: f32, y: f32) {
        self.window
            .window()
            .dispatch_event(WindowEvent::PointerPressed {
                position: LogicalPosition::new(x, y),
                button: PointerEventButton::Left,
            });
    }

    /// Release, then drain whatever the tap queued — the hand-off
    /// `UiRuntime::step()` performs on the tick after the gesture.
    pub fn release(&self, x: f32, y: f32) {
        self.window
            .window()
            .dispatch_event(WindowEvent::PointerReleased {
                position: LogicalPosition::new(x, y),
                button: PointerEventButton::Left,
            });
        self.drain_osk_key();
    }

    /// The rig's stand-in for `UiRuntime::handle_osk_key`: classify the one
    /// queued payload with the same `osk_key_action`, route insert/backspace
    /// into the real `TextInput` as the physical keyboard's
    /// `KeyPressed`/`KeyReleased` pair, and run the Return arm through the
    /// real `ComposeSendLatch` (which is where the one-send-per-instance and
    /// empty/whitespace-and-no-latch rules live).
    fn drain_osk_key(&self) {
        let Some(payload) = self.pending_osk_key.borrow_mut().take() else {
            return;
        };
        match osk_key_action(&payload) {
            OskKeyAction::Insert(text) => dispatch_key(&self.window, text),
            OskKeyAction::Backspace => dispatch_key(&self.window, &payload),
            OskKeyAction::Return => {
                let draft = self.get_draft();
                if self.send_latch.borrow_mut().try_accept(&draft) {
                    self.sends.set(self.sends.get() + 1);
                }
            }
        }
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
            "compose_heltec frame was not dirty — nothing painted"
        );
        framebuffer
    }
}

impl Default for ComposeHeltecPromoFrame {
    fn default() -> Self {
        Self::new()
    }
}

/// Dispatch one key byte as the physical keyboard does: a
/// `WindowEvent::KeyPressed`/`KeyReleased` pair with the Slint key payload.
fn dispatch_key(window: &Rc<MinimalSoftwareWindow>, text: &str) {
    window
        .window()
        .dispatch_event(WindowEvent::KeyPressed { text: text.into() });
    window
        .window()
        .dispatch_event(WindowEvent::KeyReleased { text: text.into() });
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
