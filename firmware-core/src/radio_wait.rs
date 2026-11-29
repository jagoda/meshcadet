// SPDX-License-Identifier: GPL-3.0-only
//! DIO1 wait-strategy abstraction.
//!
//! `firmware/src/radio.rs`'s `transmit` / `try_receive` /
//! `channel_activity_detection` all block until the SX1262's DIO1 line
//! asserts (TxDone / RxDone|CrcErr / CadDone respectively) or a deadline
//! elapses. `firmware/` is xtensa-only (`firmware/.cargo/config.toml` pins
//! `build.target`) and cannot be host-compiled at all — so the *shape* of
//! that wait lives here, in the host-buildable `firmware-core`, purely so a
//! host harness (`perf_loop_model`, `meshcadet-perf-radio-host-validation`)
//! can drive both the legacy spin-poll behaviour and the interrupt/
//! notification-driven replacement through one interface, without linking
//! `esp-idf-hal`.
//!
//! This is a *reporting* abstraction, not a simulation of GPIO electrical
//! behaviour: [`Dio1Wait::wait_high`] is still implemented against a real
//! pin in `firmware/src/radio.rs` (the only place that can read one); what
//! lives here is the trait boundary plus [`Dio1WaitKind`], which lets a host
//! model or test charge the right cost/timing model for whichever variant a
//! `Dio1Wait` impl says it is, and [`quantize_spin_poll_ms`], the exact
//! quantization arithmetic the legacy spin-poll variant is bound by — pulled
//! out as a pure function precisely so both the production spin-poll
//! reference (kept in `firmware/src/radio.rs` behind a `#[cfg(test)]`-only
//! path, see its doc) and a host reference model compute the identical
//! number from the identical formula, instead of two hand-copied constants
//! silently drifting apart.
//!
//! **[`level_triggered_wait`]** (added by `meshcadet-perf-radio-host-
//! validation`) is the same idea applied to the wait's *sequencing*, not
//! just its quantization arithmetic: the exact armed/fired/timed-out/
//! re-arm state machine `GpioDio1Wait::wait_high` runs against real
//! hardware, extracted into a hardware-agnostic reference function and
//! driven on host by a scriptable mock (`level_triggered_wait_tests`,
//! below) — every doc claim `GpioDio1Wait` makes in prose (the re-arm race
//! is self-correcting; a late notification is observed, not lost, and
//! consumed exactly once; the timeout path disarms; **a wake — genuine or
//! stale — never asserts unless the line reads high at the moment of the
//! check**, `GpioDio1Wait`'s "Postcondition" doc) is pinned there as a
//! runnable test, not left as an argument nobody can check.
//! `firmware/src/radio.rs`'s `GpioDio1Wait` is NOT refactored to call this
//! function — it is a proven-equivalent reference model, in the same spirit
//! as `quantize_spin_poll_ms` above, not a live dependency.
//!
//! **Arm-once policy (post-incident).** The production wait originally called
//! `PinDriver::enable_interrupt` on EVERY `wait_high`, i.e. on the
//! continuous-RX hot path. That re-enters ESP-IDF's GPIO ISR service /
//! handler-registration path, which can log, and ESP-IDF's logger shares the
//! newlib stdout mutex with the application logger. On the Heltec V4 that
//! deadlocked both cores inside `xPortEnterCriticalTimeout` shortly after UI
//! start — interrupt WDT on both cores. The fix arms the pin interrupt once
//! and afterwards only re-enables the pin's interrupt-enable bit after an
//! actual fire (`esp-idf-hal`'s ISR entry point disables it on every fire).
//! [`ArmOnceState`] is that decision logic, extracted here so it is
//! host-testable, and `GpioDio1Wait` holds one at runtime — this one is a live
//! dependency, not just a reference. [`level_triggered_wait`] below remains the
//! reference model for the notification/stale-wake/level-recheck half of the
//! wait (unchanged by the fix); its per-call `arm()` and timeout-`disarm()`
//! ordering is the PRE-fix sequencing, retained for those tests and not what
//! production does any more.
//!
//! **When the one arm happens (post-regression).** The arm is *lazy*: the first
//! blocking `wait_high` performs it, not construction. That is not a style
//! choice — it is an interrupt-budget requirement. Installing the GPIO ISR
//! service is a non-shared, level-triggered `esp_intr_alloc` at levels 1–3,
//! and this board's core 0 has exactly 11 such CPU interrupt lines
//! (`components/esp_hw_support/cpu.c`'s `intr_desc_table`, ESP-IDF v5.2.2).
//! By the time the radio is constructed, 10 of them are already taken (five by
//! IDF startup, five by drivers this firmware installs), so arming *in*
//! `Radio::init` took the last line and starved the UART1 driver installed a
//! few steps later in `main::run` — `No free interrupt inputs for UART1
//! interrupt (flags 0xE)`, then a fatal `ESP_ERR_NOT_FOUND`. Deferring the arm
//! puts it back after UART1 (which is where this wait always allocated before
//! the arm-once work) while still arming exactly once. See
//! [`crate::interrupt_budget`] for the full ledger and the headroom.

/// How a [`Dio1Wait`] implementation waits, and its quantization parameters
/// if any. Used by a host model to charge the correct simulated cost for
/// whichever variant a given implementation reports — never consulted by
/// the wait itself, which must behave correctly regardless of what it
/// reports here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dio1WaitKind {
    /// The legacy behaviour this mission removes from production: poll
    /// `is_high()` in a loop, sleeping `tick_ms` between checks
    /// (`FreeRtos::delay_ms(1)` in the removed code). Quantizes every wait
    /// up to `tick_ms`, and burns one scheduler slot per tick for the whole
    /// wait — the two costs [`quantize_spin_poll_ms`] and the module doc
    /// above both refer to.
    SpinPoll { tick_ms: u32 },
    /// Interrupt/notification-driven: the calling task blocks on an
    /// ISR-signalled FreeRTOS task notification and wakes with no polling
    /// quantization once DIO1 asserts (or the deadline elapses, likewise
    /// with no quantization on the timeout side).
    Notify,
}

/// Outcome of a single [`Dio1Wait::wait_high`] call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dio1WaitOutcome {
    /// DIO1 asserted before the deadline.
    Asserted,
    /// The deadline elapsed with DIO1 never asserting.
    TimedOut,
}

/// A DIO1 wait strategy: block until DIO1 reads high, or `timeout_ms`
/// elapses.
///
/// Implemented against real hardware exactly once, in
/// `firmware/src/radio.rs`'s `GpioDio1Wait` (GPIO ISR subscribe + a
/// FreeRTOS task notification). This trait exists so that implementation is
/// swappable, at the call sites in `transmit`/`try_receive`/
/// `channel_activity_detection`, for a host-side mock implementing the same
/// interface without linking `esp-idf-hal` — see this module's doc.
pub trait Dio1Wait {
    /// Which strategy this is, and its quantization parameters if any.
    fn kind(&self) -> Dio1WaitKind;

    /// Block (or, in a host mock, simulate blocking) until DIO1 reads high,
    /// or `timeout_ms` elapses.
    fn wait_high(&mut self, timeout_ms: u32) -> Dio1WaitOutcome;
}

// ── Arm-once interrupt bookkeeping (host-testable, live in firmware) ──────

/// What an arm-once [`Dio1Wait`] implementation must do with the pin
/// interrupt before it blocks — see [`ArmOnceState`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InterruptAction {
    /// No arm has been attempted yet. Perform THE one arm now: install the
    /// GPIO ISR service (first call only, inside ESP-IDF), set the pin's
    /// interrupt type and enable it. Happens on the first *blocking* wait —
    /// never on the fast path, and never again after this.
    Arm,
    /// The one-time arm failed (or a later re-enable did): use the bounded
    /// spin-poll for this and every subsequent wait, and never touch the
    /// interrupt again.
    SpinPoll,
    /// The pin interrupt is currently disabled because ESP-IDF HAL's ISR
    /// entry point disables it on every fire (`esp-idf-hal`'s `handle_isr`
    /// calls `gpio_intr_disable` before invoking the subscribed callback).
    /// Re-enable it — a register-level `gpio_intr_enable`, NOT
    /// `PinDriver::enable_interrupt` — before blocking.
    ReEnable,
    /// The pin interrupt is enabled; block on the notification directly.
    Block,
}

/// Arm-once bookkeeping for the DIO1 level interrupt.
///
/// # Why arm-once
///
/// `esp-idf-hal`'s `PinDriver::enable_interrupt` re-enters ESP-IDF's GPIO ISR
/// service and handler-registration path on every call. That path can log
/// (the service-install path logs on failure; its `GPIO_CHECK` macros log on
/// invalid state), and ESP-IDF's logger shares the newlib stdout mutex with
/// the application logger. Driving `enable_interrupt` from every `wait_high`
/// — i.e. from every continuous-RX poll — made a driver hot path contend for
/// that mutex with an ordinary UI `log::info!`. On the Heltec V4 both cores
/// ended up spinning in `xPortEnterCriticalTimeout` and the interrupt WDT
/// fired on both. The production `GpioDio1Wait` therefore arms exactly ONCE
/// at construction and afterwards only re-enables the pin's
/// interrupt-enable bit after an actual fire, via
/// [`InterruptAction::ReEnable`]. Every ordinary wait — including every
/// timeout in steady-state RX — takes [`InterruptAction::Block`] and makes no
/// GPIO/ISR call at all.
///
/// # State transitions
///
/// - [`ArmOnceState::unarmed`] ⇒ [`InterruptAction::Arm`]. This is the state a
///   freshly constructed `GpioDio1Wait` is in: nothing has been installed or
///   registered yet, so radio construction costs no interrupt line (see the
///   module doc's "When the one arm happens").
/// - [`Self::note_armed`] with `ok == false` ⇒ permanent
///   [`InterruptAction::SpinPoll`] (the bounded spin-poll fallback, unchanged
///   from the pre-interrupt driver). With `ok == true` ⇒ `Block`.
/// - A fire sets `needs_reenable` ([`Self::note_fired`]) ⇒ one
///   [`InterruptAction::ReEnable`]; [`Self::note_reenable`] clears it on
///   success or degrades permanently to `SpinPoll` on failure. One re-enable
///   per fire, never per wait, and no logging on the per-wait path.
///
/// This type lives here rather than in `firmware/` so the decision logic is
/// host-testable: `firmware/` is xtensa-only and its `#[cfg(test)]` blocks are
/// type-checked but never executed on the host. `GpioDio1Wait` holds one of
/// these and consults it at runtime, so the tests below exercise the decisions
/// the firmware actually ships.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ArmOnceState {
    phase: Phase,
    needs_reenable: bool,
}

/// Which of the three mutually exclusive interrupt states the wait is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    /// Construction-time state: no ISR service install, no handler, no arm.
    Unarmed,
    /// The one arm succeeded; the pin interrupt exists and is (re-)enabled
    /// per fire.
    Armed,
    /// The interrupt path is unusable; every wait is a bounded spin-poll.
    Fallback,
}

impl ArmOnceState {
    /// A freshly constructed wait: the one arm has NOT happened yet. The first
    /// blocking `wait_high` performs it (see the module doc for why the arm is
    /// deferred past `Radio::init`).
    pub const fn unarmed() -> Self {
        Self {
            phase: Phase::Unarmed,
            needs_reenable: false,
        }
    }

    /// Record the result of the one arm [`InterruptAction::Arm`] asked for. A
    /// failed arm does not fail driver init; it selects the bounded spin-poll
    /// for every wait, from then on, with no further attempts — the caller
    /// logs that transition exactly once.
    pub fn note_armed(&mut self, ok: bool) {
        self.phase = if ok { Phase::Armed } else { Phase::Fallback };
        self.needs_reenable = false;
    }

    /// The HAL ISR entry point disables the pin interrupt on every fire;
    /// record that a re-enable is required before the next block.
    pub fn note_fired(&mut self) {
        self.needs_reenable = true;
    }

    /// Decide what the wait must do before blocking.
    pub const fn next_action(&self) -> InterruptAction {
        match self.phase {
            Phase::Unarmed => InterruptAction::Arm,
            Phase::Fallback => InterruptAction::SpinPoll,
            Phase::Armed if self.needs_reenable => InterruptAction::ReEnable,
            Phase::Armed => InterruptAction::Block,
        }
    }

    /// Record the result of the `gpio_intr_enable` call that
    /// [`InterruptAction::ReEnable`] asked for. A failure degrades
    /// permanently to the bounded spin-poll; the caller logs that transition
    /// exactly once (the state change makes it unreachable afterwards).
    pub fn note_reenable(&mut self, ok: bool) {
        if ok {
            self.needs_reenable = false;
        } else {
            self.phase = Phase::Fallback;
            self.needs_reenable = false;
        }
    }

    /// True once the interrupt path is unusable and every wait spin-polls.
    pub const fn is_fallback(&self) -> bool {
        matches!(self.phase, Phase::Fallback)
    }

    /// True before the one arm has been attempted (still costing no interrupt
    /// line) — the state a wait leaves only via [`Self::note_armed`].
    pub const fn is_unarmed(&self) -> bool {
        matches!(self.phase, Phase::Unarmed)
    }

    /// True once the one arm succeeded (normal operating state).
    pub const fn is_armed(&self) -> bool {
        matches!(self.phase, Phase::Armed)
    }
}

/// Given that DIO1 would actually assert `edge_at_ms` milliseconds after a
/// spin-poll of `tick_ms`-spaced `is_high()` checks starts, return the
/// wall-clock delay (in ms) until the FIRST post-edge check observes it —
/// i.e. the quantization the legacy `FreeRtos::delay_ms(tick_ms)` spin-poll
/// adds on top of the real edge time. A poll happens at every multiple of
/// `tick_ms` (0, `tick_ms`, `2*tick_ms`, ...); the observed time is the
/// smallest such multiple that is `>= edge_at_ms`.
///
/// `tick_ms == 0` is treated as "poll continuously" (no quantization),
/// returning `edge_at_ms` unchanged, so a caller cannot divide by zero by
/// constructing a degenerate `SpinPoll { tick_ms: 0 }`.
pub fn quantize_spin_poll_ms(edge_at_ms: u32, tick_ms: u32) -> u32 {
    if tick_ms == 0 {
        return edge_at_ms;
    }
    edge_at_ms.div_ceil(tick_ms).saturating_mul(tick_ms)
}

// ── Level-triggered wait state machine (host-testable reference) ──────────

/// The two hardware-adjacent primitives [`level_triggered_wait`] composes,
/// abstracted so the sequencing `firmware/src/radio.rs`'s
/// `GpioDio1Wait::wait_high` follows for notification consumption (fast-path
/// level check, arm, block on notify-or-timeout, disarm-on-timeout) can be
/// driven — and every ordering of edges/timeouts/arm-failures/stale-
/// notifications exercised — by a
/// scriptable mock on host, without linking `esp-idf-hal` at all. Mirrors
/// `PinDriver`'s `is_high`/`set_interrupt_type`+`enable_interrupt`/
/// `disable_interrupt` exactly (`esp-idf-hal` 0.46.2 `src/gpio.rs`).
/// Marker error for [`LevelTriggeredLine::arm`] failing — a unit type
/// rather than a bare `Result<(), ()>` per `clippy::result_unit_err`; there
/// is exactly one way this trait's `arm` can fail (the underlying
/// arm-the-interrupt call errored) so no payload is needed, only the
/// `Result` shape.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ArmFailed;

pub trait LevelTriggeredLine {
    /// Current level of the underlying line — the fast path. Must be
    /// re-read fresh on every call, never cached: this is what makes
    /// "arming a level-triggered interrupt after the level already went
    /// high still observes it" (`GpioDio1Wait`'s "Why level-triggered, not
    /// edge-triggered" doc) hold for the SOFTWARE side of the wait too, not
    /// just the GPIO hardware's own re-evaluation.
    fn is_high(&mut self) -> bool;
    /// Arm the interrupt. `Err` models `set_interrupt_type`/
    /// `enable_interrupt` failing (real ISR-service exhaustion) — the
    /// production fallback path this abstraction deliberately does NOT
    /// re-implement (that is `quantize_spin_poll_ms`'s job, exercised
    /// separately above); a caller of [`level_triggered_wait`] that gets
    /// [`LevelTriggeredOutcome::ArmFailed`] decides what to do next, the
    /// same way `GpioDio1Wait::wait_high` falls back to
    /// `spin_poll_fallback`.
    fn arm(&mut self) -> Result<(), ArmFailed>;
    /// Disarm the interrupt (`gpio_isr_handler_remove`-equivalent). Called
    /// exactly once, on the timeout path — see [`level_triggered_wait`]'s
    /// doc for why arming stays intentionally un-disarmed on the Asserted
    /// path (matches `GpioDio1Wait::wait_high`: no `disable_interrupt` call
    /// on that branch).
    fn disarm(&mut self);
}

/// The one-shot wake primitive [`level_triggered_wait`] blocks on once
/// armed — abstracts `esp_idf_hal::task::notification::Notification::wait`,
/// whose real semantics (FreeRTOS `xTaskGenericNotifyWait`, `esp-idf-hal`
/// 0.46.2 `src/task.rs:127-138`) are exactly what a conforming mock must
/// reproduce for the tests below to mean anything: **a notification posted
/// at ANY time before this call is made is observed immediately** (never
/// lost, never requiring the poster and the waiter to overlap in time —
/// `xTaskGenericNotifyFromISR`'s `eSetBits` sets the "received" state
/// unconditionally, `GpioDio1Wait`'s "Lost-wakeup semantics" doc), and
/// **exactly one call consumes it** (the state resets to "not received" on
/// every successful return, so a second, immediately-following call without
/// an intervening new notification genuinely blocks/times out rather than
/// spuriously re-firing).
pub trait OneShotNotify {
    /// Block (or, in a host mock, simulate blocking) up to `timeout_ms`;
    /// `true` if a notification was already pending OR arrived before the
    /// deadline, `false` on timeout.
    fn wait(&mut self, timeout_ms: u32) -> bool;
}

/// Outcome of [`level_triggered_wait`] — a superset of [`Dio1WaitOutcome`]
/// that also surfaces the arm-failed case a real caller must fall back on
/// (see [`LevelTriggeredLine::arm`]'s doc), rather than folding it into
/// [`Dio1WaitOutcome::TimedOut`] and hiding the distinction from a test or a
/// caller that needs to react differently to the two.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LevelTriggeredOutcome {
    Asserted,
    TimedOut,
    ArmFailed,
}

/// The notification-consumption sequencing `firmware/src/radio.rs`'s
/// `GpioDio1Wait::wait_high` follows, extracted into a hardware-agnostic
/// reference so it can be exercised on host against a scriptable
/// [`LevelTriggeredLine`] + [`OneShotNotify`] mock — this is what lets
/// `meshcadet-perf-radio-host-validation` host-test the armed / fired /
/// timed-out / spurious-wake state machine `cargo test --workspace` runs,
/// without linking `esp-idf-hal` (`firmware/` is xtensa-only and cannot be
/// host-compiled at all — same constraint this module's own top doc states).
///
/// This model deliberately retains the **pre-arm-once** per-call `arm()` and
/// timeout `disarm()` ordering it was written with: those are NOT what
/// production does any more (production arms once at construction and only
/// re-enables the pin interrupt per fire — see [`ArmOnceState`]). What this
/// function still pins is the half the arm-once fix did not change: sticky
/// notifications are hints, every wake is followed by a fresh level check,
/// a stale wake loops back, and `Asserted` never comes from a notification
/// alone.
///
/// 1. **Fast path**: if the line already reads high, return `Asserted`
///    immediately — no arm, no wait. This is the self-correcting half of
///    the re-arm-race argument: an edge that already landed before this
///    call began is still observed.
/// 2. **Arm** (pre-arm-once): if arming fails, return `ArmFailed` (caller's
///    fallback responsibility — see [`LevelTriggeredLine::arm`]'s doc).
/// 3. **Wait, then re-check**: block on the notification. A notification is
///    a HINT that something happened, not a snapshot of the line right now
///    — [`OneShotNotify`]'s sticky, exactly-once-consumed state can wake
///    this call on a notification left over from an earlier,
///    already-serviced assertion whose line has since gone low again (see
///    this module's doc and `GpioDio1Wait`'s "Lost-wakeup semantics"). So
///    every wake — genuine or stale — is followed by re-reading the line
///    before trusting it:
///    - Line reads high: `Asserted`. The interrupt is deliberately left
///      armed (matches `GpioDio1Wait::wait_high`: no `disarm()` call on
///      this branch — an already-fired level-triggered interrupt has
///      nothing further to protect against until the caller explicitly
///      re-arms via its NEXT `wait_high`-equivalent call).
///    - Line still reads low (the notification was stale): loop back and
///      wait again. The notification has already been consumed
///      (exactly-once), so this genuinely blocks for a fresh edge rather
///      than spinning.
///    - `notify.wait` itself times out: `disarm()`, then `TimedOut` — the
///      timeout-path doc's "so a later, unrelated fire doesn't land on a
///      wait no one issued".
///
/// **Postcondition**: `Asserted` is returned only when the line reads high
/// at the moment of the check — never merely because a notification fired.
/// This mirrors `GpioDio1Wait::wait_high`'s own "Postcondition" doc; unlike
/// the production wait, this reference model has no clock primitive to
/// shrink `timeout_ms` across re-waits (each `notify.wait` call below is
/// still passed the caller's original `timeout_ms`) — deadline-honouring is
/// exercised on the real implementation, not here; what this model pins is
/// the *sequencing*, i.e. that a stale wake does not end the wait early.
pub fn level_triggered_wait(
    line: &mut impl LevelTriggeredLine,
    notify: &mut impl OneShotNotify,
    timeout_ms: u32,
) -> LevelTriggeredOutcome {
    if line.is_high() {
        return LevelTriggeredOutcome::Asserted;
    }
    if line.arm().is_err() {
        return LevelTriggeredOutcome::ArmFailed;
    }
    loop {
        if !notify.wait(timeout_ms) {
            line.disarm();
            return LevelTriggeredOutcome::TimedOut;
        }
        // A notification is a hint, not a snapshot of the line — re-check
        // before trusting it (see this function's doc).
        if line.is_high() {
            return LevelTriggeredOutcome::Asserted;
        }
        // Stale: already consumed, loop back and genuinely wait again.
    }
}

#[cfg(test)]
mod level_triggered_wait_tests {
    use super::*;
    use std::collections::VecDeque;

    /// A scripted [`LevelTriggeredLine`] — call counts recorded so a test
    /// can pin exactly which operations ran, not just the final outcome.
    struct ScriptedLine {
        /// One entry consumed per `is_high()` call; the last entry repeats
        /// once exhausted (so a test can leave a steady-state level without
        /// scripting every call).
        levels: VecDeque<bool>,
        last_level: bool,
        arm_result: Result<(), ArmFailed>,
        arm_calls: u32,
        disarm_calls: u32,
    }

    impl ScriptedLine {
        fn always_low() -> Self {
            Self {
                levels: VecDeque::new(),
                last_level: false,
                arm_result: Ok(()),
                arm_calls: 0,
                disarm_calls: 0,
            }
        }

        fn with_levels(levels: impl IntoIterator<Item = bool>) -> Self {
            Self {
                levels: levels.into_iter().collect(),
                ..Self::always_low()
            }
        }

        fn arm_always_fails(mut self) -> Self {
            self.arm_result = Err(ArmFailed);
            self
        }
    }

    impl LevelTriggeredLine for ScriptedLine {
        fn is_high(&mut self) -> bool {
            self.last_level = self.levels.pop_front().unwrap_or(self.last_level);
            self.last_level
        }

        fn arm(&mut self) -> Result<(), ArmFailed> {
            self.arm_calls += 1;
            self.arm_result
        }

        fn disarm(&mut self) {
            self.disarm_calls += 1;
        }
    }

    /// A scripted [`OneShotNotify`] — one queued outcome per call, ALSO
    /// modelling the real primitive's "a notification posted before this
    /// call is still observed" property when `pending` is pre-seeded true
    /// (see [`OneShotNotify`]'s own doc).
    #[derive(Default)]
    struct ScriptedNotify {
        /// If `true`, the very next `wait()` call returns `true`
        /// immediately (models a notification already posted — e.g. a late
        /// ISR fire from a prior, already-abandoned wait cycle) and clears
        /// itself (exactly-once consumption, per the real primitive).
        pending: bool,
        /// Consulted only when `pending` is false: `true` = a fresh
        /// notification arrives before the deadline, `false` = genuine
        /// timeout.
        arrives_in_time: VecDeque<bool>,
        wait_calls: u32,
    }

    impl OneShotNotify for ScriptedNotify {
        fn wait(&mut self, _timeout_ms: u32) -> bool {
            self.wait_calls += 1;
            if self.pending {
                self.pending = false;
                return true;
            }
            self.arrives_in_time.pop_front().unwrap_or(false)
        }
    }

    // ── armed / fired ────────────────────────────────────────────────────

    #[test]
    fn fast_path_asserts_without_arming_when_already_high() {
        let mut line = ScriptedLine::with_levels([true]);
        let mut notify = ScriptedNotify::default();
        let outcome = level_triggered_wait(&mut line, &mut notify, 20);
        assert_eq!(outcome, LevelTriggeredOutcome::Asserted);
        assert_eq!(line.arm_calls, 0, "fast path must not arm");
        assert_eq!(notify.wait_calls, 0, "fast path must not wait");
    }

    #[test]
    fn armed_then_fired_within_deadline_asserts() {
        // The line goes high at the same moment the genuine edge fires the
        // ISR (that is what a level-triggered interrupt IS): scripted as a
        // second `is_high()` entry so the post-notify re-check observes it.
        let mut line = ScriptedLine::with_levels([false, true]);
        let mut notify = ScriptedNotify {
            arrives_in_time: VecDeque::from([true]),
            ..Default::default()
        };
        let outcome = level_triggered_wait(&mut line, &mut notify, 20);
        assert_eq!(outcome, LevelTriggeredOutcome::Asserted);
        assert_eq!(line.arm_calls, 1);
        assert_eq!(
            line.disarm_calls, 0,
            "the Asserted path must not disarm — matches GpioDio1Wait::wait_high"
        );
    }

    // ── timed-out ────────────────────────────────────────────────────────

    #[test]
    fn armed_then_no_edge_before_deadline_times_out_and_disarms() {
        let mut line = ScriptedLine::always_low();
        let mut notify = ScriptedNotify {
            arrives_in_time: VecDeque::from([false]),
            ..Default::default()
        };
        let outcome = level_triggered_wait(&mut line, &mut notify, 20);
        assert_eq!(outcome, LevelTriggeredOutcome::TimedOut);
        assert_eq!(line.arm_calls, 1);
        assert_eq!(
            line.disarm_calls, 1,
            "the timeout path must disarm exactly once — \"Timeout path\" doc"
        );
    }

    #[test]
    fn arm_failure_is_reported_distinctly_from_a_timeout() {
        // A real caller (`GpioDio1Wait::wait_high`) falls back to a spin
        // poll on THIS outcome specifically, not on a genuine timeout —
        // collapsing the two would silently break that branch.
        let mut line = ScriptedLine::always_low().arm_always_fails();
        let mut notify = ScriptedNotify::default();
        let outcome = level_triggered_wait(&mut line, &mut notify, 20);
        assert_eq!(outcome, LevelTriggeredOutcome::ArmFailed);
        assert_eq!(notify.wait_calls, 0, "must not wait after a failed arm");
    }

    // ── re-arm ordering ──────────────────────────────────────────────────

    #[test]
    fn re_arm_after_a_timeout_arms_again_on_the_next_call() {
        // Third scripted level is the genuine edge's own `is_high()`
        // observation, backing the second call's post-notify re-check.
        let mut line = ScriptedLine::with_levels([false, false, true]);
        let mut notify = ScriptedNotify {
            arrives_in_time: VecDeque::from([false, true]),
            ..Default::default()
        };
        let first = level_triggered_wait(&mut line, &mut notify, 20);
        assert_eq!(first, LevelTriggeredOutcome::TimedOut);
        let second = level_triggered_wait(&mut line, &mut notify, 20);
        assert_eq!(second, LevelTriggeredOutcome::Asserted);
        assert_eq!(
            line.arm_calls, 2,
            "each call must arm fresh — a timed-out wait must not leave a stale \
             armed state the next call silently relies on"
        );
    }

    #[test]
    fn a_level_that_asserts_between_calls_is_caught_by_the_next_calls_fast_path() {
        // The re-arm-race question `GpioDio1Wait`'s doc answers in prose,
        // pinned here as a state-machine test: an edge that lands in the
        // GAP between one call returning TimedOut and the next call
        // beginning is still observed — via the FAST PATH specifically
        // (`arm_calls` stays at 1, from the first call only), not because
        // the second call got lucky racing a fresh arm.
        let mut line = ScriptedLine::with_levels([false, true]);
        let mut notify = ScriptedNotify {
            arrives_in_time: VecDeque::from([false]),
            ..Default::default()
        };
        let first = level_triggered_wait(&mut line, &mut notify, 20);
        assert_eq!(first, LevelTriggeredOutcome::TimedOut);
        let second = level_triggered_wait(&mut line, &mut notify, 20);
        assert_eq!(second, LevelTriggeredOutcome::Asserted);
        assert_eq!(
            line.arm_calls, 1,
            "the second call's fast path must short-circuit before arming again"
        );
    }

    // ── spurious/stale wake (a wake is a hint, not a snapshot of the line —
    //    but a wake that IS still live is observed, not lost) ─────────────

    #[test]
    fn a_stale_pending_notification_with_the_line_low_keeps_waiting_and_can_time_out() {
        // The defect this pins the fix for: a notification pending from
        // BEFORE this call began (`ScriptedNotify::pending`) models a
        // FreeRTOS task notification left over from an earlier,
        // already-serviced-and-cleared DIO1 assertion — see
        // `GpioDio1Wait`'s "Lost-wakeup semantics" doc for how that
        // notification survives. If the line reads low when this call
        // checks it, that notification is stale and must NOT be reported
        // as `Asserted` — the wait must keep waiting for a genuine edge
        // instead (`GpioDio1Wait`'s "Postcondition" doc: `Asserted` ⇒ DIO1
        // is asserted right now).
        let mut line = ScriptedLine::always_low();
        let mut notify = ScriptedNotify {
            pending: true,
            arrives_in_time: VecDeque::from([false]),
            ..Default::default()
        };
        let outcome = level_triggered_wait(&mut line, &mut notify, 20);
        assert_eq!(outcome, LevelTriggeredOutcome::TimedOut);
        assert_eq!(
            notify.wait_calls, 2,
            "the stale pending notification must be consumed, then a fresh wait issued"
        );
        assert_eq!(
            line.disarm_calls, 1,
            "the eventual genuine timeout must still disarm"
        );
    }

    #[test]
    fn a_stale_pending_notification_does_not_prevent_a_later_genuine_edge_asserting() {
        // Same stale start as above, but a genuine edge follows within the
        // same call: the first, stale wake must not have ended the wait
        // permanently.
        let mut line = ScriptedLine::with_levels([false, false, true]);
        let mut notify = ScriptedNotify {
            pending: true,
            arrives_in_time: VecDeque::from([true]),
            ..Default::default()
        };
        let outcome = level_triggered_wait(&mut line, &mut notify, 20);
        assert_eq!(outcome, LevelTriggeredOutcome::Asserted);
        assert_eq!(notify.wait_calls, 2);
    }

    #[test]
    fn a_pending_notification_whose_level_is_still_high_asserts_immediately() {
        // The genuine lost-wakeup property, preserved: an ISR that fired
        // between the previous call ending and this one beginning, whose
        // assertion is STILL live (line reads high right now), must be
        // reported `Asserted` on this call's first wake — not require a
        // second, redundant edge. This is the case `GpioDio1Wait`'s
        // "Lost-wakeup semantics" doc names directly.
        let mut line = ScriptedLine::with_levels([false, true]);
        let mut notify = ScriptedNotify {
            pending: true,
            ..Default::default()
        };
        let outcome = level_triggered_wait(&mut line, &mut notify, 20);
        assert_eq!(outcome, LevelTriggeredOutcome::Asserted);
        assert_eq!(
            notify.wait_calls, 1,
            "a still-high pending notification must assert on the first wait, not require a second"
        );
        assert_eq!(
            line.arm_calls, 1,
            "must still arm before consulting the notifier"
        );
    }

    #[test]
    fn a_consumed_notification_does_not_bleed_into_a_second_unrelated_wait() {
        // The other half of "observed, not lost" — EXACTLY once. If the
        // mock's exactly-once consumption (`ScriptedNotify::wait`'s
        // `pending = false` reset, modelling the real primitive's state
        // reset on every successful receipt — see `OneShotNotify`'s doc)
        // ever regressed to "sticky forever", this second, unrelated call
        // (no new edge scripted, line back to low) would incorrectly also
        // report Asserted.
        let mut line = ScriptedLine::with_levels([false, true, false]);
        let mut notify = ScriptedNotify {
            pending: true,
            arrives_in_time: VecDeque::from([false]),
            ..Default::default()
        };
        let first = level_triggered_wait(&mut line, &mut notify, 20);
        assert_eq!(first, LevelTriggeredOutcome::Asserted);
        let second = level_triggered_wait(&mut line, &mut notify, 20);
        assert_eq!(
            second,
            LevelTriggeredOutcome::TimedOut,
            "a notification already consumed by the first call must not also \
             satisfy a second, later call with no new edge"
        );
    }
}

/// Tests for the arm-once decision logic `GpioDio1Wait::wait_high` drives at
/// runtime: exactly one arm, performed by the first *blocking* wait, at most
/// one cheap re-enable per actual fire, and the bounded spin-poll (with no
/// further GPIO/ISR calls) after either fails. The harness below is the exact
/// sequence of `GpioDio1Wait::wait_high`, with the hardware replaced by
/// counters; it is what turns "the steady-state path no longer calls
/// `enable_interrupt`" and "construction allocates no interrupt line" from
/// code-reading claims into assertions.
#[cfg(test)]
mod arm_once_state_tests {
    use super::*;

    /// One simulated `GpioDio1Wait`: the pin level, the arm-once state, and
    /// the two driver-call counters the fix is about.
    struct WaitHarness {
        line_high: bool,
        state: ArmOnceState,
        /// The one-time arm's result when the first blocking wait asks for it.
        arm_will_succeed: bool,
        /// `set_interrupt_type` + `enable_interrupt` calls. Exactly one, on the
        /// first blocking wait — never at construction, never per poll.
        enable_interrupt_calls: u32,
        /// `gpio_intr_enable` calls: one per fire, never per wait.
        re_enable_calls: u32,
    }

    impl WaitHarness {
        /// `GpioDio1Wait::new`:
        /// `state = ArmOnceState::unarmed()`, no driver call at all.
        fn new(arm_ok: bool) -> Self {
            Self {
                line_high: false,
                state: ArmOnceState::unarmed(),
                arm_will_succeed: arm_ok,
                enable_interrupt_calls: 0,
                re_enable_calls: 0,
            }
        }

        /// `wait_high`'s fast path: a high line returns `Asserted` without any
        /// driver call at all (deliberately before `prepare_to_block`).
        fn fast_path_asserted(&self) -> bool {
            self.line_high
        }

        /// `wait_high`'s pre-block step. `false` means "use the bounded
        /// spin-poll" — the harness does not model the poll itself because
        /// its cost is not under test here.
        fn prepare_to_block(&mut self) -> bool {
            match self.state.next_action() {
                InterruptAction::Arm => {
                    self.enable_interrupt_calls += 1;
                    self.state.note_armed(self.arm_will_succeed);
                    self.arm_will_succeed
                }
                InterruptAction::SpinPoll => false,
                InterruptAction::Block => true,
                InterruptAction::ReEnable => {
                    self.re_enable_calls += 1;
                    self.state.note_reenable(true);
                    true
                }
            }
        }

        /// One `wait_high` call that times out with no packet (the
        /// continuous-RX steady state) or asserts on the fast path.
        fn wait_high_idle(&mut self) {
            if self.fast_path_asserted() {
                return;
            }
            // `false` means the bounded spin-poll would run; the poll itself is
            // not modelled. The notification wait timing out here leaves the
            // interrupt armed (there is no disarm on the timeout path).
            let _ = self.prepare_to_block();
        }

        /// The HAL ISR ran: it disabled the pin interrupt, then signalled.
        fn isr_fired(&mut self) {
            self.line_high = true;
            self.state.note_fired();
        }

        /// The application issued ClearIrqStatus: DIO1 latches low again.
        fn clear_line(&mut self) {
            self.line_high = false;
        }
    }

    #[test]
    fn construction_does_not_arm_and_the_first_blocking_wait_arms_exactly_once() {
        // The regression this pins: `Radio::init` must cost no interrupt line,
        // because the GPIO ISR service install is a non-shared level-1..3
        // `esp_intr_alloc` and the Heltec's core 0 has none left by then.
        let mut h = WaitHarness::new(true);
        assert_eq!(
            h.enable_interrupt_calls, 0,
            "construction (Radio::init) must not arm — no interrupt line yet"
        );
        assert!(h.state.is_unarmed());

        h.wait_high_idle();
        assert_eq!(h.enable_interrupt_calls, 1, "the first block arms once");
        assert!(h.state.is_armed());

        for _ in 0..100_000 {
            h.wait_high_idle();
        }
        assert_eq!(
            h.enable_interrupt_calls, 1,
            "later waits must never re-arm, however many there are"
        );
    }

    #[test]
    fn a_fast_path_assertion_does_not_arm() {
        // A line that is already high needs no interrupt to be observed, so the
        // arm stays deferred (and the interrupt line stays unclaimed) until a
        // wait that actually has to block.
        let mut h = WaitHarness::new(true);
        h.line_high = true;
        for _ in 0..1_000 {
            h.wait_high_idle();
        }
        assert_eq!(h.enable_interrupt_calls, 0);
        assert!(h.state.is_unarmed());

        h.clear_line();
        h.wait_high_idle();
        assert_eq!(h.enable_interrupt_calls, 1);
        assert!(h.state.is_armed());
    }

    #[test]
    fn steady_state_waits_never_call_enable_interrupt_more_than_once() {
        // 100 000 RX polls with nothing arriving is the scenario that killed
        // the Heltec: the old code called `enable_interrupt` on every one.
        // Under arm-once, all of them take `Block`.
        let mut h = WaitHarness::new(true);
        for _ in 0..100_000 {
            h.wait_high_idle();
        }
        assert_eq!(
            h.enable_interrupt_calls, 1,
            "the pin interrupt must be armed exactly once"
        );
        assert_eq!(
            h.re_enable_calls, 0,
            "a timed-out wait must not touch the interrupt at all"
        );
    }

    #[test]
    fn one_fire_costs_exactly_one_re_enable_not_one_per_wait() {
        let mut h = WaitHarness::new(true);
        h.wait_high_idle();
        h.isr_fired();
        h.clear_line();
        h.wait_high_idle();
        assert_eq!(h.re_enable_calls, 1, "the fire needs one re-enable");

        for _ in 0..100_000 {
            h.wait_high_idle();
        }
        assert_eq!(
            h.re_enable_calls, 1,
            "subsequent idle waits must not re-enable again"
        );
        assert_eq!(h.enable_interrupt_calls, 1);
    }

    #[test]
    fn fast_path_assertions_defer_the_re_enable_to_the_next_blocking_wait() {
        // A fire while the line stays high is observed by the fast path, which
        // must not call into the driver at all. The pending re-enable is then
        // performed exactly once, by the next wait that actually blocks.
        let mut h = WaitHarness::new(true);
        h.wait_high_idle();
        h.isr_fired();
        h.wait_high_idle();
        assert_eq!(
            h.re_enable_calls, 0,
            "the fast path must not re-enable the interrupt"
        );

        h.clear_line();
        h.wait_high_idle();
        assert_eq!(h.re_enable_calls, 1);
    }

    #[test]
    fn failed_initial_arm_selects_the_bounded_spin_poll_for_every_wait() {
        let mut h = WaitHarness::new(false);
        for _ in 0..1_000 {
            h.wait_high_idle();
        }
        assert!(h.state.is_fallback());
        assert_eq!(h.enable_interrupt_calls, 1, "one attempt, not one per wait");
        assert_eq!(h.re_enable_calls, 0);
    }

    #[test]
    fn the_arm_state_machine_has_an_explicit_not_yet_armed_state() {
        let mut state = ArmOnceState::unarmed();
        assert!(state.is_unarmed());
        assert!(!state.is_armed());
        assert!(!state.is_fallback());
        assert_eq!(state.next_action(), InterruptAction::Arm);
        // Asking again before the arm result is recorded must not invent a
        // second action: the caller owns "arm now, then `note_armed`".
        assert_eq!(state.next_action(), InterruptAction::Arm);

        state.note_armed(true);
        assert!(!state.is_unarmed());
        assert!(state.is_armed());
        assert_eq!(state.next_action(), InterruptAction::Block);

        let mut failed = ArmOnceState::unarmed();
        failed.note_armed(false);
        assert!(failed.is_fallback());
        assert!(!failed.is_unarmed());
        assert_eq!(failed.next_action(), InterruptAction::SpinPoll);
    }

    #[test]
    fn failed_re_enable_degrades_permanently_instead_of_retrying_per_wait() {
        let mut state = ArmOnceState::unarmed();
        state.note_armed(true);
        assert_eq!(state.next_action(), InterruptAction::Block);

        state.note_fired();
        assert_eq!(state.next_action(), InterruptAction::ReEnable);

        state.note_reenable(false);
        assert!(state.is_fallback());
        for _ in 0..1_000 {
            assert_eq!(
                state.next_action(),
                InterruptAction::SpinPoll,
                "after a failed re-enable the wait must never ask for another one"
            );
        }
    }

    #[test]
    fn a_successful_re_enable_returns_to_the_blocking_state() {
        let mut state = ArmOnceState::unarmed();
        state.note_armed(true);
        state.note_fired();
        state.note_reenable(true);
        assert_eq!(state.next_action(), InterruptAction::Block);
        // A second fire asks for exactly one more re-enable.
        state.note_fired();
        assert_eq!(state.next_action(), InterruptAction::ReEnable);
        state.note_reenable(true);
        assert_eq!(state.next_action(), InterruptAction::Block);
        assert!(!state.is_fallback());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quantize_rounds_up_to_next_tick() {
        // Edge lands mid-tick: observed at the next tick boundary, not the
        // edge time itself — this is exactly the up-to-1-tick quantization
        // the campaign plan measured against the shipped spin-poll.
        assert_eq!(quantize_spin_poll_ms(1, 1), 1);
        assert_eq!(quantize_spin_poll_ms(3, 5), 5);
        assert_eq!(quantize_spin_poll_ms(5, 5), 5); // exact multiple: no extra wait
        assert_eq!(quantize_spin_poll_ms(6, 5), 10);
    }

    #[test]
    fn quantize_zero_edge_is_observed_at_zero() {
        assert_eq!(quantize_spin_poll_ms(0, 5), 0);
    }

    #[test]
    fn quantize_zero_tick_is_a_continuous_poll_noop() {
        // Degenerate input must not panic (division by zero) and must not
        // silently invent quantization for a strategy that has none.
        assert_eq!(quantize_spin_poll_ms(7, 0), 7);
        assert_eq!(quantize_spin_poll_ms(0, 0), 0);
    }

    /// A trivial host mock proving the trait boundary this module exists
    /// for: something with zero hardware dependency can stand in for
    /// `GpioDio1Wait` and be driven identically at both call sites.
    struct ScriptedWait {
        kind: Dio1WaitKind,
        edge_at_ms: Option<u32>,
    }

    impl Dio1Wait for ScriptedWait {
        fn kind(&self) -> Dio1WaitKind {
            self.kind
        }

        fn wait_high(&mut self, timeout_ms: u32) -> Dio1WaitOutcome {
            match self.edge_at_ms {
                Some(edge) if edge <= timeout_ms => Dio1WaitOutcome::Asserted,
                _ => Dio1WaitOutcome::TimedOut,
            }
        }
    }

    #[test]
    fn scripted_wait_reports_asserted_within_deadline() {
        let mut w = ScriptedWait {
            kind: Dio1WaitKind::Notify,
            edge_at_ms: Some(10),
        };
        assert_eq!(w.wait_high(20), Dio1WaitOutcome::Asserted);
    }

    #[test]
    fn scripted_wait_reports_timeout_past_deadline() {
        let mut w = ScriptedWait {
            kind: Dio1WaitKind::SpinPoll { tick_ms: 1 },
            edge_at_ms: Some(30),
        };
        assert_eq!(w.wait_high(20), Dio1WaitOutcome::TimedOut);
    }
}
