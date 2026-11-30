// SPDX-License-Identifier: GPL-3.0-only
//! UTF-8-boundary-safe byte truncation — the one clamp every text budget uses.
//!
//! # Why this exists
//!
//! Every text budget in this tree used to be a raw `&bytes[..bytes.len().min(N)]`
//! (or `text.len().min(N)` before a copy). `&[u8]` slicing cannot panic, but it
//! CAN land inside a multi-byte UTF-8 sequence. That turned into a silent,
//! total-loss defect at each end of the wire:
//!
//! - **Send path** (`firmware/src/main.rs`'s UI DM / channel builders, 120-byte
//!   wire-text cap): the receiver renders with
//!   `core::str::from_utf8(text).unwrap_or("<invalid utf8>")`, so one split
//!   codepoint at the tail discarded the WHOLE body, not just the broken tail —
//!   while the sender's own bubble still showed the full text.
//! - **History path** (`protocol::history::MAX_HISTORY_TEXT_LEN`, 64 bytes): a
//!   byte cut turns the tail into U+FFFD on reload (`from_utf8_lossy`), and
//!   U+FFFD is not in the bundled font, so it renders as a blank cell.
//!
//! This module is the single place the boundary rule lives; DM, channel/room
//! and history callers all go through [`truncate_utf8`] so they cannot drift.
//!
//! `no_std`-compatible: operates on a borrowed slice, allocates nothing.

/// Return the longest prefix of `input` that is at most `max_bytes` bytes and
/// never ends in the middle of a UTF-8 sequence.
///
/// # Semantics
///
/// - A codepoint whose encoded form would straddle the `max_bytes` limit is
///   **dropped entirely**. The result never contains a partial sequence and
///   never substitutes U+FFFD (``) for a character the caller typed.
/// - If `input` is valid UTF-8, the result is valid UTF-8 and a byte prefix of
///   `input` — so a receiver's `core::str::from_utf8` cannot fail because of
///   this truncation.
/// - `input` that is itself invalid UTF-8 (a peer sent arbitrary bytes and the
///   caller stores them verbatim, e.g. rotating history) is tolerated: invalid
///   byte units are passed through one unit at a time instead of being dropped,
///   so one pre-existing bad byte does not discard a long valid tail. The
///   result is still a byte prefix of at most `max_bytes`; validity is only
///   guaranteed when the input was valid.
/// - `input.len() <= max_bytes` returns `input` unchanged (no scanning);
///   `max_bytes == 0` returns `&[]`.
pub fn truncate_utf8(input: &[u8], max_bytes: usize) -> &[u8] {
    if input.len() <= max_bytes {
        return input;
    }

    let cap = max_bytes;
    let mut pos = 0usize;
    while pos < cap {
        match core::str::from_utf8(&input[pos..cap]) {
            // The whole remaining window is valid UTF-8: the cut is already on
            // a character boundary.
            Ok(_) => return &input[..cap],
            Err(err) => {
                let valid = err.valid_up_to();
                match err.error_len() {
                    // The window ends inside a multi-byte sequence: that
                    // codepoint straddles the limit, so drop it entirely.
                    None => return &input[..pos + valid],
                    // Pre-existing invalid bytes (not produced by this cut):
                    // skip the whole invalid unit and keep scanning.
                    Some(invalid) => pos += valid + invalid,
                }
            }
        }
    }

    // `pos` reached `cap` exactly, or an invalid unit straddled it. Every
    // complete valid codepoint inside the window already returned above, so
    // the only thing a raw byte prefix can cut here is an already-invalid
    // unit — the best answer available.
    &input[..cap]
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    /// The four UTF-8 encoded widths a text clamp can split: 1-byte ASCII,
    /// 2-byte `é`, 3-byte `€`, 4-byte `😀`.
    const SAMPLES: &[&str] = &["a", "é", "€", "😀"];

    /// Assert the four properties every truncation must hold for valid input:
    /// (a) valid UTF-8, (b) a prefix of the input, (c) ≤ the byte limit,
    /// (d) no U+FFFD introduced.
    fn assert_boundary_safe(input: &str, out: &[u8], max: usize) {
        let text = core::str::from_utf8(out)
            .unwrap_or_else(|e| panic!("max={max}: truncated output is not valid UTF-8: {e}"));
        assert!(
            input.as_bytes().starts_with(out),
            "max={max}: output is not a byte prefix of the input"
        );
        assert!(out.len() <= max, "max={max}: output is {} bytes", out.len());
        assert!(
            !text.contains('\u{FFFD}'),
            "max={max}: truncation introduced U+FFFD"
        );
    }

    /// Table: ASCII / 2-byte / 3-byte / 4-byte codepoints, each at exactly the
    /// limit, limit−1 and limit+1, where the limit is two codepoints wide.
    #[test]
    fn boundary_table_covers_every_utf8_width() {
        for unit in SAMPLES {
            let width = unit.len();
            let input = unit.repeat(4);
            let limit = width * 2;

            for max in [limit - 1, limit, limit + 1] {
                let out = truncate_utf8(input.as_bytes(), max);
                assert_boundary_safe(&input, out, max);
                // `limit` is a whole number of codepoints; limit−1 and limit+1
                // are not, so a codepoint that would straddle is dropped.
                assert_eq!(
                    out,
                    unit.repeat(max / width).as_bytes(),
                    "unit {unit:?} (width {width}) at max={max}"
                );
            }
        }
    }

    /// A string of many 4-byte emoji: every limit inside a codepoint must drop
    /// that codepoint rather than emit a partial sequence.
    #[test]
    fn many_emoji_only_cut_on_codepoint_boundaries() {
        let input = "😀".repeat(40); // 160 bytes
        for max in [0, 1, 3, 4, 5, 119, 120, 121, 122, 158, 160, 161] {
            let out = truncate_utf8(input.as_bytes(), max);
            assert_boundary_safe(&input, out, max);
            assert_eq!(out, "😀".repeat(max / 4).as_bytes(), "max={max}");
        }
    }

    /// Exhaustive invariant over a mixed-width string: for EVERY possible
    /// limit the result is valid, a prefix, within the limit, free of U+FFFD,
    /// and the LONGEST such prefix (the next codepoint really does not fit).
    #[test]
    fn every_limit_yields_the_longest_safe_prefix() {
        let input = "aé€😀 aé€😀 aé€😀 hello é€😀!";
        for max in 0..=input.len() + 4 {
            let out = truncate_utf8(input.as_bytes(), max);
            assert_boundary_safe(input, out, max);
            if let Some(next) = input[out.len()..].chars().next() {
                assert!(
                    out.len() + next.len_utf8() > max,
                    "max={max}: {next:?} would still have fit"
                );
            }
        }
    }

    /// Pre-existing invalid bytes are passed through, not treated as a reason
    /// to truncate (history stores wire bytes verbatim).
    #[test]
    fn pre_existing_invalid_bytes_pass_through() {
        // Truncation inside the invalid tail: the byte prefix is returned.
        assert_eq!(truncate_utf8(b"ok\xffabc", 5), b"ok\xffab");
        // Multiple invalid units: the scan continues past them instead of
        // stopping at the first one, so the valid tail is preserved.
        assert_eq!(truncate_utf8(b"ab\xff\xffcdef", 7), b"ab\xff\xffcde");
        // A valid input is never mutated when it already fits.
        let fits = "😀é€".as_bytes();
        assert_eq!(truncate_utf8(fits, fits.len()), fits);
        assert_eq!(truncate_utf8(fits, usize::MAX), fits);
    }

    #[test]
    fn zero_limit_and_empty_input() {
        assert_eq!(truncate_utf8(b"", 0), b"");
        assert_eq!(truncate_utf8("😀".as_bytes(), 0), b"");
        assert_eq!(truncate_utf8(b"abc", 3), b"abc");
    }
}
