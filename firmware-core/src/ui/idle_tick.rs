// SPDX-License-Identifier: GPL-3.0-only
//! Pure decision logic for `meshcadet-power-optimization` Phase 5 (the
//! idle-screen enabler leg): the dim-before-sleep step, the render-skip/
//! forced-repaint invariants around the sleep/wake transition, the adaptive
//! `ui_task` tick period, and (board-parameterised) the incoming-message
//! backlight-blink arbitration plus the sleep transition's step order.
//!
//! Everything here is plain data in, plain data out — no hardware, no
//! Slint — so it runs under `cargo test --workspace`, matching the pattern
//! `touch::touch_wake_transition` and `lock::idle_lock_due` already
//! established for the other screen-sleep-adjacent decisions. The real
//! call sites are `firmware/src/ui/mod.rs`'s `UiRuntime::step()` (the
//! screen-sleep inactivity check, `sync_blink_backlights`,
//! `sync_backlight_brightness`, and the render section), its
//! `sleep_screen` (which EXECUTES [`sleep_sequence`] rather than restating
//! the order), and `firmware/src/ui_task.rs`'s steady-state loop (the
//! `evt_rx.recv_timeout` period).

// ── Dim-before-sleep ─────────────────────────────────────────────────────────

/// How long before the real `screen_sleep_timeout_s` deadline the dim-step
/// warning engages.
///
/// A fixed lead time rather than a fraction of `screen_sleep_timeout_s`:
/// the point of the dim step is "notice before it goes dark", which is a
/// roughly constant human reaction window regardless of whether the
/// configured timeout is 10s or 120s.
pub const DIM_LEAD_MS: u64 = 3_000;

/// Percentage of the user's configured `backlight_brightness` to drive
/// during the dim-lead window.
pub const DIM_FRACTION_PCT: u32 = 25;

/// What `UiRuntime::step()`'s screen-sleep inactivity check should do this
/// tick, given how long the screen has been idle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScreenIdleAction {
    /// Not (or no longer) inside the dim-lead window — full configured
    /// brightness.
    Awake,
    /// Inside the dim-lead window before the real timeout: one step down in
    /// brightness, still awake (`screen_asleep` stays `false`) — an early
    /// warning that sleep is imminent.
    Dim,
    /// The full timeout has elapsed: go to sleep
    /// (`UiRuntime::sleep_screen`).
    Sleep,
}

/// Decide this tick's [`ScreenIdleAction`] from `elapsed_ms` (time since the
/// last touch/key activity, i.e. `now_ms.saturating_sub(last_activity_ms)`)
/// against `timeout_s` (`RuntimeSettings::screen_sleep_timeout_s`) and
/// `dim_lead_ms` (how long before the real timeout the dim step engages).
///
/// `timeout_s == 0` is the existing "never sleep" sentinel
/// (`RuntimeSettings::screen_sleep_timeout_s`'s own doc) — dimming is part
/// of the lead-up to a sleep that will never happen, so it is suppressed
/// too, not just the sleep itself: always [`ScreenIdleAction::Awake`].
///
/// `dim_lead_ms` is clamped to `timeout_ms` internally (`.min(timeout_ms)`)
/// so a short `screen_sleep_timeout_s` (the admin-menu stepper's 5s
/// decrement floor, or any other non-zero value under `DIM_LEAD_MS`/1000
/// seconds) never underflows computing the dim-start instant — the dim
/// window simply covers the whole awake period in that case (dims
/// immediately, then sleeps at the real timeout) rather than this function
/// ever panicking or silently skipping the dim step.
pub fn screen_idle_action(elapsed_ms: u64, timeout_s: u8, dim_lead_ms: u64) -> ScreenIdleAction {
    if timeout_s == 0 {
        return ScreenIdleAction::Awake;
    }
    let timeout_ms = (timeout_s as u64) * 1000;
    if elapsed_ms >= timeout_ms {
        return ScreenIdleAction::Sleep;
    }
    let dim_at_ms = timeout_ms.saturating_sub(dim_lead_ms.min(timeout_ms));
    if elapsed_ms >= dim_at_ms {
        ScreenIdleAction::Dim
    } else {
        ScreenIdleAction::Awake
    }
}

/// Brightness percentage to drive during [`ScreenIdleAction::Dim`], derived
/// from `configured_pct` (the user's `RuntimeSettings::backlight_brightness`).
///
/// A proportion of the CONFIGURED level (`DIM_FRACTION_PCT`), not a fixed
/// absolute value — a user who already runs at low brightness still sees a
/// perceptible dim step, and a user at full brightness dims by the same
/// proportion. Floored at 1, never 0: the dim step is a visible "sleep is
/// imminent" warning, distinct from `sleep_screen`'s actual backlight-off —
/// a 0% dim would look identical to already-asleep and defeats the
/// warning's whole purpose.
pub fn dim_brightness_pct(configured_pct: u8) -> u8 {
    (((configured_pct as u32) * DIM_FRACTION_PCT) / 100).max(1) as u8
}

// ── Render skip / forced repaint ─────────────────────────────────────────────

/// Whether `UiRuntime::step()`'s render section should even attempt
/// `render_if_needed` this tick.
///
/// The ST7789 is fully asleep (`SLPIN` + `DISPOFF`, `TDeckDisplay::sleep`)
/// for the entire `screen_asleep` window — its output stage is off and the
/// panel is not observable — so flushing dirty regions over SPI to it is
/// pure waste, not merely redundant. This is the render-skip half of the
/// Phase 5 objective; the xtask guard `verify-render-asleep-gate` pins that
/// `step()`'s render section actually calls this before `render_if_needed`.
pub fn render_gate(screen_asleep: bool) -> bool {
    !screen_asleep
}

/// Whether waking the screen (a `screen_asleep: true -> false` transition)
/// must force a full repaint on the very next render, rather than trusting
/// whatever partial dirty-region state Slint's `MinimalSoftwareWindow`
/// happens to hold.
///
/// Always `true` given a real wake (`was_asleep: true`): [`render_gate`]
/// above means every model update (battery/GPS/clock/incoming message) that
/// arrived while asleep had its render skipped outright, so the ST7789's
/// GRAM reflects whatever was on screen at the MOMENT sleep began, not the
/// current state. `was_asleep: false` never forces one on its own — kept as
/// an explicit input (rather than hardcoding `true` at the one call site)
/// so `UiRuntime::wake_screen` states its own precondition instead of
/// silently assuming it.
pub fn wake_forces_full_repaint(was_asleep: bool) -> bool {
    was_asleep
}

/// Whether waking `board` from sleep must bypass Slint's dirty-region cache
/// for one frame, not merely request a redraw.
///
/// This is [`wake_forces_full_repaint`] narrowed to the boards whose sleep
/// sequence actually invalidates GRAM: the Heltec's `ClearToBlack` step does,
/// so its wake needs a real full-frame repaint. The T-Deck's two-step sequence
/// never touches GRAM, so its wake keeps the pre-existing
/// `request_redraw()` behaviour (dirty regions only) — unchanged by the
/// black-fill fix.
pub fn wake_requires_full_repaint(board: UiBoard, was_asleep: bool) -> bool {
    was_asleep && sleep_sequence(board).contains(&SleepStep::ClearToBlack)
}

// ── Per-board backlight ownership (incoming-message blink) ───────────────────

/// The board identity the two screen-sleep rules below are parameterised by.
///
/// Exactly two board differences are modelled here, and only because they
/// change WHICH HARDWARE a naive "blink the backlight" rule is allowed to
/// touch:
///
/// 1. the T-Deck has a keyboard co-processor with its own backlight and a
///    PWM (LEDC) LCD backlight, and its incoming-message blink has always
///    driven the KEYBOARD's backlight only — the LCD is driven exclusively by
///    `wake_screen`/`sleep_screen`/`sync_backlight_brightness`;
/// 2. the Heltec kit has no keyboard at all and drives its LCD backlight from
///    a plain digital GPIO, so it is the LCD backlight that the blink must
///    drive there.
///
/// Everything else about a board (pins, panel geometry, drive kind) belongs to
/// `board_pins`/`ui::display`, not here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UiBoard {
    /// T-Deck Plus: the blink owns the keyboard co-processor's backlight, and
    /// the LCD backlight is never the blink's to write.
    TDeck,
    /// Heltec WiFi LoRa 32 V4 + TFT kit: no keyboard; the panel's digital
    /// backlight enable is what the blink drives.
    HeltecV4,
}

/// The backlight writes one tick's blink arbitration wants, per board.
///
/// `None` means "the blink rule does not own this output on this board" —
/// **not** "turn it off". That distinction is the whole point: on the T-Deck
/// the LCD backlight is owned solely by the screen on/off + brightness paths,
/// and a `Some(false)` there would mean the incoming-message blink is
/// switching the LCD backlight off, which must never happen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlinkOutputs {
    /// Desired keyboard-co-processor backlight state, if this board has one.
    pub keyboard: Option<bool>,
    /// Desired LCD-backlight state, if this board's LCD backlight is the
    /// blink's to drive.
    pub lcd: Option<bool>,
}

/// Decide this tick's [`BlinkOutputs`] — the single rule behind both boards'
/// incoming-message blink.
///
/// ONE rule, identical on both boards (same schedule, same `BLINK_COUNT`/
/// `BLINK_PHASE_MS` constants, no per-board pattern):
///
/// - awake: the backlight an in-use UI is lit by is simply **on**, whatever
///   the blink state is. The blink is irrelevant once awake — `wake_screen`
///   has already stopped the loop, and even a stale `blink_on` must not leave
///   an awake screen dark.
/// - asleep: the backlight follows the blink loop's on/off/quiet schedule
///   exactly (`blink_on` is `notif.poll_blink(now_ms)`'s result), so a quiet
///   gap between bursts is indistinguishable from no message at all.
///
/// The only per-board difference is which output the rule lands on (see
/// [`UiBoard`]): [`BlinkOutputs::keyboard`] on the T-Deck,
/// [`BlinkOutputs::lcd`] on the Heltec. The other field is always `None`, so a
/// caller that honours this struct structurally cannot drive the T-Deck's LCD
/// backlight from the blink, and cannot drive a non-existent Heltec keyboard.
pub fn blink_outputs(board: UiBoard, screen_asleep: bool, blink_on: bool) -> BlinkOutputs {
    let level = if screen_asleep { blink_on } else { true };
    match board {
        UiBoard::TDeck => BlinkOutputs {
            keyboard: Some(level),
            lcd: None,
        },
        UiBoard::HeltecV4 => BlinkOutputs {
            keyboard: None,
            lcd: Some(level),
        },
    }
}

// ── Sleep-transition ordering ────────────────────────────────────────────────

/// One step of the display-sleep transition, in the order it must run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SleepStep {
    /// Backlight off. FIRST, so every later step happens on a panel nobody
    /// can see, and so a blink's "on" phase is the only thing that can light
    /// it once asleep.
    BacklightOff,
    /// Fill the panel's GRAM with black, while the controller is still awake
    /// and the backlight is already off. Heltec-only (see
    /// [`sleep_sequence`]).
    ClearToBlack,
    /// Put the controller itself to sleep: `DISPOFF` then `SLPIN`
    /// (`BoardDisplay::sleep`).
    DisplaySleep,
}

/// T-Deck: backlight off, then controller sleep. No GRAM write at all — this
/// is byte-for-byte the pre-existing `sleep_screen` sequence.
const TDECK_SLEEP_SEQUENCE: &[SleepStep] = &[SleepStep::BacklightOff, SleepStep::DisplaySleep];

/// Heltec: backlight off, black-fill, then controller sleep — see
/// [`sleep_sequence`] for why the fill exists on this board only.
const HELTEC_SLEEP_SEQUENCE: &[SleepStep] = &[
    SleepStep::BacklightOff,
    SleepStep::ClearToBlack,
    SleepStep::DisplaySleep,
];

/// The ordered steps `UiRuntime::sleep_screen` must run for `board`.
///
/// This is the single source of truth for the ordering, and the runtime
/// executes the list rather than restating it — a documented-but-untested
/// sequence is exactly how this project's ordering bugs happened twice
/// already, so the order lives in data a host test can assert.
///
/// Why the ordering is what it is:
///
/// - `BacklightOff` before everything: the black-fill and the DCS commands
///   then happen on a dark panel, so no transition is ever observable.
/// - `ClearToBlack` before `DisplaySleep`: a GRAM fill needs the controller
///   awake (`DISPOFF`/`SLPIN` would reject or drop the write), and it must
///   land BEFORE the panel is declared asleep so the very first blink's "on"
///   phase already reveals black.
///
/// Why only the Heltec fills: its TFT kit is wired 3-wire (SCK/MOSI/CS, no
/// MISO), so `DISPOFF` cannot be read back — nothing can verify the
/// controller really blanked its output stage before the blink relights the
/// backlight. A one-shot black fill makes that unverifiable `DISPOFF`
/// irrelevant: whatever the controller does with its output, the GRAM it
/// would show is black. The T-Deck's sleep path is deliberately left
/// untouched (no extra SPI traffic, no new failure mode on a panel whose
/// sleep behaviour is already benchmarked and regression-gated elsewhere).
pub const fn sleep_sequence(board: UiBoard) -> &'static [SleepStep] {
    match board {
        UiBoard::TDeck => TDECK_SLEEP_SEQUENCE,
        UiBoard::HeltecV4 => HELTEC_SLEEP_SEQUENCE,
    }
}

// ── Adaptive ui_task tick ─────────────────────────────────────────────────────

/// `ui_task`'s asleep-and-idle (no blink burst live) `recv_timeout` period,
/// in milliseconds.
///
/// Constraint P2 (responsiveness) bounds this from the wake-latency side,
/// but a SECOND, harder constraint bounds it from above and is now the
/// binding one: `TouchDriver::poll_event`'s cadence contract
/// (`firmware/src/ui/touch.rs`). The GT911 does not queue events — a tap
/// whose entire press-then-release cycle completes inside one poll GAP is
/// lost outright, not delayed (M2-gate finding,
/// `meshcadet-power-m2-gate-20260823-223120079`; at the previous 120ms
/// value this dropped ~17% of 100ms taps).
///
/// The physical quantity the tap-loss mechanism bounds is that poll GAP —
/// this constant (the `recv_timeout` PERIOD) plus `ui_task`'s own
/// `UiRuntime::step()` duration plus the GT911's ~10ms internal refresh
/// latency — not this constant alone; this constant is the dominant term,
/// not the whole gap. `asleep_idle_tick_bounds_gt911_tap_loss` below can
/// only compare this constant against
/// [`crate::ui::touch::GT911_MIN_RELIABLE_TAP_MS`] — see that constant's
/// doc for the tap-loss mechanism — the other two terms are runtime
/// quantities no host test can observe, so the ~50ms headroom between them
/// (100ms floor − 50ms tick) is ASSERTED margin for those terms, not a
/// mathematically proven bound on the actual poll gap. The test still pins
/// the two constants against each other, so a future edit to either one
/// that erases even that asserted margin fails loudly instead of silently
/// reintroducing wake-tap loss.
///
/// The HONEST worst-case wake-to-first-paint number is dominated by a FIXED
/// cost this same phase introduces, not by this constant:
/// `TDeckDisplay::wake`'s mandatory `SLPOUT` settling delay (120ms — the
/// ST7789's own datasheet requirement, not tunable) plus one forced
/// full-repaint flush (~30.7ms, `docs/perf/ui-perf-baseline.md` §4.1,
/// currency 2026-08-03) already totals ~150.7ms BEFORE this period's own
/// contribution is added. **Stated bound (this phase's own re-derivation,
/// not the plan-of-record's rough "~150ms" aspiration): worst-case
/// wake-to-first-paint ≈ `ASLEEP_IDLE_TICK_MS` + 120ms + 30.7ms ≈ 200.7ms.**
/// 50ms — equal to [`ASLEEP_BLINK_TICK_MS`] — is the largest value that
/// still satisfies the GT911 tap-loss bound above; it still cuts the
/// touch/keyboard I²C poll rate from ~62.5 Hz (awake) down to 20 Hz, most of
/// this leg's win even though it is no longer the number the wake-latency
/// aspiration alone would have picked. The M2 gate re-derives this number
/// against the merged tree rather than trusting this comment.
pub const ASLEEP_IDLE_TICK_MS: u64 = 50;

/// `ui_task`'s asleep-but-blink-burst-live `recv_timeout` period, in
/// milliseconds.
///
/// Bounded by the Nyquist argument against `BLINK_PHASE_MS` (150ms,
/// `firmware_core::notification`): sampling (i.e. rendering, via
/// `sync_blink_backlights`' `notif.poll_blink` call) an on/off phase of
/// period 150ms at a rate slower than every 75ms risks missing an entire
/// phase. 50ms leaves comfortable margin under that 75ms ceiling.
pub const ASLEEP_BLINK_TICK_MS: u64 = 50;

/// Select `ui_task`'s next `evt_rx.recv_timeout` period.
///
/// Three inputs fully determine it:
/// - `screen_asleep`: `false` always wins outright at `awake_tick_ms` — a
///   slowed tick is a sleep-only trade, never one that touches perceived
///   responsiveness while the screen is actually in use (constraint P2).
/// - `blink_active`: the ONE thing that can override a slow asleep tick
///   back up, even while `screen_asleep` — see [`ASLEEP_BLINK_TICK_MS`]'s
///   doc for the Nyquist argument this exists to satisfy. Constraint P3
///   (notifications) is a correctness bound, not a nicety: a blanket
///   asleep-tick slowdown would silently break the incoming-message blink.
/// - Otherwise (`screen_asleep` and no blink burst live): `asleep_idle_tick_ms`
///   — see [`ASLEEP_IDLE_TICK_MS`]'s doc for its own bound (constraint P2
///   again, the general wake-latency case).
///
/// Deliberately only three inputs, not four: a dispatcher event already
/// queued when `recv_timeout` is called returns immediately regardless of
/// which period this function picked (`std::sync::mpsc::Receiver::
/// recv_timeout` only actually waits the full period when the queue is
/// empty), so a "pending events" input would add a parameter this function
/// could never observe a wrong answer from — the channel's own semantics
/// already give an immediate wake for that case, for free.
pub fn next_tick_period_ms(
    screen_asleep: bool,
    blink_active: bool,
    awake_tick_ms: u64,
    asleep_idle_tick_ms: u64,
    asleep_blink_tick_ms: u64,
) -> u64 {
    if !screen_asleep {
        return awake_tick_ms;
    }
    if blink_active {
        asleep_blink_tick_ms
    } else {
        asleep_idle_tick_ms
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::touch::GT911_MIN_RELIABLE_TAP_MS;

    // ── ASLEEP_IDLE_TICK_MS vs. the GT911 tap-loss bound ─────────────────
    //
    // The binding invariant this pins: `TouchDriver::poll_event`
    // (`firmware/src/ui/touch.rs`) can only guarantee catching a physical
    // tap if it is called at least once during that tap's press-to-release
    // window. `ASLEEP_IDLE_TICK_MS` widening past
    // `GT911_MIN_RELIABLE_TAP_MS` reopens the M2-gate wake-tap-loss finding
    // (`meshcadet-power-m2-gate-20260823-223120079`) for taps at or above
    // that floor — a regression this host test catches without any I2C/HIL
    // rig, same rationale as `touch::touch_wake_transition`'s tests.
    #[test]
    fn asleep_idle_tick_bounds_gt911_tap_loss() {
        // Both operands are `const`, so this is decidable at compile time —
        // clippy's `assertions_on_constants` correctly flags a runtime
        // `assert!` here as dead weight and points at the inline-const-block
        // form instead. Wrapping it in `const { .. }` keeps the invariant
        // exactly as binding as a runtime assert would have been (a
        // violation still fails loudly, not silently) while satisfying
        // `-D warnings` — but this whole `mod tests` is `#[cfg(test)]`, so
        // that failure is scoped to test compilation: a seeded violation
        // (`ASLEEP_IDLE_TICK_MS` widened past `GT911_MIN_RELIABLE_TAP_MS`)
        // leaves `cargo build -p firmware-core` exiting 0 — this module
        // never compiles into that artifact — and only fails `cargo test`
        // (or `cargo test --no-run`, which compiles but does not execute
        // the suite) with E0080 at this `const` block. Confirmed directly:
        // seeding `ASLEEP_IDLE_TICK_MS = 150` leaves `cargo build
        // -p firmware-core` at exit 0 while `cargo test --no-run
        // -p firmware-core` fails with exactly that E0080.
        const {
            assert!(
                ASLEEP_IDLE_TICK_MS <= GT911_MIN_RELIABLE_TAP_MS,
                "ASLEEP_IDLE_TICK_MS exceeds GT911_MIN_RELIABLE_TAP_MS — a tap of the \
                 reference floor duration can now complete entirely inside one asleep poll \
                 gap and be lost outright, not merely delayed (see both constants' docs)",
            );
        }
    }

    // ── screen_idle_action ───────────────────────────────────────────────

    #[test]
    fn never_sleep_sentinel_is_always_awake() {
        assert_eq!(
            screen_idle_action(0, 0, DIM_LEAD_MS),
            ScreenIdleAction::Awake
        );
        assert_eq!(
            screen_idle_action(1_000_000, 0, DIM_LEAD_MS),
            ScreenIdleAction::Awake,
            "timeout_s == 0 must never dim or sleep, regardless of elapsed time"
        );
    }

    #[test]
    fn well_before_the_dim_window_is_awake() {
        // 30s timeout, 3s dim lead -> dim starts at 27s. 10s elapsed is
        // comfortably before that.
        assert_eq!(
            screen_idle_action(10_000, 30, 3_000),
            ScreenIdleAction::Awake
        );
    }

    #[test]
    fn inside_the_dim_lead_window_is_dim() {
        // 30s timeout, 3s dim lead -> dim window is [27_000, 30_000).
        assert_eq!(screen_idle_action(27_000, 30, 3_000), ScreenIdleAction::Dim);
        assert_eq!(screen_idle_action(29_999, 30, 3_000), ScreenIdleAction::Dim);
    }

    #[test]
    fn at_or_past_the_timeout_is_sleep() {
        assert_eq!(
            screen_idle_action(30_000, 30, 3_000),
            ScreenIdleAction::Sleep
        );
        assert_eq!(
            screen_idle_action(60_000, 30, 3_000),
            ScreenIdleAction::Sleep,
            "well past the timeout must still resolve to Sleep, not overflow/panic"
        );
    }

    #[test]
    fn short_timeout_shorter_than_dim_lead_dims_immediately_then_sleeps() {
        // 2s timeout, 3s dim lead: dim_at_ms clamps to 0 (dim_lead_ms.min(timeout_ms)),
        // so the whole awake window is the dim window.
        assert_eq!(screen_idle_action(0, 2, 3_000), ScreenIdleAction::Dim);
        assert_eq!(screen_idle_action(1_999, 2, 3_000), ScreenIdleAction::Dim);
        assert_eq!(screen_idle_action(2_000, 2, 3_000), ScreenIdleAction::Sleep);
    }

    // ── dim_brightness_pct ───────────────────────────────────────────────

    #[test]
    fn dims_to_a_quarter_of_full_brightness() {
        assert_eq!(dim_brightness_pct(100), 25);
    }

    #[test]
    fn dims_proportionally_to_a_lower_configured_setting() {
        assert_eq!(dim_brightness_pct(40), 10);
    }

    #[test]
    fn never_dims_all_the_way_to_zero() {
        // BACKLIGHT_BRIGHTNESS_MIN_PCT is 10 (pin_menu.rs) -> 10*25/100 = 2.
        assert_eq!(dim_brightness_pct(10), 2);
        // A pathological/legacy-blob value of 1 would compute to 0 before
        // the floor — must still show SOMETHING, distinct from asleep.
        assert_eq!(dim_brightness_pct(1), 1);
        assert_eq!(dim_brightness_pct(0), 1);
    }

    // ── render_gate / wake_forces_full_repaint ───────────────────────────

    #[test]
    fn render_gate_skips_only_while_asleep() {
        assert!(render_gate(false), "awake must render");
        assert!(
            !render_gate(true),
            "asleep must skip render_if_needed entirely"
        );
    }

    #[test]
    fn wake_forces_full_repaint_only_on_a_real_wake() {
        assert!(wake_forces_full_repaint(true));
        assert!(!wake_forces_full_repaint(false));
    }

    /// The black-fill fix must not change the T-Deck's wake behaviour: only a
    /// board whose sleep sequence contains `ClearToBlack` needs the one-shot
    /// full repaint.
    #[test]
    fn only_the_black_filling_board_needs_a_full_wake_repaint() {
        assert!(
            wake_requires_full_repaint(UiBoard::HeltecV4, true),
            "the Heltec black-fills GRAM at sleep, so its wake must repaint the whole frame"
        );
        assert!(
            !wake_requires_full_repaint(UiBoard::TDeck, true),
            "the T-Deck never touches GRAM at sleep, so its wake keeps request_redraw()"
        );
        for board in [UiBoard::TDeck, UiBoard::HeltecV4] {
            assert!(
                !wake_requires_full_repaint(board, false),
                "an already-awake tick must never force a full repaint ({board:?})"
            );
        }
    }

    // ── blink_outputs ────────────────────────────────────────────────────

    #[test]
    fn heltec_asleep_blink_on_lights_the_lcd_backlight() {
        assert_eq!(
            blink_outputs(UiBoard::HeltecV4, true, true),
            BlinkOutputs {
                keyboard: None,
                lcd: Some(true),
            },
            "the Heltec has no keyboard — the blink must reach its LCD backlight"
        );
    }

    #[test]
    fn heltec_asleep_blink_off_is_dark() {
        // Both the "off" half of a phase and the quiet gap between bursts
        // arrive here as `blink_on == false` and must both mean dark.
        assert_eq!(
            blink_outputs(UiBoard::HeltecV4, true, false),
            BlinkOutputs {
                keyboard: None,
                lcd: Some(false),
            }
        );
    }

    #[test]
    fn heltec_awake_lcd_backlight_is_on_regardless_of_the_blink_state() {
        for blink_on in [false, true] {
            assert_eq!(
                blink_outputs(UiBoard::HeltecV4, false, blink_on),
                BlinkOutputs {
                    keyboard: None,
                    lcd: Some(true),
                },
                "awake always wins outright (blink_on={blink_on})"
            );
        }
    }

    #[test]
    fn tdeck_drives_only_the_keyboard_backlight() {
        // The keyboard arm's pre-existing behaviour, unchanged: asleep
        // follows the blink schedule, awake is simply on.
        for (screen_asleep, blink_on, expected) in [
            (true, true, true),
            (true, false, false),
            (false, true, true),
            (false, false, true),
        ] {
            assert_eq!(
                blink_outputs(UiBoard::TDeck, screen_asleep, blink_on),
                BlinkOutputs {
                    keyboard: Some(expected),
                    lcd: None,
                },
                "screen_asleep={screen_asleep} blink_on={blink_on}"
            );
        }
    }

    #[test]
    fn tdeck_lcd_backlight_is_never_the_blinks_to_drive() {
        // The whole T-Deck-untouched proof in one place: NO input combination
        // makes the blink arbitration ask for a write to the LCD backlight,
        // so `sync_blink_backlights`' cfg-gated Heltec arm can never run on
        // the T-Deck even if its inputs go stale/contradictory.
        for screen_asleep in [false, true] {
            for blink_on in [false, true] {
                assert!(
                    blink_outputs(UiBoard::TDeck, screen_asleep, blink_on)
                        .lcd
                        .is_none(),
                    "screen_asleep={screen_asleep} blink_on={blink_on}"
                );
            }
        }
    }

    #[test]
    fn no_board_ever_asks_the_blink_to_drive_two_outputs_at_once() {
        for board in [UiBoard::TDeck, UiBoard::HeltecV4] {
            for screen_asleep in [false, true] {
                for blink_on in [false, true] {
                    let out = blink_outputs(board, screen_asleep, blink_on);
                    assert!(
                        !(out.keyboard.is_some() && out.lcd.is_some()),
                        "{board:?} was asked to drive both backlights at once"
                    );
                    assert!(
                        out.keyboard.is_some() || out.lcd.is_some(),
                        "{board:?} was asked to drive nothing at all — a board's awake state must \
                         always have a backlight owner"
                    );
                }
            }
        }
    }

    // ── sleep_sequence ───────────────────────────────────────────────────

    #[test]
    fn heltec_sleep_sequence_orders_backlight_off_then_black_fill_then_dispoff() {
        // The ordering contract itself, asserted — not just documented:
        // backlight off FIRST (so the fill is invisible), fill while the
        // controller is still awake, and only then DISPOFF/SLPIN.
        assert_eq!(
            sleep_sequence(UiBoard::HeltecV4),
            &[
                SleepStep::BacklightOff,
                SleepStep::ClearToBlack,
                SleepStep::DisplaySleep,
            ]
        );
    }

    #[test]
    fn tdeck_sleep_sequence_has_no_black_fill() {
        assert_eq!(
            sleep_sequence(UiBoard::TDeck),
            &[SleepStep::BacklightOff, SleepStep::DisplaySleep],
            "the T-Deck's sleep path must stay exactly as it was — no GRAM write at all"
        );
        assert!(!sleep_sequence(UiBoard::TDeck).contains(&SleepStep::ClearToBlack));
    }

    #[test]
    fn every_sleep_sequence_goes_dark_first_and_asleep_last() {
        for board in [UiBoard::TDeck, UiBoard::HeltecV4] {
            let steps = sleep_sequence(board);
            assert_eq!(
                steps.first(),
                Some(&SleepStep::BacklightOff),
                "{board:?}: nothing may be visible while the panel transitions"
            );
            assert_eq!(
                steps.last(),
                Some(&SleepStep::DisplaySleep),
                "{board:?}: DISPOFF/SLPIN must be the last step of entering sleep"
            );
            // A black fill is only meaningful BEFORE the controller sleeps and
            // only AFTER the backlight is off; assert both relations rather
            // than re-stating the whole list, so an inserted step elsewhere
            // still cannot reorder these two.
            if let Some(fill) = steps.iter().position(|s| *s == SleepStep::ClearToBlack) {
                let dark = steps.iter().position(|s| *s == SleepStep::BacklightOff);
                let sleep = steps.iter().position(|s| *s == SleepStep::DisplaySleep);
                assert!(dark.unwrap() < fill, "{board:?}: fill before backlight-off");
                assert!(fill < sleep.unwrap(), "{board:?}: fill after DISPOFF/SLPIN");
            }
        }
    }

    // ── next_tick_period_ms ──────────────────────────────────────────────

    const AWAKE_MS: u64 = 16;

    // "The whole point of Phase 5 is a slower asleep tick than the awake
    // one" — both sides are constants, so this is a COMPILE-time check
    // (clippy correctly flags a runtime `assert!` over two consts as dead
    // weight; a `const` block is the right home for it, not a `#[test]`).
    const _: () = assert!(
        ASLEEP_IDLE_TICK_MS > AWAKE_MS,
        "asleep-idle tick must be slower than the awake tick"
    );

    #[test]
    fn awake_period_is_exactly_the_awake_tick_unchanged() {
        assert_eq!(
            next_tick_period_ms(
                false,
                false,
                AWAKE_MS,
                ASLEEP_IDLE_TICK_MS,
                ASLEEP_BLINK_TICK_MS
            ),
            AWAKE_MS
        );
        assert_eq!(
            next_tick_period_ms(
                false,
                true,
                AWAKE_MS,
                ASLEEP_IDLE_TICK_MS,
                ASLEEP_BLINK_TICK_MS
            ),
            AWAKE_MS,
            "awake always wins outright, even if blink_active is somehow true"
        );
    }

    #[test]
    fn asleep_with_no_blink_burst_is_the_slow_idle_period() {
        assert_eq!(
            next_tick_period_ms(
                true,
                false,
                AWAKE_MS,
                ASLEEP_IDLE_TICK_MS,
                ASLEEP_BLINK_TICK_MS
            ),
            ASLEEP_IDLE_TICK_MS
        );
    }

    #[test]
    fn asleep_with_a_live_blink_burst_never_exceeds_the_nyquist_bound() {
        let period = next_tick_period_ms(
            true,
            true,
            AWAKE_MS,
            ASLEEP_IDLE_TICK_MS,
            ASLEEP_BLINK_TICK_MS,
        );
        assert_eq!(period, ASLEEP_BLINK_TICK_MS);
        // BLINK_PHASE_MS = 150 (firmware_core::notification) -> Nyquist
        // ceiling is 75ms. Cross-checked against the real constant, not a
        // hardcoded literal, so a future change to BLINK_PHASE_MS re-derives
        // this bound instead of silently going stale.
        assert!(
            period <= crate::notification::BLINK_PHASE_MS / 2,
            "asleep-blink tick period {period}ms exceeds the Nyquist bound against a {}ms blink \
             phase — the incoming-message blink would stop rendering correctly",
            crate::notification::BLINK_PHASE_MS,
        );
    }
}
