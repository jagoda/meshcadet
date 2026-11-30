// SPDX-License-Identifier: GPL-3.0-only
//! Human-facing rendering for the `status` command's board line.
//!
//! Kept in the library (like [`crate::history_format`]) rather than inline in
//! `main.rs` so the degraded-output contract is testable: `board` comes from
//! the OPTIONAL `FRAME_QUERY_DEVICE_INFO` pair, and firmware that predates
//! that frame answers silence once provisioned. "Silence" must render as an
//! explicit unknown line — never as a failed `status` readout — and the
//! contract deserves a test with a mock device, not just a string unit test.

use anyhow::Result;
use protocol::provisioning::RspDeviceInfoPayload;

/// The `status` command's `board` line value.
///
/// - `Ok(info)` with a slug: the slug verbatim (the same string the image
///   carries in `esp_app_desc.version`).
/// - `Ok(info)` with `board_len == 0`: the device answered but named no board.
/// - `Err(_)`: no answer — silence from pre-device-info firmware (or the
///   unprovisioned server's `RSP_ERROR`, or a genuine transport failure). The
///   caller must not fail `status` for it, so this states why the value is
///   unknown instead of hiding the fact.
pub fn format_board(result: &Result<RspDeviceInfoPayload>) -> String {
    match result {
        Ok(info) if info.board_len > 0 => info.board_slug().to_string(),
        Ok(_) => "(unknown — device reported no board slug)".to_string(),
        Err(_) => "(unknown — firmware predates device-info)".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use protocol::provisioning::{DEVICE_INFO_FLAG_HAS_DISPLAY, DEVICE_INFO_PROTOCOL_VERSION};

    fn device_info(board: &[u8]) -> RspDeviceInfoPayload {
        RspDeviceInfoPayload::new(
            board,
            DEVICE_INFO_PROTOCOL_VERSION,
            DEVICE_INFO_FLAG_HAS_DISPLAY,
        )
        .expect("test slug fits the fixed-width field")
    }

    #[test]
    fn prints_the_reported_slug() {
        assert_eq!(format_board(&Ok(device_info(b"heltec-v4"))), "heltec-v4");
        assert_eq!(format_board(&Ok(device_info(b"tdeck-plus"))), "tdeck-plus");
    }

    #[test]
    fn degrades_when_firmware_predates_the_frame() {
        // Provisioned pre-device-info firmware answers SILENCE, so the probe
        // fails; `status` must still print an explicit unknown line rather
        // than failing or hanging.
        let err = anyhow::anyhow!("timeout waiting for response frame");
        assert_eq!(
            format_board(&Err::<RspDeviceInfoPayload, _>(err)),
            "(unknown — firmware predates device-info)"
        );
    }

    #[test]
    fn degrades_when_no_slug_is_reported() {
        assert_eq!(
            format_board(&Ok(device_info(b""))),
            "(unknown — device reported no board slug)"
        );
    }
}
