// SPDX-License-Identifier: GPL-3.0-only
//! Screen-lock overlay — PORTRAIT (Heltec 240x320) arrangement.
//!
//! # Why this file exists (ADR-0018 D1/D2)
//!
//! The T-Deck Plus is landscape 320x240 and the Heltec V4 + TFT kit is
//! portrait 240x320. The frames are TRANSPOSES rather than scales, so the
//! arrangement is written per frame while the STRUCTURE stays shared:
//! `keypad.slint` (the 3x4 numeric pad) and `pin_dots.slint` (the four-dot
//! progress row, with its wrong-PIN `reject` pulse) are the same components
//! both frames compose; `screens/mod.rs` compiles exactly one of `lock.rs`
//! (T-Deck landscape) and this file (Heltec portrait) behind the
//! `board-heltec-v4` feature, so the T-Deck binary never contains this
//! markup (ADR-0016 D6's compile-time-selection pattern).
//!
//! # What changes from the landscape composition, and what does not
//!
//! Same geometry story as `pin_entry_portrait.rs` — a 3x4 pad is the one
//! input surface portrait is *better* at, so the 240px width is generous
//! rather than binding: 44px keys (the touch floor, which the landscape
//! composition cannot afford inside its 240px-tall panel) become ~51px tall
//! rows and 72px wide columns.
//!
//! Height budget (portrait):
//!
//! ```text
//! title bar                                   44
//! dot row                                     40
//! numpad  6 + 4*44 + 3*6 + 6 = 206 minimum   206 (stretches to 236)
//! ------------------------------------------------
//! total                                      290 minimum, 320 laid out
//! ```
//!
//! The D4 backoff countdown replaces the pad **in the same 236px
//! allocation** the pad occupies once stretched (it is the screen's
//! `vertical-stretch` child), so both states fill the frame identically and
//! neither can push the title or the dot row off a 320px panel.
//!
//! **Unchanged**: no cancel affordance (D7 — nothing is reachable while
//! locked), the D5 count-only waiting-message badge (now a 44x24 pill so it
//! reads at arm's length), the escalating lockout that swaps the pad for the
//! countdown, the transient `reject_trigger` dot pulse (not the removed
//! border flash), the one-shot `reveal_opacity` entry fade, and the Rust
//! wrapper below, which is a verbatim copy of the landscape module's.
//!
//! # Touch targets
//!
//! | Target | Size | Verdict |
//! |---|---|---|
//! | Keypad keys | 72 x ~51 | above the 44px floor |
//! | Waiting-message badge | 44x24 (display only) | not interactive |
//!
//! There is no touch target on this screen below the 44px floor — including
//! the alert-state backoff panel, which has nothing to touch by design.

slint::slint! {
    import { Theme } from "../theme.slint";
    import { Keypad } from "../keypad.slint";
    import { PinDots } from "../pin_dots.slint";
    import { CrescentMoon, SpaceBackdrop } from "../motifs.slint";

    export component LockScreenUi inherits Window {
        // Root WindowItem size comes from the platform-set logical frame
        // (`MinimalSoftwareWindow::set_size`). Do not pin 240x320 here: a
        // Window root has no `parent`, and orientation changes must reflow.
        background: Theme.bg-space;

        // ── Height budget — see this file's module doc ──
        //   title 44 + dot row 40 + numpad 206 (stretched to 236) = 320

        // Waiting-message count only (D5) — no sender, no preview. `<= 0`
        // hides the badge entirely (nothing waiting).
        in property <int>    unread_count: 0;
        // Number of digits entered so far (0-4).
        in-out property <int> digits_entered: 0;
        // Escalating-backoff state (firmware_core::ui::lock D4): while
        // `backing_off`, the numpad is replaced by `lockout_text`
        // ("Try again in Ns") entirely — no attempt can be made at all,
        // so there is nothing to disable/re-enable per-key.
        in property <bool>   backing_off: false;
        in property <string> lockout_text: "";
        // Transient wrong-PIN reject cue — setting this `true` starts the
        // pulse; the sibling Timer below resets it.
        in-out property <bool> reject_trigger: false;
        // Shared full-window starfield texture — see pin_entry's identical
        // property for why this isn't a SpaceBackdrop default.
        in property <image>   backdrop_image;

        callback digit_pressed(int);   // 0-9
        callback backspace_pressed;
        callback confirm_pressed;

        // Auto-reset for reject_trigger — same trigger-property + Timer
        // idiom (and 350ms duration) the landscape composition uses.
        Timer {
            interval: 350ms;
            running: root.reject_trigger;
            triggered => { root.reject_trigger = false; }
        }

        // ── One-shot screen-entry reveal — a fresh `LockScreen` is
        // constructed each time the lock trips, so `init` fires exactly once
        // per mount.
        in-out property <float> reveal_opacity: 0;
        animate reveal_opacity { duration: 200ms; easing: ease-out; }
        init => { self.reveal_opacity = 1.0; }

        // Full-window dim starfield backdrop, sized to the portrait frame —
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
            // 44px band: crescent moon + 🔒 motif, the word the user needs
            // ("Locked"), and the count-only waiting-message badge. There is
            // no cancel affordance by design (D7).
            Rectangle {
                height: 44px;
                background: Theme.surface;
                HorizontalLayout {
                    padding-left: 8px;
                    padding-right: 8px;
                    spacing: 6px;
                    alignment: center;
                    Rectangle {
                        width: 18px;
                        CrescentMoon {
                            width: 18px;
                            height: 18px;
                            y: (parent.height - self.height) / 2;
                        }
                    }
                    Text { text: "🔒"; font-size: Theme.icon-lg; color: Theme.warn; vertical-alignment: center; }
                    Text {
                        text: "Locked";
                        font-size: Theme.size-subtitle; // 15px
                        font-weight: 600;
                        color: Theme.text-primary;
                        vertical-alignment: center;
                    }
                    Rectangle { horizontal-stretch: 1.0; }
                    // ── D5: count-only waiting-message badge ──────────────────
                    // No sender, no preview — see module doc. Hidden entirely
                    // at zero rather than showing "0".
                    if unread_count > 0 : Rectangle {
                        width: 44px;
                        height: 24px;
                        border-radius: 12px;
                        background: Theme.surface-raised;
                        HorizontalLayout {
                            alignment: center;
                            spacing: 3px;
                            Text { text: "✉"; font-size: Theme.size-meta; color: Theme.text-secondary; vertical-alignment: center; }
                            Text { text: unread_count; font-size: Theme.size-meta; color: Theme.text-primary; vertical-alignment: center; }
                        }
                    }
                }
            }

            // ── Dot row ─────────────────────────────────────────────────────
            // Shared `PinDots` at portrait proportions (40px row, 22px dots,
            // 20px gap), including this screen's transient wrong-PIN
            // `reject` pulse.
            PinDots {
                count: digits_entered;
                reject: reject_trigger;
                row-height: 40px;
                dot-size: 22px;
                dot-gap: 20px;
                row-padding-top: 9px;
                mascot-size: 30px;
                mascot-inset: 6px;
            }

            // ── Numpad (hidden while backing off) ──────────────────────────
            // Shared `Keypad` — same portrait key box as `pin_entry`'s
            // composition (44px rows minimum, 6px gaps/pad, ~51px rows laid
            // out). Hiding the pad while backing off is this screen's lockout
            // state, not pad structure.
            if !backing_off : Keypad {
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

            // ── Backoff countdown (replaces the numpad entirely — D4) ──────
            // Fills the same stretched allocation the pad occupies, so the
            // two states paint the same frame with nothing to touch in either
            // direction that could move the title or dot row.
            if backing_off : Rectangle {
                vertical-stretch: 1.0;
                background: Theme.bg-space;
                VerticalLayout {
                    alignment: center;
                    spacing: 8px;
                    Text {
                        text: "⏳";
                        font-size: Theme.size-hero; // 28px
                        color: Theme.warn;
                        horizontal-alignment: center;
                    }
                    Text {
                        text: lockout_text;
                        font-size: Theme.size-body-lg;
                        color: Theme.text-secondary;
                        horizontal-alignment: center;
                    }
                }
            }
        }
    }
}

/// Rust-side wrapper + PIN-digit state machine.
///
/// Mirrors `PinEntryScreen`'s shape (see that module's doc): a fresh
/// `LockScreen` is constructed each time the lock trips (both idle-timeout
/// and boot-locked — see `UiRuntime::trip_lock`), never reused/reset across
/// visits, so `init` fires exactly once per mount just like every other
/// per-visit screen in this UI.
pub struct LockScreen {
    component: self::LockScreenUi,
}

impl LockScreen {
    pub fn new() -> anyhow::Result<Self> {
        let component = self::LockScreenUi::new()
            .map_err(|e| anyhow::anyhow!("slint component init: {:?}", e))?;
        component.set_backdrop_image(crate::ui::backdrop_asset::shared_backdrop_image());
        component.show()
            .map_err(|e| anyhow::anyhow!("slint window show: {:?}", e))?;
        Ok(LockScreen { component })
    }

    /// Set the D5 count-only waiting-message badge. `<= 0` hides it
    /// entirely (see `LockScreenUi.unread_count`'s doc).
    pub fn set_unread_count(&self, n: i32) {
        self.component.set_unread_count(n);
    }

    /// Enter the backoff-countdown state, replacing the numpad with
    /// `lockout_text` (e.g. "Try again in 23s") — the caller
    /// (`UiRuntime::step`) recomputes and re-calls this every tick while a
    /// lockout is active so the countdown visibly ticks down.
    pub fn set_backing_off(&self, lockout_text: &str) {
        self.component.set_backing_off(true);
        self.component.set_lockout_text(lockout_text.into());
    }

    /// Leave the backoff-countdown state, restoring the numpad.
    pub fn clear_backing_off(&self) {
        self.component.set_backing_off(false);
    }

    /// Fire the transient wrong-PIN reject cue (see `PinDot`'s doc) — NOT
    /// the removed border flash (this mission's hard constraint).
    pub fn trigger_reject(&self) {
        self.component.set_reject_trigger(true);
    }

    /// Wire digit/backspace/confirm callbacks. `digit_buf` is a shared
    /// buffer the caller owns (mirrors `PinEntryScreen::wire_pin_callbacks`);
    /// `on_confirmed(digits)` fires on ✓ press with the full entered digit
    /// sequence, AFTER the Slint dot counter and buffer are already reset —
    /// see that method's identical contract for why. There is no
    /// `on_cancelled` — this screen has no cancel affordance (D7: nothing is
    /// reachable while locked, so there is no legitimate destination to
    /// cancel to).
    pub fn wire_pin_callbacks(
        &self,
        digit_buf: std::rc::Rc<std::cell::RefCell<Vec<u8>>>,
        on_confirmed: impl Fn(Vec<u8>) + 'static,
    ) {
        let comp_d = self.component.clone_strong();
        let buf_d = digit_buf.clone();
        self.component.on_digit_pressed(move |d| {
            let mut buf = buf_d.borrow_mut();
            if buf.len() < 4 {
                // ASCII digit bytes ('0'=0x30 .. '9'=0x39) — matches
                // firmware_core::lock_store's stored PIN byte convention.
                buf.push(b'0'.wrapping_add(d as u8));
                comp_d.set_digits_entered(buf.len() as i32);
            }
        });

        let comp_b = self.component.clone_strong();
        let buf_b = digit_buf.clone();
        self.component.on_backspace_pressed(move || {
            let mut buf = buf_b.borrow_mut();
            if !buf.is_empty() {
                buf.pop();
                comp_b.set_digits_entered(buf.len() as i32);
            }
        });

        let comp_c = self.component.clone_strong();
        let buf_c = digit_buf.clone();
        self.component.on_confirm_pressed(move || {
            let digits = buf_c.borrow().clone();
            comp_c.set_digits_entered(0);
            buf_c.borrow_mut().clear();
            on_confirmed(digits);
        });
    }

    pub fn show(&self) {
        self.component.show().ok();
    }

    pub fn hide(&self) {
        self.component.hide().ok();
    }
}
