// SPDX-License-Identifier: GPL-3.0-only
//! PIN entry surface — PORTRAIT (Heltec 240x320) arrangement.
//!
//! # Why this file exists (ADR-0018 D1/D2)
//!
//! The T-Deck Plus is landscape 320x240 and the Heltec V4 + TFT kit is
//! portrait 240x320. The frames are TRANSPOSES rather than scales, so the
//! arrangement is written per frame while the STRUCTURE stays shared:
//! `keypad.slint` (the 3x4 numeric pad) and `pin_dots.slint` (the four-dot
//! progress row) are the same components both frames compose;
//! `screens/mod.rs` compiles exactly one of `pin_entry.rs` (T-Deck landscape)
//! and this file (Heltec portrait) behind the `board-heltec-v4` feature, so
//! the T-Deck binary never contains this markup (ADR-0016 D6's
//! compile-time-selection pattern).
//!
//! # This is where portrait is strictly better
//!
//! A 3x4 numeric pad needs 3 columns, not the 10 a QWERTY needs (ADR-0018
//! D6), so the 240px width is not binding here — it is generous:
//!
//! | | landscape 320x240 | portrait 240x320 |
//! |---|---|---|
//! | key box | ~103 wide x 36 tall | **72 wide x ~51 tall** |
//! | keypad minimum height | 166px | 206px (44px keys + 6px gaps + 6px pad) |
//! | pad share of the frame | 69% | 65% (236 of 320) |
//! | cancel target | 32x30 | **44x44** |
//!
//! The landscape key is 36px tall — 8px under the 44px touch floor this UI
//! uses everywhere else, and `keypad.slint`'s own module doc records why it
//! cannot grow: a 44px key overran the 240px-tall panel and clipped the
//! bottom row. Portrait has 320px of height, so the floor is affordable:
//! `key-height: 44px` is the row minimum and the layout divides the ~30px of
//! surplus evenly, giving ~51px rows. **Nothing on this screen is below the
//! 44px floor**, which no other screen in this UI can say.
//!
//! Height budget (must stay <= 320px so the bottom keypad row is on-screen):
//!
//! ```text
//! title bar                 44
//! dot row                   40
//! numpad  6 + 4*44 + 3*6 + 6 = 206 minimum (stretches to 236)
//! ------------------------------------------------
//! total                    290 minimum, 320 laid out
//! ```
//!
//! # What the composition owns
//!
//! The 44px title band, the 40px dot row's dot geometry, and the keypad's
//! key box/gap/radius/type size. The state machine (digit buffer, dot
//! counter, confirm gating on `digits_entered == 4`, cancel) is unchanged,
//! and the Rust wrapper below is a verbatim copy of the landscape module's —
//! the frames differ in composition, not in behaviour.
//!
//! The `CrescentMoon` + 🔐 title motif and the `CadetPeeking` mascot that
//! `pin_dots.slint` parks at the row's right edge are kept: at 240px the
//! mascot (26px + 6px inset) sits clear of the centred 22px dots, which span
//! the row's middle 130px.

slint::slint! {
    import { Theme } from "../theme.slint";
    import { Keypad } from "../keypad.slint";
    import { PinDots } from "../pin_dots.slint";
    import { CrescentMoon, SpaceBackdrop } from "../motifs.slint";

    export component PinEntryScreenUi inherits Window {
        // Root WindowItem size comes from the platform-set logical frame
        // (`MinimalSoftwareWindow::set_size`). Do not pin 240x320 here: a
        // Window root has no `parent`, and orientation changes must reflow.
        background: Theme.bg-space;

        // ── Height budget — see this file's module doc ──
        //   title 44 + dot row 40 + numpad 206 (stretched to 236) = 320

        in property <string>  menu_title: "Admin Menu";
        in property <string>  subtitle: "Enter your PIN";
        // Number of digits entered so far (0–4).
        in-out property <int> digits_entered: 0;
        // Shared full-window starfield texture, set once by Rust right after
        // construction (`ui::backdrop_asset::shared_backdrop_image()`).
        in property <image>   backdrop_image;

        // Callbacks
        callback digit_pressed(int);   // 0–9
        callback backspace_pressed;
        callback confirm_pressed;
        callback cancel_pressed;

        // ── One-shot screen-entry reveal — every PIN prompt constructs a
        // fresh component, so `init` fires exactly once per mount.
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

            // ── Title ───────────────────────────────────────────────────────
            // 44px band: crescent moon + 🔐 motif, the reason-dependent
            // title, and a 44x44 cancel target (the landscape 32x30 ✕ is
            // below the touch floor).
            Rectangle {
                height: 44px;
                background: Theme.surface;
                HorizontalLayout {
                    padding-left: 8px;
                    padding-right: 4px;
                    spacing: 6px;
                    alignment: center;
                    // Crescent moon + lock motif — same icon-column idiom as
                    // the landscape composition, inside the taller band.
                    Rectangle {
                        width: 18px;
                        CrescentMoon {
                            width: 18px;
                            height: 18px;
                            y: (parent.height - self.height) / 2;
                        }
                    }
                    // Amber — this screen's "security / needs-attention"
                    // semantic (`Theme.warn`).
                    Text { text: "🔐"; font-size: Theme.icon-lg; color: Theme.warn; vertical-alignment: center; }
                    Text {
                        text: menu_title;
                        font-size: Theme.size-subtitle; // 15px
                        font-weight: 600;
                        color: Theme.text-primary;
                        vertical-alignment: center;
                    }
                    Rectangle { horizontal-stretch: 1.0; }
                    // Cancel (X) — 44x44, the touch floor.
                    Rectangle {
                        width: 44px; height: 44px;
                        Text { text: "✕"; font-size: Theme.size-title; color: Theme.text-secondary;
                               horizontal-alignment: center; vertical-alignment: center; }
                        TouchArea { clicked => { root.cancel_pressed(); } }
                    }
                }
            }

            // ── Dot row ─────────────────────────────────────────────────────
            // Shared `PinDots` at portrait proportions: a 40px row with
            // 22px dots and a 20px gap (the landscape row is 28px / 18px /
            // 16px). The row is not interactive; the dots are progress
            // feedback, so they are free to grow with the frame. This screen
            // has no lockout, so `reject` is never set.
            PinDots {
                count: digits_entered;
                row-height: 40px;
                dot-size: 22px;
                dot-gap: 20px;
                row-padding-top: 9px;
                mascot-size: 30px;
                mascot-inset: 6px;
            }

            // ── Numpad ──────────────────────────────────────────────────────
            // Shared `Keypad`. 44px keys are the touch floor AND the row
            // minimum; with 240px of width the pad's three columns are
            // 72px wide each (6px pad + 6px gaps), and the leftover height
            // is divided evenly between the four rows. The confirm key's
            // "all four digits entered" gating stays here — it is this
            // screen's PIN state, not pad structure.
            Keypad {
                confirm-enabled: digits_entered == 4;
                key-height: 44px;
                key-gap: 6px;
                pad-padding: 6px;
                key-radius: 10px;
                key-font-size: Theme.size-display;
                digit_pressed(d) => { root.digit_pressed(d); }
                backspace_pressed => { root.backspace_pressed(); }
                confirm_pressed => { root.confirm_pressed(); }
            }
        }
    }
}

/// Rust-side PIN state machine.
///
/// The caller supplies a verification closure that returns `true` if the PIN
/// matches. [`wire_pin_callbacks`][Self::wire_pin_callbacks] wires the digit
/// callbacks against a caller-owned digit buffer; on `Confirm`, the closure is
/// invoked.
pub struct PinEntryScreen {
    component: self::PinEntryScreenUi,
}

impl PinEntryScreen {
    pub fn new(title: &str) -> anyhow::Result<Self> {
        let component = self::PinEntryScreenUi::new()
            .map_err(|e| anyhow::anyhow!("slint component init: {:?}", e))?;
        component.set_menu_title(title.into());
        component.set_backdrop_image(crate::ui::backdrop_asset::shared_backdrop_image());
        component.show()
            .map_err(|e| anyhow::anyhow!("slint window show: {:?}", e))?;
        Ok(PinEntryScreen { component })
    }

    /// Wire digit, backspace, confirm, and cancel callbacks — **the correct
    /// implementation** (use this instead of `wire_callbacks`).
    ///
    /// `digit_buf` is a shared buffer maintained by the caller; the digit and
    /// backspace handlers update it and keep the Slint dot-counter in sync.
    ///
    /// `on_confirmed(digits)` is called on ✓ press with the full entered digit
    /// sequence.  The Slint counter is reset to 0 and the buffer cleared before
    /// `on_confirmed` fires, so the handler may immediately set a pending
    /// navigation flag without worrying about stale display state.
    ///
    /// `on_cancelled()` is called on ✕ press.
    pub fn wire_pin_callbacks(
        &self,
        digit_buf: std::rc::Rc<std::cell::RefCell<Vec<u8>>>,
        on_confirmed: impl Fn(Vec<u8>) + 'static,
        on_cancelled: impl Fn() + 'static,
    ) {
        // ── digit pressed ─────────────────────────────────────────────────────
        let comp_d = self.component.clone_strong();
        let buf_d  = digit_buf.clone();
        self.component.on_digit_pressed(move |d| {
            let mut buf = buf_d.borrow_mut();
            if buf.len() < 4 {
                // The stored PIN bytes are ASCII ('0'=0x30 … '9'=0x39).
                // The Slint numpad fires digit_pressed(0) … digit_pressed(9) as
                // raw integers; add b'0' to produce the matching ASCII byte.
                buf.push(b'0'.wrapping_add(d as u8));
                comp_d.set_digits_entered(buf.len() as i32);
            }
        });

        // ── backspace ─────────────────────────────────────────────────────────
        let comp_b = self.component.clone_strong();
        let buf_b  = digit_buf.clone();
        self.component.on_backspace_pressed(move || {
            let mut buf = buf_b.borrow_mut();
            if !buf.is_empty() {
                buf.pop();
                comp_b.set_digits_entered(buf.len() as i32);
            }
        });

        // ── confirm ───────────────────────────────────────────────────────────
        let comp_c = self.component.clone_strong();
        let buf_c  = digit_buf.clone();
        self.component.on_confirm_pressed(move || {
            let digits = buf_c.borrow().clone();
            // Reset visual state immediately so the display is clean whether
            // the PIN is correct or wrong.
            comp_c.set_digits_entered(0);
            buf_c.borrow_mut().clear();
            on_confirmed(digits);
        });

        // ── cancel ────────────────────────────────────────────────────────────
        self.component.on_cancel_pressed(on_cancelled);
    }

    // NOTE: no standalone `on_cancel_pressed` / `on_digit_pressed` /
    // `on_backspace_pressed` / `on_confirm_pressed` / `reset` here.
    // `wire_pin_callbacks` above is the sole caller of the component's raw
    // callbacks (each screen is single-use: a fresh `PinEntryScreen` is
    // created per PIN prompt — see `UiRuntime::navigate_to_pin_entry` — so
    // there is no reset-and-reuse path either).

    /// Re-attach this (already-constructed) component as the window's
    /// current one — see `message_view.rs`'s identical `show()` doc for the
    /// screen-lock D3 retained-overlay rationale.
    pub fn show(&self) { self.component.show().ok(); }
    pub fn hide(&self) { self.component.hide().ok(); }
}
