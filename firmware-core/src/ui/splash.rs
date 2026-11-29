// SPDX-License-Identifier: GPL-3.0-only
//! Boot splash screen — pure dismissal-gate decision.
//!
//! The `slint::slint!{}` view and the `SplashScreen` Rust wrapper (the
//! ripple animation choreography) stay in
//! `firmware/src/ui/screens/splash.rs` — they depend on Slint; only the
//! plain-data dismissal predicate below moves here so its tests execute
//! under `cargo test --workspace` (this crate is a detached, cross-compiled
//! workspace — see `Cargo.toml`'s doc comment — so a `#[cfg(test)]` block
//! written there would type-check but never run). See
//! `docs/adr/0005-firmware-core-extraction.md`.

/// Pure decision function for the boot-splash dismissal gate (see
/// `screens::splash` module doc and `UiRuntime::SPLASH_MIN_MS`/
/// `SPLASH_MAX_MS`). Extracted as a pure function so the core acceptance
/// logic (animation always completes, splash never lingers once settled,
/// defensive cap) has host-checkable unit tests independent of the
/// Slint/display stack.
///
/// `elapsed_ms` is measured from the splash's first `step()` tick (used ONLY
/// by the `max_ms` defensive cap below). `animation_elapsed_ms` is `None`
/// until `UiRuntime::step()` actually fires `SplashScreen::start_animation()`
/// (gated on `mark_app_ready()` — see that method's doc), and `Some(ms)`
/// thereafter, measured from ITS OWN clock (`splash_animation_started_ms`) —
/// a different, later zero point than `elapsed_ms` whenever `mark_app_ready()`
/// arrives after the splash's first tick.
///
/// Dismiss once EITHER:
/// - `animation_elapsed_ms` is `Some(ms)` with `ms >= min_ms` (normal path:
///   the one-shot splash animation has started AND had time to finish), OR
/// - the animation has NOT started and `elapsed_ms >= max_ms` (defensive cap).
///
/// The two branches are **exclusive, not additive**: once the animation has
/// started, only its own clock decides. `max_ms` is a wedge guard for "boot
/// never reached `mark_app_ready()` at all", not a second, earlier settle
/// deadline. It used to be an unconditional second chance to dismiss, which
/// made the cap, not the animation, the normal dismissal path on any board
/// whose bring-up reached `mark_app_ready()` later than `max_ms - min_ms`
/// after the splash's first tick — on the Heltec V4 (portrait: `min_ms`
/// 1750, `max_ms` 2500, i.e. a 750 ms window) bring-up takes ~1.2 s, so the
/// cap always landed ~430 ms *before* the 1750 ms floor and every boot
/// dismissed mid-hold with
/// `splash SPLASH_MAX_MS reached before the intro animation settled`. The
/// animation's clock is monotonic and its floor is always reached, so the
/// exclusive form still cannot wedge the UI; it only stops the cap from
/// truncating an animation that legitimately started late.
///
/// Consequence worth knowing when reading boot timings: a boot that marks the
/// app ready at `t_ready` ms keeps the splash for `t_ready + min_ms` (bounded,
/// because `t_ready` is bounded by whenever the caller gives up on boot), and
/// only a boot that never marks ready is bounded by `max_ms`.
pub fn splash_should_dismiss(
    elapsed_ms: u64,
    animation_elapsed_ms: Option<u64>,
    min_ms: u64,
    max_ms: u64,
) -> bool {
    match animation_elapsed_ms {
        // Started: the animation's own clock is the settle deadline, and it
        // always reaches it. `elapsed_ms`/`max_ms` are not consulted.
        Some(ms) => ms >= min_ms,
        // Never started: the only way out is the defensive cap.
        None => elapsed_ms >= max_ms,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Mirrors `UiRuntime::SPLASH_MIN_MS`/`SPLASH_MAX_MS` (inlined rather than
    // referenced: those are private associated consts on a lifetime-generic
    // type, and `splash_should_dismiss` takes the thresholds as plain
    // parameters precisely so callers — including these tests — don't need
    // a concrete `UiRuntime<'d>` to exercise it).
    const MIN_MS: u64 = 1600;
    const MAX_MS: u64 = 2400;

    // Portrait (Heltec 240x320) twins of the two constants above — mirrors of
    // `UiRuntime`'s `#[cfg(feature = "board-heltec-v4")]` values. This crate
    // has no board feature, so both envelopes are pinned here; see
    // `screens::splash_portrait`'s "Re-timing" section for why the portrait
    // pair is larger (a 1300 ms ripple cycle, then the same 450 ms settled
    // hold the landscape pair keeps after its 1150 ms cycle).
    const PORTRAIT_MIN_MS: u64 = 1750;
    const PORTRAIT_MAX_MS: u64 = 2500;

    #[test]
    fn animation_not_started_never_dismisses_below_max() {
        assert!(!splash_should_dismiss(0, None, MIN_MS, MAX_MS));
        assert!(!splash_should_dismiss(MAX_MS - 1, None, MIN_MS, MAX_MS));
    }

    #[test]
    fn animation_started_but_not_settled_waits() {
        // The animation has started (app_ready fired and `start_animation()`
        // ran) but hasn't had time to play through — must NOT dismiss yet,
        // regardless of how much boot-clock time (`elapsed_ms`) has passed.
        assert!(!splash_should_dismiss(0, Some(0), MIN_MS, MAX_MS));
        assert!(!splash_should_dismiss(
            MIN_MS - 1,
            Some(MIN_MS - 1),
            MIN_MS,
            MAX_MS
        ));
    }

    #[test]
    fn animation_settled_dismisses() {
        assert!(splash_should_dismiss(MIN_MS, Some(MIN_MS), MIN_MS, MAX_MS));
        assert!(splash_should_dismiss(
            MIN_MS + 500,
            Some(MIN_MS + 500),
            MIN_MS,
            MAX_MS
        ));
    }

    #[test]
    fn animation_started_late_settles_on_its_own_clock_not_the_boot_clock() {
        // The whole point of decoupling the two clocks: `mark_app_ready()` can
        // fire well after the splash's first `step()` tick. Here the boot
        // clock (`elapsed_ms`) is already past `MIN_MS`, but the animation
        // only just started (`animation_elapsed_ms = Some(0)`) — must still
        // wait for the ANIMATION's own clock to reach `MIN_MS`, not dismiss
        // just because the boot clock did.
        assert!(!splash_should_dismiss(
            MIN_MS + 200,
            Some(0),
            MIN_MS,
            MAX_MS
        ));
        assert!(splash_should_dismiss(
            MIN_MS + 200,
            Some(MIN_MS),
            MIN_MS,
            MAX_MS
        ));
    }

    #[test]
    fn max_cap_dismisses_even_when_animation_never_started() {
        assert!(splash_should_dismiss(MAX_MS, None, MIN_MS, MAX_MS));
        assert!(splash_should_dismiss(MAX_MS + 1000, None, MIN_MS, MAX_MS));
    }

    // The Heltec V4 field regression this branch fixes. The cap is measured
    // from the splash's first `step()` tick; `mark_app_ready()` (and with it
    // the animation's own clock) arrives only after the radio/GPS/history
    // bring-up, ~1.2 s later. The 2500 ms cap therefore landed before the
    // portrait floor of 1750 ms had elapsed on the animation's clock, and
    // every boot dismissed by cap while logging
    // "SPLASH_MAX_MS (2500 ms) reached before the intro animation settled".
    // The cap must NOT preempt a started animation.
    #[test]
    fn the_cap_never_preempts_a_started_animation() {
        assert!(!splash_should_dismiss(MAX_MS, Some(0), MIN_MS, MAX_MS));
        assert!(!splash_should_dismiss(
            MAX_MS,
            Some(MIN_MS - 1),
            MIN_MS,
            MAX_MS
        ));
        assert!(!splash_should_dismiss(
            MAX_MS + 10_000,
            Some(MIN_MS - 1),
            MIN_MS,
            MAX_MS
        ));
        // ... and the very next millisecond of the animation's own clock
        // dismisses, so the exclusive form is not a hidden extension.
        assert!(splash_should_dismiss(
            MAX_MS + 10_000,
            Some(MIN_MS),
            MIN_MS,
            MAX_MS
        ));
    }

    #[test]
    fn a_late_app_ready_still_gets_the_portrait_settled_hold() {
        // Numbers from the Heltec boot log that opened this bug: the ripple's
        // dedicated render loop reported `done (1318 ms elapsed)` and the gate
        // then logged the cap firing. Model it as ~1.2 s to `mark_app_ready()`
        // plus one full 1300 ms ripple cycle on the animation's own clock.
        const APP_READY_MS: u64 = 1200;
        const RIPPLE_TOTAL_MS: u64 = 1300;
        // The gate's first post-ripple tick: the boot clock has reached the
        // cap, the animation clock has finished its first cycle but not the
        // settled hold. Must NOT dismiss (this is the logged bug).
        assert!(!splash_should_dismiss(
            APP_READY_MS + RIPPLE_TOTAL_MS,
            Some(RIPPLE_TOTAL_MS),
            PORTRAIT_MIN_MS,
            PORTRAIT_MAX_MS
        ));
        // 450 ms later the animation's own floor is reached and the splash
        // dismisses as *settled*, past the cap and (correctly) regardless of
        // it.
        assert!(splash_should_dismiss(
            APP_READY_MS + PORTRAIT_MIN_MS,
            Some(PORTRAIT_MIN_MS),
            PORTRAIT_MIN_MS,
            PORTRAIT_MAX_MS
        ));
        // Same boot if `mark_app_ready()` never arrives: the cap still clears
        // the static logo on its own.
        assert!(splash_should_dismiss(
            PORTRAIT_MAX_MS,
            None,
            PORTRAIT_MIN_MS,
            PORTRAIT_MAX_MS
        ));
    }

    // Pins the coordination constraint between the two thresholds
    // themselves, not just `splash_should_dismiss`'s branch logic — a future
    // edit to either constant (or to the splash animation's total duration
    // in `screens::splash`) that breaks the "lingers a bit longer, total
    // time still ~2-2.5 s max, animation still completes" envelope should
    // fail here rather than only be caught by eyeballing the on-device
    // timing.
    // These three assertions compare `MIN_MS`/`MAX_MS`/`SPLASH_ANIMATION_TOTAL_MS`
    // — all `const` — so clippy's `assertions_on_constants` lint fires (the
    // outcome is statically known). Deliberately kept as ordinary runtime
    // `assert!`s rather than clippy's suggested `const { assert!(..) }`: this
    // is a `#[test]` pinning a coordination invariant between the two
    // thresholds, the same shape as every other test in this module, and
    // moving it into a const-eval context would be a behavior change (a
    // `cargo test` failure vs. a `cargo build` failure) this extraction —
    // a behavior-preserving move — does not authorize.
    #[test]
    #[allow(clippy::assertions_on_constants)]
    fn min_and_max_stay_within_the_acceptance_envelope() {
        // Animation timeline total, from `screens::splash`'s module doc.
        const SPLASH_ANIMATION_TOTAL_MS: u64 = 1150;
        // Portrait twin, from `screens::splash_portrait`'s "Re-timing" table
        // (ring 1 1000 ms, ring 2 +300 ms delay / 1000 ms).
        const PORTRAIT_SPLASH_ANIMATION_TOTAL_MS: u64 = 1300;
        assert!(
            MIN_MS >= SPLASH_ANIMATION_TOTAL_MS,
            "SPLASH_MIN_MS must stay >= the one-shot animation's total \
             duration or the splash can dismiss mid-animation",
        );
        assert!(
            MIN_MS < MAX_MS,
            "the defensive cap must sit above the floor"
        );
        assert!(
            MAX_MS <= 2500,
            "SPLASH_MAX_MS must stay within the ~2-2.5 s acceptance budget",
        );
        assert!(
            PORTRAIT_MIN_MS >= PORTRAIT_SPLASH_ANIMATION_TOTAL_MS,
            "the portrait SPLASH_MIN_MS must stay >= the portrait ripple's total \
             duration or the splash can dismiss mid-animation",
        );
        assert!(
            PORTRAIT_MIN_MS < PORTRAIT_MAX_MS,
            "the portrait defensive cap must sit above the portrait floor"
        );
        assert!(
            PORTRAIT_MAX_MS <= 2500,
            "the portrait SPLASH_MAX_MS must stay within the ~2-2.5 s \
             acceptance budget",
        );
        // The portrait composition re-times the ring rather than re-scaling
        // it (the frame-relative expansion rate is what is held constant), so
        // its cycle is longer than the landscape one. Pin that direction: a
        // future edit that "fixes" the portrait pair back onto the landscape
        // numbers without re-checking the ring duration would otherwise pass
        // the three assertions above.
        assert!(
            PORTRAIT_SPLASH_ANIMATION_TOTAL_MS > SPLASH_ANIMATION_TOTAL_MS,
            "the portrait ripple cycle is deliberately longer than the \
             landscape one (see screens::splash_portrait's Re-timing section)",
        );
    }
}
