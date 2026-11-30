// SPDX-License-Identifier: GPL-3.0-only
//! Pure resolution of "which channel does compose open on" — ADR-0019 §D4.
//!
//! One precedence chain, one function, host-tested:
//!
//! 1. **`explicit`** — the conversation the user opened (`active_convo`).
//!    Always present today (the T-Deck has no conversation-less compose
//!    entry), so this branch is the only one a current device takes; the rest
//!    take over the moment such an entry exists.
//! 2. **`last_used`** — the most recent channel compose was opened for
//!    (`UiRuntime::last_compose_channel`, RAM only), validated against the
//!    boot catalog so a channel removed since the last boot cannot resurrect.
//! 3. **`default`** — `ChannelSet::default_hash()` (§D3), validated against
//!    the catalog for the same reason: a stale flag degrades to step 4 rather
//!    than to nothing.
//! 4. **first in index order** — the documented last resort.
//! 5. **`None`** — no channel is provisioned; compose is unreachable, and any
//!    send attempt is refused per §D2's `GroupSendRefused`.
//!
//! Nothing is persisted (§D4): `last_used` is per-boot UI state, so step 2
//! starts empty every boot and falls straight to the default — the specified
//! behaviour. If that ever needs to survive a reboot the path is a third
//! additive field in the `mc_rts` blob, never a `ProvisionedConfig` change.

/// Resolve the channel a compose should open on, following ADR-0019 §D4's
/// precedence chain.
///
/// `catalog` is the boot channel catalog's hashes **in index order** (the
/// same order `ChannelSet::from_config` projects and `build_channel_items`
/// renders). It is the validity domain for steps 2–4: any candidate absent
/// from it is skipped, so a channel removed since boot cannot be re-selected
/// and a stale default degrades to the next step instead of to nothing.
///
/// `explicit` is deliberately NOT filtered through the catalog: it names the
/// conversation the user actually opened, and re-addressing that compose to a
/// different channel would silently send the message into the wrong thread.
/// §D2's visible refusal is the correct surface for an unresolvable explicit
/// target — never a silent redirect.
///
/// Pure, allocation-free, and `no_std`-friendly (plain `Option`/`slice`), so
/// both the firmware and `firmware-core`'s host tests exercise the same code.
pub fn resolve(
    explicit: Option<u8>,
    last_used: Option<u8>,
    default: Option<u8>,
    catalog: &[u8],
) -> Option<u8> {
    if explicit.is_some() {
        return explicit;
    }
    if let Some(hash) = last_used {
        if catalog.contains(&hash) {
            return Some(hash);
        }
    }
    if let Some(hash) = default {
        if catalog.contains(&hash) {
            return Some(hash);
        }
    }
    catalog.first().copied()
}

#[cfg(test)]
mod tests {
    use super::resolve;

    // The five §D4 branches, one test each — plus the explicit-target rule.

    #[test]
    fn explicit_wins_over_everything_else() {
        assert_eq!(
            resolve(Some(0x10), Some(0x20), Some(0x30), &[0x10, 0x20, 0x30]),
            Some(0x10),
            "the conversation the user opened is the compose target"
        );
    }

    #[test]
    fn explicit_is_never_redirected_to_another_channel() {
        // Not in the catalog (a stale conversation hash): returning another
        // channel would send the message into the wrong thread. The refusal
        // surface (§D2) is the correct outcome, so the explicit hash passes
        // through unchanged.
        assert_eq!(
            resolve(Some(0x99), Some(0x20), Some(0x30), &[0x20, 0x30]),
            Some(0x99)
        );
    }

    #[test]
    fn last_used_wins_when_there_is_no_explicit_target_and_it_still_exists() {
        assert_eq!(
            resolve(None, Some(0x20), Some(0x30), &[0x10, 0x20, 0x30]),
            Some(0x20),
            "the last channel compose was opened for beats the stored default"
        );
    }

    #[test]
    fn last_used_absent_from_the_catalog_falls_through_to_the_default() {
        assert_eq!(
            resolve(None, Some(0x99), Some(0x30), &[0x10, 0x20, 0x30]),
            Some(0x30),
            "a channel removed since boot cannot resurrect"
        );
    }

    #[test]
    fn default_absent_from_the_catalog_falls_through_to_the_first_entry() {
        assert_eq!(
            resolve(None, None, Some(0x99), &[0x10, 0x20, 0x30]),
            Some(0x10),
            "a stale default degrades to the last resort, never to nothing"
        );
    }

    #[test]
    fn first_catalog_entry_is_the_last_resort() {
        assert_eq!(
            resolve(None, None, None, &[0x10, 0x20, 0x30]),
            Some(0x10),
            "first in index order"
        );
        // Index order is the input order, not sorted order.
        assert_eq!(resolve(None, None, None, &[0x30, 0x10, 0x20]), Some(0x30));
    }

    #[test]
    fn empty_catalog_is_none_for_every_input() {
        assert_eq!(
            resolve(None, None, None, &[]),
            None,
            "no channel provisioned"
        );
        assert_eq!(
            resolve(None, Some(0x20), Some(0x30), &[]),
            None,
            "stale volatile state against an empty catalog resolves nothing"
        );
    }

    #[test]
    fn duplicate_catalog_entries_still_resolve_to_the_input_hash() {
        // Two channels sharing a 1-byte hash (defect X-4) are one conversation
        // on the wire; the chain must not care that the catalog repeats it.
        assert_eq!(
            resolve(None, Some(0x20), None, &[0x10, 0x20, 0x20]),
            Some(0x20)
        );
    }
}
