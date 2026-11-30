// SPDX-License-Identifier: GPL-3.0-only
//! Wire-text budgeting for messages originated by the touch UI's Compose
//! screen — the pure, host-testable half of `firmware/src/main.rs`'s
//! `build_ui_dm` / `build_ui_grp_txt`.
//!
//! Both builders cap the on-air text region at [`MAX_UI_MSG_BYTES`] for frame
//! size reasons, but they compose different strings: a DM body is the text
//! alone, while a channel message is `"<sender_name>: <body>"` — so the channel
//! budget must account for the prefix **explicitly** rather than clamping the
//! composed string after the fact. Both go through
//! [`protocol::truncate_utf8`], so a codepoint that would straddle the limit is
//! dropped whole and the receiver's `from_utf8(...).unwrap_or("<invalid
//! utf8>")` can never discard an entire body because of one split codepoint.
//!
//! The firmware call sites are cross-compiled (their `#[cfg(test)]` blocks never
//! run on host), which is exactly why this policy lives here instead of in
//! `firmware/src/main.rs`.

use protocol::{format_channel_text_capped, truncate_utf8};

/// Maximum UTF-8 byte count for a UI-composed message's on-air text region —
/// DM body, or channel `"<name>: <body>"` text, prefix included.
///
/// Capped so the AES-ECB-padded plaintext (5-byte header + ≤120-byte text =
/// ≤125 bytes → ceil_16 = 128 bytes) keeps the DM / GRP_TXT frame well under
/// the 255-byte LoRa MTU.  Frame worst-case:
///   header(1) + path_len(1) + dest(1) + src(1) + MAC(2) + AES(128) = 134 B.
///
/// The identical cap applies to the whole channel text, so the body's usable
/// length is `MAX_UI_MSG_BYTES - sender_name.len() - 2` (the `": "` delimiter).
pub const MAX_UI_MSG_BYTES: usize = 120;

/// Clamp a UI-composed **DM body** to [`MAX_UI_MSG_BYTES`].
///
/// Boundary-safe (see [`protocol::truncate_utf8`]): the returned slice is the
/// longest prefix that fits, a codepoint straddling the limit is dropped
/// entirely, and no U+FFFD is ever substituted. The ACK hash is computed over
/// this returned slice, so sender and receiver agree on the same text.
pub fn truncate_body(body: &[u8]) -> &[u8] {
    truncate_utf8(body, MAX_UI_MSG_BYTES)
}

/// Build the channel wire text `"<sender_name>: <body>"` into `out`, capped at
/// [`MAX_UI_MSG_BYTES`] bytes **total** (prefix included), boundary-safe.
///
/// The `": "` delimiter is part of the MeshCore sender-prefix convention, so it
/// is budgeted with the name; see [`format_channel_text_capped`] for the exact
/// truncation rules.
pub fn format_channel_wire_text(sender_name: &[u8], body: &[u8], out: &mut [u8]) -> usize {
    format_channel_text_capped(sender_name, body, MAX_UI_MSG_BYTES, out)
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use protocol::{parse_channel_text, CHANNEL_NAME_DELIM};

    fn assert_valid_prefix(input: &[u8], out: &[u8]) {
        let text = core::str::from_utf8(out).expect("truncated text must be valid UTF-8");
        assert!(input.starts_with(out), "must be a byte prefix of the input");
        assert!(!text.contains('\u{FFFD}'), "no replacement character");
    }

    /// D1 arithmetic from the brief: 116 ASCII + 😀 = 120 B fits; 117, 118 or
    /// 119 ASCII + 😀 (121–123 B) previously cut the emoji at 120 B, which the
    /// receiver rendered as `<invalid utf8>` for the WHOLE body. Now the emoji
    /// is dropped whole.
    #[test]
    fn dm_body_cap_drops_a_straddling_codepoint() {
        // 115 / 116 ASCII + 😀 = 119 / 120 B: fits, so the body is untouched.
        for fill in [115usize, 116] {
            let body = std::format!("{}😀", "a".repeat(fill));
            let out = truncate_body(body.as_bytes());
            assert_valid_prefix(body.as_bytes(), out);
            assert!(out.len() <= MAX_UI_MSG_BYTES);
            assert_eq!(
                out,
                body.as_bytes(),
                "fill={fill}: a body within the cap must not be truncated"
            );
        }
        // 117 .. 119 ASCII + 😀 = 121 .. 123 B: the emoji straddles byte 120
        // and is dropped whole — never a partial sequence.
        for fill in [117usize, 118, 119] {
            let body = std::format!("{}😀", "a".repeat(fill));
            let out = truncate_body(body.as_bytes());
            assert_valid_prefix(body.as_bytes(), out);
            assert!(out.len() <= MAX_UI_MSG_BYTES);
            assert_eq!(out, "a".repeat(fill).as_bytes(), "fill={fill}");
        }
    }

    /// 2-byte / 3-byte / 4-byte codepoints at exactly the limit and one over.
    /// The "one over" case is built with an ASCII prefix whose length makes the
    /// codepoint START before byte 120 and END after it — a raw clamp would cut
    /// it three ways out of four.
    #[test]
    fn dm_body_cap_table_for_every_utf8_width() {
        for unit in ["é", "€", "😀"] {
            let width = unit.len();

            // Ends exactly at the cap: kept whole.
            let fill = MAX_UI_MSG_BYTES - width;
            let body = std::format!("{}{unit}", "a".repeat(fill));
            assert_eq!(body.len(), MAX_UI_MSG_BYTES);
            let out = truncate_body(body.as_bytes());
            assert_valid_prefix(body.as_bytes(), out);
            assert_eq!(
                out,
                body.as_bytes(),
                "{unit:?}: exact-fit must be untouched"
            );

            // Straddles the cap by one byte: dropped whole.
            let fill = MAX_UI_MSG_BYTES - width + 1;
            let body = std::format!("{}{unit}", "a".repeat(fill));
            assert_eq!(body.len(), MAX_UI_MSG_BYTES + 1);
            let out = truncate_body(body.as_bytes());
            assert_valid_prefix(body.as_bytes(), out);
            assert!(out.len() <= MAX_UI_MSG_BYTES);
            assert_eq!(
                out,
                "a".repeat(fill).as_bytes(),
                "{unit:?}: straddler dropped"
            );
        }
    }

    /// The channel budget is the whole `"<name>: <body>"` string: a long body
    /// must not steal frame headroom, and it must not silently lose an extra
    /// `len(name) + 2` bytes (the pre-fix post-hoc subtraction).
    #[test]
    fn channel_cap_accounts_for_the_name_prefix() {
        let name = b"Alice";
        let prefix_len = name.len() + CHANNEL_NAME_DELIM.len();
        let body = "a".repeat(MAX_UI_MSG_BYTES * 2);

        let mut out = [0u8; 160];
        let n = format_channel_wire_text(name, body.as_bytes(), &mut out);

        assert_eq!(n, MAX_UI_MSG_BYTES);
        let (parsed_name, parsed_body) = parse_channel_text(&out[..n]);
        assert_eq!(parsed_name, Some(&name[..]));
        assert_eq!(parsed_body.len(), MAX_UI_MSG_BYTES - prefix_len);
        assert_eq!(
            parsed_body,
            "a".repeat(MAX_UI_MSG_BYTES - prefix_len).as_bytes()
        );
    }

    /// The channel body's remaining budget can land inside a multi-byte
    /// codepoint (113 B body budget vs 3-byte `€` → 37 fit, the 38th straddles).
    /// It must be dropped whole so the whole prefixed text stays valid UTF-8.
    #[test]
    fn channel_cap_never_splits_the_body_codepoint() {
        let name = b"Alice";
        let prefix_len = name.len() + CHANNEL_NAME_DELIM.len();
        let body = "€".repeat(40);

        let mut out = [0u8; 160];
        let n = format_channel_wire_text(name, body.as_bytes(), &mut out);
        assert!(n <= MAX_UI_MSG_BYTES);

        let (parsed_name, parsed_body) = parse_channel_text(&out[..n]);
        assert_eq!(parsed_name, Some(&name[..]));
        assert_valid_prefix(body.as_bytes(), parsed_body);
        let budget = MAX_UI_MSG_BYTES - prefix_len;
        assert_eq!(parsed_body, "€".repeat(budget / 3).as_bytes());
        assert_eq!(n, prefix_len + (budget / 3) * 3);
    }
}
