// SPDX-License-Identifier: GPL-3.0-only
//! Idempotency predicates for the persisting `SET_*` admin frames.
//!
//! `admin_server`'s runtime-edit model is "mutate the live value and persist
//! immediately" — unlike first-boot provisioning there is no staged commit.
//! That is fine for a single request, but a host that **retries** a mutating
//! frame (the web page retried one mutating frame five times in a single
//! history-export capture) turns a repeated request into repeated flash
//! writes. NOR flash has a finite erase budget and each `SET_*` persist
//! rewrites the whole `ProvisionedConfig` blob (or the dedicated store's
//! blob), so a no-op retry is real wear for zero state change.
//!
//! These predicates answer exactly one question — **would persisting this
//! value change anything?** — so each persisting `SET_*` arm in
//! `firmware/src/admin_server.rs` can skip its NVS write, log the no-op, and
//! still reply `RSP_OK`. The reply shape is deliberately identical either
//! way: the protocol stays "RSP_OK means the requested state is durable", and
//! a host cannot (and must not need to) tell a redundant request from a real
//! write. The only observable differences are the absent flash write and one
//! log line.
//!
//! `FRAME_COMMIT_PROVISIONING` deliberately does **not** use these: it is an
//! explicit "re-persist the live config" request (the host's `commit`
//! command), so a commit whose scalar values happen to match what is already
//! stored must still write — that is the command's entire purpose. See its
//! handler doc in `admin_server.rs`.
//!
//! # How equality is decided
//!
//! Each predicate compares the **stored form** the caller would write, not a
//! re-encoded frame:
//!
//! - `notif_defaults` are two booleans; field-wise comparison is exact.
//! - Fixed-width, length-carrying values (the admin PIN, the screen-lock PIN,
//!   the device display name, the region name) are compared by length first,
//!   then byte-for-byte over the **semantic prefix** `[..len]` — the bytes
//!   the value actually carries. The identity/region stores persist only
//!   that prefix; the config blob persists the admin PIN's zero padding too,
//!   but the padding is not part of the PIN's value (length + digits are),
//!   so comparing it would force a spurious write for the same PIN.
//!
//! Pure: no NVS, no clock, no frame decoding. The caller owns reading the
//! current value and performing (or skipping) the persist.

use protocol::provisioning::{LOCK_PIN_LEN, MAX_PIN_LEN};

use crate::config_store::NotifDefaults;

/// Would persisting `incoming` notif defaults change the stored value?
pub fn notif_defaults_changed(current: &NotifDefaults, incoming: &NotifDefaults) -> bool {
    current.visual != incoming.visual || current.audible != incoming.audible
}

/// Would persisting `incoming` as the admin PIN change the stored value?
///
/// `current`/`current_len` is the live `ProvisionedConfig` field pair (the
/// same pair `config_store` persists); `incoming`/`incoming_len` is the
/// decode-path-validated `SetPinPayload`. `incoming_len == 0` is the
/// `reset-pin` command and compares like any other value: an already-unset
/// PIN is a no-op.
pub fn admin_pin_changed(
    current: &[u8; MAX_PIN_LEN],
    current_len: u8,
    incoming: &[u8; MAX_PIN_LEN],
    incoming_len: u8,
) -> bool {
    !same_prefix(current, current_len, incoming, incoming_len)
}

/// Would persisting `incoming` as the screen-lock PIN change the stored
/// value?
///
/// `current`/`current_len` is what `lock_store::load` returned. The incoming
/// lock PIN is always exactly [`LOCK_PIN_LEN`] bytes — `decode_set_lock_pin`
/// refuses any other length — so only the stored length can differ.
pub fn lock_pin_changed(
    current: &[u8; LOCK_PIN_LEN],
    current_len: u8,
    incoming: &[u8; LOCK_PIN_LEN],
) -> bool {
    !same_prefix(current, current_len, incoming, LOCK_PIN_LEN as u8)
}

/// Would persisting `incoming` as a length-carrying name change the stored
/// value?
///
/// Shared by `SET_DEVICE_NAME` (identity store `mc_id`/`name`) and
/// `SET_REGION` (region store `mc_region`/`name`): both persist the unpadded
/// prefix, both use `name_len == 0` as the explicit clear.
pub fn name_changed(current: &[u8], current_len: u8, incoming: &[u8], incoming_len: u8) -> bool {
    !same_prefix(current, current_len, incoming, incoming_len)
}

/// Length first, then the stored (unpadded) prefix.
///
/// A declared length that over-runs its backing slice is never a match and is
/// never used to index: every constructor in the decode path bounds-checks,
/// but a length field is a length field, and this must not be the thing that
/// panics under `panic = "abort"` if a future caller feeds it stored bytes.
fn same_prefix(current: &[u8], current_len: u8, incoming: &[u8], incoming_len: u8) -> bool {
    if current_len != incoming_len {
        return false;
    }
    let len = (current_len as usize)
        .min(current.len())
        .min(incoming.len());
    // The comparison length is the smaller of the two backing slices; when
    // the declared length over-ran either one, a shorter prefix match must
    // not be reported as equal.
    if len != current_len as usize || len != incoming_len as usize {
        return false;
    }
    current[..len] == incoming[..len]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn defaults(visual: bool, audible: bool) -> NotifDefaults {
        NotifDefaults { visual, audible }
    }

    // ── notif defaults ───────────────────────────────────────────────────────

    #[test]
    fn identical_notif_defaults_are_not_a_change() {
        for (visual, audible) in [(true, true), (true, false), (false, true), (false, false)] {
            let current = defaults(visual, audible);
            assert!(!notif_defaults_changed(
                &current,
                &defaults(visual, audible)
            ));
        }
    }

    #[test]
    fn either_notif_default_flipping_is_a_change() {
        let current = defaults(true, true);
        assert!(notif_defaults_changed(&current, &defaults(false, true)));
        assert!(notif_defaults_changed(&current, &defaults(true, false)));
        assert!(notif_defaults_changed(&current, &defaults(false, false)));
    }

    // ── admin PIN ────────────────────────────────────────────────────────────

    fn padded_pin(pin: &[u8]) -> [u8; MAX_PIN_LEN] {
        let mut out = [0u8; MAX_PIN_LEN];
        out[..pin.len()].copy_from_slice(pin);
        out
    }

    #[test]
    fn identical_admin_pin_is_not_a_change() {
        let current = padded_pin(b"1234");
        assert!(!admin_pin_changed(&current, 4, &padded_pin(b"1234"), 4));
    }

    #[test]
    fn changed_admin_pin_is_a_change() {
        let current = padded_pin(b"1234");
        // Same length, different digit.
        assert!(admin_pin_changed(&current, 4, &padded_pin(b"1235"), 4));
        // Different length (append).
        assert!(admin_pin_changed(&current, 4, &padded_pin(b"12345"), 5));
        // Different length (reset-pin: clear an existing PIN).
        assert!(admin_pin_changed(&current, 4, &padded_pin(b""), 0));
    }

    #[test]
    fn unset_admin_pin_matched_by_an_empty_incoming_pin_is_not_a_change() {
        let current = padded_pin(b"");
        assert!(!admin_pin_changed(&current, 0, &padded_pin(b""), 0));
        // A PIN arriving on an unset pin is a real write.
        assert!(admin_pin_changed(&current, 0, &padded_pin(b"4321"), 4));
    }

    #[test]
    fn admin_pin_padding_bytes_are_not_significant() {
        // The padding past `pin_len` is not persisted as part of the value;
        // only `[..len]` is compared, so a stray padding byte must not turn
        // a semantically identical PIN into a redundant flash write.
        let mut current = padded_pin(b"1234");
        current[MAX_PIN_LEN - 1] = 0xFF;
        assert!(!admin_pin_changed(&current, 4, &padded_pin(b"1234"), 4));
    }

    // ── screen-lock PIN ──────────────────────────────────────────────────────

    #[test]
    fn identical_lock_pin_is_not_a_change() {
        let current = *b"1234";
        assert!(!lock_pin_changed(&current, LOCK_PIN_LEN as u8, b"1234"));
    }

    #[test]
    fn changed_lock_pin_is_a_change() {
        let current = *b"1234";
        assert!(lock_pin_changed(&current, LOCK_PIN_LEN as u8, b"4321"));
        // No PIN stored yet (length 0) — any incoming PIN is a real write,
        // even one whose leading bytes happen to match the zeroed buffer.
        let unset = [0u8; LOCK_PIN_LEN];
        assert!(lock_pin_changed(&unset, 0, b"1234"));
    }

    // ── length-carrying names (device name / region) ─────────────────────────

    #[test]
    fn identical_name_is_not_a_change() {
        let current = *b"hermes\0\0";
        assert!(!name_changed(&current, 6, b"hermes\0\0", 6));
    }

    #[test]
    fn changed_name_is_a_change() {
        let current = *b"hermes\0\0";
        // Different bytes, same length (`hermeS` vs `hermes`).
        assert!(name_changed(&current, 6, b"hermeS\0\0", 6));
        // Same prefix, different length.
        assert!(name_changed(&current, 6, b"hermes!", 7));
        // Clear vs. set.
        assert!(name_changed(&current, 6, b"\0\0\0\0\0\0\0\0", 0));
    }

    #[test]
    fn name_padding_bytes_are_not_significant() {
        let mut current = *b"hermes\0\0";
        current[7] = 0xAA;
        assert!(!name_changed(&current, 6, b"hermes\0\0", 6));
        // Two empty names match regardless of their padding.
        assert!(!name_changed(&current[..0], 0, b"ignored", 0));
    }

    #[test]
    fn forged_length_past_the_buffer_is_never_a_match() {
        let current = *b"hermes\0\0";
        assert!(name_changed(&current, 200, &current, 200));
    }
}
