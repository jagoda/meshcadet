// SPDX-License-Identifier: GPL-3.0-only
//! Pitch map from the shared notification policy to the Heltec kit piezo's
//! usable band.
//!
//! # Why the piezo needs its own pitch
//!
//! The tone *pattern* — which tones, in which order, for how long, and the
//! gaps between them — is board-independent and lives in
//! [`crate::notification::tone_sequence`] / [`crate::ui::buzzer`]. Its
//! frequencies (220–1 320 Hz, [`POLICY_MIN_HZ`]–[`POLICY_MAX_HZ`]) were chosen
//! for the T-Deck Plus's broadband I2S speaker and are exactly what that
//! sink must keep playing.
//!
//! The Heltec V4 + TFT kit's audible sink is a different transducer: a bare
//! **passive piezo** with a nominal **~4 kHz resonance** (Heltec's buzzer
//! module page; the part identification and drive rationale are in
//! `firmware/src/ui/heltec_buzzer.rs`). A 4 kHz resonator driven at the
//! policy's 784 Hz (or 220 Hz) is far off resonance and is effectively
//! inaudible — the hardware-observed silence this module fixes. Pitch is a
//! property of the transducer, so the piezo sink renders the shared pattern
//! in the transducer's band instead of forwarding the policy's frequencies
//! verbatim.
//!
//! This mapping is the pure, host-tested half of that decision: it is a
//! function of one frequency, with no hardware dependency, so its properties
//! run under `cargo test --workspace` even though the LEDC sink itself is
//! cross-compiled and never executed on the host.
//!
//! # The map
//!
//! A **monotonic linear** map over the policy's *actual* frequency range:
//!
//! ```text
//! policy 220 Hz  -> 3 700 Hz   (POLICY_MIN_HZ -> BAND_MIN_HZ)
//! policy 1320 Hz -> 4 300 Hz   (POLICY_MAX_HZ -> BAND_MAX_HZ)
//! ```
//!
//! `f' = BAND_MIN_HZ + (f - POLICY_MIN_HZ) * (BAND_MAX_HZ - BAND_MIN_HZ)
//!                       / (POLICY_MAX_HZ - POLICY_MIN_HZ)`
//!
//! ## Why 3 700–4 300 Hz
//!
//! The vendor gives the element a *nominal* ~4 000 Hz resonance, not a
//! tolerance-qualified band. ±300 Hz is ±7.5 % around that nominal: close
//! enough that every policy tone lands in the element's high-output region
//! (driving it at 3.7 kHz is still recognisably a loud beep, unlike 784 Hz),
//! and wide enough that the shared pattern's order and relative spacing
//! survive the compression from the policy's 1 100 Hz span into 600 Hz. Wider
//! would trade output for separation the pattern does not need; narrower
//! would collapse the two-tone chirps toward a single perceived pitch.
//!
//! ## Why linear rather than logarithmic
//!
//! The policy's tones convey their interval as absolute frequency steps at
//! the bottom of the audio range; a linear map keeps those steps
//! proportional. Concretely, `PinSuccess`'s 784 → 1047 Hz (263 Hz apart)
//! maps to 4 007 → 4 151 Hz (144 Hz apart): ordered low-then-high and about
//! 3.6 % apart, comfortably above the ~0.5–1 % frequency discrimination
//! threshold at 4 kHz. A log map would preserve the frequency *ratio*
//! instead and compress that pair to ~97 Hz — still audible, but with less
//! separation for the interval the admin-menu confirmation actually plays.
//! Integer arithmetic also makes the map exactly reproducible and its
//! monotonicity trivial to test.
//!
//! # Silence, and inputs outside the policy range
//!
//! `freq_hz == 0` is the policy's silence sentinel ([`crate::ui::buzzer`]'s
//! `audible_steps` uses it for gaps) and maps to `0`: silence stays silent,
//! never a quiet 3.7 kHz tone. Any non-zero input outside the policy range is
//! clamped to the nearest endpoint before mapping, so a future policy tone
//! cannot retune the LEDC timer outside the transducer's band. The
//! diagnostics-only boot burst is already in-band and is played through the
//! sink's identity path, not through this function (see
//! `firmware/src/ui/heltec_buzzer.rs`).

/// Lowest pitch the shared notification policy uses (`PinError`'s low tone),
/// mapped to [`BAND_MIN_HZ`].
///
/// Pinned against the actual policy table by
/// `policy_range_matches_the_map_endpoints`; if the policy ever gains a lower
/// tone, that test fails rather than the map silently compressing.
pub const POLICY_MIN_HZ: u32 = 220;

/// Highest pitch the shared notification policy uses (`IncomingDm`'s chirp's
/// high tone), mapped to [`BAND_MAX_HZ`]. See [`POLICY_MIN_HZ`].
pub const POLICY_MAX_HZ: u32 = 1_320;

/// Bottom of the piezo's usable band: 300 Hz below the element's nominal
/// ~4 kHz resonance. See this module's "Why 3 700–4 300 Hz".
pub const BAND_MIN_HZ: u32 = 3_700;

/// Top of the piezo's usable band: 300 Hz above the element's nominal ~4 kHz
/// resonance. See this module's "Why 3 700–4 300 Hz".
pub const BAND_MAX_HZ: u32 = 4_300;

/// Map a shared-policy frequency to the Heltec piezo's band.
///
/// Monotonic (strictly increasing for distinct in-range non-zero inputs) and
/// total: `0 -> 0`, in-range values are linearly interpolated between the
/// endpoints, and out-of-range values clamp into the band. See this module's
/// doc for the endpoints' justification.
pub fn piezo_freq_hz(freq_hz: u32) -> u32 {
    if freq_hz == 0 {
        return 0;
    }
    let clamped = freq_hz.clamp(POLICY_MIN_HZ, POLICY_MAX_HZ);
    BAND_MIN_HZ
        + (clamped - POLICY_MIN_HZ) * (BAND_MAX_HZ - BAND_MIN_HZ) / (POLICY_MAX_HZ - POLICY_MIN_HZ)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notification::{tone_sequence, ALL_NOTIF_EVENTS};
    use crate::ui::buzzer::audible_steps;

    /// The policy's actual frequencies, ascending and deduplicated. Derived
    /// from the table (not restated) so a policy edit is reflected here.
    fn policy_frequencies() -> Vec<u32> {
        let mut freqs: Vec<u32> = ALL_NOTIF_EVENTS
            .iter()
            .flat_map(|event| tone_sequence(*event))
            .map(|burst| burst.freq_hz)
            .filter(|freq| *freq > 0)
            .collect();
        freqs.sort_unstable();
        freqs.dedup();
        freqs
    }

    /// The exact mapped values for the policy as it stands. A change here is
    /// an audible change on the Heltec (though not on the T-Deck), so it must
    /// be deliberate — same posture as the I2S stream table in
    /// [`crate::ui::buzzer`].
    const MAPPED_POLICY_PITCHES: &[(u32, u32)] = &[
        (220, 3_700),
        (330, 3_760),
        (523, 3_865),
        (660, 3_940),
        (784, 4_007),
        (880, 4_060),
        (1_047, 4_151),
        (1_320, 4_300),
    ];

    #[test]
    fn policy_range_matches_the_map_endpoints() {
        let freqs = policy_frequencies();
        assert_eq!(
            freqs.first().copied(),
            Some(POLICY_MIN_HZ),
            "the policy's lowest tone moved — update POLICY_MIN_HZ and the \
             mapping endpoints deliberately",
        );
        assert_eq!(
            freqs.last().copied(),
            Some(POLICY_MAX_HZ),
            "the policy's highest tone moved — update POLICY_MAX_HZ and the \
             mapping endpoints deliberately",
        );
    }

    #[test]
    fn every_policy_tone_maps_inside_the_piezo_band() {
        for freq in policy_frequencies() {
            let mapped = piezo_freq_hz(freq);
            assert!(
                (BAND_MIN_HZ..=BAND_MAX_HZ).contains(&mapped),
                "{freq} Hz mapped to {mapped} Hz, outside the \
                 {BAND_MIN_HZ}–{BAND_MAX_HZ} Hz piezo band",
            );
        }
        // The endpoints land exactly on the band edges, not merely inside.
        assert_eq!(piezo_freq_hz(POLICY_MIN_HZ), BAND_MIN_HZ);
        assert_eq!(piezo_freq_hz(POLICY_MAX_HZ), BAND_MAX_HZ);
    }

    #[test]
    fn mapping_is_monotonic_across_the_policy_set() {
        let freqs = policy_frequencies();
        let mapped: Vec<u32> = freqs.iter().map(|freq| piezo_freq_hz(*freq)).collect();
        for pair in mapped.windows(2) {
            assert!(
                pair[0] < pair[1],
                "the pitch map inverted or collapsed: {mapped:?} for {freqs:?}",
            );
        }
    }

    #[test]
    fn mapping_preserves_the_policys_linear_spacing() {
        // A linear map must scale every interval by the same factor
        // (600/1100 here) up to integer rounding — this is what "the chirp
        // still sounds low-then-high" means beyond bare ordering.
        let freqs = policy_frequencies();
        for pair in freqs.windows(2) {
            let policy_delta = pair[1] - pair[0];
            let mapped_delta = piezo_freq_hz(pair[1]) - piezo_freq_hz(pair[0]);
            let expected =
                policy_delta * (BAND_MAX_HZ - BAND_MIN_HZ) / (POLICY_MAX_HZ - POLICY_MIN_HZ);
            assert!(
                mapped_delta.abs_diff(expected) <= 1,
                "{policy_delta} Hz at policy {pair:?} mapped to a \
                 {mapped_delta} Hz step, expected {expected} Hz (±1 rounding)",
            );
        }
    }

    #[test]
    fn the_pinned_mapped_table_is_exact() {
        for (policy, expected) in MAPPED_POLICY_PITCHES {
            assert_eq!(
                piezo_freq_hz(*policy),
                *expected,
                "the piezo pitch for the policy's {policy} Hz tone changed",
            );
        }
        assert_eq!(
            MAPPED_POLICY_PITCHES
                .iter()
                .map(|(policy, _)| *policy)
                .collect::<Vec<_>>(),
            policy_frequencies(),
            "the pinned table must cover the policy's actual frequency set",
        );
    }

    #[test]
    fn zero_frequency_stays_silent() {
        assert_eq!(
            piezo_freq_hz(0),
            0,
            "the policy's silence sentinel must never become an audible tone",
        );
        // Defensive: every silence step the shared sequencer emits also maps
        // to silence, so a sink that mapped a step unconditionally is safe.
        for event in ALL_NOTIF_EVENTS {
            for step in audible_steps(tone_sequence(*event)) {
                if step.freq_hz == 0 {
                    assert_eq!(piezo_freq_hz(step.freq_hz), 0);
                }
            }
        }
    }

    #[test]
    fn pin_success_is_still_low_then_high() {
        let seq = tone_sequence(crate::notification::NotifEvent::PinSuccess);
        assert_eq!(seq.len(), 2, "PinSuccess is the two-tone confirmation");
        let low = piezo_freq_hz(seq[0].freq_hz);
        let high = piezo_freq_hz(seq[1].freq_hz);
        assert!(
            low < high,
            "PinSuccess must sound low-then-high on the piezo too: \
             {} Hz ({}) -> {} Hz ({})",
            low,
            seq[0].freq_hz,
            high,
            seq[1].freq_hz,
        );
        // And not merely ordered — audibly apart (>= 3 % at 4 kHz).
        assert!(
            high - low >= BAND_MIN_HZ * 3 / 100,
            "PinSuccess's two notes are only {} Hz apart — too close to \
             distinguish on the piezo",
            high - low,
        );
    }

    #[test]
    fn out_of_range_inputs_clamp_into_the_band() {
        assert_eq!(piezo_freq_hz(1), BAND_MIN_HZ);
        assert_eq!(piezo_freq_hz(POLICY_MIN_HZ - 1), BAND_MIN_HZ);
        assert_eq!(piezo_freq_hz(POLICY_MAX_HZ + 1), BAND_MAX_HZ);
        assert_eq!(piezo_freq_hz(u32::MAX), BAND_MAX_HZ);
    }
}
