// SPDX-License-Identifier: GPL-3.0-only
//! Notification-defaults reply — the pure half of both firmware servers'
//! `FRAME_QUERY_NOTIF_DEFAULTS` arms.
//!
//! `FRAME_SET_NOTIF_DEFAULTS` (visual + audible) has always been write-only:
//! a host could push a pair but never read back the one the device actually
//! stores, so the web provisioner's checkboxes always rendered unchecked
//! regardless of what was saved. `FRAME_QUERY_NOTIF_DEFAULTS` /
//! `FRAME_RSP_NOTIF_DEFAULTS` close that gap, and this module is the single
//! place both servers build the answer:
//!
//! - `firmware/src/admin_server.rs` (provisioned, the normal case) answers
//!   from the live `ProvisionedConfig::notif_defaults` field its own
//!   `SET_NOTIF_DEFAULTS` arm mutates and persists, so a value written in the
//!   same USB session is read back identically.
//! - `firmware/src/provisioning_server.rs` (unprovisioned first boot) answers
//!   from the staged `ProvisionedConfig` its `SET_NOTIF_DEFAULTS` arm mutates,
//!   so the answer before a commit is the value a commit would persist.
//!
//! Both call [`encode_response`] with that pair; the wire encoding itself is
//! `protocol::provisioning::encode_rsp_notif_defaults`, which is the *same*
//! `visual(1) | audible(1)` layout the SET frame carries (delegated, not
//! re-implemented). Keeping this in `firmware-core` rather than inline in the
//! two server files is what makes the SET-value → RSP-decode symmetry testable
//! under `cargo test --workspace`: the firmware crate's test blocks never run
//! (detached workspace, `harness = false` — ADR-0005).

use protocol::provisioning::{encode_rsp_notif_defaults, NotifDefaultsPayload};

/// Encode a `FRAME_RSP_NOTIF_DEFAULTS` payload for the stored `visual` /
/// `audible` pair, returning the encoded length (always 2).
///
/// Infallible: the payload is two fixed-width flag bytes, so there is no
/// length field to overflow and no validation to fail. Callers own the
/// `send_frame` write.
pub fn encode_response(visual: bool, audible: bool, out: &mut [u8]) -> usize {
    encode_rsp_notif_defaults(&NotifDefaultsPayload { visual, audible }, out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use protocol::provisioning::{
        decode_rsp_notif_defaults, decode_set_notif_defaults, encode_set_notif_defaults, ProvError,
    };

    /// The whole point of the frame pair: a value that came in over a
    /// `SET_NOTIF_DEFAULTS` frame and was stored must come back out over
    /// `QUERY_NOTIF_DEFAULTS` as the same pair. This walks the exact path a
    /// device takes — decode the SET payload, hand the stored flags to
    /// `encode_response`, decode the RSP payload — for every combination.
    #[test]
    fn set_value_survives_to_the_query_answer_for_every_combination() {
        for (visual, audible) in [(true, true), (true, false), (false, true), (false, false)] {
            // Host → device: what `meshcadet set-notif-defaults` / the
            // provisioner page puts on the wire.
            let mut set_buf = [0u8; 8];
            let set_len = encode_set_notif_defaults(visual, audible, &mut set_buf);
            let stored =
                decode_set_notif_defaults(&set_buf[..set_len]).expect("SET payload decodes");

            // Device → host: the stored pair, answered from the same store.
            let mut rsp_buf = [0u8; 8];
            let rsp_len = encode_response(stored.visual, stored.audible, &mut rsp_buf);
            assert_eq!(rsp_len, 2, "the reply is two flag bytes, always");
            let readback =
                decode_rsp_notif_defaults(&rsp_buf[..rsp_len]).expect("RSP payload decodes");

            assert_eq!(
                readback, stored,
                "a written pair must read back identically"
            );
            assert_eq!(readback.visual, visual);
            assert_eq!(readback.audible, audible);
        }
    }

    /// The write and the read-back are one encoding, not two that happen to
    /// agree today: the same pair produces identical bytes through either
    /// path.
    #[test]
    fn response_bytes_are_identical_to_the_set_payload_bytes() {
        for (visual, audible) in [(true, true), (true, false), (false, true), (false, false)] {
            let mut set_buf = [0u8; 8];
            let set_len = encode_set_notif_defaults(visual, audible, &mut set_buf);
            let mut rsp_buf = [0u8; 8];
            let rsp_len = encode_response(visual, audible, &mut rsp_buf);
            assert_eq!(&set_buf[..set_len], &rsp_buf[..rsp_len]);
        }
    }

    /// A truncated reply is a decode error, never a silent `false`/`false` —
    /// the difference between "the device says off" and "the device's answer
    /// was too short to read" is exactly what the page's unsupported/unknown
    /// state exists to preserve.
    #[test]
    fn truncated_response_is_rejected_not_read_as_both_off() {
        assert_eq!(
            decode_rsp_notif_defaults(&[]),
            Err(ProvError::TruncatedPayload)
        );
        assert_eq!(
            decode_rsp_notif_defaults(&[1]),
            Err(ProvError::TruncatedPayload)
        );
    }
}
