// SPDX-License-Identifier: GPL-3.0-only
//! Firmware-side USB-serial provisioning server.
//!
//! Runs exclusively in the UNPROVISIONED first-boot state.  Reads provisioning
//! frames directly from the USB-Serial-JTAG driver ring buffer (bypassing the
//! VFS line discipline that blocks binary frames lacking a newline terminator),
//! processes each command, and saves the resulting config to NVS via
//! [`config_store`] when a [`FRAME_COMMIT_PROVISIONING`] frame arrives.
//!
//! # Protocol
//!
//! All frames follow the `protocol::provisioning` wire format (ADR-0002).
//! The host CLI (`host/`) encodes frames; this module decodes them and
//! encodes the response frames it sends back.
//!
//! # Exit condition
//!
//! `run()` returns `Ok(())` after a successful `CommitProvisioning` — the
//! config has been persisted to NVS.  The caller (`main.rs`) then calls
//! `esp_restart()` so the device reboots cleanly into the provisioned state.
//!
//! # Logging vs. binary output
//!
//! Log messages (via `log::info!`) go to the ESP-IDF console (UART0 /
//! USB-JTAG).  Binary response frames are written to `stdout`.  On a single
//! USB-JTAG port these share the same byte stream, so the host CLI must sync
//! on the `PROV_MAGIC` bytes when reading responses — standard framing
//! synchronisation, identical to how radio receivers sync on preambles.

use std::io::Write;

use anyhow::anyhow;
use esp_idf_svc::nvs::{EspNvsPartition, NvsDefault};

use protocol::provisioning::{
    FRAME_ADD_CHANNEL, FRAME_ADD_CONTACT, FRAME_ADD_ROOM, FRAME_COMMIT_PROVISIONING,
    FRAME_DEL_CHANNEL, FRAME_DEL_CONTACT, FRAME_DEL_ROOM, FRAME_QUERY_CHANNELS,
    FRAME_QUERY_CONTACTS, FRAME_QUERY_DEVICE_INFO, FRAME_QUERY_NOTIF_DEFAULTS, FRAME_QUERY_REGION,
    FRAME_QUERY_ROOMS, FRAME_QUERY_STATUS,
    FRAME_UPDATE_CHANNEL, FRAME_UPDATE_CONTACT, FRAME_UPDATE_ROOM,
    FRAME_RSP_CHANNEL, FRAME_RSP_CHANNELS_DONE, FRAME_RSP_CONTACT, FRAME_RSP_CONTACTS_DONE,
    FRAME_RSP_DEVICE_INFO, FRAME_RSP_ERROR, FRAME_RSP_IDENTITY, FRAME_RSP_NOTIF_DEFAULTS,
    FRAME_RSP_OK, FRAME_RSP_REGION, FRAME_RSP_STATUS,
    FRAME_SET_DEVICE_NAME, FRAME_SET_NOTIF_DEFAULTS, FRAME_SET_PIN, FRAME_SET_REGION,
    FRAME_OVERHEAD, FRAME_EXPORT_CONFIG, FRAME_IMPORT_CONFIG_ABORT,
    FRAME_IMPORT_CONFIG_BEGIN, FRAME_IMPORT_CONFIG_CHUNK, FRAME_IMPORT_CONFIG_COMMIT,
    FRAME_RSP_CONFIG_CHUNK, FRAME_RSP_CONFIG_DONE,
    MAX_CONFIG_CHUNK_DATA_LEN, MAX_CONFIG_CHUNK_PAYLOAD_LEN, MAX_REGION_NAME_LEN,
    PROV_MAGIC, RSP_CONFIG_DONE_PAYLOAD_LEN, RSP_DEVICE_INFO_PAYLOAD_LEN,
    decode_frame, encode_frame,
    decode_add_contact, decode_del_contact,
    decode_add_channel, decode_del_channel,
    decode_set_device_name, decode_set_notif_defaults, decode_set_pin,
    encode_rsp_status, encode_rsp_identity, encode_rsp_error,
    encode_rsp_contact, encode_rsp_channel,
    encode_rsp_config_chunk, encode_rsp_config_done,
    frame_needs_usb_packet_split,
    RspStatusPayload,
};
use protocol::channel_hash_var;

use firmware_core::device_info;
use firmware_core::notif_admin;
use firmware_core::region_admin::{self, QueryRegionOutcome, SetRegionOutcome};
use firmware_core::room_admin::{self, AddRoomOutcome, DelRoomOutcome};
use firmware_core::update_admin::{
    self, UpdateChannelOutcome, UpdateContactOutcome, UpdateRoomOutcome,
};

use crate::config_store::{
    Channel, ChannelListFull, ChannelNotFound, ChannelUpsert, Contact, NotifDefaults,
    ProvisionedConfig, RadioPreset, RoomExtra, MAX_CHANNELS, MAX_CONTACTS, MAX_NAME_LEN,
    MAX_PIN_LEN, ROLE_CHAT,
};

/// Frame receive buffer.  Sized to hold the largest possible provisioning frame
/// plus headroom for partial reads.
const RX_BUF_LEN: usize = 512;

/// Application error codes sent in `RspError.error_code`.
mod err {
    pub const CONTACT_LIST_FULL: u8 = 0x01;
    pub const CHANNEL_LIST_FULL: u8 = 0x02;
    pub const CONTACT_NOT_FOUND: u8 = 0x03;
    pub const CHANNEL_NOT_FOUND: u8 = 0x04;
    pub const DECODE_ERROR: u8      = 0x05;
    pub const STORAGE_ERROR: u8     = 0x06;
    /// `FRAME_SET_REGION` carried a name the device will not key: over 31
    /// bytes, a byte outside upstream's set, or a leading `$` (private
    /// region — upstream has no keystore to key it with). Also used by
    /// `FRAME_QUERY_REGION` when the *stored* name is unusable, so the host
    /// status command surfaces the fail-closed state instead of a plausible
    /// looking region (ADR-0015 D4). Mirrors `admin_server`'s code.
    pub const REGION_INVALID: u8    = 0x08;
    /// An internal invariant failed while building a reply the host asked for
    /// (e.g. the compile-time board slug does not fit the device-info field).
    /// A build defect, not a bad request — reported so the host degrades
    /// cleanly instead of seeing a silent timeout.
    pub const INTERNAL: u8          = 0x09;
    /// Config import/export: malformed/unsupported backup data (shared code).
    pub const CONFIG_INVALID: u8 = protocol::provisioning::ERR_CONFIG_INVALID;
    /// Config import/export: import frame out of sequence / incomplete (shared code).
    pub const CONFIG_SEQUENCE: u8 = protocol::provisioning::ERR_CONFIG_SEQUENCE;
}

// ── Public entry point ────────────────────────────────────────────────────────

/// Run the provisioning server until `CommitProvisioning` is received and the
/// config has been written to NVS.
///
/// `identity_pubkey` is the device's own Ed25519 public key, returned in
/// `QueryStatus` / `RspIdentity` responses so the host CLI can confirm the target
/// device identity before provisioning.
pub fn run(
    nvs_partition: EspNvsPartition<NvsDefault>,
    identity_pubkey: &[u8; 32],
    #[cfg(feature = "diagnostics")]
    rx_counter: &std::sync::atomic::AtomicU32,
) -> anyhow::Result<()> {
    log::info!("prov_server: ready — waiting for provisioning frames on USB-serial");
    log::info!("prov_server: send QUERY_STATUS (0x01) to begin");

    let null_contact = Contact {
        pubkey: [0u8; 32],
        telemetry_enable: false,
        role: ROLE_CHAT,
        display_name: [0u8; MAX_NAME_LEN],
        display_name_len: 0,
    };
    let null_channel = Channel {
        secret: [0u8; 32],
        key_len: 32,
        primary: false,
        name: [0u8; MAX_NAME_LEN],
        name_len: 0,
    };

    // `Box`ed rather than held inline on this thread's 8 KiB stack: at ~3.5 KiB
    // (`size_of::<ProvisionedConfig>()`, dominated by `room_extras:
    // [RoomExtra; MAX_CONTACTS]`), plus another ~3.5 KiB transiently on every
    // `save_provisioned_config` persist (see that fn's own comment), this
    // struct is exactly the pattern that caused a boot-time `pthread`-task
    // stack overflow in the sibling `admin_server` thread — see the
    // `boot-pthread-stack-overflow-fix` mission. `admin_server` was the
    // CONFIRMED overflow site (its `pthread` task is what actually crashed on
    // hardware), but this thread carries the identical struct on a SMALLER
    // (8 KiB vs. 12 KiB) stack, so it gets the same fix preventively rather
    // than left as a live, merely-unconfirmed risk.
    let mut staging = Box::new(ProvisionedConfig {
        contacts:       [null_contact; MAX_CONTACTS],
        contact_count:  0,
        channels:       [null_channel; MAX_CHANNELS],
        channel_count:  0,
        room_extras:    [RoomExtra::EMPTY; MAX_CONTACTS],
        room_count:     0,
        radio_preset:   RadioPreset::default(),
        notif_defaults: NotifDefaults::default(),
        pin:            [0u8; MAX_PIN_LEN],
        pin_len:        0,
        lock_flags:     0,
    });

    // Device display name lives in the identity store (`mc_id`/`name`), not
    // the provisioning config blob above — it applies immediately (like
    // SET_PIN/SET_NOTIF_DEFAULTS do NOT), independent of CommitProvisioning.
    // Load whatever is already persisted (empty on first boot) so QUERY_STATUS
    // reflects it, and keep it in sync in-thread as SET_DEVICE_NAME arrives.
    let (mut device_name, mut device_name_len) =
        crate::identity_store::load_name(nvs_partition.clone()).unwrap_or_else(|e| {
            log::warn!("prov_server: identity_store::load_name failed: {:?} — starting unnamed", e);
            ([0u8; MAX_NAME_LEN], 0)
        });

    let mut rx_buf  = [0u8; RX_BUF_LEN];
    let mut rx_len  = 0usize;
    let mut stdout_ = std::io::stdout();
    let mut import_session = firmware_core::config_backup::ConfigImportSession::new();

    // Stack HWM immediately after setup, before the frame loop — mirrors
    // `admin_server::run`'s identical instrumentation, added the same
    // mission. Unconditional: a stack overflow reboots the task before any
    // later periodic tick could fire.
    const PROV_SERVER_STACK_B: u32 = 8192;
    crate::log_thread_stack_hwm("prov_server", PROV_SERVER_STACK_B);

    loop {
        // ── Read more bytes ──────────────────────────────────────────────────
        // Read directly from the USB-Serial-JTAG driver ring buffer, bypassing
        // the VFS line discipline.  std::io::stdin() holds bytes until a CR/LF
        // arrives; binary provisioning frames carry no newline, so they would
        // sit unread forever via the VFS path.  usb_serial_jtag_read_bytes()
        // returns however many bytes are in the ring buffer immediately
        // (ticks_to_wait = 0 → non-blocking); the delay below handles idle.
        if rx_len < RX_BUF_LEN {
            let slice = &mut rx_buf[rx_len..];
            // SAFETY: driver is installed before this thread is spawned (main.rs).
            let n_signed = unsafe {
                esp_idf_svc::sys::usb_serial_jtag_read_bytes(
                    slice.as_mut_ptr() as *mut core::ffi::c_void,
                    slice.len() as u32,
                    0, // non-blocking: return immediately; delay below handles idle
                )
            };
            if n_signed <= 0 {
                // No bytes available — yield and retry.
                esp_idf_hal::delay::FreeRtos::delay_ms(50);
                continue;
            }
            let n = n_signed as usize;
            rx_len += n;
            // Raw-byte hex log — compiled in only with --features diagnostics.
            // Logs the cumulative byte count and last ≤16 bytes before
            // find_magic_start so non-frame bytes are visible during bring-up.
            //
            // `buffer_holds_secret_bearing_frame` (firmware-core, host-tested)
            // decides whether `rx_buf` currently holds — anywhere, not just at
            // offset 0 — an ADD_CHANNEL/DEL_CHANNEL header. Those are the only
            // frame types whose payload is raw channel-secret bytes, and a
            // large one commonly arrives split across multiple non-blocking
            // `usb_serial_jtag_read_bytes` calls, so the tail window can
            // straddle the payload on more than one read. Redact the hex in
            // that case instead of dumping it — the byte count is still
            // useful for bring-up, the secret material is not.
            #[cfg(feature = "diagnostics")]
            {
                let total = rx_counter.fetch_add(
                    n as u32,
                    std::sync::atomic::Ordering::Relaxed,
                ) + n as u32;
                let secret_bearing =
                    firmware_core::prov_diag::buffer_holds_secret_bearing_frame(&rx_buf[..rx_len]);
                if secret_bearing {
                    log::info!(
                        "prov_server: raw RX n={} total={} [redacted: channel-secret frame]",
                        n, total
                    );
                } else {
                    let tail_start = rx_len.saturating_sub(16);
                    let tail = &rx_buf[tail_start..rx_len];
                    let mut hex = [b'0'; 32];
                    for (i, &b) in tail.iter().enumerate().take(16) {
                        let hi = b >> 4;
                        let lo = b & 0x0F;
                        hex[i * 2]     = if hi < 10 { b'0' + hi } else { b'a' + hi - 10 };
                        hex[i * 2 + 1] = if lo < 10 { b'0' + lo } else { b'a' + lo - 10 };
                    }
                    let hex_str = core::str::from_utf8(&hex[..tail.len() * 2]).unwrap_or("?");
                    log::info!("prov_server: raw RX n={} total={} [{}]", n, total, hex_str);
                }
            }
        }

        // ── Frame synchronisation ────────────────────────────────────────────
        // Discard bytes that cannot be the start of a valid frame.  ASCII log
        // traffic and espflash monitor banners appear here before the first
        // provisioning frame arrives.
        let sync = find_magic_start(&rx_buf[..rx_len]);
        if sync > 0 {
            rx_buf.copy_within(sync..rx_len, 0);
            rx_len -= sync;
            continue;
        }

        // A candidate whose length field already decodes to more than any
        // real request could ever carry can never resolve via `TruncatedFrame`
        // below — it would need `rx_buf` to grow to `7 + plen` bytes, which
        // for a corrupted/oversized `plen` can exceed `RX_BUF_LEN` and would
        // otherwise sit absorbing host traffic until the full-buffer flush
        // fires. Reject it here instead, exactly like a bad magic/CRC match:
        // drop 1 byte and resync immediately. Mirrors the host/browser
        // clients' own guard against the opposite direction (see
        // `firmware_core::rx_loop_guard::oversized_plen`'s doc comment).
        if firmware_core::rx_loop_guard::oversized_plen(
            &rx_buf[..rx_len],
            firmware_core::rx_loop_guard::MAX_VALID_REQUEST_PAYLOAD_LEN,
        ) {
            log::warn!("prov_server: oversized plen in candidate frame — resyncing");
            if rx_len > 0 {
                rx_buf.copy_within(1..rx_len, 0);
                rx_len -= 1;
            }
            continue;
        }

        // ── Try to decode one frame ──────────────────────────────────────────
        match decode_frame(&rx_buf[..rx_len]) {
            Ok((frame_type, payload)) => {
                let payload_len = payload.len();
                let frame_len   = FRAME_OVERHEAD + payload_len;

                // Copy payload before shifting buffer.
                let mut payload_copy = [0u8; 256];
                let copy_len = payload_len.min(payload_copy.len());
                payload_copy[..copy_len].copy_from_slice(&payload[..copy_len]);

                // Consume the frame.
                rx_buf.copy_within(frame_len..rx_len, 0);
                rx_len -= frame_len;

                let done = process_frame(
                    frame_type,
                    &payload_copy[..copy_len],
                    &mut staging,
                    &nvs_partition,
                    identity_pubkey,
                    &mut device_name,
                    &mut device_name_len,
                    &mut import_session,
                    &mut stdout_,
                )?;
                // Sampled after every handled frame (not just at startup, and
                // BEFORE the `done`-triggered early return below) so the
                // deepest call path — `process_frame` →
                // `save_provisioned_config` on `FRAME_COMMIT_PROVISIONING` —
                // is covered too, not just the boot-time baseline above.
                // Mirrors `admin_server::run`'s equivalent.
                crate::log_thread_stack_hwm("prov_server", PROV_SERVER_STACK_B);
                if done {
                    log::info!("prov_server: provisioning committed — caller will reboot");
                    return Ok(());
                }
            }

            Err(protocol::provisioning::ProvError::TruncatedFrame) => {
                // Need more data — UNLESS the buffer is already full with no
                // valid frame in hand, in which case this candidate can never
                // resolve and the loop would spin forever without a physical
                // reset. Shared with `admin_server::run`'s identical arm —
                // see `firmware_core::rx_loop_guard` for the full mechanism
                // and why this must not be a second hand-rolled copy.
                if firmware_core::rx_loop_guard::flush_if_rx_buffer_full(&mut rx_len, RX_BUF_LEN) {
                    log::warn!("prov_server: RX buffer full with no valid frame — flushing");
                }
            }
            Err(protocol::provisioning::ProvError::BadMagic) => {
                // Shouldn't happen after find_magic_start, but be defensive.
                if rx_len > 0 {
                    rx_buf.copy_within(1..rx_len, 0);
                    rx_len -= 1;
                }
            }
            Err(e) => {
                log::warn!("prov_server: frame decode error: {:?}", e);
                if rx_len > 0 {
                    rx_buf.copy_within(1..rx_len, 0);
                    rx_len -= 1;
                }
            }
        }
    }
}

// ── Frame processor ───────────────────────────────────────────────────────────

/// Process one decoded provisioning command.  Returns `true` if
/// `CommitProvisioning` was processed successfully.
#[allow(clippy::too_many_arguments)]
fn process_frame(
    frame_type: u8,
    payload: &[u8],
    staging: &mut ProvisionedConfig,
    nvs_partition: &EspNvsPartition<NvsDefault>,
    identity_pubkey: &[u8; 32],
    device_name: &mut [u8; MAX_NAME_LEN],
    device_name_len: &mut u8,
    import_session: &mut firmware_core::config_backup::ConfigImportSession,
    out: &mut impl Write,
) -> anyhow::Result<bool> {
    match frame_type {
        // ── QUERY_STATUS ─────────────────────────────────────────────────────
        FRAME_QUERY_STATUS => {
            log::info!("prov_server: QUERY_STATUS — contacts={} channels={}",
                staging.contact_count, staging.channel_count);
            // Send RspStatus. GPS hardware is not initialised until AFTER the
            // provisioning gate in main.rs (step 6, past this thread's
            // lifetime), so this server has no fix/clock-sync data to report —
            // always "never" (no fix, not synced), mirroring the on-device
            // GPS status view before first fix.
            let status = RspStatusPayload {
                provisioned:   false, // by definition (we are in the unprovisioned server)
                pubkey:        *identity_pubkey,
                contact_count: staging.contact_count,
                channel_count: staging.channel_count,
                gps_has_fix: false,
                gps_lat_e7: 0,
                gps_lon_e7: 0,
                gps_fix_age_secs: 0,
                gps_clock_synced: false,
                gps_clock_sync_age_secs: 0,
                // The battery ADC (like GPS) is not initialised until AFTER
                // the provisioning gate in main.rs — see the GPS comment
                // just above. Report "0%, not charging" rather than a reading
                // this server has no way to take.
                battery_percent: 0,
                battery_charging: false,
                battery_raw_mv: 0,
                battery_held_raw_mv: 0,
                // No reading taken yet (same rationale as the fields
                // above) — Unknown/unconfirmed, not a real settled bucket.
                battery_level: 0,
                battery_confirmed: false,
            };
            let mut pbuf = [0u8; 64];
            let plen = encode_rsp_status(&status, &mut pbuf);
            send_frame(out, FRAME_RSP_STATUS, &pbuf[..plen])?;
            // Also send RspIdentity for host CLI convenience.
            let mut ibuf = [0u8; 64];
            let ilen = encode_rsp_identity(
                identity_pubkey,
                &device_name[..*device_name_len as usize],
                &mut ibuf,
            );
            send_frame(out, FRAME_RSP_IDENTITY, &ibuf[..ilen])?;
        }

        // ── QUERY_CONTACTS ───────────────────────────────────────────────────
        // Stream every staged contact (index-ordered) as RSP_CONTACT frames,
        // terminated by RSP_CONTACTS_DONE — mirrors the history-export pattern.
        // Reads the live staging set so add/del are reflected immediately.
        FRAME_QUERY_CONTACTS => {
            let cnt = staging.contact_count as usize;
            log::info!("prov_server: QUERY_CONTACTS — {} contact(s)", cnt);
            for i in 0..cnt {
                let c = &staging.contacts[i];
                // Clamp against the backing array: the staging copy is
                // filled from decode-validated frames today, but this is a
                // `ProvisionedConfig`-shaped record and must never be the
                // thing that panics (`panic = "abort"` ⇒ boot loop) if a
                // stored record reaches it. Mirrors `admin_server`'s
                // QUERY_CONTACTS clamp.
                let name_len = (c.display_name_len as usize).min(c.display_name.len());
                let name = &c.display_name[..name_len];
                let mut pbuf = [0u8; 80];
                let plen = encode_rsp_contact(i as u8, &c.pubkey, c.telemetry_enable, name, &mut pbuf);
                send_frame(out, FRAME_RSP_CONTACT, &pbuf[..plen])?;
            }
            send_frame(out, FRAME_RSP_CONTACTS_DONE, &[])?;
        }

        // ── QUERY_CHANNELS ───────────────────────────────────────────────────
        FRAME_QUERY_CHANNELS => {
            let cnt = staging.channel_count as usize;
            log::info!("prov_server: QUERY_CHANNELS — {} channel(s)", cnt);
            for i in 0..cnt {
                let ch = &staging.channels[i];
                let hash = channel_hash_var(&ch.secret[..ch.key_len_resolved()]);
                let name_len = (ch.name_len as usize).min(ch.name.len());
                let name = &ch.name[..name_len];
                let mut pbuf = [0u8; 80];
                let plen = encode_rsp_channel(i as u8, hash, ch.key_len, ch.primary, name, &mut pbuf);
                send_frame(out, FRAME_RSP_CHANNEL, &pbuf[..plen])?;
            }
            send_frame(out, FRAME_RSP_CHANNELS_DONE, &[])?;
        }

        // ── ADD_CONTACT ──────────────────────────────────────────────────────
        FRAME_ADD_CONTACT => {
            match decode_add_contact(payload) {
                Ok(c) => {
                    if staging.contact_count as usize >= MAX_CONTACTS {
                        return send_error(out, err::CONTACT_LIST_FULL, b"contact list full");
                    }
                    let i = staging.contact_count as usize;
                    staging.contacts[i] = Contact {
                        pubkey:            c.pubkey,
                        telemetry_enable:  c.telemetry_enable,
                        role:              ROLE_CHAT,
                        display_name:      c.display_name,
                        display_name_len:  c.display_name_len,
                    };
                    staging.contact_count += 1;
                    log::info!("prov_server: ADD_CONTACT pub_hash=0x{:02x} telemetry={} name_len={}",
                        c.pubkey[0], c.telemetry_enable, c.display_name_len);
                    send_ok(out)?;
                }
                Err(e) => {
                    log::warn!("prov_server: ADD_CONTACT decode: {:?}", e);
                    return send_error(out, err::DECODE_ERROR, b"add_contact decode error");
                }
            }
        }

        // ── UPDATE_CONTACT ───────────────────────────────────────────────────
        // In-place update of an existing staged contact (telemetry and/or
        // display name); unselected fields and the contact's slot/role are
        // preserved. Decode/mutate logic is shared with admin_server via
        // firmware_core::update_admin. Staged like ADD/DEL_CONTACT — persisted
        // only on COMMIT_PROVISIONING.
        FRAME_UPDATE_CONTACT => {
            match update_admin::handle_update_contact(staging, payload) {
                UpdateContactOutcome::Updated { applied, .. }
                | UpdateContactOutcome::Unchanged(applied) => {
                    log::info!(
                        "prov_server: UPDATE_CONTACT pub_hash=0x{:02x} telemetry={:?} name_len={:?}",
                        applied.pubkey[0],
                        applied.telemetry_enable,
                        applied.display_name_len,
                    );
                    send_ok(out)?;
                }
                UpdateContactOutcome::NotFound => {
                    return send_error(out, err::CONTACT_NOT_FOUND, b"contact not found");
                }
                UpdateContactOutcome::DecodeError => {
                    log::warn!("prov_server: UPDATE_CONTACT decode error");
                    return send_error(out, err::DECODE_ERROR, b"update_contact decode error");
                }
            }
        }

        // ── DEL_CONTACT ──────────────────────────────────────────────────────
        FRAME_DEL_CONTACT => {
            match decode_del_contact(payload) {
                Ok(d) => {
                    let cnt = staging.contact_count as usize;
                    match staging.contacts[..cnt].iter().position(|c| c.pubkey == d.pubkey) {
                        Some(idx) => {
                            for j in idx..cnt - 1 {
                                staging.contacts[j] = staging.contacts[j + 1];
                            }
                            staging.contact_count -= 1;
                            log::info!("prov_server: DEL_CONTACT pub_hash=0x{:02x}", d.pubkey[0]);
                            send_ok(out)?;
                        }
                        None => return send_error(out, err::CONTACT_NOT_FOUND, b"contact not found"),
                    }
                }
                Err(e) => {
                    log::warn!("prov_server: DEL_CONTACT decode: {:?}", e);
                    return send_error(out, err::DECODE_ERROR, b"del_contact decode error");
                }
            }
        }

        // ── UPDATE_CHANNEL ───────────────────────────────────────────────────
        // Rename an existing staged channel by its full 32-byte secret; the
        // secret, key_len, and primary/default flag are preserved.
        FRAME_UPDATE_CHANNEL => {
            match update_admin::handle_update_channel(staging, payload) {
                UpdateChannelOutcome::Updated { name_len, .. }
                | UpdateChannelOutcome::Unchanged { name_len, .. } => {
                    log::info!("prov_server: UPDATE_CHANNEL name_len={}", name_len);
                    send_ok(out)?;
                }
                UpdateChannelOutcome::NotFound => {
                    return send_error(out, err::CHANNEL_NOT_FOUND, b"channel not found");
                }
                UpdateChannelOutcome::DecodeError => {
                    log::warn!("prov_server: UPDATE_CHANNEL decode error");
                    return send_error(out, err::DECODE_ERROR, b"update_channel decode error");
                }
            }
        }

        // ── ADD_CHANNEL ──────────────────────────────────────────────────────
        // Idempotent UPSERT keyed on the channel secret — same shared helper as
        // the runtime admin_server, so re-adding a known key during first-boot
        // provisioning renames/refreshes in place instead of stacking
        // cryptographically-identical duplicates.  Enforces at-most-one-primary.
        FRAME_ADD_CHANNEL => {
            match decode_add_channel(payload) {
                Ok(ch) => {
                    let new_channel = Channel {
                        secret:   ch.secret,
                        key_len:  ch.key_len,
                        primary:  ch.primary,
                        name:     ch.name,
                        name_len: ch.name_len,
                    };
                    match staging.upsert_channel(new_channel) {
                        Ok(outcome) => {
                            log::info!(
                                "prov_server: ADD_CHANNEL ({}) hash=0x{:02x} key_len={} primary={} name_len={}",
                                match outcome {
                                    ChannelUpsert::Updated => "updated",
                                    ChannelUpsert::Added => "added",
                                },
                                // Safe unresolved: decode_add_channel already
                                // rejected any key_len outside {16, 32} above,
                                // so `ch` (an AddChannelPayload, not a stored
                                // Channel) can't carry a bad value here.
                                channel_hash_var(&ch.secret[..ch.key_len as usize]),
                                ch.key_len, ch.primary, ch.name_len
                            );
                            send_ok(out)?;
                        }
                        Err(ChannelListFull) => {
                            return send_error(out, err::CHANNEL_LIST_FULL, b"channel list full");
                        }
                    }
                }
                Err(e) => {
                    log::warn!("prov_server: ADD_CHANNEL decode: {:?}", e);
                    return send_error(out, err::DECODE_ERROR, b"add_channel decode error");
                }
            }
        }

        // ── DEL_CHANNEL ──────────────────────────────────────────────────────
        // Same shared `config_store::remove_channel` as the runtime
        // admin_server — one compaction implementation, including the
        // deterministic default promotion when the removed entry was the
        // default (successor, else predecessor; ADR-0019 §D3 layer 2).
        FRAME_DEL_CHANNEL => {
            match decode_del_channel(payload) {
                Ok(d) => match staging.remove_channel(&d.secret) {
                    Ok(removed) => {
                        let hash = channel_hash_var(
                            &removed.secret[..removed.key_len_resolved()],
                        );
                        let default = match staging.default_channel() {
                            Some(ch) => format!(
                                "0x{:02x}",
                                channel_hash_var(&ch.secret[..ch.key_len_resolved()])
                            ),
                            None => "none (no channels)".to_string(),
                        };
                        log::info!(
                            "prov_server: DEL_CHANNEL hash=0x{:02x} — default is now {}",
                            hash, default,
                        );
                        send_ok(out)?;
                    }
                    Err(ChannelNotFound) => {
                        return send_error(out, err::CHANNEL_NOT_FOUND, b"channel not found")
                    }
                },
                Err(e) => {
                    log::warn!("prov_server: DEL_CHANNEL decode: {:?}", e);
                    return send_error(out, err::DECODE_ERROR, b"del_channel decode error");
                }
            }
        }

        // ── QUERY_ROOMS ──────────────────────────────────────────────────────
        // Stream every staged room-server contact as RSP_ROOM frames,
        // terminated by RSP_ROOMS_DONE — mirrors QUERY_CONTACTS/QUERY_CHANNELS.
        // `room_admin::handle_query_rooms` (firmware-core, host-tested) builds
        // the encoded (frame_type, payload) pairs from the live staging set.
        FRAME_QUERY_ROOMS => {
            log::info!("prov_server: QUERY_ROOMS — {} room(s)", staging.room_count);
            for (frame_type, room_payload) in room_admin::handle_query_rooms(staging) {
                send_frame(out, frame_type, &room_payload)?;
            }
        }

        // ── QUERY_REGION ─────────────────────────────────────────────────────
        // ADR-0015 D2/D5: the host CLI's `status` command and the web
        // provisioner's status panel read the region back through this
        // dedicated pair rather than a trailing `RSP_STATUS` field. Without
        // this arm the frame fell through to the `unknown` arm below and the
        // host timed out (`status` hung until its retry deadline). The stored
        // name is read FRESH on every call — there is no staged copy because
        // `SET_REGION` below persists immediately, so flash is the single
        // source of truth — and the empty name is the no-region reply.
        FRAME_QUERY_REGION => {
            let (name, name_len) = match crate::region_store::load_name(nvs_partition.clone()) {
                Ok(v) => v,
                Err(e) => {
                    log::error!("prov_server: QUERY_REGION — region_store::load_name failed: {:?}", e);
                    return send_error(out, err::STORAGE_ERROR, b"region store read failed");
                }
            };
            let mut pbuf = [0u8; 1 + MAX_REGION_NAME_LEN];
            match region_admin::handle_query_region(&name[..name_len as usize], &mut pbuf) {
                QueryRegionOutcome::Encoded(plen) => {
                    log::info!("prov_server: QUERY_REGION — name_len={}", name_len);
                    send_frame(out, FRAME_RSP_REGION, &pbuf[..plen])?;
                }
                QueryRegionOutcome::StoredNameUnusable(e) => {
                    // FAIL CLOSED surfacing (ADR-0015 D4): report the fault
                    // rather than echoing a name every host-side decoder — and
                    // this device's own boot-time key derivation — would
                    // reject.
                    log::error!(
                        "prov_server: QUERY_REGION — stored region name unusable: {:?} — \
                         flood emission is disabled until it is cleared or re-set",
                        e,
                    );
                    return send_error(
                        out,
                        err::REGION_INVALID,
                        b"stored region name is invalid; set-region --clear or set-region --name <name>",
                    );
                }
            }
        }

        // ── QUERY_DEVICE_INFO ────────────────────────────────────────────────
        // ADR-0002: a dedicated query/response pair, not another field on the
        // frozen `RspStatusPayload`. The slug comes from the SAME compile-time
        // board model the image's `esp_app_desc.version` slug is guarded
        // against (`firmware_core::board::BoardId::slug`, tied to
        // `xtask::board_slug::BOARD_BUILDS` by a host test), so the descriptor
        // the flasher reads and this answer cannot disagree. Handled here as
        // well as in `admin_server` because a device is queryable both before
        // and after provisioning, and the answer must not change across that
        // boundary.
        FRAME_QUERY_DEVICE_INFO => {
            let board = crate::board_pins::BOARD;
            let mut pbuf = [0u8; RSP_DEVICE_INFO_PAYLOAD_LEN];
            match device_info::encode_response(board, &mut pbuf) {
                Ok(plen) => {
                    log::info!(
                        "prov_server: QUERY_DEVICE_INFO — board={}",
                        board.board_id().slug()
                    );
                    send_frame(out, FRAME_RSP_DEVICE_INFO, &pbuf[..plen])?;
                }
                Err(e) => {
                    log::error!("prov_server: QUERY_DEVICE_INFO encode failed: {:?}", e);
                    return send_error(out, err::INTERNAL, b"device-info encode failed");
                }
            }
        }

        // ── ADD_ROOM ─────────────────────────────────────────────────────────
        // Stage a room-server contact so a room can be provisioned in the
        // first-provisioning flow, not only by a post-provisioning admin edit
        // (`admin_server.rs`'s equivalent arm). Same shared
        // `room_admin::handle_add_room` dispatch, same upsert-keyed-on-pubkey
        // semantics; only committed to NVS on FRAME_COMMIT_PROVISIONING
        // (staging model — see this file's module doc), unlike the runtime
        // server's immediate persist.
        FRAME_ADD_ROOM => {
            match room_admin::handle_add_room(staging, payload) {
                AddRoomOutcome::Added | AddRoomOutcome::Updated => {
                    // payload[0] is the pubkey's first byte per AddRoomPayload's
                    // wire layout — see admin_server.rs's equivalent arm.
                    log::info!(
                        "prov_server: ADD_ROOM pub_hash=0x{:02x}",
                        payload.first().copied().unwrap_or(0)
                    );
                    send_ok(out)?;
                }
                AddRoomOutcome::ListFull => {
                    return send_error(out, err::CONTACT_LIST_FULL, b"contact list full");
                }
                AddRoomOutcome::DecodeError => {
                    log::warn!("prov_server: ADD_ROOM decode error");
                    return send_error(out, err::DECODE_ERROR, b"add_room decode error");
                }
            }
        }

        // ── UPDATE_ROOM ──────────────────────────────────────────────────────
        // Rename an existing staged room contact by pubkey; role, guest
        // password, learned extras, and every other field are preserved.
        FRAME_UPDATE_ROOM => {
            match update_admin::handle_update_room(staging, payload) {
                UpdateRoomOutcome::Updated { pubkey, name_len, .. }
                | UpdateRoomOutcome::Unchanged { pubkey, name_len } => {
                    log::info!(
                        "prov_server: UPDATE_ROOM pub_hash=0x{:02x} name_len={}",
                        pubkey[0],
                        name_len,
                    );
                    send_ok(out)?;
                }
                UpdateRoomOutcome::NotFound => {
                    return send_error(out, err::CONTACT_NOT_FOUND, b"room not found");
                }
                UpdateRoomOutcome::DecodeError => {
                    log::warn!("prov_server: UPDATE_ROOM decode error");
                    return send_error(out, err::DECODE_ERROR, b"update_room decode error");
                }
            }
        }

        // ── DEL_ROOM ─────────────────────────────────────────────────────────
        FRAME_DEL_ROOM => {
            match room_admin::handle_del_room(staging, payload) {
                DelRoomOutcome::Removed => {
                    log::info!(
                        "prov_server: DEL_ROOM pub_hash=0x{:02x}",
                        payload.first().copied().unwrap_or(0)
                    );
                    send_ok(out)?;
                }
                DelRoomOutcome::NotFound => {
                    return send_error(out, err::CONTACT_NOT_FOUND, b"room not found");
                }
                DelRoomOutcome::DecodeError => {
                    log::warn!("prov_server: DEL_ROOM decode error");
                    return send_error(out, err::DECODE_ERROR, b"del_room decode error");
                }
            }
        }

        // ── QUERY_NOTIF_DEFAULTS ────────────────────────────────────────────
        // The read half of the `SET_NOTIF_DEFAULTS` arm below, and the
        // unprovisioned half of the pair whose provisioned half lives in
        // `admin_server.rs` — a device is queryable both before and after
        // first-boot provisioning, and the answer must not change across that
        // boundary.
        //
        // Answers from `staging.notif_defaults`, the same staged
        // `ProvisionedConfig` field the `SET_NOTIF_DEFAULTS` arm below
        // mutates. So a `SET_NOTIF_DEFAULTS` in this session is read back
        // identically (see `firmware_core::notif_admin`'s symmetry test), and
        // before any SET the reply is the compile-time default a commit would
        // persist — never a hardcoded `false`/`false` invented by the client.
        FRAME_QUERY_NOTIF_DEFAULTS => {
            let defaults = staging.notif_defaults;
            log::info!(
                "prov_server: QUERY_NOTIF_DEFAULTS visual={} audible={}",
                defaults.visual, defaults.audible
            );
            let mut pbuf = [0u8; 2];
            let plen = notif_admin::encode_response(defaults.visual, defaults.audible, &mut pbuf);
            send_frame(out, FRAME_RSP_NOTIF_DEFAULTS, &pbuf[..plen])?;
        }

        // ── SET_NOTIF_DEFAULTS ───────────────────────────────────────────────
        FRAME_SET_NOTIF_DEFAULTS => {
            match decode_set_notif_defaults(payload) {
                Ok(n) => {
                    staging.notif_defaults = NotifDefaults { visual: n.visual, audible: n.audible };
                    log::info!("prov_server: SET_NOTIF_DEFAULTS visual={} audible={}",
                        n.visual, n.audible);
                    send_ok(out)?;
                }
                Err(e) => {
                    log::warn!("prov_server: SET_NOTIF_DEFAULTS decode: {:?}", e);
                    return send_error(out, err::DECODE_ERROR, b"set_notif_defaults decode error");
                }
            }
        }

        // ── SET_PIN ──────────────────────────────────────────────────────────
        FRAME_SET_PIN => {
            match decode_set_pin(payload) {
                Ok(p) => {
                    staging.pin     = p.pin;
                    staging.pin_len = p.pin_len;
                    log::info!("prov_server: SET_PIN len={}", p.pin_len);
                    send_ok(out)?;
                }
                Err(e) => {
                    log::warn!("prov_server: SET_PIN decode: {:?}", e);
                    return send_error(out, err::DECODE_ERROR, b"set_pin decode error");
                }
            }
        }

        // ── SET_DEVICE_NAME ──────────────────────────────────────────────────
        // Unlike SET_PIN/SET_NOTIF_DEFAULTS (staged, persisted only on
        // CommitProvisioning), the device name persists to the identity store
        // immediately — it is a property of the node's identity, not the mesh
        // provisioning config, and applies the same way before or after
        // first-boot provisioning completes.
        FRAME_SET_DEVICE_NAME => {
            match decode_set_device_name(payload) {
                Ok(n) => {
                    match crate::identity_store::set_name(nvs_partition.clone(), &n.name[..n.name_len as usize]) {
                        Ok(()) => {
                            *device_name = n.name;
                            *device_name_len = n.name_len;
                            log::info!("prov_server: SET_DEVICE_NAME len={}", n.name_len);
                            send_ok(out)?;
                        }
                        Err(e) => {
                            log::error!("prov_server: identity_store::set_name failed: {:?}", e);
                            return send_error(out, err::STORAGE_ERROR, b"NVS save failed");
                        }
                    }
                }
                Err(e) => {
                    log::warn!("prov_server: SET_DEVICE_NAME decode: {:?}", e);
                    return send_error(out, err::DECODE_ERROR, b"set_device_name decode error");
                }
            }
        }

        // ── SET_REGION ───────────────────────────────────────────────────────
        // MeshCore region scoping (ADR-0015 D2/D5). Persists IMMEDIATELY, like
        // SET_DEVICE_NAME and unlike the staged SET_PIN/SET_NOTIF_DEFAULTS
        // above: the region lives in its own `mc_region` NVS key, not in the
        // provisioning blob, so it needs no CommitProvisioning to take effect
        // on flash. It takes effect ON AIR at the next boot — the emission
        // scope is derived exactly once at boot and held by the radio loop
        // (`firmware_core::region_scope`), because a frame's transport code
        // must stay byte-identical across its retries; on this first-boot path
        // a `COMMIT_PROVISIONING` reboots anyway.
        //
        // An empty name is the explicit CLEAR command (there is no separate
        // clear frame). Validation, the `$`-private rejection and the
        // clear-as-empty semantics are all decided in `region_admin`
        // (firmware-core, host-tested); this arm only owns the NVS write, the
        // ack, and the log line — which never echoes the name at length, just
        // its length, mirroring the other provisioning arms.
        FRAME_SET_REGION => {
            match region_admin::handle_set_region(payload) {
                SetRegionOutcome::Apply(v) => {
                    match crate::region_store::save(nvs_partition.clone(), &v.name, v.name_len) {
                        Ok(()) => {
                            log::info!(
                                "prov_server: SET_REGION len={} — persisted (applies to on-air \
                                 emission at next boot)",
                                v.name_len,
                            );
                            send_ok(out)?;
                        }
                        Err(e) => {
                            log::error!("prov_server: SET_REGION — region_store::save failed: {:?}", e);
                            return send_error(out, err::STORAGE_ERROR, b"NVS save failed");
                        }
                    }
                }
                SetRegionOutcome::PrivateUnsupported => {
                    log::warn!(
                        "prov_server: SET_REGION — private ($) region refused (no upstream \
                         private keystore)",
                    );
                    return send_error(
                        out,
                        err::REGION_INVALID,
                        b"private ($) regions are unsupported; use a public region name",
                    );
                }
                SetRegionOutcome::InvalidName(e) => {
                    log::warn!("prov_server: SET_REGION — invalid region name: {:?}", e);
                    return send_error(
                        out,
                        err::REGION_INVALID,
                        b"invalid region name (1-31 chars: '-', '#', digits, 'A' and above)",
                    );
                }
                SetRegionOutcome::DecodeError => {
                    log::warn!("prov_server: SET_REGION decode error");
                    return send_error(out, err::DECODE_ERROR, b"set_region decode error");
                }
            }
        }

        // ── EXPORT_CONFIG ────────────────────────────────────────────────────
        // Read-only/idempotent canonical `.mcbk` stream over the current
        // staging/defaults + device name/region. Never reads the identity seed
        // (only `identity_pubkey` as informational source metadata). Logs
        // lengths/counts only, never backup bytes.
        FRAME_EXPORT_CONFIG => {
            match crate::config_backup_store::build_live_backup_bytes(
                nvs_partition,
                *identity_pubkey,
                &*device_name,
                *device_name_len,
                &*staging,
            ) {
                Ok(mut bytes) => {
                    let total_len = bytes.len() as u16;
                    let content_len = bytes
                        .len()
                        .saturating_sub(firmware_core::config_backup::BACKUP_CRC_LEN);
                    let crc = firmware_core::config_backup::crc32(&bytes[..content_len]);
                    let mut offset = 0usize;
                    let mut chunks = 0usize;
                    for chunk in bytes.chunks(MAX_CONFIG_CHUNK_DATA_LEN) {
                        let mut pbuf = [0u8; MAX_CONFIG_CHUNK_PAYLOAD_LEN];
                        let plen = encode_rsp_config_chunk(offset as u16, chunk, &mut pbuf)
                            .map_err(|e| anyhow!("encode config chunk: {:?}", e))?;
                        send_frame(out, FRAME_RSP_CONFIG_CHUNK, &pbuf[..plen])?;
                        offset += chunk.len();
                        chunks += 1;
                    }
                    let mut dbuf = [0u8; RSP_CONFIG_DONE_PAYLOAD_LEN];
                    let dlen = encode_rsp_config_done(
                        total_len,
                        crc,
                        firmware_core::config_backup::BACKUP_VERSION,
                        &mut dbuf,
                    );
                    send_frame(out, FRAME_RSP_CONFIG_DONE, &dbuf[..dlen])?;
                    for b in &mut bytes {
                        *b = 0;
                    }
                    log::info!(
                        "prov_server: EXPORT_CONFIG — {} bytes in {} chunk(s) (contacts={} channels={} rooms={})",
                        total_len,
                        chunks,
                        staging.contact_count,
                        staging.channel_count,
                        staging.room_count,
                    );
                }
                Err(crate::config_backup_store::LiveBackupError::Invalid(e)) => {
                    log::warn!("prov_server: EXPORT_CONFIG — staging config invalid: {}", e);
                    return send_error(out, err::CONFIG_INVALID, b"config backup invalid");
                }
                Err(crate::config_backup_store::LiveBackupError::Storage(e)) => {
                    log::error!("prov_server: EXPORT_CONFIG — storage read failed: {}", e);
                    return send_error(out, err::STORAGE_ERROR, b"config backup read failed");
                }
            }
        }

        // ── IMPORT_CONFIG_BEGIN / CHUNK / COMMIT / ABORT ────────────────────
        // Same shared pure state machine as admin_server. No flash write
        // before COMMIT; COMMIT writes the canonical backup blob to the NVS
        // journal as the single commit point, replies RSP_OK, drains USB
        // ~250 ms, then returns done so main reboots and boot-apply runs.
        FRAME_IMPORT_CONFIG_BEGIN
        | FRAME_IMPORT_CONFIG_CHUNK
        | FRAME_IMPORT_CONFIG_COMMIT
        | FRAME_IMPORT_CONFIG_ABORT => {
            use firmware_core::config_backup::ImportFrameAction;
            match firmware_core::config_backup::handle_import_frame(import_session, frame_type, payload) {
                ImportFrameAction::ReplyOk => {
                    if frame_type == FRAME_IMPORT_CONFIG_ABORT {
                        log::info!("prov_server: IMPORT_CONFIG ABORT — staging cleared");
                    } else if frame_type == FRAME_IMPORT_CONFIG_BEGIN {
                        log::info!(
                            "prov_server: IMPORT_CONFIG BEGIN — version={} total_len={}",
                            firmware_core::config_backup::BACKUP_VERSION,
                            import_session.expected_total_len(),
                        );
                    } else {
                        log::info!(
                            "prov_server: IMPORT_CONFIG CHUNK — staged={}/{}",
                            import_session.staged_len(),
                            import_session.expected_total_len(),
                        );
                    }
                    send_ok(out)?;
                }
                ImportFrameAction::RejectConfigInvalid => {
                    log::warn!("prov_server: config import rejected (invalid) — session cleared");
                    return send_error(out, err::CONFIG_INVALID, b"config backup invalid");
                }
                ImportFrameAction::RejectConfigSequence => {
                    log::warn!("prov_server: config import rejected (sequence) — session cleared");
                    return send_error(
                        out,
                        err::CONFIG_SEQUENCE,
                        b"config import sequence error",
                    );
                }
                ImportFrameAction::CommitReady {
                    mut canonical,
                    contact_count,
                    channel_count,
                    room_count,
                } => {
                    let journal_res = crate::config_backup_store::write_pending_idempotent(
                        nvs_partition,
                        &canonical,
                    );
                    let bytes_len = canonical.len();
                    for b in &mut canonical {
                        *b = 0;
                    }
                    match journal_res {
                        Ok(wrote) => {
                            import_session.abort();
                            log::info!(
                                "prov_server: IMPORT_CONFIG COMMIT — journal {} ({} bytes; contacts={} channels={} rooms={})",
                                if wrote { "written" } else { "already present" },
                                bytes_len,
                                contact_count,
                                channel_count,
                                room_count,
                            );
                            send_ok(out)?;
                            esp_idf_hal::delay::FreeRtos::delay_ms(250);
                            return Ok(true);
                        }
                        Err(e) => {
                            log::error!(
                                "prov_server: IMPORT_CONFIG journal write failed: {:?}",
                                e
                            );
                            return send_error(out, err::STORAGE_ERROR, b"NVS journal write failed");
                        }
                    }
                }
            }
        }

        // ── COMMIT_PROVISIONING ──────────────────────────────────────────────
        FRAME_COMMIT_PROVISIONING => {
            log::info!("prov_server: COMMIT_PROVISIONING — persisting to NVS");
            match crate::config_store::save_provisioned_config(nvs_partition.clone(), staging) {
                Ok(()) => {
                    send_ok(out)?;
                    // USB-DRAIN GUARD (HIL "commit → 0-byte timeout" fix): send_ok
                    // flushes the RSP_OK into the USB-Serial-JTAG TX ring, but the
                    // bytes still have to be transferred to the host over USB.  The
                    // caller (main.rs) reacts to our `Ok(true)` by calling
                    // `esp_restart()`, and that reset re-enumerates the USB device —
                    // discarding any TX bytes the controller has not yet handed to
                    // the host.  Without this dwell the host's `commit` reliably
                    // times out "accumulated 0 bytes" even though provisioning DID
                    // persist.  250 ms is far longer than a USB micro-frame, so the
                    // 7-byte RSP_OK reaches the host before the reboot.
                    esp_idf_hal::delay::FreeRtos::delay_ms(250);
                    return Ok(true); // caller exits the loop and reboots
                }
                Err(e) => {
                    log::error!("prov_server: NVS save failed: {:?}", e);
                    send_error(out, err::STORAGE_ERROR, b"NVS save failed")?;
                }
            }
        }

        unknown => {
            log::warn!("prov_server: unknown frame type 0x{:02x}", unknown);
            send_error(out, 0xFF, b"unknown frame type")?;
        }
    }
    Ok(false)
}

// ── Response helpers ──────────────────────────────────────────────────────────

fn send_ok(out: &mut impl Write) -> anyhow::Result<()> {
    // Route through send_frame so the RSP_OK shares the same serial-TX lock
    // discipline as every other frame (no separate, unlocked write path).
    send_frame(out, FRAME_RSP_OK, &[])
}

fn send_error(out: &mut impl Write, code: u8, msg: &[u8]) -> anyhow::Result<bool> {
    let mut payload_buf = [0u8; 128];
    let plen = encode_rsp_error(code, msg, &mut payload_buf);
    send_frame(out, FRAME_RSP_ERROR, &payload_buf[..plen])?;
    Ok(false)
}

/// 64-BYTE-MULTIPLE USB-PACKET HAZARD (audited, this mission — see
/// `protocol::provisioning::frame_needs_usb_packet_split`'s doc comment and
/// test module for the full audit and the reachable frame types/inputs that
/// hit it; not the current connect-wedge defect, and NOT device-verified —
/// this crate is xtensa-only and this container has no Xtensa toolchain).
/// Mirrors `admin_server::send_frame`'s identical split: if the encoded
/// frame's total length lands on an exact multiple of the USB full-speed
/// max packet size (64 bytes), the final byte is written (and flushed) as
/// its own separate call so the last USB packet the frame produces is
/// always short.
fn send_frame(out: &mut impl Write, frame_type: u8, payload: &[u8]) -> anyhow::Result<()> {
    let mut frame_buf = [0u8; 512];
    let n = encode_frame(frame_type, payload, &mut frame_buf);
    // Hold the shared serial-TX lock across the whole frame (write + flush): the
    // first-boot UI pump thread logs concurrently on this same USB-Serial-JTAG
    // stdout, so without the lock a log line could interleave mid-frame and
    // corrupt the host's parse — identical mechanism to the post-provisioning
    // admin_server defect. The C logger takes the same lock via the
    // serial_console vprintf hook. No logging inside this section → no nesting.
    let _tx = crate::serial_console::lock_tx();
    if frame_needs_usb_packet_split(n) {
        out.write_all(&frame_buf[..n - 1]).map_err(|e| anyhow!("stdout write: {}", e))?;
        out.flush().map_err(|e| anyhow!("stdout flush: {}", e))?;
        out.write_all(&frame_buf[n - 1..n]).map_err(|e| anyhow!("stdout write: {}", e))?;
        out.flush().map_err(|e| anyhow!("stdout flush: {}", e))?;
    } else {
        out.write_all(&frame_buf[..n]).map_err(|e| anyhow!("stdout write: {}", e))?;
        out.flush().map_err(|e| anyhow!("stdout flush: {}", e))?;
    }
    Ok(())
}

// ── Frame synchronisation ─────────────────────────────────────────────────────

/// Return the index of the first byte in `buf` that could be the start of a
/// `PROV_MAGIC` sequence.  Returns `buf.len()` if no candidate start is found.
fn find_magic_start(buf: &[u8]) -> usize {
    let m0 = PROV_MAGIC[0];
    let m1 = PROV_MAGIC[1];
    for i in 0..buf.len() {
        if buf[i] == m0 {
            if i + 1 < buf.len() {
                if buf[i + 1] == m1 {
                    return i;
                }
                // This 0x4D is not part of MAGIC — keep scanning.
            } else {
                return i; // MAGIC[0] at end — can't discard yet
            }
        }
    }
    buf.len()
}
