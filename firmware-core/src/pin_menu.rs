// SPDX-License-Identifier: GPL-3.0-only
//! PIN-gated on-device admin menu — runtime toggle logic.
//!
//! This module is pure Rust with NO ESP-IDF dependencies so its tests compile
//! on a stable host toolchain (`cargo test` from the workspace root).
//!
//! # Responsibilities
//!
//! - `verify_pin()`: constant-time PIN check.
//! - `apply_menu_action()`: apply a `MenuAction` to `RuntimeSettings`,
//!   reporting an explicit refusal when an action would create an
//!   unsatisfiable lock (see [`MenuActionOutcome`]).
//! - Callers (e.g. an on-device OLED menu loop) are responsible for:
//!   - Soliciting the PIN from the user (button / touchpad input).
//!   - Persisting `RuntimeSettings` to NVS after `apply_menu_action` returns.
//!   - Enforcing lock flags before presenting the menu.
//!
//! # Security notes
//!
//! `verify_pin` uses a constant-time byte comparison that does not short-circuit
//! on mismatch.  This avoids timing side-channels on devices without hardware
//! constant-time facilities.  A zero-length stored PIN means "no PIN set" and
//! always returns `false` regardless of the entered PIN.

use protocol::provisioning::{
    LOCK_NO_DEVICE_DISABLE, LOCK_SCREEN_ENABLE, LOCK_TIMEOUT_DEFAULT_S, LOCK_TIMEOUT_MAX_S,
    LOCK_TIMEOUT_MIN_S,
};

/// Every currently-defined `lock_flags` bit — [`LOCK_SCREEN_ENABLE`] ∪
/// [`LOCK_NO_DEVICE_DISABLE`] (deep-review pass 1, F3). [`MenuAction::
/// SetLockFlags`] masks its raw wire byte against this before storing it, so
/// an undefined/reserved bit set by a future or malformed wire payload can
/// never persist into `lock_flags` and later be silently reinterpreted once
/// a bit beyond these two is ever defined.
const LOCK_FLAGS_DEFINED_MASK: u8 = LOCK_SCREEN_ENABLE | LOCK_NO_DEVICE_DISABLE;

/// Maximum PIN length in bytes (matches `provisioning::MAX_PIN_LEN`).
pub const MAX_PIN_LEN: usize = 16;

/// Maximum number of contacts tracked for per-contact telemetry toggle.
pub const MAX_CONTACTS: usize = 16;

/// Screen-sleep (backlight-off) inactivity timeout, in whole seconds.
///
/// `0` is the sentinel for "never sleep" (a deliberate design decision, 2026-07-03 —
/// chosen over a separate disable toggle). Valid range is `0..=SCREEN_SLEEP_MAX_S`.
pub const SCREEN_SLEEP_DEFAULT_S: u8 = 30;
/// Upper bound of the screen-sleep timeout range (inclusive).
pub const SCREEN_SLEEP_MAX_S: u8 = 120;

/// Backlight brightness, as a percentage of full LEDC duty (`TDeckDisplay::
/// set_brightness`).
///
/// `100` reproduces today's shipped on/off behavior exactly (`set_backlight(true)`
/// == full duty) — the plan of record (`meshcadet-power-optimization` Phase 4)
/// is explicit that this leg must not change the shipped default; only the
/// user, via the admin-menu stepper, moves it below 100.
pub const BACKLIGHT_BRIGHTNESS_DEFAULT_PCT: u8 = 100;
/// Upper bound of the brightness range (inclusive) — 100% = full duty.
pub const BACKLIGHT_BRIGHTNESS_MAX_PCT: u8 = 100;
/// Lower bound of the brightness range (inclusive). Deliberately non-zero:
/// `0` would leave the panel visibly dark while the screen is nominally
/// *awake* — screen-off is a distinct, separately-owned state
/// (`screen_sleep_timeout_s` / `set_backlight(false)`), never an overloaded
/// brightness value (same non-overloading discipline `lock_timeout_s`
/// already established for its own timeout field — see that field's doc).
pub const BACKLIGHT_BRIGHTNESS_MIN_PCT: u8 = 10;

// ── RuntimeSettings ───────────────────────────────────────────────────────────

/// Mutable runtime settings that the on-device admin menu can toggle.
///
/// These are separate from the provisioning config (contacts, channels, radio)
/// and can be changed without a laptop after a PIN is verified.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuntimeSettings {
    /// Whether visual notifications are active (LED/screen).
    pub notif_visual: bool,
    /// Whether audible notifications are active (buzzer).
    pub notif_audible: bool,
    /// Per-contact telemetry enable flags.  Index matches contact slot.
    pub contact_telemetry: [bool; MAX_CONTACTS],
    /// Number of contact slots in use (0..=MAX_CONTACTS).
    pub contact_count: u8,
    /// Feature-lock flags (see `protocol::provisioning::LOCK_*`).
    pub lock_flags: u8,
    /// Screen-sleep (backlight-off) inactivity timeout, in seconds.
    /// `0..=SCREEN_SLEEP_MAX_S`; `0` means "never sleep". Default
    /// `SCREEN_SLEEP_DEFAULT_S` (30s).
    pub screen_sleep_timeout_s: u8,
    /// Screen-lock idle timeout, in seconds — independent of
    /// `screen_sleep_timeout_s` (plan D1: shared `last_activity_ms` clock,
    /// no shared field, no grace period). Valid range
    /// `LOCK_TIMEOUT_MIN_S..=LOCK_TIMEOUT_MAX_S`. **No zero sentinel** —
    /// on/off rides `lock_flags` bit 0 (`LOCK_SCREEN_ENABLE`), never an
    /// overloaded timeout value (plan D1's explicit rejection of the
    /// screen-sleep sentinel pattern for this field).
    pub lock_timeout_s: u16,
    /// Backlight brightness, `BACKLIGHT_BRIGHTNESS_MIN_PCT..=BACKLIGHT_BRIGHTNESS_MAX_PCT`
    /// (10..=100), as a percentage of full LEDC duty applied via
    /// `TDeckDisplay::set_brightness` while the screen is awake. Default
    /// `BACKLIGHT_BRIGHTNESS_DEFAULT_PCT` (100%) reproduces today's
    /// always-full-duty behavior untouched.
    pub backlight_brightness: u8,
}

impl RuntimeSettings {
    /// Create a default `RuntimeSettings` with notifications enabled, no locks,
    /// and all contact telemetry disabled.
    pub fn default_enabled() -> Self {
        Self {
            notif_visual: true,
            notif_audible: true,
            contact_telemetry: [false; MAX_CONTACTS],
            contact_count: 0,
            lock_flags: 0,
            screen_sleep_timeout_s: SCREEN_SLEEP_DEFAULT_S,
            lock_timeout_s: LOCK_TIMEOUT_DEFAULT_S,
            backlight_brightness: BACKLIGHT_BRIGHTNESS_DEFAULT_PCT,
        }
    }
}

impl Default for RuntimeSettings {
    fn default() -> Self {
        Self::default_enabled()
    }
}

// ── MenuAction ────────────────────────────────────────────────────────────────

/// A single action the admin menu can apply to `RuntimeSettings`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MenuAction {
    /// Enable or disable visual notifications.
    SetNotifVisual(bool),
    /// Enable or disable audible notifications.
    SetNotifAudible(bool),
    /// Enable or disable telemetry forwarding for a contact slot.
    ///
    /// `apply_menu_action` below has a full, test-covered handler for this,
    /// but no on-device screen constructs it yet — `ui::mod::navigate_to_admin_menu`
    /// only wires up notif-visual/audible and screen-sleep-timeout today.
    /// Kept for the per-contact telemetry toggle screen this is designed for.
    #[allow(dead_code)]
    SetContactTelemetry {
        /// Contact slot index (0..MAX_CONTACTS).
        contact_index: usize,
        /// Whether telemetry is enabled for this contact.
        enabled: bool,
    },
    /// Overwrite all feature-lock flags at once.
    ///
    /// `apply_menu_action` masks the raw byte against
    /// [`LOCK_FLAGS_DEFINED_MASK`] before storing it — the wire byte this
    /// rides in (`FRAME_SET_LOCK_CONFIG`'s `lock_flags`) is a full `u8` with
    /// only bits 0/1 currently defined; storing it unmasked would let any
    /// undefined/reserved bit a future or malformed host write sets persist
    /// into NVS and be silently reinterpreted the moment a bit beyond these
    /// two is ever defined (deep-review pass 1, F3).
    ///
    /// Same status as `SetContactTelemetry` above: handled, tested, not yet
    /// reachable from any on-device menu row.
    ///
    /// Lockout fence: a payload carrying [`LOCK_SCREEN_ENABLE`] is REFUSED
    /// (`MenuActionOutcome::RefusedLockNeedsPin`) when no lock PIN is stored —
    /// the enable bit is stripped rather than persisted, because the lock
    /// screen can only be satisfied by that PIN. A payload without the enable
    /// bit (e.g. `--disable`'s `0`) is always applied.
    #[allow(dead_code)]
    SetLockFlags(u8),
    /// Set the screen-sleep inactivity timeout, in seconds. Clamped to
    /// `0..=SCREEN_SLEEP_MAX_S` by `apply_menu_action` — `0` means never sleep.
    SetScreenSleepTimeout(u8),
    /// Enable or disable the screen lock. Sets/clears `lock_flags` bit 0
    /// (`LOCK_SCREEN_ENABLE`) only — bit 1 (`LOCK_NO_DEVICE_DISABLE`, reserved,
    /// not shipped this campaign) and any other bits are left untouched.
    ///
    /// Enabling is REFUSED when no lock PIN is stored (the lock screen could
    /// never be unlocked); disabling is always applied, including from the
    /// inconsistent enabled-without-PIN state an older build could persist.
    SetLockEnabled(bool),
    /// Set the screen-lock idle timeout, in seconds. Clamped to
    /// `LOCK_TIMEOUT_MIN_S..=LOCK_TIMEOUT_MAX_S` by `apply_menu_action` — the
    /// single source of truth, mirroring `SetScreenSleepTimeout`'s re-clamp
    /// regardless of what the widget/protocol frame passed.
    SetLockTimeout(u16),
    /// Set the backlight brightness, as a percentage of full duty. Clamped
    /// to `BACKLIGHT_BRIGHTNESS_MIN_PCT..=BACKLIGHT_BRIGHTNESS_MAX_PCT` by
    /// `apply_menu_action` — the single source of truth, mirroring
    /// `SetScreenSleepTimeout`/`SetLockTimeout`'s re-clamp regardless of what
    /// the widget/protocol frame passed.
    SetBacklightBrightness(u8),
}

// ── verify_pin ────────────────────────────────────────────────────────────────

/// Verify a PIN entered by the user against the stored PIN.
///
/// Returns `false` immediately if `stored_pin_len == 0` (no PIN configured).
///
/// Uses a constant-time comparison that does not short-circuit on mismatch.
pub fn verify_pin(entered: &[u8], stored_pin: &[u8; MAX_PIN_LEN], stored_pin_len: u8) -> bool {
    let slen = stored_pin_len as usize;
    // A zero-length stored PIN means "no PIN set" — always deny.
    if slen == 0 {
        return false;
    }
    // Length mismatch: set a flag but still do the full comparison to avoid
    // leaking length via timing.
    let mut mismatch: u8 = if entered.len() != slen { 1 } else { 0 };
    // Compare up to MAX_PIN_LEN bytes; pad entered with 0x00 if shorter.
    for i in 0..MAX_PIN_LEN {
        let a = if i < entered.len() { entered[i] } else { 0x00 };
        let b = stored_pin[i];
        mismatch |= a ^ b;
    }
    // Also OR in any bytes in `entered` beyond slen (catches longer input).
    for &b in entered.iter().skip(slen) {
        mismatch |= b;
    }
    mismatch == 0
}

// ── apply_menu_action ─────────────────────────────────────────────────────────

/// Result of one [`apply_menu_action`] call.
///
/// Almost every action lands in [`Self::Applied`]; the one refusal exists to
/// keep the screen lock reachable: the lock screen verifies against the
/// *screen-lock* PIN, and the admin PIN deliberately does not unlock it, so
/// enabling the lock with `lock_pin_len == 0` produces a device whose lock
/// screen no PIN can satisfy — the exact field lockout
/// `boots_locked`/`admin_server` also fence off. Returned (never swallowed)
/// so the caller can tell the user why and put its widget back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuActionOutcome {
    /// The action was applied (values are still clamped to their documented
    /// valid ranges, exactly as before).
    Applied,
    /// A lock-ENABLING action (`SetLockEnabled(true)`, or `SetLockFlags`
    /// carrying [`LOCK_SCREEN_ENABLE`]) was refused because no screen-lock
    /// PIN is configured. `RuntimeSettings` is left with the enable bit
    /// clear; every other part of the action's payload is still applied.
    RefusedLockNeedsPin,
}

impl MenuActionOutcome {
    /// Whether the action took effect (the caller's persist step is still
    /// allowed on refusal — a `SetLockFlags` refusal strips a legacy enable
    /// bit, which is a change worth persisting).
    pub fn is_applied(self) -> bool {
        matches!(self, Self::Applied)
    }
}

/// Apply a `MenuAction` to `RuntimeSettings`.
///
/// The caller is responsible for:
/// 1. Verifying the PIN before calling this.
/// 2. Checking lock flags to restrict available actions.
/// 3. Persisting the modified `RuntimeSettings` to NVS after returning.
///
/// Invalid contact indices are silently ignored. Out-of-range timeout /
/// brightness values are clamped (unchanged behaviour).
///
/// `lock_pin_len` is the number of bytes in the stored screen-lock PIN (`0`
/// = none configured). It is a REQUIRED parameter rather than an optional
/// hint so no caller can enable the lock without asserting that fact: the
/// lock screen can only be unlocked with that PIN, so enabling the lock
/// without one is a guaranteed lockout (see [`MenuActionOutcome`]).
/// Disabling is always allowed — that is the recovery direction, including
/// from an already-inconsistent `lock_flags` value written by an older
/// build.
pub fn apply_menu_action(
    action: &MenuAction,
    settings: &mut RuntimeSettings,
    lock_pin_len: u8,
) -> MenuActionOutcome {
    match action {
        MenuAction::SetNotifVisual(v) => {
            settings.notif_visual = *v;
            MenuActionOutcome::Applied
        }
        MenuAction::SetNotifAudible(v) => {
            settings.notif_audible = *v;
            MenuActionOutcome::Applied
        }
        MenuAction::SetContactTelemetry {
            contact_index,
            enabled,
        } => {
            if *contact_index < MAX_CONTACTS {
                settings.contact_telemetry[*contact_index] = *enabled;
            }
            // Out-of-bounds indices are still silently ignored (unchanged).
            MenuActionOutcome::Applied
        }
        MenuAction::SetLockFlags(flags) => {
            // Mask first (F3), then apply the lockable gate to the resulting
            // enable bit. Refusing strips the bit instead of storing it: an
            // already-inconsistent device converges to the consistent state,
            // and the host/on-device caller sees `RefusedLockNeedsPin`.
            let masked = *flags & LOCK_FLAGS_DEFINED_MASK;
            if masked & LOCK_SCREEN_ENABLE != 0 && lock_pin_len == 0 {
                settings.lock_flags = masked & !LOCK_SCREEN_ENABLE;
                MenuActionOutcome::RefusedLockNeedsPin
            } else {
                settings.lock_flags = masked;
                MenuActionOutcome::Applied
            }
        }
        MenuAction::SetScreenSleepTimeout(secs) => {
            settings.screen_sleep_timeout_s = (*secs).min(SCREEN_SLEEP_MAX_S);
            MenuActionOutcome::Applied
        }
        MenuAction::SetLockEnabled(enabled) => {
            if *enabled && lock_pin_len == 0 {
                // Not set, and the existing flags are not touched: this is
                // the menu row's "refuse to enable without a PIN" fence.
                MenuActionOutcome::RefusedLockNeedsPin
            } else if *enabled {
                settings.lock_flags |= LOCK_SCREEN_ENABLE;
                MenuActionOutcome::Applied
            } else {
                settings.lock_flags &= !LOCK_SCREEN_ENABLE;
                MenuActionOutcome::Applied
            }
        }
        MenuAction::SetLockTimeout(secs) => {
            settings.lock_timeout_s = (*secs).clamp(LOCK_TIMEOUT_MIN_S, LOCK_TIMEOUT_MAX_S);
            MenuActionOutcome::Applied
        }
        MenuAction::SetBacklightBrightness(pct) => {
            settings.backlight_brightness =
                (*pct).clamp(BACKLIGHT_BRIGHTNESS_MIN_PCT, BACKLIGHT_BRIGHTNESS_MAX_PCT);
            MenuActionOutcome::Applied
        }
    }
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    /// A real screen-lock PIN's wire length (see
    /// `protocol::provisioning::LOCK_PIN_LEN`). Any non-zero value means "a
    /// PIN exists", which is all the lockout fence checks.
    const TEST_LOCK_PIN_LEN: u8 = 4;

    /// `apply_menu_action` with a lock PIN configured — the state in which
    /// enabling the lock is allowed. The refusal tests below call
    /// `apply_menu_action` directly with `lock_pin_len = 0`.
    fn apply_with_pin(action: &MenuAction, settings: &mut RuntimeSettings) -> MenuActionOutcome {
        apply_menu_action(action, settings, TEST_LOCK_PIN_LEN)
    }

    fn make_pin(bytes: &[u8]) -> ([u8; MAX_PIN_LEN], u8) {
        let len = bytes.len().min(MAX_PIN_LEN);
        let mut buf = [0u8; MAX_PIN_LEN];
        buf[..len].copy_from_slice(&bytes[..len]);
        (buf, len as u8)
    }

    // ── verify_pin ────────────────────────────────────────────────────────

    /// Acceptance: correct PIN is accepted.
    #[test]
    fn pin_correct_accepted() {
        let (stored, slen) = make_pin(b"1234");
        assert!(verify_pin(b"1234", &stored, slen));
    }

    /// Acceptance: wrong PIN is rejected.
    #[test]
    fn pin_wrong_rejected() {
        let (stored, slen) = make_pin(b"1234");
        assert!(!verify_pin(b"5678", &stored, slen));
    }

    #[test]
    fn pin_empty_stored_always_rejected() {
        let stored = [0u8; MAX_PIN_LEN];
        // stored_pin_len = 0 means no PIN configured.
        assert!(!verify_pin(b"", &stored, 0));
        assert!(!verify_pin(b"1234", &stored, 0));
    }

    #[test]
    fn pin_longer_entry_rejected() {
        let (stored, slen) = make_pin(b"1234");
        assert!(!verify_pin(b"12345", &stored, slen));
    }

    #[test]
    fn pin_shorter_entry_rejected() {
        let (stored, slen) = make_pin(b"1234");
        assert!(!verify_pin(b"123", &stored, slen));
    }

    #[test]
    fn pin_empty_entry_rejected_when_pin_set() {
        let (stored, slen) = make_pin(b"1234");
        assert!(!verify_pin(b"", &stored, slen));
    }

    #[test]
    fn pin_max_length_accepted() {
        let pin = [0xAB_u8; MAX_PIN_LEN];
        let (stored, slen) = make_pin(&pin);
        assert!(verify_pin(&pin, &stored, slen));
    }

    #[test]
    fn pin_single_byte_mismatch_rejected() {
        let (stored, slen) = make_pin(b"correct-pin");
        let mut wrong = b"correct-pin".to_vec();
        wrong[5] = b'X';
        assert!(!verify_pin(&wrong, &stored, slen));
    }

    // ── apply_menu_action ─────────────────────────────────────────────────

    #[test]
    fn set_notif_visual_off() {
        let mut s = RuntimeSettings::default();
        assert!(s.notif_visual);
        apply_with_pin(&MenuAction::SetNotifVisual(false), &mut s);
        assert!(!s.notif_visual);
    }

    #[test]
    fn set_notif_visual_on() {
        let mut s = RuntimeSettings {
            notif_visual: false,
            ..Default::default()
        };
        apply_with_pin(&MenuAction::SetNotifVisual(true), &mut s);
        assert!(s.notif_visual);
    }

    #[test]
    fn set_notif_audible_off() {
        let mut s = RuntimeSettings::default();
        apply_with_pin(&MenuAction::SetNotifAudible(false), &mut s);
        assert!(!s.notif_audible);
    }

    #[test]
    fn set_contact_telemetry_enable() {
        let mut s = RuntimeSettings::default();
        apply_with_pin(
            &MenuAction::SetContactTelemetry {
                contact_index: 3,
                enabled: true,
            },
            &mut s,
        );
        assert!(s.contact_telemetry[3]);
        // Other slots unaffected.
        assert!(!s.contact_telemetry[0]);
        assert!(!s.contact_telemetry[15]);
    }

    #[test]
    fn set_contact_telemetry_disable() {
        let mut s = RuntimeSettings::default();
        s.contact_telemetry[7] = true;
        apply_with_pin(
            &MenuAction::SetContactTelemetry {
                contact_index: 7,
                enabled: false,
            },
            &mut s,
        );
        assert!(!s.contact_telemetry[7]);
    }

    #[test]
    fn set_contact_telemetry_out_of_bounds_ignored() {
        let mut s = RuntimeSettings::default();
        // Must not panic; index MAX_CONTACTS is out of range.
        apply_with_pin(
            &MenuAction::SetContactTelemetry {
                contact_index: MAX_CONTACTS,
                enabled: true,
            },
            &mut s,
        );
        // All slots still false.
        for &v in &s.contact_telemetry {
            assert!(!v);
        }
    }

    #[test]
    fn set_lock_flags() {
        let mut s = RuntimeSettings::default();
        assert_eq!(s.lock_flags, 0);
        apply_with_pin(&MenuAction::SetLockFlags(0x03), &mut s);
        assert_eq!(s.lock_flags, 0x03);
    }

    #[test]
    fn set_lock_flags_clear() {
        let mut s = RuntimeSettings {
            lock_flags: 0xFF,
            ..Default::default()
        };
        apply_with_pin(&MenuAction::SetLockFlags(0x00), &mut s);
        assert_eq!(s.lock_flags, 0x00);
    }

    /// Regression guard (deep-review pass 1, F3): a raw wire byte with bits
    /// beyond the two currently-defined `LOCK_*` flags set must be masked
    /// down before it lands in `lock_flags` — an unmasked write would let an
    /// undefined/reserved bit persist to NVS and be silently reinterpreted
    /// the moment a bit beyond `LOCK_SCREEN_ENABLE`/`LOCK_NO_DEVICE_DISABLE`
    /// is ever defined.
    #[test]
    fn set_lock_flags_masks_undefined_bits() {
        let mut s = RuntimeSettings::default();
        apply_with_pin(&MenuAction::SetLockFlags(0xFF), &mut s);
        assert_eq!(
            s.lock_flags, 0x03,
            "only LOCK_SCREEN_ENABLE|LOCK_NO_DEVICE_DISABLE may persist, not the raw wire byte"
        );
    }

    /// The two currently-defined bits themselves must still pass through
    /// untouched — the mask must not also clip legitimate flag combinations.
    #[test]
    fn set_lock_flags_preserves_defined_bits() {
        let mut s = RuntimeSettings::default();
        apply_with_pin(&MenuAction::SetLockFlags(LOCK_SCREEN_ENABLE), &mut s);
        assert_eq!(s.lock_flags, LOCK_SCREEN_ENABLE);

        apply_with_pin(&MenuAction::SetLockFlags(LOCK_NO_DEVICE_DISABLE), &mut s);
        assert_eq!(s.lock_flags, LOCK_NO_DEVICE_DISABLE);
    }

    // ── lockout fence: enabling the lock requires a lock PIN ───────────────

    /// Layer 2 of the lockout fix: the on-device menu's
    /// `SetLockEnabled(true)` must be REFUSED when no lock PIN is configured.
    /// The lock screen only accepts the screen-lock PIN (the admin PIN
    /// deliberately does not unlock it), so accepting this would create the
    /// field incident's unsatisfiable boot-locked device.
    #[test]
    fn set_lock_enabled_refused_without_a_lock_pin() {
        let mut s = RuntimeSettings::default();
        let outcome = apply_menu_action(&MenuAction::SetLockEnabled(true), &mut s, 0);
        assert_eq!(outcome, MenuActionOutcome::RefusedLockNeedsPin);
        assert!(!outcome.is_applied());
        assert_eq!(
            s.lock_flags & LOCK_SCREEN_ENABLE,
            0,
            "the enable bit must NOT be set when no lock PIN exists"
        );
    }

    /// Same fence on the full-bitfield host/provisioner action: a wire byte
    /// carrying the enable bit is refused, not stored.
    #[test]
    fn set_lock_flags_refused_without_a_lock_pin() {
        let mut s = RuntimeSettings::default();
        let outcome = apply_menu_action(&MenuAction::SetLockFlags(LOCK_SCREEN_ENABLE), &mut s, 0);
        assert_eq!(outcome, MenuActionOutcome::RefusedLockNeedsPin);
        assert_eq!(s.lock_flags & LOCK_SCREEN_ENABLE, 0);
    }

    /// The refusal is specific to the enable bit: other flag bits in the same
    /// payload still land, so `SetLockFlags` does not become an all-or-nothing
    /// action.
    #[test]
    fn set_lock_flags_refusal_still_applies_other_bits() {
        let mut s = RuntimeSettings::default();
        let outcome = apply_menu_action(&MenuAction::SetLockFlags(0x03), &mut s, 0);
        assert_eq!(outcome, MenuActionOutcome::RefusedLockNeedsPin);
        assert_eq!(s.lock_flags, LOCK_NO_DEVICE_DISABLE);
    }

    /// With a PIN configured, enabling works exactly as before.
    #[test]
    fn set_lock_enabled_allowed_with_a_lock_pin() {
        let mut s = RuntimeSettings::default();
        let outcome = apply_with_pin(&MenuAction::SetLockEnabled(true), &mut s);
        assert_eq!(outcome, MenuActionOutcome::Applied);
        assert_eq!(s.lock_flags & LOCK_SCREEN_ENABLE, LOCK_SCREEN_ENABLE);
    }

    /// …and so does the full-bitfield host/provisioner action.
    #[test]
    fn set_lock_flags_allowed_with_a_lock_pin() {
        let mut s = RuntimeSettings::default();
        let outcome = apply_with_pin(&MenuAction::SetLockFlags(LOCK_SCREEN_ENABLE), &mut s);
        assert_eq!(outcome, MenuActionOutcome::Applied);
        assert_eq!(s.lock_flags, LOCK_SCREEN_ENABLE);
    }

    /// DISABLING is never gated by the PIN check — it is the recovery
    /// direction. `lock-config --disable` sends `SetLockFlags(0)`.
    #[test]
    fn set_lock_flags_disable_recovers_inconsistent_state_without_a_lock_pin() {
        // The exact field state: enabled, but no PIN to satisfy the screen.
        let mut s = RuntimeSettings {
            lock_flags: LOCK_SCREEN_ENABLE,
            ..Default::default()
        };
        let outcome = apply_menu_action(&MenuAction::SetLockFlags(0), &mut s, 0);
        assert_eq!(outcome, MenuActionOutcome::Applied);
        assert_eq!(s.lock_flags, 0, "--disable must clear the flag with no PIN");
    }

    /// The on-device `SetLockEnabled(false)` half of the same recovery.
    #[test]
    fn set_lock_enabled_false_allowed_without_a_lock_pin() {
        let mut s = RuntimeSettings {
            lock_flags: LOCK_SCREEN_ENABLE,
            ..Default::default()
        };
        let outcome = apply_menu_action(&MenuAction::SetLockEnabled(false), &mut s, 0);
        assert_eq!(outcome, MenuActionOutcome::Applied);
        assert_eq!(s.lock_flags & LOCK_SCREEN_ENABLE, 0);
    }

    // ── screen-sleep timeout ──────────────────────────────────────────────

    /// Acceptance: default is 30s.
    #[test]
    fn screen_sleep_timeout_defaults_to_30s() {
        let s = RuntimeSettings::default();
        assert_eq!(s.screen_sleep_timeout_s, 30);
        assert_eq!(s.screen_sleep_timeout_s, SCREEN_SLEEP_DEFAULT_S);
    }

    #[test]
    fn set_screen_sleep_timeout_within_range() {
        let mut s = RuntimeSettings::default();
        apply_with_pin(&MenuAction::SetScreenSleepTimeout(45), &mut s);
        assert_eq!(s.screen_sleep_timeout_s, 45);
    }

    /// Acceptance: 0 is the "never sleep" sentinel and must be settable.
    #[test]
    fn set_screen_sleep_timeout_zero_is_never_sleep() {
        let mut s = RuntimeSettings::default();
        apply_with_pin(&MenuAction::SetScreenSleepTimeout(0), &mut s);
        assert_eq!(s.screen_sleep_timeout_s, 0);
    }

    /// Acceptance: the upper bound (120s) is settable.
    #[test]
    fn set_screen_sleep_timeout_max_bound() {
        let mut s = RuntimeSettings::default();
        apply_with_pin(&MenuAction::SetScreenSleepTimeout(120), &mut s);
        assert_eq!(s.screen_sleep_timeout_s, 120);
    }

    /// A value above the 0-120 range is clamped, not silently accepted —
    /// `apply_menu_action` is the single point of truth for the invariant so
    /// no caller (UI stepper, future protocol path) can push an out-of-range
    /// timeout into NVS.
    #[test]
    fn set_screen_sleep_timeout_above_max_clamped() {
        let mut s = RuntimeSettings::default();
        apply_with_pin(&MenuAction::SetScreenSleepTimeout(255), &mut s);
        assert_eq!(s.screen_sleep_timeout_s, SCREEN_SLEEP_MAX_S);
    }

    // ── screen-lock enable + timeout ────────────────────────────────────────

    /// Acceptance: default lock timeout is 300s (5 min, plan D1).
    #[test]
    fn lock_timeout_defaults_to_300s() {
        let s = RuntimeSettings::default();
        assert_eq!(s.lock_timeout_s, 300);
        assert_eq!(s.lock_timeout_s, LOCK_TIMEOUT_DEFAULT_S);
    }

    #[test]
    fn set_lock_enabled_sets_only_bit_zero() {
        let mut s = RuntimeSettings::default();
        assert_eq!(s.lock_flags, 0);
        apply_with_pin(&MenuAction::SetLockEnabled(true), &mut s);
        assert_eq!(s.lock_flags, LOCK_SCREEN_ENABLE);
    }

    #[test]
    fn set_lock_enabled_preserves_other_flag_bits() {
        // Bit 1 (LOCK_NO_DEVICE_DISABLE, reserved) is set independently and
        // must survive an on-device enable/disable toggle untouched.
        let mut s = RuntimeSettings {
            lock_flags: 0x02,
            ..Default::default()
        };
        apply_with_pin(&MenuAction::SetLockEnabled(true), &mut s);
        assert_eq!(s.lock_flags, 0x03, "bit 0 set, bit 1 preserved");
        apply_with_pin(&MenuAction::SetLockEnabled(false), &mut s);
        assert_eq!(s.lock_flags, 0x02, "bit 0 cleared, bit 1 still preserved");
    }

    #[test]
    fn set_lock_timeout_within_range() {
        let mut s = RuntimeSettings::default();
        apply_with_pin(&MenuAction::SetLockTimeout(60), &mut s);
        assert_eq!(s.lock_timeout_s, 60);
    }

    /// Acceptance: a lock timeout below `LOCK_TIMEOUT_MIN_S` (15) is clamped
    /// UP, never accepted verbatim — `apply_menu_action` is the single
    /// source of truth for this bound regardless of what any surface passed.
    #[test]
    fn set_lock_timeout_below_min_clamped_up() {
        let mut s = RuntimeSettings::default();
        apply_with_pin(&MenuAction::SetLockTimeout(1), &mut s);
        assert_eq!(s.lock_timeout_s, LOCK_TIMEOUT_MIN_S);
        apply_with_pin(&MenuAction::SetLockTimeout(0), &mut s);
        assert_eq!(
            s.lock_timeout_s, LOCK_TIMEOUT_MIN_S,
            "no zero sentinel for this field — D1 puts on/off on lock_flags bit 0"
        );
    }

    /// Acceptance: a lock timeout above `LOCK_TIMEOUT_MAX_S` (3600) is
    /// clamped DOWN, never accepted verbatim.
    #[test]
    fn set_lock_timeout_above_max_clamped_down() {
        let mut s = RuntimeSettings::default();
        apply_with_pin(&MenuAction::SetLockTimeout(u16::MAX), &mut s);
        assert_eq!(s.lock_timeout_s, LOCK_TIMEOUT_MAX_S);
    }

    #[test]
    fn set_lock_timeout_bounds_are_settable_exactly() {
        let mut s = RuntimeSettings::default();
        apply_with_pin(&MenuAction::SetLockTimeout(LOCK_TIMEOUT_MIN_S), &mut s);
        assert_eq!(s.lock_timeout_s, LOCK_TIMEOUT_MIN_S);
        apply_with_pin(&MenuAction::SetLockTimeout(LOCK_TIMEOUT_MAX_S), &mut s);
        assert_eq!(s.lock_timeout_s, LOCK_TIMEOUT_MAX_S);
    }

    // ── backlight brightness ────────────────────────────────────────────────

    /// Acceptance: default is 100% (today's always-full-duty behavior) —
    /// this leg must not change the shipped default (plan of record Phase 4).
    #[test]
    fn backlight_brightness_defaults_to_100_pct() {
        let s = RuntimeSettings::default();
        assert_eq!(s.backlight_brightness, 100);
        assert_eq!(s.backlight_brightness, BACKLIGHT_BRIGHTNESS_DEFAULT_PCT);
    }

    #[test]
    fn set_backlight_brightness_within_range() {
        let mut s = RuntimeSettings::default();
        apply_with_pin(&MenuAction::SetBacklightBrightness(50), &mut s);
        assert_eq!(s.backlight_brightness, 50);
    }

    /// Acceptance: a value below `BACKLIGHT_BRIGHTNESS_MIN_PCT` (10) is
    /// clamped UP, never accepted verbatim — `0` must never persist (that
    /// would leave the panel dark while nominally awake; see the constant's
    /// own doc for why there is no zero sentinel here).
    #[test]
    fn set_backlight_brightness_below_min_clamped_up() {
        let mut s = RuntimeSettings::default();
        apply_with_pin(&MenuAction::SetBacklightBrightness(0), &mut s);
        assert_eq!(s.backlight_brightness, BACKLIGHT_BRIGHTNESS_MIN_PCT);
    }

    /// Acceptance: a value above `BACKLIGHT_BRIGHTNESS_MAX_PCT` (100) is
    /// clamped DOWN, never accepted verbatim.
    #[test]
    fn set_backlight_brightness_above_max_clamped_down() {
        let mut s = RuntimeSettings::default();
        apply_with_pin(&MenuAction::SetBacklightBrightness(u8::MAX), &mut s);
        assert_eq!(s.backlight_brightness, BACKLIGHT_BRIGHTNESS_MAX_PCT);
    }

    #[test]
    fn set_backlight_brightness_bounds_are_settable_exactly() {
        let mut s = RuntimeSettings::default();
        apply_with_pin(
            &MenuAction::SetBacklightBrightness(BACKLIGHT_BRIGHTNESS_MIN_PCT),
            &mut s,
        );
        assert_eq!(s.backlight_brightness, BACKLIGHT_BRIGHTNESS_MIN_PCT);
        apply_with_pin(
            &MenuAction::SetBacklightBrightness(BACKLIGHT_BRIGHTNESS_MAX_PCT),
            &mut s,
        );
        assert_eq!(s.backlight_brightness, BACKLIGHT_BRIGHTNESS_MAX_PCT);
    }

    /// Acceptance: wrong PIN is rejected, correct PIN is accepted,
    /// menu action is applied after correct PIN.
    #[test]
    fn pin_menu_acceptance_gate() {
        let (stored, slen) = make_pin(b"s3cr3t");

        // Wrong PIN denied.
        assert!(!verify_pin(b"wrong", &stored, slen));

        // Correct PIN accepted.
        assert!(verify_pin(b"s3cr3t", &stored, slen));

        // Apply a menu action after verification.
        let mut settings = RuntimeSettings::default();
        apply_with_pin(&MenuAction::SetNotifAudible(false), &mut settings);
        assert!(
            !settings.notif_audible,
            "action must apply after PIN accepted"
        );
    }

    #[test]
    fn multiple_actions_accumulate() {
        let mut s = RuntimeSettings::default();
        apply_with_pin(&MenuAction::SetNotifVisual(false), &mut s);
        apply_with_pin(&MenuAction::SetNotifAudible(false), &mut s);
        apply_with_pin(
            &MenuAction::SetContactTelemetry {
                contact_index: 0,
                enabled: true,
            },
            &mut s,
        );
        apply_with_pin(&MenuAction::SetLockFlags(0x01), &mut s);

        assert!(!s.notif_visual);
        assert!(!s.notif_audible);
        assert!(s.contact_telemetry[0]);
        assert_eq!(s.lock_flags, 0x01);
    }
}
