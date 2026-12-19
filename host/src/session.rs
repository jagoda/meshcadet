// SPDX-License-Identifier: GPL-3.0-only
//! Provisioning session: frame-level I/O + high-level provisioning commands.
//!
//! `Session<T>` owns a `Transport` and exposes one method per provisioning
//! operation.  All methods are synchronous (block until response or timeout).
//!
//! Frame format reference: `docs/adr/0002-provisioning-wire-format.md`.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::Context;

use firmware_core::config_backup::{
    crc32, decode_backup, encode_backup, BACKUP_CRC_LEN, BACKUP_VERSION, MAX_BACKUP_LEN,
};
use protocol::history::{decode_rsp_history_entry, HistoryEntry, MAX_RSP_HISTORY_ENTRY_PAYLOAD};
use protocol::provisioning::{
    // decode helpers
    decode_frame,
    decode_rsp_channel,
    decode_rsp_config_chunk,
    decode_rsp_config_done,
    decode_rsp_contact,
    decode_rsp_device_info,
    decode_rsp_error,
    decode_rsp_identity,
    decode_rsp_lock,
    decode_rsp_region,
    decode_rsp_room,
    decode_rsp_status,
    // encode helpers
    encode_add_channel,
    encode_add_contact,
    encode_add_room,
    encode_config_chunk,
    encode_del_channel,
    encode_del_contact,
    encode_del_room,
    encode_frame,
    encode_import_config_begin,
    encode_query_advert,
    encode_set_device_name,
    encode_set_lock_config,
    encode_set_lock_pin,
    encode_set_notif_defaults,
    encode_set_pin,
    encode_set_region,
    encode_update_channel,
    encode_update_contact,
    encode_update_room,
    ProvError,
    RspChannelPayload,
    RspContactPayload,
    RspDeviceInfoPayload,
    RspLockPayload,
    RspRegionPayload,
    RspRoomPayload,
    RspStatusPayload,
    CONFIG_CHUNK_HEADER_LEN,
    // frame-type constants
    FRAME_ADD_CHANNEL,
    FRAME_ADD_CONTACT,
    FRAME_ADD_ROOM,
    FRAME_CLEAR_HISTORY,
    FRAME_COMMIT_PROVISIONING,
    FRAME_DEL_CHANNEL,
    FRAME_DEL_CONTACT,
    FRAME_DEL_ROOM,
    FRAME_EXPORT_CONFIG,
    FRAME_EXPORT_HISTORY,
    FRAME_IMPORT_CONFIG_ABORT,
    FRAME_IMPORT_CONFIG_BEGIN,
    FRAME_IMPORT_CONFIG_CHUNK,
    FRAME_IMPORT_CONFIG_COMMIT,
    FRAME_QUERY_ADVERT,
    FRAME_QUERY_CHANNELS,
    FRAME_QUERY_CONTACTS,
    FRAME_QUERY_DEVICE_INFO,
    FRAME_QUERY_LOCK,
    FRAME_QUERY_REGION,
    FRAME_QUERY_ROOMS,
    FRAME_QUERY_STATUS,
    FRAME_RSP_ADVERT,
    FRAME_RSP_CHANNEL,
    FRAME_RSP_CHANNELS_DONE,
    FRAME_RSP_CONFIG_CHUNK,
    FRAME_RSP_CONFIG_DONE,
    FRAME_RSP_CONTACT,
    FRAME_RSP_CONTACTS_DONE,
    FRAME_RSP_DEVICE_INFO,
    FRAME_RSP_ERROR,
    FRAME_RSP_HISTORY_DONE,
    FRAME_RSP_HISTORY_ENTRY,
    FRAME_RSP_IDENTITY,
    FRAME_RSP_LOCK,
    FRAME_RSP_NOTIF_DEFAULTS,
    FRAME_RSP_OK,
    FRAME_RSP_REGION,
    FRAME_RSP_ROOM,
    FRAME_RSP_ROOMS_DONE,
    FRAME_RSP_STATUS,
    FRAME_SET_DEVICE_NAME,
    FRAME_SET_LOCK_CONFIG,
    FRAME_SET_LOCK_PIN,
    FRAME_SET_NOTIF_DEFAULTS,
    FRAME_SET_PIN,
    FRAME_SET_REGION,
    FRAME_UPDATE_CHANNEL,
    FRAME_UPDATE_CONTACT,
    FRAME_UPDATE_ROOM,
    LOCK_PIN_LEN,
    MAX_CONFIG_CHUNK_DATA_LEN,
    MAX_CONFIG_CHUNK_PAYLOAD_LEN,
    MAX_REGION_NAME_LEN,
    // frame synchronisation
    PROV_MAGIC,
};
use protocol::MAX_ADVERT_CARD_LEN;

use crate::transport::Transport;

/// Upper bound on any legitimate provisioning frame payload — used only by
/// `Session::recv_frame`'s false-`PROV_MAGIC`-in-log-noise guard to tell a
/// genuine frame header apart from ASCII log traffic that happens to contain
/// the two magic bytes. Must track the single largest payload any frame type
/// can carry. `FRAME_RSP_ADVERT`'s self-advert card (up to
/// `MAX_ADVERT_CARD_LEN` = 134 bytes) is currently the largest, ahead of
/// `FRAME_RSP_HISTORY_ENTRY` (`MAX_RSP_HISTORY_ENTRY_PAYLOAD` = 72 bytes) —
/// a plen guard hardcoded to the smaller of the two would misclassify every
/// genuine advert-card frame as noise and byte-drain it into a timeout.
const MAX_VALID_FRAME_PAYLOAD_LEN: usize = {
    let advert_or_history = if MAX_RSP_HISTORY_ENTRY_PAYLOAD > MAX_ADVERT_CARD_LEN {
        MAX_RSP_HISTORY_ENTRY_PAYLOAD
    } else {
        MAX_ADVERT_CARD_LEN
    };
    if MAX_CONFIG_CHUNK_PAYLOAD_LEN > advert_or_history {
        MAX_CONFIG_CHUNK_PAYLOAD_LEN
    } else {
        advert_or_history
    }
};

/// Maximum number of well-formed frames a SINGLE request will skip before
/// failing, when those frames clearly are not the reply it is waiting for
/// (`send_recv_with_retry`'s `expected` set).
///
/// Why this exists: a real device session hit
/// `unexpected response frame 0x8E (expected RSP_OK 0x80)` from `set-lock-pin`
/// — 0x8E is `RSP_REGION`, the late reply to an earlier `QUERY_REGION`, still
/// in the USB-serial stream. The generic path used by every mutation command
/// treated any valid-but-unexpected frame as fatal, while the history path and
/// the log-noise path already resynced past leftovers. That made the lockout
/// recovery path (`set-lock-pin`, `lock-config --disable`) probabilistic — a
/// recovery path that fails on stale bytes is not a recovery path.
///
/// The bound is deliberately small: history export uses 64 because its reply
/// is a genuine multi-frame stream that can interleave with strays, whereas a
/// single-response request legitimately sees only the odd leftover reply
/// (a `QUERY_STATUS` pair plus a late `RSP_REGION` is three frames at the very
/// most). Eight leaves generous headroom for a few retried commands' replies
/// while still failing fast on a device that is genuinely stuck or on a
/// stream that is actually the wrong conversation. Every skip is logged to
/// stderr; a skipped frame is NEVER accepted as the answer.
///
/// Genuinely INVALID frames (bad magic/CRC) are unaffected: `recv_frame`'s
/// existing 1-byte-resync path handles those, as before.
pub const MAX_STRAY_REPLY_FRAMES: u32 = 8;

/// Per-attempt receive timeout for the OPTIONAL `FRAME_QUERY_DEVICE_INFO`
/// probe, in milliseconds. Deliberately shorter than the session's 500 ms
/// default: this probe's failure mode is silence from a firmware that predates
/// the frame, which no number of retries can turn into a reply.
pub const DEVICE_INFO_ATTEMPT_MS: u64 = 400;

/// Overall budget for that probe, in milliseconds.
///
/// Firmware that predates `FRAME_QUERY_DEVICE_INFO` answers **silence** once
/// provisioned (`admin_server`'s unknown-frame arm sends no reply at all), so
/// the only honest outcome is "unknown" — and it has to arrive fast. Spending
/// the session's full 10 s retry budget on a frame that will never be answered
/// would make `meshcadet status` look hung against every older device; 1.5 s
/// is a bounded nuisance that is still comfortably above any real answer time
/// (the reply is 19 bytes built from a compile-time constant).
pub const DEVICE_INFO_TOTAL_MS: u64 = 1_500;

/// Outcome of [`Session::import_config`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImportConfigOutcome {
    /// Device acknowledged COMMIT with `RSP_OK`; it reboots to apply.
    Committed,
    /// COMMIT was sent but the connection closed/timed out before a reply —
    /// expected as the device reboots; reconnect and verify the applied
    /// config.
    CommittedWithDisconnect,
}

// ── Session ───────────────────────────────────────────────────────────────────

/// Provisioning session over a `Transport`.
pub struct Session<T: Transport> {
    transport: T,
    /// How long to wait for a complete response frame before giving up on one
    /// retry attempt.  Overridden to `retry_attempt_ms` inside
    /// `send_recv_with_retry` for the duration of the retry loop.
    frame_timeout: Duration,
    /// Persistent byte accumulation buffer.
    ///
    /// Leftover bytes from a previous `recv_frame` call (e.g. when the
    /// transport delivers multiple frames in a burst) are kept here so the
    /// next call picks them up without a round-trip to the transport.
    acc_buf: Vec<u8>,
    /// Per-attempt receive timeout used by `send_recv_with_retry` (ms).
    /// Default: 500 ms.  Lower values are useful in tests to keep the
    /// dropped-frame test fast.
    retry_attempt_ms: u64,
    /// Overall retry deadline used by `send_recv_with_retry` (ms).
    /// Default: 10 000 ms (10 s).
    retry_total_ms: u64,
    /// Device display name from the most recent `RSP_IDENTITY` frame (always
    /// received as the second frame of a `query_status()` round-trip).
    /// `None` if no name is persisted on the device, or before the first
    /// `query_status()` call in this session.
    last_device_name: Option<String>,
}

impl<T: Transport> Session<T> {
    /// Create a session with a 5-second per-frame timeout and default retry
    /// parameters (500 ms per attempt, 10 s overall).
    pub fn new(transport: T) -> Self {
        Self {
            transport,
            frame_timeout: Duration::from_secs(5),
            acc_buf: Vec::new(),
            retry_attempt_ms: 500,
            retry_total_ms: 10_000,
            last_device_name: None,
        }
    }

    /// Create a session with a custom per-frame timeout (useful in tests).
    ///
    /// Retry parameters default to 500 ms / 10 s; use [`Session::with_retry_params`]
    /// to override them as well.
    pub fn with_timeout(transport: T, secs: u64) -> Self {
        Self {
            transport,
            frame_timeout: Duration::from_secs(secs),
            acc_buf: Vec::new(),
            retry_attempt_ms: 500,
            retry_total_ms: 10_000,
            last_device_name: None,
        }
    }

    /// Create a session with fully custom timeout and retry parameters.
    ///
    /// Primarily for testing: production code should use [`Session::new`].
    /// Setting `retry_attempt_ms` to a small value (e.g. 50) keeps the
    /// dropped-frame test fast.
    pub fn with_retry_params(
        transport: T,
        frame_secs: u64,
        retry_attempt_ms: u64,
        retry_total_ms: u64,
    ) -> Self {
        Self {
            transport,
            frame_timeout: Duration::from_secs(frame_secs),
            acc_buf: Vec::new(),
            retry_attempt_ms,
            retry_total_ms,
            last_device_name: None,
        }
    }

    // ── Low-level frame I/O ───────────────────────────────────────────────────

    fn send_frame(&mut self, frame_type: u8, payload: &[u8]) -> anyhow::Result<()> {
        let mut buf = [0u8; 512];
        let n = encode_frame(frame_type, payload, &mut buf);
        self.transport.send(&buf[..n])
    }

    /// Accumulate bytes from the transport until a complete provisioning frame
    /// is available, then decode and return `(frame_type, payload_bytes)`.
    ///
    /// Uses `self.acc_buf` as a persistent accumulation buffer so that bytes
    /// delivered ahead of the current frame (e.g. in a streaming response) are
    /// preserved for the next call rather than silently discarded.
    ///
    /// Magic-byte synchronisation: the T-Deck firmware writes ESP-IDF log lines
    /// (boot banner, UNPROVISIONED notice, `prov_server: ready`, UI pump
    /// messages) to the same USB-serial port used for provisioning frames.
    /// `recv_frame` calls `find_magic_start` to discard any leading non-frame
    /// bytes before attempting to parse, mirroring `find_magic_start` in
    /// `firmware/src/provisioning_server.rs`.
    ///
    /// Invariants:
    /// - Returns `Err` if no complete frame arrives within `frame_timeout`.
    /// - On `CrcMismatch` or `BadMagic` from `decode_frame` (false `PROV_MAGIC`
    ///   sequence in log traffic), advances 1 byte and re-scans.
    fn recv_frame(&mut self) -> anyhow::Result<(u8, Vec<u8>)> {
        let deadline = Instant::now() + self.frame_timeout;

        loop {
            if Instant::now() > deadline {
                anyhow::bail!(
                    "timeout waiting for response frame (accumulated {} bytes)",
                    self.acc_buf.len()
                );
            }

            // Pull more bytes from the transport into the persistent buffer.
            let mut tmp = [0u8; 256];
            let n = self
                .transport
                .recv(&mut tmp)
                .context("transport recv error")?;
            self.acc_buf.extend_from_slice(&tmp[..n]);

            // Discard all bytes that precede a PROV_MAGIC sequence.  The device
            // writes ESP-IDF log lines on the same USB-serial before (and
            // sometimes between) provisioning frames.  This mirrors
            // `find_magic_start` in `firmware/src/provisioning_server.rs`.
            let sync = find_magic_start(&self.acc_buf);
            if sync > 0 {
                self.acc_buf.drain(..sync);
            }

            // Frame layout: magic(2) + type(1) + len_lo(1) + len_hi(1) + payload(N) + crc(2)
            // We need at least 5 bytes to determine payload_len.
            if self.acc_buf.len() >= 5 {
                let plen = (self.acc_buf[3] as usize) | ((self.acc_buf[4] as usize) << 8);
                // Guard against false PROV_MAGIC in log traffic.  All valid
                // protocol payloads fit within MAX_VALID_FRAME_PAYLOAD_LEN;
                // a larger plen means the "MC" at acc_buf[0..2] was ASCII log
                // noise, not a real frame header.  Advance 1 byte so
                // find_magic_start can re-scan on the next iteration.
                if plen > MAX_VALID_FRAME_PAYLOAD_LEN {
                    self.acc_buf.drain(..1);
                    continue;
                }
                let total = 7 + plen;
                if self.acc_buf.len() >= total {
                    match decode_frame(&self.acc_buf[..total]) {
                        Ok((ft, payload_slice)) => {
                            let result = (ft, payload_slice.to_vec());
                            // Consume only the current frame; leave remaining bytes
                            // for the next call.
                            self.acc_buf.drain(..total);
                            return Ok(result);
                        }
                        Err(ProvError::CrcMismatch) | Err(ProvError::BadMagic) => {
                            // False PROV_MAGIC sequence in log traffic: advance
                            // 1 byte past the fake magic and re-scan on the next
                            // iteration.
                            self.acc_buf.drain(..1);
                        }
                        Err(e) => {
                            anyhow::bail!("frame decode error: {:?}", e);
                        }
                    }
                }
            }

            // No new data: yield briefly to avoid hot-spinning on a real port.
            if n == 0 {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }

    /// Send a command frame and wait for the response, retrying the send every
    /// `self.retry_attempt_ms` milliseconds until a valid response frame
    /// arrives or `self.retry_total_ms` milliseconds have elapsed.
    ///
    /// Belt-and-suspenders against timing races: even with the DTR/RTS fix in
    /// `SerialTransport::open()`, a kernel modem-line glitch or a marginal USB
    /// cable can drop the first command frame.  Retrying every 500 ms
    /// (production default) with a 10 s overall deadline means any single lost
    /// frame self-heals without user intervention.
    ///
    /// `expected` lists the frame types that can legitimately answer this
    /// request (normally a response type plus `RSP_ERROR`). A well-formed
    /// frame of any OTHER type is treated as a leftover reply to an earlier
    /// command — the shared USB-serial stream can still carry one when this
    /// process opens the port, and this is exactly the `RSP_REGION`-as-reply-
    /// to-`set-lock-pin` desync observed in the field — and is SKIPPED (with a
    /// stderr warning), not returned and not accepted as the answer. At most
    /// [`MAX_STRAY_REPLY_FRAMES`] such frames are skipped per request; past
    /// that bound the frame is returned unchanged so the caller's existing
    /// "unexpected response" error is what the user sees. Must be non-empty.
    ///
    /// Limitation, stated rather than papered over: a leftover frame of the SAME
    /// type this request expects is indistinguishable from its real reply —
    /// the wire format carries no request id or sequence number — so skipping
    /// can only be based on frame TYPE. That is enough for the reported
    /// failure (`RSP_REGION` as the first frame of `set-lock-pin`) and for
    /// every other cross-command leftover, which is what this resync is for.
    ///
    /// Between retry attempts the persistent `acc_buf` is cleared so that log
    /// bytes accumulated during any device-side processing delay do not confuse
    /// the next `recv_frame` call.
    fn send_recv_with_retry(
        &mut self,
        frame_type: u8,
        payload: &[u8],
        expected: &[u8],
    ) -> anyhow::Result<(u8, Vec<u8>)> {
        self.send_recv_with_retry_bounded(
            frame_type,
            payload,
            expected,
            self.retry_attempt_ms,
            self.retry_total_ms,
        )
    }

    /// [`Session::send_recv_with_retry`] with an explicit per-attempt and
    /// overall budget instead of this session's instance defaults.
    ///
    /// Exists for the OPTIONAL device-info probe ([`Session::query_device_info`]),
    /// whose failure mode is silence from firmware that predates the frame —
    /// waiting the session's full 10 s budget to learn "no answer" would make
    /// every `status` against an older device look hung. Every other command
    /// keeps the session-wide budget so a genuinely dropped frame still
    /// self-heals. See [`DEVICE_INFO_ATTEMPT_MS`]/[`DEVICE_INFO_TOTAL_MS`].
    fn send_recv_with_retry_bounded(
        &mut self,
        frame_type: u8,
        payload: &[u8],
        expected: &[u8],
        attempt_ms: u64,
        total_ms: u64,
    ) -> anyhow::Result<(u8, Vec<u8>)> {
        let deadline = Instant::now() + Duration::from_millis(total_ms);
        let attempt_timeout = Duration::from_millis(attempt_ms);
        let saved_timeout = self.frame_timeout;
        self.frame_timeout = attempt_timeout;

        loop {
            if let Err(e) = self.send_frame(frame_type, payload) {
                self.frame_timeout = saved_timeout;
                return Err(e);
            }
            let mut stray_frames = 0u32;
            loop {
                match self.recv_frame() {
                    Ok((ft, rsp_payload)) => {
                        if expected.contains(&ft) {
                            self.frame_timeout = saved_timeout;
                            return Ok((ft, rsp_payload));
                        }
                        stray_frames += 1;
                        if stray_frames > MAX_STRAY_REPLY_FRAMES {
                            // Bound exhausted: hand the frame back unchanged so
                            // the caller's own "unexpected response ..." error
                            // remains the failure the user sees.
                            self.frame_timeout = saved_timeout;
                            return Ok((ft, rsp_payload));
                        }
                        eprintln!(
                            "warning: ignoring stray reply 0x{:02X} while waiting for {},\n         skipping it (leftover reply to an earlier command, not a corrupted stream)",
                            ft,
                            format_expected(expected),
                        );
                    }
                    Err(_) if Instant::now() < deadline => {
                        // This attempt timed out but we still have overall
                        // budget. Clear the Session-level accumulation buffer
                        // AND the OS-level receive buffer before retrying.
                        // Without the OS flush, a late reply from the previous
                        // send (arriving after the retry_attempt_ms deadline)
                        // would sit in the kernel buffer and be consumed as the
                        // reply to the re-sent command, causing
                        // command/response desync.
                        self.acc_buf.clear();
                        if let Err(e) = self.transport.flush_input() {
                            self.frame_timeout = saved_timeout;
                            return Err(e);
                        }
                        // Loop → send again.
                        break;
                    }
                    Err(e) => {
                        self.frame_timeout = saved_timeout;
                        return Err(e);
                    }
                }
            }
        }
    }

    /// Send a command frame and assert the response is `RSP_OK`.
    fn send_and_expect_ok(&mut self, frame_type: u8, payload: &[u8]) -> anyhow::Result<()> {
        let (ft, rsp_payload) =
            self.send_recv_with_retry(frame_type, payload, &[FRAME_RSP_OK, FRAME_RSP_ERROR])?;
        match ft {
            FRAME_RSP_OK => Ok(()),
            FRAME_RSP_ERROR => {
                let e = decode_rsp_error(&rsp_payload)
                    .map_err(|de| anyhow::anyhow!("decode RSP_ERROR payload: {:?}", de))?;
                let msg =
                    std::str::from_utf8(&e.msg[..e.msg_len as usize]).unwrap_or("<invalid utf-8>");
                anyhow::bail!("device returned error {}: {}", e.error_code, msg)
            }
            _ => anyhow::bail!(
                "unexpected response frame 0x{:02X} (expected RSP_OK 0x{:02X})",
                ft,
                FRAME_RSP_OK,
            ),
        }
    }

    // ── High-level provisioning API ───────────────────────────────────────────

    /// Query the device's provisioning status and identity.
    ///
    /// The firmware sends TWO response frames for `QUERY_STATUS`: first
    /// `FRAME_RSP_STATUS` (0x82) then `FRAME_RSP_IDENTITY` (0x83).  This
    /// method consumes both so that `FRAME_RSP_IDENTITY` does not accumulate
    /// in the receive buffer and cause command/response desync on the next
    /// operation.
    pub fn query_status(&mut self) -> anyhow::Result<RspStatusPayload> {
        let (ft, payload) = self.send_recv_with_retry(
            FRAME_QUERY_STATUS,
            &[],
            &[FRAME_RSP_STATUS, FRAME_RSP_ERROR],
        )?;
        let status = match ft {
            FRAME_RSP_STATUS => decode_rsp_status(&payload)
                .map_err(|e| anyhow::anyhow!("decode RSP_STATUS payload: {:?}", e))?,
            FRAME_RSP_ERROR => {
                let e = decode_rsp_error(&payload)
                    .map_err(|de| anyhow::anyhow!("decode RSP_ERROR payload: {:?}", de))?;
                let msg =
                    std::str::from_utf8(&e.msg[..e.msg_len as usize]).unwrap_or("<invalid utf-8>");
                anyhow::bail!("device error {}: {}", e.error_code, msg)
            }
            _ => anyhow::bail!("unexpected response 0x{:02X} to QUERY_STATUS", ft),
        };
        // Consume the trailing RSP_IDENTITY frame that the firmware always sends
        // after RSP_STATUS.  Leaving it in the buffer would desync the next command.
        // Decode it (rather than discard) to capture the persisted device name —
        // `last_device_name()` exposes it after this call.
        let (ft2, id_payload) = self.recv_frame().map_err(|e| {
            anyhow::anyhow!("timeout waiting for RSP_IDENTITY after RSP_STATUS: {}", e)
        })?;
        if ft2 != FRAME_RSP_IDENTITY {
            anyhow::bail!(
                "expected RSP_IDENTITY (0x{:02X}) after RSP_STATUS; got 0x{:02X}",
                FRAME_RSP_IDENTITY,
                ft2
            );
        }
        let identity = decode_rsp_identity(&id_payload)
            .map_err(|e| anyhow::anyhow!("decode RSP_IDENTITY payload: {:?}", e))?;
        self.last_device_name = if identity.device_name_len > 0 {
            Some(
                String::from_utf8_lossy(&identity.device_name[..identity.device_name_len as usize])
                    .into_owned(),
            )
        } else {
            None
        };
        Ok(status)
    }

    /// The device display name captured by the most recent [`Session::query_status`]
    /// call.  `None` if no name is persisted on the device, or if `query_status`
    /// has not yet been called this session.
    pub fn last_device_name(&self) -> Option<&str> {
        self.last_device_name.as_deref()
    }

    /// Ask the device to build and return its signed self-advert "biz card"
    /// (see `protocol::advert::build_self_advert_card`).
    ///
    /// Sends `FRAME_QUERY_ADVERT` carrying the host's current unix time —
    /// this USB-only, host-driven path has no dependence on GPS or the GPS
    /// shield's own battery-backed RTC (see `protocol::provisioning`'s
    /// `FRAME_QUERY_ADVERT` doc) and stamps the card with this
    /// host-supplied value instead — and returns the raw card bytes from
    /// `FRAME_RSP_ADVERT` verbatim.
    ///
    /// The host cannot build this card itself: the signature requires the
    /// device's Ed25519 private key, which never leaves the device (campaign
    /// guard, `meshcadet-advert-card-host-cli` mission notes). This call is
    /// the only legitimate source of a card.
    pub fn query_advert(&mut self) -> anyhow::Result<Vec<u8>> {
        let host_unix_time = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as u32)
            .unwrap_or(0);
        let mut payload_buf = [0u8; 4];
        let plen = encode_query_advert(host_unix_time, &mut payload_buf);
        let (ft, payload) = self.send_recv_with_retry(
            FRAME_QUERY_ADVERT,
            &payload_buf[..plen],
            &[FRAME_RSP_ADVERT, FRAME_RSP_ERROR],
        )?;
        match ft {
            FRAME_RSP_ADVERT => {
                // Structural sanity check before trusting the payload: header
                // (1) + path_len (1) + pubkey (32) + timestamp (4) +
                // signature (64) = 102 bytes is the fixed prefix every
                // self-advert card carries ahead of its variable-length
                // appdata (see `protocol::advert`'s wire-format doc comment).
                // Anything shorter, or with the wrong header byte, cannot be
                // a genuine card — fail loudly here with an actionable error
                // rather than silently handing the CLI a garbage
                // `meshcore://<hex>` URI to display or pipe.
                const MIN_ADVERT_CARD_LEN: usize = 102;
                const ADVERT_HEADER_BYTE: u8 = 0x11;
                if payload.len() < MIN_ADVERT_CARD_LEN {
                    anyhow::bail!(
                        "RSP_ADVERT payload too short ({} bytes; need at least {} for a \
                         structurally valid card)",
                        payload.len(),
                        MIN_ADVERT_CARD_LEN,
                    );
                }
                if payload[0] != ADVERT_HEADER_BYTE {
                    anyhow::bail!(
                        "RSP_ADVERT card has unexpected header byte 0x{:02X} (expected 0x{:02X})",
                        payload[0],
                        ADVERT_HEADER_BYTE,
                    );
                }
                Ok(payload)
            }
            FRAME_RSP_ERROR => {
                let e = decode_rsp_error(&payload)
                    .map_err(|de| anyhow::anyhow!("decode RSP_ERROR payload: {:?}", de))?;
                let msg =
                    std::str::from_utf8(&e.msg[..e.msg_len as usize]).unwrap_or("<invalid utf-8>");
                anyhow::bail!("device error {}: {}", e.error_code, msg)
            }
            _ => anyhow::bail!(
                "unexpected response 0x{:02X} to QUERY_ADVERT (expected RSP_ADVERT 0x{:02X})",
                ft,
                FRAME_RSP_ADVERT,
            ),
        }
    }

    /// Enumerate the device's configured contacts.
    ///
    /// Sends `FRAME_QUERY_CONTACTS`, then receives a stream of
    /// `FRAME_RSP_CONTACT` frames terminated by `FRAME_RSP_CONTACTS_DONE`.
    /// Returns the entries in device-index order.
    ///
    /// Served by the firmware's provisioning server against the in-progress
    /// (pre-commit) staging config — pair it with `add-contact` / `del-contact`
    /// / `status` to verify the configured set before `commit`.
    pub fn list_contacts(&mut self) -> anyhow::Result<Vec<RspContactPayload>> {
        let (mut ft, mut payload) = self.send_recv_with_retry(
            FRAME_QUERY_CONTACTS,
            &[],
            &[FRAME_RSP_CONTACT, FRAME_RSP_CONTACTS_DONE, FRAME_RSP_ERROR],
        )?;
        let mut entries: Vec<RspContactPayload> = Vec::new();
        loop {
            match ft {
                FRAME_RSP_CONTACT => {
                    let c = decode_rsp_contact(&payload)
                        .map_err(|e| anyhow::anyhow!("decode RSP_CONTACT: {:?}", e))?;
                    entries.push(c);
                }
                FRAME_RSP_CONTACTS_DONE => break,
                FRAME_RSP_ERROR => {
                    let e = decode_rsp_error(&payload)
                        .map_err(|de| anyhow::anyhow!("decode RSP_ERROR: {:?}", de))?;
                    let msg = std::str::from_utf8(&e.msg[..e.msg_len as usize])
                        .unwrap_or("<invalid utf-8>");
                    anyhow::bail!("device error {}: {}", e.error_code, msg)
                }
                other => anyhow::bail!(
                    "unexpected frame 0x{:02X} during contact enumeration",
                    other
                ),
            }
            (ft, payload) = self.recv_frame()?;
        }
        Ok(entries)
    }

    /// Enumerate the device's configured channels.
    ///
    /// Sends `FRAME_QUERY_CHANNELS`, then receives a stream of
    /// `FRAME_RSP_CHANNEL` frames terminated by `FRAME_RSP_CHANNELS_DONE`.
    /// Returns the entries in device-index order.
    pub fn list_channels(&mut self) -> anyhow::Result<Vec<RspChannelPayload>> {
        let (mut ft, mut payload) = self.send_recv_with_retry(
            FRAME_QUERY_CHANNELS,
            &[],
            &[FRAME_RSP_CHANNEL, FRAME_RSP_CHANNELS_DONE, FRAME_RSP_ERROR],
        )?;
        let mut entries: Vec<RspChannelPayload> = Vec::new();
        loop {
            match ft {
                FRAME_RSP_CHANNEL => {
                    let ch = decode_rsp_channel(&payload)
                        .map_err(|e| anyhow::anyhow!("decode RSP_CHANNEL: {:?}", e))?;
                    entries.push(ch);
                }
                FRAME_RSP_CHANNELS_DONE => break,
                FRAME_RSP_ERROR => {
                    let e = decode_rsp_error(&payload)
                        .map_err(|de| anyhow::anyhow!("decode RSP_ERROR: {:?}", de))?;
                    let msg = std::str::from_utf8(&e.msg[..e.msg_len as usize])
                        .unwrap_or("<invalid utf-8>");
                    anyhow::bail!("device error {}: {}", e.error_code, msg)
                }
                other => anyhow::bail!(
                    "unexpected frame 0x{:02X} during channel enumeration",
                    other
                ),
            }
            (ft, payload) = self.recv_frame()?;
        }
        Ok(entries)
    }

    /// Enumerate the device's configured room-server contacts.
    ///
    /// Sends `FRAME_QUERY_ROOMS`, then receives a stream of `FRAME_RSP_ROOM`
    /// frames terminated by `FRAME_RSP_ROOMS_DONE`. Returns the entries in
    /// device-index order. The guest password is never present in the
    /// response (see `FRAME_RSP_ROOM`'s doc comment in
    /// `protocol::provisioning`) — there is nothing for this method to leak.
    pub fn list_rooms(&mut self) -> anyhow::Result<Vec<RspRoomPayload>> {
        let (mut ft, mut payload) = self.send_recv_with_retry(
            FRAME_QUERY_ROOMS,
            &[],
            &[FRAME_RSP_ROOM, FRAME_RSP_ROOMS_DONE, FRAME_RSP_ERROR],
        )?;
        let mut entries: Vec<RspRoomPayload> = Vec::new();
        loop {
            match ft {
                FRAME_RSP_ROOM => {
                    let r = decode_rsp_room(&payload)
                        .map_err(|e| anyhow::anyhow!("decode RSP_ROOM: {:?}", e))?;
                    entries.push(r);
                }
                FRAME_RSP_ROOMS_DONE => break,
                FRAME_RSP_ERROR => {
                    let e = decode_rsp_error(&payload)
                        .map_err(|de| anyhow::anyhow!("decode RSP_ERROR: {:?}", de))?;
                    let msg = std::str::from_utf8(&e.msg[..e.msg_len as usize])
                        .unwrap_or("<invalid utf-8>");
                    anyhow::bail!("device error {}: {}", e.error_code, msg)
                }
                other => anyhow::bail!("unexpected frame 0x{:02X} during room enumeration", other),
            }
            (ft, payload) = self.recv_frame()?;
        }
        Ok(entries)
    }

    /// Add a contact.  `name` is a UTF-8 display name (empty = use pub_hash as label).
    pub fn add_contact(
        &mut self,
        pubkey: &[u8; 32],
        telemetry_enable: bool,
        name: &[u8],
    ) -> anyhow::Result<()> {
        let mut buf = [0u8; 80];
        let plen = encode_add_contact(pubkey, telemetry_enable, name, &mut buf);
        self.send_and_expect_ok(FRAME_ADD_CONTACT, &buf[..plen])
    }

    /// Delete a contact by its Ed25519 public key.
    pub fn del_contact(&mut self, pubkey: &[u8; 32]) -> anyhow::Result<()> {
        let mut buf = [0u8; 32];
        let plen = encode_del_contact(pubkey, &mut buf);
        self.send_and_expect_ok(FRAME_DEL_CONTACT, &buf[..plen])
    }

    /// Update an existing contact in place, keyed by its full 32-byte pubkey.
    ///
    /// `telemetry_enable` and `name` are independent optional updates: `None`
    /// preserves that stored field, while `Some(&[])` clears the display name.
    /// At least one must be `Some`. Every other field (pubkey, role, room
    /// extras, and any other contact) is preserved by the device. A telemetry
    /// change applies to the live radio policy gate immediately.
    pub fn update_contact(
        &mut self,
        pubkey: &[u8; 32],
        telemetry_enable: Option<bool>,
        name: Option<&[u8]>,
    ) -> anyhow::Result<()> {
        let mut buf = [0u8; 80];
        let plen = encode_update_contact(pubkey, telemetry_enable, name, &mut buf)
            .map_err(|e| anyhow::anyhow!("invalid update-contact payload: {:?}", e))?;
        self.send_and_expect_ok(FRAME_UPDATE_CONTACT, &buf[..plen])
    }

    /// Add (or replace) a channel.
    ///
    /// `key_len` must be 16 (128-bit channel) or 32 (256-bit channel).
    /// For 128-bit channels, `secret[16..32]` must be zero-padded on the
    /// caller side; the firmware uses `key_len` to select the correct
    /// channel-hash computation.
    pub fn add_channel(
        &mut self,
        secret: &[u8; 32],
        key_len: u8,
        primary: bool,
        name: &[u8],
    ) -> anyhow::Result<()> {
        let mut buf = [0u8; 80];
        let plen = encode_add_channel(secret, key_len, primary, name, &mut buf);
        self.send_and_expect_ok(FRAME_ADD_CHANNEL, &buf[..plen])
    }

    /// Delete a channel by its 32-byte secret.
    pub fn del_channel(&mut self, secret: &[u8; 32]) -> anyhow::Result<()> {
        let mut buf = [0u8; 32];
        let plen = encode_del_channel(secret, &mut buf);
        self.send_and_expect_ok(FRAME_DEL_CHANNEL, &buf[..plen])
    }

    /// Rename an existing channel in place, keyed by its full 32-byte secret.
    /// The secret, key length, and default/primary flag are preserved; an
    /// empty `name` clears the stored display name.
    pub fn update_channel(&mut self, secret: &[u8; 32], name: &[u8]) -> anyhow::Result<()> {
        let mut buf = [0u8; 80];
        let plen = encode_update_channel(secret, name, &mut buf)
            .map_err(|e| anyhow::anyhow!("invalid update-channel payload: {:?}", e))?;
        self.send_and_expect_ok(FRAME_UPDATE_CHANNEL, &buf[..plen])
    }

    /// Add (or replace) a room-server contact.
    ///
    /// `guest_password` crosses the USB link in the clear (ADR-0001 §4 — the
    /// cable is the authentication); it is encoded straight into the frame
    /// payload and never logged, echoed, or embedded in an error message by
    /// this method or `send_and_expect_ok`.
    pub fn add_room(
        &mut self,
        pubkey: &[u8; 32],
        guest_password: &[u8],
        name: &[u8],
    ) -> anyhow::Result<()> {
        let mut buf = [0u8; 96];
        let plen = encode_add_room(pubkey, guest_password, name, &mut buf);
        self.send_and_expect_ok(FRAME_ADD_ROOM, &buf[..plen])
    }

    /// Delete a room-server contact by its Ed25519 public key.
    pub fn del_room(&mut self, pubkey: &[u8; 32]) -> anyhow::Result<()> {
        let mut buf = [0u8; 32];
        let plen = encode_del_room(pubkey, &mut buf);
        self.send_and_expect_ok(FRAME_DEL_ROOM, &buf[..plen])
    }

    /// Rename an existing room-server contact in place, keyed by its pubkey.
    /// The room's role, guest password, and learned session extras are
    /// preserved; an empty `name` clears the stored display name.
    pub fn update_room(&mut self, pubkey: &[u8; 32], name: &[u8]) -> anyhow::Result<()> {
        let mut buf = [0u8; 80];
        let plen = encode_update_room(pubkey, name, &mut buf)
            .map_err(|e| anyhow::anyhow!("invalid update-room payload: {:?}", e))?;
        self.send_and_expect_ok(FRAME_UPDATE_ROOM, &buf[..plen])
    }

    /// Set notification defaults.
    pub fn set_notif_defaults(&mut self, visual: bool, audible: bool) -> anyhow::Result<()> {
        let mut buf = [0u8; 2];
        let plen = encode_set_notif_defaults(visual, audible, &mut buf);
        self.send_and_expect_ok(FRAME_SET_NOTIF_DEFAULTS, &buf[..plen])
    }

    /// Set (or reset) the admin PIN.  `pin` must be ≤ `MAX_PIN_LEN` bytes.
    pub fn set_pin(&mut self, pin: &[u8]) -> anyhow::Result<()> {
        let mut buf = [0u8; 20];
        let plen = encode_set_pin(pin, &mut buf);
        self.send_and_expect_ok(FRAME_SET_PIN, &buf[..plen])
    }

    /// Set (or reset) the screen-lock PIN — distinct from the admin PIN set
    /// by [`Session::set_pin`]. `pin` must be exactly [`LOCK_PIN_LEN`]
    /// ASCII-digit bytes; the caller (the CLI's `set-lock-pin`/
    /// `reset-lock-pin` commands) validates this before the call so a
    /// malformed PIN never reaches the port — this method trusts its input.
    pub fn set_lock_pin(&mut self, pin: &[u8; LOCK_PIN_LEN]) -> anyhow::Result<()> {
        let mut buf = [0u8; LOCK_PIN_LEN];
        let plen = encode_set_lock_pin(pin, &mut buf);
        self.send_and_expect_ok(FRAME_SET_LOCK_PIN, &buf[..plen])
    }

    /// Set the screen-lock enable flag(s) and idle timeout.
    ///
    /// `lock_timeout_s` is not clamped here — the caller (the CLI's
    /// `lock-config` command) rejects an out-of-range `--timeout` before
    /// this call; the wire decode itself does not clamp either (see
    /// [`protocol::provisioning::SetLockConfigPayload::lock_timeout_s`]'s doc
    /// comment) — clamping is firmware-core's job.
    pub fn set_lock_config(&mut self, lock_flags: u8, lock_timeout_s: u16) -> anyhow::Result<()> {
        let mut buf = [0u8; 3];
        let plen = encode_set_lock_config(lock_flags, lock_timeout_s, &mut buf);
        self.send_and_expect_ok(FRAME_SET_LOCK_CONFIG, &buf[..plen])
    }

    /// Query the device's current screen-lock configuration and PIN-set
    /// state. Sends `FRAME_QUERY_LOCK` (empty payload), expects
    /// `FRAME_RSP_LOCK` back — a single-frame round trip, unlike
    /// `query_status`'s STATUS+IDENTITY pair.
    pub fn query_lock(&mut self) -> anyhow::Result<RspLockPayload> {
        let (ft, payload) =
            self.send_recv_with_retry(FRAME_QUERY_LOCK, &[], &[FRAME_RSP_LOCK, FRAME_RSP_ERROR])?;
        match ft {
            FRAME_RSP_LOCK => decode_rsp_lock(&payload)
                .map_err(|e| anyhow::anyhow!("decode RSP_LOCK payload: {:?}", e)),
            FRAME_RSP_ERROR => {
                let e = decode_rsp_error(&payload)
                    .map_err(|de| anyhow::anyhow!("decode RSP_ERROR payload: {:?}", de))?;
                let msg =
                    std::str::from_utf8(&e.msg[..e.msg_len as usize]).unwrap_or("<invalid utf-8>");
                anyhow::bail!("device error {}: {}", e.error_code, msg)
            }
            _ => anyhow::bail!(
                "unexpected response 0x{:02X} to QUERY_LOCK (expected RSP_LOCK 0x{:02X})",
                ft,
                FRAME_RSP_LOCK,
            ),
        }
    }

    /// Query the device's compile-time board identity.
    ///
    /// Sends `FRAME_QUERY_DEVICE_INFO` (empty payload) and expects a single
    /// `FRAME_RSP_DEVICE_INFO` back: the board slug the image itself carries in
    /// `esp_app_desc.version`, a device-info protocol version, and capability
    /// flags. `board_len == 0` means the device reported no slug.
    ///
    /// OPTIONAL FRAME, SHORT BUDGET: firmware that predates the frame answers
    /// **silence** once provisioned (`admin_server`'s unknown-frame arm emits no
    /// reply) — and `RSP_ERROR(unknown frame type)` on the unprovisioned
    /// server — so this call uses its own bounded budget
    /// ([`DEVICE_INFO_ATTEMPT_MS`]/[`DEVICE_INFO_TOTAL_MS`]) instead of the
    /// session's ~10 s retry deadline. Callers must treat an `Err` as "board
    /// unknown (firmware predates device-info)", never as a failed session —
    /// see `host/src/main.rs`'s `format_board`.
    pub fn query_device_info(&mut self) -> anyhow::Result<RspDeviceInfoPayload> {
        let (ft, payload) = self.send_recv_with_retry_bounded(
            FRAME_QUERY_DEVICE_INFO,
            &[],
            &[FRAME_RSP_DEVICE_INFO, FRAME_RSP_ERROR],
            DEVICE_INFO_ATTEMPT_MS,
            DEVICE_INFO_TOTAL_MS,
        )?;
        match ft {
            FRAME_RSP_DEVICE_INFO => decode_rsp_device_info(&payload)
                .map_err(|e| anyhow::anyhow!("decode RSP_DEVICE_INFO payload: {:?}", e)),
            FRAME_RSP_ERROR => {
                let e = decode_rsp_error(&payload)
                    .map_err(|de| anyhow::anyhow!("decode RSP_ERROR payload: {:?}", de))?;
                let msg =
                    std::str::from_utf8(&e.msg[..e.msg_len as usize]).unwrap_or("<invalid utf-8>");
                anyhow::bail!("device error {}: {}", e.error_code, msg)
            }
            _ => anyhow::bail!(
                "unexpected response 0x{:02X} to QUERY_DEVICE_INFO (expected RSP_DEVICE_INFO 0x{:02X})",
                ft,
                FRAME_RSP_DEVICE_INFO,
            ),
        }
    }

    /// Query the device's configured MeshCore region name.
    ///
    /// Sends `FRAME_QUERY_REGION` (empty payload) and expects a single
    /// `FRAME_RSP_REGION` back. `name_len == 0` means no region is
    /// configured (the device emits unscoped `ROUTE_TYPE_FLOOD`).
    pub fn query_region(&mut self) -> anyhow::Result<RspRegionPayload> {
        let (ft, payload) = self.send_recv_with_retry(
            FRAME_QUERY_REGION,
            &[],
            &[FRAME_RSP_REGION, FRAME_RSP_ERROR],
        )?;
        match ft {
            FRAME_RSP_REGION => decode_rsp_region(&payload)
                .map_err(|e| anyhow::anyhow!("decode RSP_REGION payload: {:?}", e)),
            FRAME_RSP_ERROR => {
                let e = decode_rsp_error(&payload)
                    .map_err(|de| anyhow::anyhow!("decode RSP_ERROR payload: {:?}", de))?;
                let msg =
                    std::str::from_utf8(&e.msg[..e.msg_len as usize]).unwrap_or("<invalid utf-8>");
                anyhow::bail!("device error {}: {}", e.error_code, msg)
            }
            _ => anyhow::bail!(
                "unexpected response 0x{:02X} to QUERY_REGION (expected RSP_REGION 0x{:02X})",
                ft,
                FRAME_RSP_REGION,
            ),
        }
    }

    /// Set (or clear, with an empty slice) the device's MeshCore region.
    ///
    /// `name` must pass `protocol::region::validate_region_name`; an invalid
    /// or `$`-private name is refused here rather than sent (fail closed —
    /// the device's decoder rejects it too). Empty means "no region", and
    /// the device must emit plain unscoped flood frames in that state.
    pub fn set_region(&mut self, name: &[u8]) -> anyhow::Result<()> {
        let mut buf = [0u8; 1 + MAX_REGION_NAME_LEN];
        let plen = encode_set_region(name, &mut buf).map_err(|_| {
            anyhow::anyhow!(
                "invalid region name: must be 1-{} bytes of upstream region characters, and must not start with '$' (private regions are unsupported)",
                MAX_REGION_NAME_LEN
            )
        })?;
        self.send_and_expect_ok(FRAME_SET_REGION, &buf[..plen])
    }

    /// Set (or clear, with an empty slice) the device display name.
    ///
    /// Persists to the device's identity store (NVS) immediately — survives a
    /// reboot the same way the Ed25519 identity itself does — regardless of
    /// whether the device has completed first-boot provisioning yet.
    /// `name` must be ≤ `MAX_NAME_LEN` (32) bytes.
    pub fn set_device_name(&mut self, name: &[u8]) -> anyhow::Result<()> {
        let mut buf = [0u8; 40];
        let plen = encode_set_device_name(name, &mut buf);
        self.send_and_expect_ok(FRAME_SET_DEVICE_NAME, &buf[..plen])
    }

    /// Commit provisioning: persist config to flash.
    ///
    /// On a first-boot device the firmware reboots into the mesh after committing
    /// (closing the USB-serial connection).  On an already-provisioned device the
    /// runtime handler re-persists live config and replies RSP_OK without rebooting.
    pub fn commit(&mut self) -> anyhow::Result<()> {
        self.send_and_expect_ok(FRAME_COMMIT_PROVISIONING, &[])
    }

    /// Clear ALL persisted conversation history on the device: every DM
    /// contact and channel conversation, both sent and received entries.
    ///
    /// Sends `FRAME_CLEAR_HISTORY` (empty payload) and expects `RSP_OK`. The
    /// flash-backed store is erased immediately, but the device's live
    /// in-memory UI state is not (see `docs/adr/0002-provisioning-wire-format.md`'s
    /// `CLEAR_HISTORY` amendment for the reboot-required design decision) — the
    /// caller (the CLI's `clear-history` command) is responsible for telling
    /// the user a reboot is needed before the cleared state shows on screen.
    pub fn clear_history(&mut self) -> anyhow::Result<()> {
        self.send_and_expect_ok(FRAME_CLEAR_HISTORY, &[])
    }

    /// Export the device's complete logical configuration as a `.mcbk`
    /// backup, verifying chunk contiguity, the terminal DONE metadata, the
    /// backup CRC-32, and strict schema/semantic validation before returning.
    ///
    /// The returned bytes are an unencrypted bearer secret (channel keys, room
    /// guest passwords, admin PIN, lock PIN). Callers must never log or print
    /// them; use `firmware_core::config_backup::decode_backup` for a
    /// non-secret summary.
    pub fn export_config(&mut self) -> anyhow::Result<Vec<u8>> {
        let (mut ft, mut payload) = self.send_recv_with_retry(
            FRAME_EXPORT_CONFIG,
            &[],
            &[
                FRAME_RSP_CONFIG_CHUNK,
                FRAME_RSP_CONFIG_DONE,
                FRAME_RSP_ERROR,
            ],
        )?;
        let mut bytes: Vec<u8> = Vec::new();
        let mut stray_frames: u32 = 0;
        const MAX_STRAY_FRAMES: u32 = 64;
        loop {
            match ft {
                FRAME_RSP_CONFIG_CHUNK => {
                    let chunk = decode_rsp_config_chunk(&payload)
                        .map_err(|e| anyhow::anyhow!("decode RSP_CONFIG_CHUNK payload: {:?}", e))?;
                    let dl = chunk.data_len as usize;
                    if chunk.offset as usize != bytes.len() {
                        anyhow::bail!(
                            "config export chunk sequence error: expected offset {}, got {}",
                            bytes.len(),
                            chunk.offset
                        );
                    }
                    if bytes.len().saturating_add(dl) > MAX_BACKUP_LEN {
                        anyhow::bail!(
                            "config export exceeds maximum backup size ({} bytes)",
                            MAX_BACKUP_LEN
                        );
                    }
                    bytes.extend_from_slice(&chunk.data[..dl]);
                }
                FRAME_RSP_CONFIG_DONE => {
                    let done = decode_rsp_config_done(&payload)
                        .map_err(|e| anyhow::anyhow!("decode RSP_CONFIG_DONE payload: {:?}", e))?;
                    if done.version != BACKUP_VERSION {
                        anyhow::bail!("config export unsupported backup version {}", done.version);
                    }
                    if done.total_len as usize != bytes.len() {
                        anyhow::bail!(
                            "config export length mismatch: DONE declared {} bytes, received {}",
                            done.total_len,
                            bytes.len()
                        );
                    }
                    if bytes.len() < BACKUP_CRC_LEN {
                        anyhow::bail!("config export too short for a backup");
                    }
                    let content_len = bytes.len() - BACKUP_CRC_LEN;
                    let actual_crc = crc32(&bytes[..content_len]);
                    if actual_crc != done.crc32 {
                        anyhow::bail!(
                            "config export CRC mismatch: DONE declared 0x{:08x}, computed 0x{:08x}",
                            done.crc32,
                            actual_crc
                        );
                    }
                    decode_backup(&bytes).map_err(|e| {
                        anyhow::anyhow!("device exported invalid config backup: {e}")
                    })?;
                    return Ok(bytes);
                }
                FRAME_RSP_ERROR => {
                    let e = decode_rsp_error(&payload)
                        .map_err(|de| anyhow::anyhow!("decode RSP_ERROR: {:?}", de))?;
                    let msg = std::str::from_utf8(&e.msg[..e.msg_len as usize])
                        .unwrap_or("<invalid utf-8>");
                    anyhow::bail!("device error {}: {}", e.error_code, msg);
                }
                FRAME_RSP_STATUS
                | FRAME_RSP_IDENTITY
                | FRAME_RSP_OK
                | FRAME_RSP_CONTACT
                | FRAME_RSP_CONTACTS_DONE
                | FRAME_RSP_CHANNEL
                | FRAME_RSP_CHANNELS_DONE
                | FRAME_RSP_ROOM
                | FRAME_RSP_ROOMS_DONE
                | FRAME_RSP_HISTORY_ENTRY
                | FRAME_RSP_HISTORY_DONE
                | FRAME_RSP_ADVERT
                | FRAME_RSP_LOCK
                | FRAME_RSP_REGION
                | FRAME_RSP_DEVICE_INFO
                | FRAME_RSP_NOTIF_DEFAULTS => {
                    stray_frames += 1;
                    if stray_frames > MAX_STRAY_FRAMES {
                        anyhow::bail!(
                            "too many stray non-config frames (last: 0x{:02X}) during config export",
                            ft
                        );
                    }
                    eprintln!(
                        "warning: ignoring stray frame 0x{:02X} during config export",
                        ft
                    );
                }
                other => {
                    anyhow::bail!("unexpected frame 0x{:02X} during config export", other);
                }
            }
            (ft, payload) = self.recv_frame()?;
        }
    }

    /// Ask the device to replace its entire configuration with `bytes` (a
    /// validated `.mcbk` backup), using chunked staging + a single journaled
    /// COMMIT.
    ///
    /// The backup is validated locally (format, CRC, semantics) before any
    /// frame is sent. BEGIN/CHUNK retries are idempotent on the device; any
    /// failure before/during COMMIT triggers a best-effort ABORT. A
    /// connection drop/timeout after COMMIT was sent is reported as
    /// [`ImportConfigOutcome::CommittedWithDisconnect`] because the device
    /// reboots to apply the journal — reconcile with a reconnect/verify.
    pub fn import_config(&mut self, bytes: &[u8]) -> anyhow::Result<ImportConfigOutcome> {
        let backup =
            decode_backup(bytes).map_err(|e| anyhow::anyhow!("invalid config backup: {e}"))?;
        let canonical = encode_backup(&backup)
            .map_err(|e| anyhow::anyhow!("config backup cannot be canonicalized: {e}"))?;
        if canonical.as_slice() != bytes {
            anyhow::bail!("invalid config backup: non-canonical encoding");
        }
        if bytes.len() > u16::MAX as usize {
            anyhow::bail!("config backup too large for the wire protocol");
        }
        let total_len = bytes.len() as u16;
        let content_len = bytes.len().saturating_sub(BACKUP_CRC_LEN);
        let crc = crc32(&bytes[..content_len]);

        let mut begin = [0u8; 7];
        let plen = encode_import_config_begin(BACKUP_VERSION, total_len, crc, &mut begin);
        if let Err(e) = self.send_and_expect_ok(FRAME_IMPORT_CONFIG_BEGIN, &begin[..plen]) {
            self.best_effort_abort();
            return Err(e.context("config import BEGIN failed"));
        }

        let mut offset: usize = 0;
        for chunk in bytes.chunks(MAX_CONFIG_CHUNK_DATA_LEN) {
            let mut buf = [0u8; MAX_CONFIG_CHUNK_PAYLOAD_LEN];
            let plen = encode_config_chunk(offset as u16, chunk, &mut buf)
                .map_err(|e| anyhow::anyhow!("encode config chunk: {:?}", e))?;
            debug_assert_eq!(plen, CONFIG_CHUNK_HEADER_LEN + chunk.len());
            if let Err(e) = self.send_and_expect_ok(FRAME_IMPORT_CONFIG_CHUNK, &buf[..plen]) {
                self.best_effort_abort();
                return Err(e.context(format!("config import CHUNK at offset {} failed", offset)));
            }
            offset += chunk.len();
        }
        debug_assert_eq!(offset, bytes.len());

        // COMMIT: retry is idempotent on the device (already-journaled commit
        // is acknowledged without rewriting), but a post-commit reboot may
        // drop the connection — treat that as expected success with a verify
        // note rather than a hard failure.
        let saved_timeout = self.frame_timeout;
        self.frame_timeout = Duration::from_millis(self.retry_attempt_ms);
        let deadline = Instant::now() + Duration::from_millis(self.retry_total_ms);
        let mut sent_once = false;
        let commit_result = loop {
            if let Err(e) = self.send_frame(FRAME_IMPORT_CONFIG_COMMIT, &[]) {
                if sent_once {
                    break Ok(ImportConfigOutcome::CommittedWithDisconnect);
                }
                break Err(e.context("sending config import COMMIT"));
            }
            sent_once = true;
            let mut stray = 0u32;
            let attempt = loop {
                match self.recv_frame() {
                    Ok((FRAME_RSP_OK, _)) => break Some(Ok(ImportConfigOutcome::Committed)),
                    Ok((FRAME_RSP_ERROR, p)) => {
                        let e = decode_rsp_error(&p)
                            .map_err(|de| anyhow::anyhow!("decode RSP_ERROR: {:?}", de))?;
                        let msg = std::str::from_utf8(&e.msg[..e.msg_len as usize])
                            .unwrap_or("<invalid utf-8>");
                        // Device-side rejection: no reboot; clear sync.
                        self.best_effort_abort();
                        break Some(Err(anyhow::anyhow!(
                            "device returned error {}: {}",
                            e.error_code,
                            msg
                        )));
                    }
                    Ok((ft, _)) => {
                        stray += 1;
                        if stray > MAX_STRAY_REPLY_FRAMES {
                            self.best_effort_abort();
                            break Some(Err(anyhow::anyhow!(
                                "unexpected response frame 0x{:02X} to config import COMMIT",
                                ft
                            )));
                        }
                    }
                    Err(e) => {
                        // A transport error / timeout after COMMIT was sent:
                        // the device may already have committed the journal
                        // and begun rebooting. Do not retry blindly into a
                        // dead link; report expected-success-with-verify.
                        if e.to_string().contains("timeout waiting") && Instant::now() < deadline {
                            break None; // retry after the attempt window
                        }
                        break Some(Ok(ImportConfigOutcome::CommittedWithDisconnect));
                    }
                }
            };
            match attempt {
                Some(r) => break r,
                None => {
                    if Instant::now() >= deadline {
                        break Ok(ImportConfigOutcome::CommittedWithDisconnect);
                    }
                    self.acc_buf.clear();
                    let _ = self.transport.flush_input();
                }
            }
        };
        self.frame_timeout = saved_timeout;
        commit_result
    }

    fn best_effort_abort(&mut self) {
        let attempt = self.retry_attempt_ms.clamp(1, 200);
        let total = self.retry_total_ms.max(attempt).min(500);
        let _ = self.send_recv_with_retry_bounded(
            FRAME_IMPORT_CONFIG_ABORT,
            &[],
            &[FRAME_RSP_OK, FRAME_RSP_ERROR],
            attempt,
            total,
        );
    }

    /// Export conversation history from the device.
    ///
    /// Sends `FRAME_EXPORT_HISTORY`, then receives a stream of
    /// `FRAME_RSP_HISTORY_ENTRY` frames terminated by `FRAME_RSP_HISTORY_DONE`.
    ///
    /// Returns `(entry, is_ours)` pairs in oldest-first order — `is_ours` is
    /// `true` for a message this device sent, `false` for one it received
    /// (`sender_hash`
    /// alone cannot distinguish direction, since it is always the
    /// conversation hash for both). Returns an error if the device responds
    /// with `RSP_ERROR` or if a frame-level error occurs.
    ///
    /// Tolerates a bounded number of *stray* well-formed replies to an
    /// unrelated command (`RSP_STATUS`, `RSP_IDENTITY`, `RSP_OK`,
    /// `RSP_CONTACT[S_DONE]`, `RSP_CHANNEL[S_DONE]`) arriving before the real
    /// history stream. `SerialTransport::open` clears the kernel receive buffer exactly once,
    /// at connection time; that clear races against bytes from an *earlier*
    /// CLI invocation's command that are still in flight over USB at the
    /// instant this process opens the port (e.g. a `status` run whose own
    /// `send_recv_with_retry` retried after the dropped-first-frame timing
    /// glitch documented on that method — the device answers both the
    /// original and the retried request, and `query_status()` only ever
    /// reads one `RSP_STATUS`/`RSP_IDENTITY` pair, leaving the other
    /// trailing, unread, in the OS buffer when that earlier process exits).
    /// A stray reply to another command is harmless leftover noise here, not
    /// evidence of a corrupted stream — skip it and keep waiting for the
    /// real `HISTORY_ENTRY`/`HISTORY_DONE` frames. The skip count is bounded
    /// so a device that is genuinely stuck (or a truly corrupted stream)
    /// still surfaces as an error rather than hanging or looping forever.
    pub fn export_history(&mut self) -> anyhow::Result<Vec<(HistoryEntry, bool)>> {
        // Use the retry wrapper for the initial command so a timing race is
        // healed before the streaming response begins.  The first frame from
        // the device is HISTORY_ENTRY, HISTORY_DONE, or RSP_ERROR — all
        // handled inside the loop below.
        let (mut ft, mut payload) = self.send_recv_with_retry(
            FRAME_EXPORT_HISTORY,
            &[],
            &[
                FRAME_RSP_HISTORY_ENTRY,
                FRAME_RSP_HISTORY_DONE,
                FRAME_RSP_ERROR,
            ],
        )?;

        let mut entries: Vec<(HistoryEntry, bool)> = Vec::new();
        let mut stray_frames = 0u32;
        const MAX_STRAY_FRAMES: u32 = 64;

        // Receive the streamed response.  The persistent acc_buf in recv_frame
        // ensures that when the transport delivers multiple frames in one read
        // (e.g. HISTORY_ENTRY + HISTORY_DONE concatenated), none are lost.
        loop {
            match ft {
                FRAME_RSP_HISTORY_ENTRY => {
                    if let Some((_idx, entry, is_ours)) = decode_rsp_history_entry(&payload) {
                        entries.push((entry, is_ours));
                    } else {
                        anyhow::bail!("malformed RSP_HISTORY_ENTRY payload");
                    }
                }
                FRAME_RSP_HISTORY_DONE => {
                    // End of stream.
                    break;
                }
                FRAME_RSP_ERROR => {
                    let e = decode_rsp_error(&payload)
                        .map_err(|de| anyhow::anyhow!("decode RSP_ERROR: {:?}", de))?;
                    let msg = std::str::from_utf8(&e.msg[..e.msg_len as usize])
                        .unwrap_or("<invalid utf-8>");
                    anyhow::bail!("device error {}: {}", e.error_code, msg)
                }
                FRAME_RSP_STATUS
                | FRAME_RSP_IDENTITY
                | FRAME_RSP_OK
                | FRAME_RSP_CONTACT
                | FRAME_RSP_CONTACTS_DONE
                | FRAME_RSP_CHANNEL
                | FRAME_RSP_CHANNELS_DONE => {
                    stray_frames += 1;
                    if stray_frames > MAX_STRAY_FRAMES {
                        anyhow::bail!(
                            "too many stray non-history frames (last: 0x{:02X}) during \
                             history export — device may be stuck, or the stream is \
                             genuinely corrupted rather than carrying leftover replies",
                            ft
                        );
                    }
                    eprintln!(
                        "warning: ignoring stray frame 0x{:02X} during history export \
                         (leftover reply to an earlier command, not a corrupted stream)",
                        ft
                    );
                }
                other => {
                    anyhow::bail!("unexpected frame 0x{:02X} during history export", other);
                }
            }
            // Receive the next streaming frame (no retry — the device is already
            // awake and streaming; a timeout here is a genuine protocol error).
            (ft, payload) = self.recv_frame()?;
        }

        Ok(entries)
    }
}

// ── Frame synchronisation ─────────────────────────────────────────────────────

/// Render an `expected` frame-type list for the stray-reply warning, e.g.
/// `"0x80/0x8E"`, so the log names exactly what the request was waiting for.
fn format_expected(expected: &[u8]) -> String {
    expected
        .iter()
        .map(|ft| format!("0x{ft:02X}"))
        .collect::<Vec<_>>()
        .join("/")
}

/// Return the index of the first byte in `buf` that could be the start of a
/// `PROV_MAGIC` sequence.  Returns `buf.len()` if no candidate start is found.
///
/// Identical in logic to `find_magic_start` in
/// `firmware/src/provisioning_server.rs` — the host and device parsers share
/// the same resync strategy so that interleaved ASCII log traffic on the shared
/// USB-serial channel is transparent to both sides.
fn find_magic_start(buf: &[u8]) -> usize {
    let m0 = PROV_MAGIC[0];
    let m1 = PROV_MAGIC[1];
    for i in 0..buf.len() {
        if buf[i] == m0 {
            if i + 1 < buf.len() {
                if buf[i + 1] == m1 {
                    return i;
                }
                // m0 not followed by m1 — keep scanning.
            } else {
                // m0 at the end of the buffer — can't confirm or deny yet;
                // preserve it for the next recv iteration.
                return i;
            }
        }
    }
    buf.len() // No magic candidate found — discard the entire buffer.
}
