// SPDX-License-Identifier: GPL-3.0-only
//! Device-info reply — the pure half of both firmware servers'
//! `FRAME_QUERY_DEVICE_INFO` arms.
//!
//! `FRAME_RSP_DEVICE_INFO` answers "which board is this?" over the
//! provisioning cable: the static board slug the image itself carries in
//! `esp_app_desc.version`, the device-info protocol version, and a small
//! capability-flags byte. The wire layout lives in
//! `protocol::provisioning::RspDeviceInfoPayload`; this module is only the
//! board-model → payload translation, kept here (not in `firmware/src/`) so it
//! runs under `cargo test --workspace`: the firmware crate is a detached
//! workspace whose binary is `harness = false`, so a `#[cfg(test)]` block
//! inside `firmware/src/**` type-checks but never executes (ADR-0005).
//!
//! # The slug is the descriptor slug
//!
//! [`BoardId::slug`](crate::board::BoardId::slug) is the single source of
//! truth for the string. The descriptor's value comes from the board's
//! sdkconfig overlay (`CONFIG_APP_PROJECT_VER`, guarded by
//! `xtask::board_slug`), and `xtask`'s
//! `board_id_slugs_match_the_board_build_matrix` test asserts the two lists are
//! the same set — so the web flasher (which reads the descriptor before
//! writing flash) and the provisioner (which queries this frame afterwards)
//! cannot disagree about a board's name.
//!
//! # Why flags are derived, not restated
//!
//! [`flags_for`] reads the existing [`BoardVariant`] facts
//! (`panel_profile`, `text_entry`, `buzzer_fitted`) instead of a per-board
//! constant table, so a panel/kit change moves the advertised capability with
//! it. Unknown flag bits are ignored by every decoder
//! (`protocol::provisioning::decode_rsp_device_info` keeps the byte verbatim),
//! so adding a bit later is a compatible change.

use protocol::provisioning::{
    encode_rsp_device_info, ProvError, RspDeviceInfoPayload, DEVICE_INFO_FLAG_BUZZER,
    DEVICE_INFO_FLAG_HAS_DISPLAY, DEVICE_INFO_FLAG_PHYSICAL_KEYBOARD, DEVICE_INFO_PROTOCOL_VERSION,
};

use crate::board::{BoardVariant, TextEntry};

/// The capability flags this build can honestly advertise about `board`.
///
/// Every bit is read from the board model, never from a `#[cfg]` here: the
/// build's `BoardVariant` is the compile-time board selection (`BOARD` in
/// `firmware/src/board_pins.rs`).
pub const fn flags_for(board: BoardVariant) -> u8 {
    let mut flags = 0u8;
    if board.panel_profile().is_some() {
        flags |= DEVICE_INFO_FLAG_HAS_DISPLAY;
    }
    if matches!(board.text_entry(), Some(TextEntry::PhysicalKeyboard)) {
        flags |= DEVICE_INFO_FLAG_PHYSICAL_KEYBOARD;
    }
    if board.buzzer_fitted() {
        flags |= DEVICE_INFO_FLAG_BUZZER;
    }
    flags
}

/// Build the `FRAME_RSP_DEVICE_INFO` payload for `board` into `out`,
/// returning the encoded length.
///
/// Both servers call this with the same compile-time `BOARD`, so the
/// unprovisioned and provisioned paths answer identically — the board cannot
/// change under a device between first-boot provisioning and runtime.
pub fn encode_response(board: BoardVariant, out: &mut [u8]) -> Result<usize, ProvError> {
    let payload = RspDeviceInfoPayload::new(
        board.board_id().slug().as_bytes(),
        DEVICE_INFO_PROTOCOL_VERSION,
        flags_for(board),
    )?;
    encode_rsp_device_info(&payload, out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::board::{BoardId, ALL_BOARD_IDS, ALL_BOARD_VARIANTS};
    use protocol::provisioning::{
        decode_rsp_device_info, MAX_BOARD_SLUG_LEN, RSP_DEVICE_INFO_PAYLOAD_LEN,
    };

    /// Every board id's slug is representable in the fixed-width field and
    /// looks like the descriptor slug it has to equal
    /// (`xtask::board_slug::BOARD_BUILDS`): lowercase ASCII + `-`.
    #[test]
    fn every_board_slug_fits_the_fixed_field_and_is_descriptor_shaped() {
        for &id in ALL_BOARD_IDS {
            let slug = id.slug();
            assert!(!slug.is_empty(), "{id:?} has an empty slug");
            assert!(
                slug.len() <= MAX_BOARD_SLUG_LEN,
                "{id:?} slug {slug:?} is {} bytes, over the {MAX_BOARD_SLUG_LEN}-byte field",
                slug.len()
            );
            assert!(
                slug.is_ascii(),
                "{id:?} slug {slug:?} must be ASCII to be a Kconfig string value"
            );
            assert!(
                slug.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'),
                "{id:?} slug {slug:?} must be lowercase ASCII letters/digits/'-'"
            );
        }
    }

    #[test]
    fn slugs_are_distinct_per_board() {
        assert_eq!(BoardId::TDeckPlus.slug(), "tdeck-plus");
        assert_eq!(BoardId::HeltecV4.slug(), "heltec-v4");
        assert_ne!(BoardId::TDeckPlus.slug(), BoardId::HeltecV4.slug());
    }

    #[test]
    fn every_variant_encodes_and_decodes_its_board_slug() {
        for &board in ALL_BOARD_VARIANTS {
            let mut buf = [0u8; RSP_DEVICE_INFO_PAYLOAD_LEN];
            let plen = encode_response(board, &mut buf).expect("slug fits the fixed field");
            assert_eq!(plen, RSP_DEVICE_INFO_PAYLOAD_LEN);

            let decoded =
                decode_rsp_device_info(&buf[..plen]).expect("a frame we just encoded must decode");
            assert_eq!(decoded.board_slug(), board.board_id().slug());
            assert_eq!(decoded.board_len as usize, board.board_id().slug().len());
            assert_eq!(decoded.protocol_version, DEVICE_INFO_PROTOCOL_VERSION);
            assert_eq!(decoded.flags, flags_for(board));
        }
    }

    #[test]
    fn flags_report_display_keyboard_and_buzzer_per_variant() {
        // T-Deck Plus: 320x240 panel + physical keyboard, no kit buzzer.
        let tdeck = BoardVariant::TDeckPlus;
        assert_eq!(
            flags_for(tdeck),
            DEVICE_INFO_FLAG_HAS_DISPLAY | DEVICE_INFO_FLAG_PHYSICAL_KEYBOARD
        );
        assert!(!tdeck.buzzer_fitted(), "the T-Deck has no kit buzzer role");

        // Heltec V4 + TFT kit: panel and buzzer, no physical keyboard
        // (on-screen text entry only).
        let kit = BoardVariant::HeltecV4 {
            memory: crate::board::MemoryVariant::R2,
            panel: crate::board::PanelVariant::TftKit,
        };
        assert_eq!(
            flags_for(kit),
            DEVICE_INFO_FLAG_HAS_DISPLAY | DEVICE_INFO_FLAG_BUZZER
        );

        // Bare Heltec OLED: no UI panel at all and no buzzer.
        let bare = BoardVariant::HeltecV4 {
            memory: crate::board::MemoryVariant::R2,
            panel: crate::board::PanelVariant::Bare,
        };
        assert_eq!(flags_for(bare), 0);
    }

    #[test]
    fn flags_never_claim_a_capability_the_board_model_denies() {
        // Ties the advertised bits back to the same model methods the firmware
        // uses to decide whether it may draw / drive / accept keys — a flag
        // set that contradicted those would be worse than no flags at all.
        for &board in ALL_BOARD_VARIANTS {
            let flags = flags_for(board);
            assert_eq!(
                flags & DEVICE_INFO_FLAG_HAS_DISPLAY != 0,
                board.panel_profile().is_some(),
                "{board:?}: display flag disagrees with panel_profile()"
            );
            assert_eq!(
                flags & DEVICE_INFO_FLAG_BUZZER != 0,
                board.buzzer_fitted(),
                "{board:?}: buzzer flag disagrees with buzzer_fitted()"
            );
            assert_eq!(
                flags & DEVICE_INFO_FLAG_PHYSICAL_KEYBOARD != 0,
                matches!(board.text_entry(), Some(TextEntry::PhysicalKeyboard)),
                "{board:?}: keyboard flag disagrees with text_entry()"
            );
        }
    }
}
