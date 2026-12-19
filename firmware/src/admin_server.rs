// SPDX-License-Identifier: GPL-3.0-only
//! Post-provisioning admin USB-serial server.
//!
//! Runs as a background thread after the device is provisioned.  Handles
//! admin requests that arrive over USB-JTAG serial at runtime — history
//! export, status/identity/contact/channel queries, and runtime edits to the
//! provisioned contact/channel set.  The PIN-gated on-device menu (`pin_menu`)
//! handles on-device toggles without a laptop; this server handles
//! laptop-originated requests.
//!
//! # Protocol
//!
//! Identical framing to the provisioning wire format (ADR-0002): MAGIC(2) +
//! type(1) + len_lo(1) + len_hi(1) + payload(N) + CRC16(2).
//!
//! # Frame types handled
//!
//! | Frame type              | Direction   | Action |
//! |-------------------------|-------------|--------|
//! | `FRAME_QUERY_STATUS`    | host→device | reply `RSP_STATUS` (provisioned) + `RSP_IDENTITY` |
//! | `FRAME_QUERY_CONTACTS`  | host→device | stream `RSP_CONTACT` per contact, then `RSP_CONTACTS_DONE` |
//! | `FRAME_QUERY_CHANNELS`  | host→device | stream `RSP_CHANNEL` per channel, then `RSP_CHANNELS_DONE` |
//! | `FRAME_ADD_CONTACT`     | host→device | append contact, persist to NVS, reply `RSP_OK` / `RSP_ERROR` |
//! | `FRAME_UPDATE_CONTACT`  | host→device | update an existing contact's telemetry and/or display name in place (all other fields preserved), persist to NVS (skipped when unchanged), apply a telemetry change live to the shared `PolicyFilter`, reply `RSP_OK` / `RSP_ERROR` |
//! | `FRAME_DEL_CONTACT`     | host→device | remove contact, persist to NVS, reply `RSP_OK` / `RSP_ERROR` |
//! | `FRAME_ADD_CHANNEL`     | host→device | upsert channel by secret (known key updates in place, new key appends), persist to NVS, reply `RSP_OK` / `RSP_ERROR` |
//! | `FRAME_UPDATE_CHANNEL`  | host→device | rename an existing channel by full secret in place (key/key_len/default preserved), persist to NVS (skipped when unchanged), reply `RSP_OK` / `RSP_ERROR` |
//! | `FRAME_DEL_CHANNEL`     | host→device | remove channel, persist to NVS, reply `RSP_OK` / `RSP_ERROR` |
//! | `FRAME_QUERY_ROOMS`     | host→device | stream `RSP_ROOM` per configured room-server contact, then `RSP_ROOMS_DONE` |
//! | `FRAME_ADD_ROOM`        | host→device | upsert a room-server contact (`role = ROLE_ROOM`) by pubkey plus its `RoomExtra` (guest password, fresh session state), erase its dedicated session-store blob (a re-add is a full replace — FINDING D), persist to NVS, reply `RSP_OK` / `RSP_ERROR` |
//! | `FRAME_UPDATE_ROOM`     | host→device | rename an existing room-server contact by pubkey in place (role, guest password, session extras preserved), persist to NVS (skipped when unchanged), reply `RSP_OK` / `RSP_ERROR` |
//! | `FRAME_DEL_ROOM`        | host→device | remove a room-server contact AND its `RoomExtra`, erase its dedicated session-store blob (FINDING D), persist to NVS, reply `RSP_OK` / `RSP_ERROR` — the dispatcher's live `room_runtime` entry is pruned only on the NEXT REBOOT (FINDING E, reboot-required MVP, mirrors `FRAME_CLEAR_HISTORY`'s posture) |
//! | `FRAME_SET_NOTIF_DEFAULTS`| host→device | update notif defaults, persist to NVS (skipped when unchanged), reply `RSP_OK` / `RSP_ERROR` |
//! | `FRAME_QUERY_NOTIF_DEFAULTS`| host→device | reply `RSP_NOTIF_DEFAULTS` with the CURRENT `visual`/`audible` pair, read from the same `ProvisionedConfig::notif_defaults` field `SET_NOTIF_DEFAULTS` writes above (so a value written in this session reads back identically) |
//! | `FRAME_SET_PIN`         | host→device | set/reset PIN, persist to NVS (skipped when unchanged), reply `RSP_OK` / `RSP_ERROR` |
//! | `FRAME_SET_DEVICE_NAME` | host→device | set device display name, persist to identity store (skipped when unchanged), reply `RSP_OK` / `RSP_ERROR` |
//! | `FRAME_COMMIT_PROVISIONING`| host→device | re-persist live config **unconditionally**, reply `RSP_OK` (no reboot) |
//! | `FRAME_EXPORT_HISTORY`  | host→device | stream all history entries, then send DONE; `RSP_ERROR(STORAGE_ERROR)` instead if the history store is absent or unreadable |
//! | `FRAME_CLEAR_HISTORY`   | host→device | erase ALL persisted conversation history (every DM + channel, both directions), reply `RSP_OK` / `RSP_ERROR` — flash effect immediate, UI in-memory state needs a reboot to reflect it (see handler doc comment) |
//! | `FRAME_QUERY_ADVERT`    | host→device | build + sign this device's self-advert card, reply `RSP_ADVERT` with the raw card bytes — written straight to this serial reply, **never** enqueued onto `txq`/the radio dispatcher (see handler doc comment) |
//! | `FRAME_QUERY_LOCK`      | host→device | reply `RSP_LOCK` with the CURRENT `lock_flags`/`lock_timeout_s` (read fresh from `mc_rts` every call — the on-device admin menu can change them without going through this thread) and whether a screen-lock PIN is stored (`mc_lock`) |
//! | `FRAME_QUERY_REGION`    | host→device | reply `RSP_REGION` with the region name read fresh from the dedicated `mc_region` store (`name_len == 0` ⇒ no region configured), or `RSP_ERROR(REGION_INVALID)` if the stored name cannot be keyed |
//! | `FRAME_QUERY_DEVICE_INFO`| host→device | reply `RSP_DEVICE_INFO` with this build's board slug (the same string the image carries in `esp_app_desc.version`), device-info protocol version and capability flags — the provisioned half of the pair whose unprovisioned half lives in `provisioning_server.rs` |
//! | `FRAME_SET_REGION`      | host→device | set/clear the MeshCore region name in the dedicated `mc_region` store (immediate persist, `name_len == 0` clears, skipped when unchanged), reply `RSP_OK` / `RSP_ERROR` — takes effect on air at the NEXT BOOT (the emission scope is a boot-time snapshot) |
//! | `FRAME_SET_LOCK_PIN`    | host→device | set/reset the screen-lock PIN (distinct from the admin PIN above), persist to the dedicated `mc_lock` NVS store (skipped when unchanged), forward `UiEvent::LockPinChanged` to the UI thread so it takes effect live rather than only at next boot, reply `RSP_OK` / `RSP_ERROR` |
//! | `FRAME_SET_LOCK_CONFIG` | host→device | forward the new enable-flags/timeout to the UI thread as `UiEvent::LockConfigChanged` over the cloned `evt_tx` — **not** persisted by this thread (the `mc_rts` single-writer invariant, see this file's own module doc below); `RSP_OK` means "accepted and forwarded," not "persisted". An ENABLE bit is refused with `RSP_ERROR(LOCK_PIN_REQUIRED)` when no screen-lock PIN is stored — the lockout fence; `--disable` (no enable bit) is always forwarded, including from the inconsistent state |
//!
//! `QUERY_STATUS` is the host CLI's connect-and-verify command (`meshcadet
//! status` / `identity`).  The unprovisioned [`provisioning_server`] answers it
//! during first-boot provisioning; once the device is provisioned that server
//! is gone and `admin_server` is the only runtime serial handler, so it must
//! answer `QUERY_STATUS` too — otherwise `meshcadet status` against a
//! provisioned device hangs until the host's retry deadline expires.
//!
//! The same reasoning applies to every other host CLI command.  Earlier this
//! server held a *read-only boot snapshot* of the contact/channel set and
//! answered only the `QUERY_*` frames; the edit frames (`ADD_CHANNEL`,
//! `DEL_CHANNEL`, `ADD_CONTACT`, `DEL_CONTACT`) fell through to the
//! unknown-frame arm (logged at `debug`, no reply emitted), so e.g. `meshcadet
//! add-channel` against a provisioned device hung until the host's retry
//! deadline expired.  Because the snapshot was immutable, runtime edits were
//! also invisible — `list-channels` could not reflect anything the host added.
//!
//! This server now owns the loaded [`ProvisionedConfig`] as the single mutable
//! source of truth plus an NVS partition handle.  The `QUERY_*` replies read it
//! and the edit frames mutate it and persist the whole config blob back to NVS
//! (`config_store::save_provisioned_config`) — so `QUERY_STATUS` counts and the
//! `QUERY_CONTACTS` / `QUERY_CHANNELS` streams stay consistent by construction,
//! and an added channel appears in the very next `list-channels`.  The channel
//! `secret` is held in this thread's memory (as in the config) but never enters
//! a response: only the on-air `channel_hash` is encoded into `RSP_CHANNEL`.
//!
//! Runtime edits persist to NVS immediately (no separate commit/reboot, unlike
//! first-boot provisioning).  The live radio loop continues to use the
//! channel/contact set captured at boot for allowlisting/channels/names;
//! persisted edits there take full effect on the next boot (ADR-0019
//! §Consequences). The ONE exception is contact telemetry: `UPDATE_CONTACT`
//! also updates the shared `PolicyFilter` (`main.rs`'s `static POLICY`) before
//! replying `RSP_OK`, so the telemetry gate changes immediately for existing
//! contacts without a reboot (the same live-update goal as
//! `FRAME_SET_LOCK_CONFIG`'s UI forward, without moving the allowlist itself).
//!
//! # Idempotent `SET_*` persistence
//!
//! Every persisting `SET_*` arm compares the incoming value with the current
//! one first (`firmware_core::admin_set`) and skips the NVS write when nothing
//! would change, logging the no-op.  The reply is `RSP_OK` either way: the
//! protocol contract stays "the requested state is durable", so the host
//! cannot (and must not need to) distinguish a redundant request from a real
//! write.  This exists because a *retrying* host — the web page retried one
//! mutating frame five times in a single history-export field capture — would
//! otherwise turn every retry into a whole-blob flash write.  `COMMIT_PROVISIONING`
//! is the deliberate exception (see its arm): commit is an explicit
//! "re-persist the live config" request, not an idempotent setter.
//!
//! # The `mc_rts` single-writer invariant (screen-lock plan D2)
//!
//! **This thread must never write the `mc_rts` (`runtime_settings_store`)
//! namespace.** That store's sole writer is the UI thread — see
//! `runtime_settings_store.rs`'s module doc for the read-modify-write race a
//! second writer would open. `FRAME_SET_LOCK_CONFIG` therefore does not call
//! `runtime_settings_store::save` (or touch `pin_menu::RuntimeSettings` at
//! all) the way `FRAME_SET_NOTIF_DEFAULTS`/`FRAME_SET_PIN` mutate and persist
//! `ProvisionedConfig` above; it forwards the new value to the UI thread as a
//! `UiEvent::LockConfigChanged` instead, over the `evt_tx` clone this
//! thread's `run()` is spawned with (`main.rs`'s admin_server spawn site —
//! `SyncSender` is `Clone`, constructed well before that spawn). This is
//! what makes "lock enable/timeout configurable from all three surfaces
//! (on-device admin menu, web provisioner, host CLI)" possible without
//! reopening `mc_rts`'s config-ownership split
//! (`checklists/meshcadet-firmware-dispatcher-stateful-feature.md`'s last
//! item).
//!
//! Reads of `mc_rts` (`FRAME_QUERY_LOCK`, below) are unrestricted — the
//! invariant is about writes, not reads.
//!
//! # Undecodable host RX is observable, not silent
//!
//! Every byte the frame loop discards without producing a frame — leading
//! non-magic bytes during resync, a bad CRC/magic candidate, an oversized
//! length, or a partial frame dropped when the RX buffer fills — is fed to
//! `firmware_core::serial_rx::UndecodableRxWindow`. The first event logs
//! immediately; subsequent events are aggregated and summarised at most once
//! per `UNDECODABLE_RX_LOG_INTERVAL_MS` with the discarded byte/event counts
//! and the leading bytes of the first candidate. Channel-secret frames are
//! redacted (`firmware_core::prov_diag`). This is deliberately rate-limited:
//! a desynced stream otherwise produces one warning per discarded byte, and
//! the previous per-error warning had no byte context at all.

use std::io::Write;
use std::sync::mpsc::SyncSender;

use anyhow::anyhow;
use esp_idf_svc::nvs::{EspNvsPartition, NvsDefault};

use protocol::channel_hash_var;
use protocol::provisioning::{
    FRAME_ADD_CHANNEL, FRAME_ADD_CONTACT, FRAME_ADD_ROOM, FRAME_CLEAR_HISTORY,
    FRAME_COMMIT_PROVISIONING, FRAME_DEL_CHANNEL, FRAME_DEL_CONTACT, FRAME_DEL_ROOM,
    FRAME_UPDATE_CHANNEL, FRAME_UPDATE_CONTACT, FRAME_UPDATE_ROOM,
    FRAME_EXPORT_HISTORY, FRAME_QUERY_ADVERT, FRAME_QUERY_CHANNELS, FRAME_QUERY_CONTACTS,
    FRAME_QUERY_DEVICE_INFO, FRAME_QUERY_LOCK, FRAME_QUERY_NOTIF_DEFAULTS, FRAME_QUERY_REGION,
    FRAME_QUERY_ROOMS, FRAME_QUERY_STATUS,
    FRAME_RSP_ADVERT, FRAME_RSP_CHANNEL, FRAME_RSP_CHANNELS_DONE, FRAME_RSP_CONTACT,
    FRAME_RSP_CONTACTS_DONE, FRAME_RSP_DEVICE_INFO, FRAME_RSP_ERROR, FRAME_RSP_HISTORY_DONE,
    FRAME_RSP_HISTORY_ENTRY, FRAME_RSP_IDENTITY, FRAME_RSP_LOCK, FRAME_RSP_NOTIF_DEFAULTS,
    FRAME_RSP_OK, FRAME_RSP_REGION,
    FRAME_RSP_STATUS, FRAME_SET_DEVICE_NAME, FRAME_SET_LOCK_CONFIG, FRAME_SET_LOCK_PIN,
    FRAME_SET_NOTIF_DEFAULTS, FRAME_SET_PIN, FRAME_SET_REGION,
    FRAME_OVERHEAD, FRAME_EXPORT_CONFIG, FRAME_IMPORT_CONFIG_ABORT, FRAME_IMPORT_CONFIG_BEGIN,
    FRAME_IMPORT_CONFIG_CHUNK, FRAME_IMPORT_CONFIG_COMMIT, FRAME_RSP_CONFIG_CHUNK,
    FRAME_RSP_CONFIG_DONE, LOCK_PIN_LEN, LOCK_SCREEN_ENABLE, MAX_CONFIG_CHUNK_DATA_LEN,
    MAX_CONFIG_CHUNK_PAYLOAD_LEN, MAX_NAME_LEN, MAX_REGION_NAME_LEN, PROV_MAGIC, ProvError,
    RSP_CONFIG_DONE_PAYLOAD_LEN, RSP_DEVICE_INFO_PAYLOAD_LEN, RspLockPayload, RspStatusPayload,
    decode_add_channel, decode_add_contact, decode_del_channel, decode_del_contact, decode_frame,
    decode_set_device_name, decode_set_lock_config, decode_set_lock_pin, decode_set_notif_defaults,
    decode_set_pin,
    encode_frame, encode_rsp_channel, encode_rsp_config_chunk, encode_rsp_config_done,
    encode_rsp_contact, encode_rsp_error, encode_rsp_identity, encode_rsp_lock, encode_rsp_status,
    frame_needs_usb_packet_split,
};
use protocol::{
    encode_rsp_history_entry, Identity, PolicyFilter, MAX_ADVERT_CARD_LEN,
    MAX_RSP_HISTORY_ENTRY_PAYLOAD,
};

use firmware_core::admin_set;
use firmware_core::device_info;
use firmware_core::history_admin::{self, ExportOutcome};
use firmware_core::notif_admin;
use firmware_core::region_admin::{self, QueryRegionOutcome, SetRegionOutcome};
use firmware_core::room_admin::{self, AddRoomOutcome, DelRoomOutcome};
use firmware_core::update_admin::{
    self, UpdateChannelOutcome, UpdateContactOutcome, UpdateRoomOutcome,
};
use firmware_core::ui::ui_task_boundary::send_or_count;

use crate::advert_ts_store;
use crate::config_store::{
    Channel, ChannelListFull, ChannelNotFound, ChannelUpsert, Contact, ContactListFull,
    ContactUpsert, NotifDefaults, ProvisionedConfig, ROLE_CHAT,
};
use crate::history_store::HistoryStore;
use crate::room_session;
use crate::ui::UiEvent;

/// Frame receive buffer.  Sized to match `provisioning_server` (512 B) so the
/// largest host command frame always fits: an `ADD_CONTACT` / `ADD_CHANNEL`
/// with a full `MAX_NAME_LEN` name is up to 74 bytes, and the host's retry
/// logic can burst several command frames into the USB-JTAG ring before this
/// thread next polls.  The previous 64-byte buffer could not hold a long-name
/// edit frame (it would forever decode as `TruncatedFrame`, hanging that
/// command) nor absorb a retry burst without spanning frame boundaries
/// awkwardly — a latent desync source under the host's 500 ms retry cadence.
const RX_BUF_LEN: usize = 512;

/// This thread's stack budget in bytes — must track `main.rs`'s
/// `admin_server` spawn-site `.stack_size(...)` call exactly; see that call's
/// doc comment for the sizing rationale (raised from 12288 to 24576,
/// `admin-server-stack-overflow-fix` mission). Module-level (not local to
/// [`run`]) so [`handle_frame`]'s `FRAME_QUERY_ADVERT` arm can also log an
/// in-handler HWM sample — the exact path whose worst case (an Ed25519 sign
/// plus two NVS round-trips) was invisible to `run`'s own two sample sites,
/// which can only ever fire before or after a frame's own handling, never
/// during it.
const ADMIN_SERVER_STACK_B: u32 = 24576;

/// Application error codes sent in `RspError.error_code`.  Mirrors the
/// `provisioning_server` codes so the host sees identical errors in either state.
mod err {
    pub const CONTACT_LIST_FULL: u8 = 0x01;
    pub const CHANNEL_LIST_FULL: u8 = 0x02;
    pub const CONTACT_NOT_FOUND: u8 = 0x03;
    pub const CHANNEL_NOT_FOUND: u8 = 0x04;
    pub const DECODE_ERROR: u8      = 0x05;
    pub const STORAGE_ERROR: u8     = 0x06;
    /// `FRAME_SET_LOCK_CONFIG` decoded fine but could not be forwarded to the
    /// UI thread (the `UiEvent` queue was full or the UI thread is gone) —
    /// distinct from `STORAGE_ERROR` because nothing was written to NVS
    /// either way; see that handler's doc for the ack-asymmetry this exists
    /// to preserve (`RSP_OK` must mean "accepted and forwarded," never a
    /// silently swallowed forward failure).
    pub const FORWARD_ERROR: u8     = 0x07;
    /// `FRAME_SET_REGION` carried a name the device will not key (over 31
    /// bytes, a byte outside upstream's set, or a leading `$` private
    /// region), or `FRAME_QUERY_REGION` found a stored name that cannot be
    /// keyed — the fail-closed state ADR-0015 D4 requires be *visible* rather
    /// than silently degraded to unscoped emission. Same code as
    /// `provisioning_server`'s, so the host sees one error either way.
    pub const REGION_INVALID: u8    = 0x08;
    /// `FRAME_SET_LOCK_CONFIG` asked to set the screen-lock ENABLE bit, but no
    /// screen-lock PIN is stored (`mc_lock`'s length is 0). The lock screen
    /// verifies against that PIN and the admin PIN deliberately does not
    /// unlock it, so this combination would boot to an unsatisfiable lock
    /// screen — the field lockout this fence exists to make unreachable from
    /// the host/provisioner path too. `--disable`/`lock_flags = 0` is never
    /// refused; it is the recovery direction.
    pub const LOCK_PIN_REQUIRED: u8 = 0x09;
    /// An internal invariant failed while building a reply the host asked for
    /// (e.g. the compile-time board slug does not fit the device-info field).
    /// A build defect, not a bad request — reported so the host degrades
    /// cleanly instead of seeing a silent timeout. Same code as
    /// `provisioning_server`'s.
    pub const INTERNAL: u8          = 0x0A;
    /// Config import/export: malformed/unsupported backup data (shared code).
    pub const CONFIG_INVALID: u8 = protocol::provisioning::ERR_CONFIG_INVALID;
    /// Config import/export: import frame out of sequence / incomplete (shared code).
    pub const CONFIG_SEQUENCE: u8 = protocol::provisioning::ERR_CONFIG_SEQUENCE;
}

/// Entry point for the admin server thread.
///
/// Loops forever reading frames from stdin and responding over stdout.
/// Intended to be spawned via `std::thread::Builder::new().stack_size(12288).spawn(...)`
/// — see `main.rs`'s actual spawn site (the `admin_server` thread) for the
/// full 8 KiB → 12 KiB sizing history; this doc previously said `8192`, stale
/// since that bump.
///
/// `history` must be the shared global `HISTORY` mutex so that export reads
/// are mutually excluded with main-thread appends (module-level mutex discipline).
///
/// `identity` is the device's own Ed25519 identity (public key, returned in
/// the `QUERY_STATUS` / `RSP_IDENTITY` replies; the seed, used to sign the
/// `QUERY_ADVERT` self-advert card — this thread needs the whole `Identity`,
/// not just the pubkey, for that reason). It is a `Clone` of the one
/// `main.rs` holds; the seed staying in two in-memory copies is no wider an
/// exposure than the existing single-thread copy (never leaves the device
/// over any interface — see `identity_store.rs`'s doc).
///
/// `config` is the provisioned config loaded at boot — the single mutable
/// source of truth for the `QUERY_*` replies and the `ADD_*` / `DEL_*` edits.
/// It is moved into the thread; runtime edits mutate it and persist the whole
/// blob back to `nvs_partition`. `Box`ed rather than held inline: at ~3.5 KiB
/// (`size_of::<ProvisionedConfig>()`, dominated by `room_extras:
/// [RoomExtra; MAX_CONTACTS]`) an inline copy resident for this thread's
/// entire lifetime — on top of the transient ~3.5 KiB `save_provisioned_config`
/// blob buffer allocated on every persist — was the root cause of a boot-time
/// stack overflow in this task (see the `boot-pthread-stack-overflow-fix`
/// mission); the doc comment at this fn's `stack_size` call site had
/// (incorrectly) budgeted the struct at ~1.6 KiB, half its real size.
///
/// `gps_status` is the shared GPS status snapshot the main thread refreshes
/// every dispatcher-loop iteration (same cross-thread mutex pattern as
/// `history`) — read here to answer `QUERY_STATUS` with live fix / clock-sync
/// fields.
///
/// `battery_status` is the shared battery status snapshot (charge percentage +
/// charging state), refreshed the same way as `gps_status` — read here so
/// `QUERY_STATUS` reports the same battery reading the radio telemetry
/// RESPONSE and the admin-menu screen show (single shared source; see
/// `battery` module docs).
///
/// `policy` is the shared runtime `PolicyFilter` (`main.rs`'s `static
/// POLICY`). `FRAME_UPDATE_CONTACT` updates an existing contact's telemetry
/// flag here under the same mutex the dispatcher loop consults, so the gate
/// changes before `RSP_OK` goes back to the host (no reboot).
///
/// `evt_tx` is a clone of the dispatcher/UI event channel (ADR-0012 D3),
/// constructed by `main.rs` well before this thread is spawned —
/// `FRAME_SET_LOCK_CONFIG` forwards a `UiEvent::LockConfigChanged` over it
/// rather than writing `mc_rts` directly (see this module's doc for the
/// single-writer invariant this exists to preserve), and `FRAME_SET_LOCK_PIN`
/// forwards a `UiEvent::LockPinChanged` over it so a live lock-PIN write
/// takes effect immediately rather than only at the next boot (see that
/// handler's doc comment).
pub fn run(
    history: &'static std::sync::Mutex<Option<HistoryStore>>,
    gps_status: &'static std::sync::Mutex<crate::gps::GpsStatus>,
    battery_status: &'static std::sync::Mutex<crate::battery::BatteryStatus>,
    policy: &'static std::sync::Mutex<PolicyFilter>,
    identity: Identity,
    mut config: Box<ProvisionedConfig>,
    nvs_partition: EspNvsPartition<NvsDefault>,
    evt_tx: SyncSender<UiEvent>,
) -> bool {
    // Device display name lives in the identity store (`mc_id`/`name`), not
    // the provisioned config blob — see identity_store.rs doc comment. Load
    // whatever is already persisted (possibly set during first-boot
    // provisioning, or empty) so QUERY_STATUS reflects it, and keep it in
    // sync in-thread as SET_DEVICE_NAME arrives.
    let (mut device_name, mut device_name_len) =
        crate::identity_store::load_name(nvs_partition.clone()).unwrap_or_else(|e| {
            log::warn!("admin_server: identity_store::load_name failed: {:?} — starting unnamed", e);
            ([0u8; MAX_NAME_LEN], 0)
        });

    let mut rx_buf = [0u8; RX_BUF_LEN];
    let mut rx_len = 0usize;
    let mut stdout_ = std::io::stdout();
    let mut import_session = firmware_core::config_backup::ConfigImportSession::new();
    // Count of `UiEvent::LockConfigChanged`/`UiEvent::LockPinChanged`
    // forwards dropped because the UI event queue was full/disconnected
    // (`send_or_count`, ADR-0012 C2) — this thread's own local counter,
    // distinct from `main.rs`'s dispatcher-loop `evt_dropped` (a different
    // thread, a different channel-degradation budget). Logged inline on
    // every drop (`FRAME_SET_LOCK_CONFIG`/`FRAME_SET_LOCK_PIN`'s arms), not
    // just periodically — a host-initiated config write is rare enough that
    // a drop is worth surfacing immediately, unlike the high-frequency
    // per-tick pushes `main.rs` batches into a periodic log line.
    let mut evt_dropped: u32 = 0;

    // Rate-limited window for host bytes that arrive but never decode to a
    // valid frame (bad CRC/magic, an oversized length, or a partial frame
    // dropped when the RX buffer fills). Without this, a desynced or
    // truncated inbound stream is discarded silently — the symptom that made
    // the pre-driver RX latch look like "the device ignores us". See
    // `firmware_core::serial_rx`'s module doc for the reporting contract.
    let mut undecodable_rx = firmware_core::serial_rx::UndecodableRxWindow::new();

    // Stack HWM immediately after setup, before the frame loop — the exact
    // point an on-hardware boot crashed as a `pthread`-task stack overflow
    // (see `main.rs`'s `admin_server` spawn site and the
    // `boot-pthread-stack-overflow-fix` mission). Unconditional (not gated on
    // a periodic timer, unlike `main.rs`'s 30 s sample): a stack overflow
    // reboots the task before any later tick could fire, so this is the
    // sample most likely to ever get logged if headroom regresses again.
    // See the module-level `ADMIN_SERVER_STACK_B` doc comment for why a THIRD
    // sample site was needed (`FRAME_QUERY_ADVERT`'s own arm, below).
    crate::log_thread_stack_hwm("admin_server", ADMIN_SERVER_STACK_B);

    loop {
        // ── Read more bytes ──────────────────────────────────────────────────
        // Bypass VFS line discipline: binary admin-server frames carry no
        // newline, so std::io::stdin() would never deliver them.  Read directly
        // from the driver ring buffer instead (ticks_to_wait = 0, non-blocking).
        if rx_len < RX_BUF_LEN {
            let slice = &mut rx_buf[rx_len..];
            // SAFETY: driver installed at boot in main.rs before this thread.
            let n_signed = unsafe {
                esp_idf_svc::sys::usb_serial_jtag_read_bytes(
                    slice.as_mut_ptr() as *mut core::ffi::c_void,
                    slice.len() as u32,
                    0, // non-blocking
                )
            };
            if n_signed <= 0 {
                esp_idf_hal::delay::FreeRtos::delay_ms(50);
                continue;
            }
            rx_len += n_signed as usize;
        }

        // ── Frame synchronisation ────────────────────────────────────────────
        let sync = find_magic_start(&rx_buf[..rx_len]);
        if sync > 0 {
            log_undecodable_rx(&mut undecodable_rx, sync as u32, &rx_buf[..sync]);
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
            log_undecodable_rx(&mut undecodable_rx, 1, &rx_buf[..rx_len]);
            log::debug!("admin_server: oversized plen in candidate frame — resyncing");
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
                let frame_len = FRAME_OVERHEAD + payload_len;

                // Copy payload before shifting buffer.
                let mut payload_copy = [0u8; 256];
                let copy_len = payload_len.min(payload_copy.len());
                payload_copy[..copy_len].copy_from_slice(&payload[..copy_len]);

                // Consume the frame from rx_buf.
                rx_buf.copy_within(frame_len..rx_len, 0);
                rx_len -= frame_len;

                let mut done = false;
                if let Err(e) = handle_frame(
                    frame_type,
                    &payload_copy[..copy_len],
                    history,
                    gps_status,
                    battery_status,
                    policy,
                    &identity,
                    &mut config,
                    &nvs_partition,
                    &mut device_name,
                    &mut device_name_len,
                    &evt_tx,
                    &mut evt_dropped,
                    &mut import_session,
                    &mut done,
                    &mut stdout_,
                ) {
                    log::warn!("admin_server: handle_frame error: {}", e);
                }
                if done {
                    return true;
                }
                // Every handled frame's own call depth (`handle_frame` →
                // `handle_add_room`/`handle_del_room`/… → `persist_or_rollback`/
                // `persist_setting` → `save_provisioned_config`) is the other
                // place real HIL headroom matters — sampled here rather than
                // only once at startup so an edit-triggered regression is
                // caught too, not just the boot-time baseline logged above.
                crate::log_thread_stack_hwm("admin_server", ADMIN_SERVER_STACK_B);
            }
            Err(ProvError::TruncatedFrame) => {
                // Not enough bytes yet — wait for more, UNLESS the buffer is
                // already full with no valid frame in hand. Shared with
                // `provisioning_server::run`'s identical arm via
                // `firmware_core::rx_loop_guard::flush_if_rx_buffer_full` —
                // see that function's doc comment for the real hazard this
                // defends against (a host-sent oversized/desynced frame) and
                // why "boot-time log noise" is NOT the mechanism (retracted:
                // this device's own log output has no path back into its own
                // RX buffer). This used to be a second hand-rolled copy of
                // the same comparison that silently drifted out of parity
                // with the sibling loop — hence the shared call instead of
                // a third hand transcription.
                let buffered = rx_len;
                if firmware_core::rx_loop_guard::flush_if_rx_buffer_full(&mut rx_len, RX_BUF_LEN) {
                    // The flush is a partial frame being dropped — feed the
                    // discarded bytes to the same rate-limited warning as a
                    // bad CRC instead of leaving it silent.
                    log_undecodable_rx(&mut undecodable_rx, buffered as u32, &rx_buf[..buffered]);
                    log::debug!("admin_server: RX buffer full with no valid frame — flushing");
                }
            }
            Err(e) => {
                // Bad CRC or magic mismatch.  Discard the first byte and resync.
                log::debug!("admin_server: frame decode error: {:?}", e);
                log_undecodable_rx(&mut undecodable_rx, 1, &rx_buf[..rx_len]);
                if rx_len > 0 {
                    rx_buf.copy_within(1..rx_len, 0);
                    rx_len -= 1;
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_frame(
    frame_type: u8,
    payload: &[u8],
    history: &std::sync::Mutex<Option<HistoryStore>>,
    gps_status: &std::sync::Mutex<crate::gps::GpsStatus>,
    battery_status: &std::sync::Mutex<crate::battery::BatteryStatus>,
    policy: &std::sync::Mutex<PolicyFilter>,
    identity: &Identity,
    config: &mut ProvisionedConfig,
    nvs_partition: &EspNvsPartition<NvsDefault>,
    device_name: &mut [u8; MAX_NAME_LEN],
    device_name_len: &mut u8,
    evt_tx: &SyncSender<UiEvent>,
    evt_dropped: &mut u32,
    import_session: &mut firmware_core::config_backup::ConfigImportSession,
    done: &mut bool,
    out: &mut impl Write,
) -> anyhow::Result<()> {
    match frame_type {
        // ── QUERY_STATUS ─────────────────────────────────────────────────────
        // The host CLI's connect-and-verify command.  Mirror the provisioning
        // server's two-frame reply (RSP_STATUS then RSP_IDENTITY) so that the
        // host's `Session::query_status` — which consumes both frames — works
        // identically against a provisioned device.  `provisioned` is `true`
        // here by construction: admin_server only runs after the provisioned
        // gate in main.rs.  The counts read the live config so they match the
        // QUERY_CONTACTS / QUERY_CHANNELS streams below.
        FRAME_QUERY_STATUS => {
            log::info!(
                "admin_server: QUERY_STATUS — provisioned contacts={} channels={}",
                config.contact_count, config.channel_count
            );
            // Poisoned-mutex fallback: a panic elsewhere while holding the
            // lock must not hang QUERY_STATUS forever — report "never" (no
            // fix / not synced) rather than propagating the poison here.
            let gps = gps_status.lock().map(|g| *g).unwrap_or_else(|e| *e.into_inner());
            // Same poisoned-mutex fallback for battery: report "unknown"
            // (0%, not charging) rather than propagating the poison.
            let battery = battery_status.lock().map(|b| *b).unwrap_or_else(|e| *e.into_inner());
            // `battery.level` is already the DISPLAYED (boot-settled-gated)
            // bucket `BatteryDriver::status()` computes — see
            // `firmware_core::battery::battery_level_to_wire`'s doc for why
            // this derives `battery_confirmed` from `level` rather than
            // reusing `battery.confirmed` (the NVS-trust latch).
            let (battery_level, battery_confirmed) =
                crate::battery::battery_level_to_wire(battery.level);
            let status = RspStatusPayload {
                provisioned: true,
                pubkey: identity.pubkey,
                contact_count: config.contact_count,
                channel_count: config.channel_count,
                gps_has_fix: gps.has_fix,
                gps_lat_e7: gps.lat_e7,
                gps_lon_e7: gps.lon_e7,
                gps_fix_age_secs: gps.fix_age_secs,
                gps_clock_synced: gps.clock_synced,
                gps_clock_sync_age_secs: gps.clock_sync_age_secs,
                battery_percent: battery.percent,
                battery_charging: battery.charging,
                battery_raw_mv: crate::battery::clamp_raw_mv_for_wire(battery.raw_mv),
                battery_held_raw_mv: crate::battery::clamp_raw_mv_for_wire(battery.held_raw_mv),
                battery_level,
                battery_confirmed,
            };
            let mut pbuf = [0u8; 64];
            let plen = encode_rsp_status(&status, &mut pbuf);
            send_frame(out, FRAME_RSP_STATUS, &pbuf[..plen])?;

            let mut ibuf = [0u8; 64];
            let ilen = encode_rsp_identity(
                &identity.pubkey,
                &device_name[..*device_name_len as usize],
                &mut ibuf,
            );
            send_frame(out, FRAME_RSP_IDENTITY, &ibuf[..ilen])?;
        }
        // ── QUERY_ADVERT ─────────────────────────────────────────────────────
        // Build + sign this device's self-advert "biz card" and reply
        // RSP_ADVERT with the raw card bytes — the host/browser-side
        // provisioner UI's "share my card" action.
        //
        // GUARD (non-negotiable, campaign-wide): the card is built by
        // `firmware_core::advert::handle_query_advert`, a pure function whose
        // signature has no `TxQueue` / dispatcher / radio parameter anywhere
        // in its call graph, and its result goes straight into `send_frame`
        // below (the provisioning serial writer) — this handler never
        // touches `txq`, the dispatcher, or any radio path, structurally,
        // not just by convention.
        //
        // Timestamp: this handler runs on the USB-only, host-driven
        // provisioning path (see the GUARD above) with no dependence on GPS
        // or the GPS shield's own battery-backed RTC, so `identity`'s card
        // cannot use `main.rs`'s `tx_epoch_base` (a per-boot `esp_random()`
        // value, rebased onto GPS wall-clock time only once/if `gps` syncs —
        // useless here either way, see `firmware_core::advert` module docs:
        // MeshCore's replay guard on the RECEIVING peer drops a re-imported
        // advert when `timestamp <= last_advert_timestamp` already on file
        // for that contact). `advert_ts_store` persists a durable, strictly
        // increasing counter across reboots instead; the NVS write happens
        // BEFORE the reply is sent (see `advert_ts_store::save_last_advert_ts`'s
        // doc) so a crash between the two cannot regress it.
        //
        // Name: the configured device name, or (if unset) a pub_hash-derived
        // `MeshCadet-<HH>` label — an advert with an empty name is silently
        // dropped by every receiver, so this never emits one.
        //
        // STACK (`admin-server-stack-overflow-fix` mission): this is the arm
        // that device-confirmed the `admin_server` `pthread` stack overflow
        // (maintainer-run HIL evidence 2026-09-23 — `rst:0xc RTC_SW_CPU_RST`, not
        // the earlier-suspected `rst:0x15 USB_UART_CHIP_RESET`). `card_buf` is
        // only `MAX_ADVERT_CARD_LEN` = 134 B, small on its own — the real
        // pressure is `handle_query_advert`'s Ed25519 sign
        // (curve25519-dalek + SHA-512, a large call frame) stacked on top of
        // an already-thin boot-time margin (5092 B free at a measured 7196 B
        // / 12288 B HWM). `card_buf` is heap-allocated anyway, both as
        // belt-and-suspenders headroom and to match the precedent this same
        // hazard shape (a large on-stack buffer overflowing a `pthread` task)
        // was fixed with everywhere else in this thread (`ProvisionedConfig`,
        // `config_store`'s blob buffers — see the `boot-pthread-stack-
        // overflow-fix` mission and this file's module doc). The primary
        // remedy is the `main.rs` spawn site's stack_size raise (12288 ->
        // 24576); this HWM sample is the new instrumentation that closes the
        // gap that hid the bug for ten rounds (see this arm's own log line
        // below and `ADMIN_SERVER_STACK_B`'s module-level doc comment).
        FRAME_QUERY_ADVERT => {
            let name_str =
                std::str::from_utf8(&device_name[..*device_name_len as usize]).unwrap_or("");
            let nvs_last = advert_ts_store::load_last_advert_ts(nvs_partition.clone());
            let mut card_buf = vec![0u8; MAX_ADVERT_CARD_LEN].into_boxed_slice();
            let result = firmware_core::advert::handle_query_advert(
                identity,
                payload,
                nvs_last,
                name_str,
                &mut card_buf,
            );
            // Sampled here, inside the handler, not only at `run`'s two
            // existing sites (before the frame loop / after a frame is
            // successfully handled) — a frame that overflows mid-handler
            // never reaches either of those, which is exactly what made this
            // arm's worst-case path structurally invisible for ten rounds.
            crate::log_thread_stack_hwm("admin_server", ADMIN_SERVER_STACK_B);
            match result {
                Ok((n, new_ts)) => {
                    // Persist BEFORE replying (see doc comment above).
                    advert_ts_store::save_last_advert_ts(nvs_partition.clone(), new_ts);
                    log::info!(
                        "admin_server: QUERY_ADVERT — {} byte card, timestamp={}",
                        n, new_ts
                    );
                    send_frame(out, FRAME_RSP_ADVERT, &card_buf[..n])?;
                }
                Err(e) => {
                    log::warn!("admin_server: QUERY_ADVERT decode: {:?}", e);
                    return send_error(out, err::DECODE_ERROR, b"query_advert decode error");
                }
            }
        }
        // ── QUERY_CONTACTS ───────────────────────────────────────────────────
        // Stream every provisioned contact (index-ordered) as RSP_CONTACT
        // frames, terminated by RSP_CONTACTS_DONE — mirrors the provisioning
        // server's QUERY_CONTACTS response so the host's `Session::list_contacts`
        // works identically against a provisioned device.
        FRAME_QUERY_CONTACTS => {
            let cnt = config.contact_count as usize;
            log::info!("admin_server: QUERY_CONTACTS — {} contact(s)", cnt);
            for i in 0..cnt {
                let c = &config.contacts[i];
                // Clamp against the backing array length: a corrupt NVS blob with
                // name_len > MAX_NAME_LEN would otherwise panic the thread (the
                // build is panic=abort → device reboot), masquerading as a hung /
                // empty enumeration.
                let name_len = (c.display_name_len as usize).min(c.display_name.len());
                let name = &c.display_name[..name_len];
                let mut pbuf = [0u8; 80];
                let plen = encode_rsp_contact(i as u8, &c.pubkey, c.telemetry_enable, name, &mut pbuf);
                send_frame(out, FRAME_RSP_CONTACT, &pbuf[..plen])?;
            }
            send_frame(out, FRAME_RSP_CONTACTS_DONE, &[])?;
        }
        // ── QUERY_CHANNELS ───────────────────────────────────────────────────
        // Stream every provisioned channel (index-ordered) as RSP_CHANNEL
        // frames, terminated by RSP_CHANNELS_DONE.  The channel_hash is computed
        // here (key_len-aware) so the secret never leaves the device.
        FRAME_QUERY_CHANNELS => {
            let cnt = config.channel_count as usize;
            log::info!("admin_server: QUERY_CHANNELS — {} channel(s)", cnt);
            for i in 0..cnt {
                let ch = &config.channels[i];
                // Clamp both length fields against their backing arrays: a corrupt
                // NVS blob with key_len > 32 or name_len > MAX_NAME_LEN would
                // otherwise panic the thread (panic=abort → device reboot),
                // surfacing to the host as a hung / empty channel enumeration.
                // `key_len_resolved()` is the shared clamp — see its doc comment
                // and `ChannelSet::from_config`'s identical use on the radio path.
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
        // Idempotent UPSERT keyed on the contact's pubkey (its cryptographic
        // identity), then persist the whole blob to NVS.  A known pubkey updates
        // the existing entry in place (telemetry flag / name refreshed; count
        // unchanged) — re-adding the same contact no longer stacks duplicates.
        // A new pubkey appends.  The next QUERY_CONTACTS / QUERY_STATUS reflects
        // it immediately.
        //
        // DEFECT FIX (pull-telemetry-not-answered-for-enabled-contact): the prior
        // append-only path stacked a duplicate when a contact was re-added to
        // enable telemetry.  Because the dispatcher's PolicyFilter and the
        // telemetry gate are first-match-wins, the stale (telemetry=false) entry
        // shadowed the refreshed one, so `list-contacts` showed telemetry=true
        // while the on-air pull was silently dropped.  Upsert keeps the stored
        // flag and the enforced gate in agreement.
        FRAME_ADD_CONTACT => {
            match decode_add_contact(payload) {
                Ok(c) => {
                    let new_contact = Contact {
                        pubkey:           c.pubkey,
                        telemetry_enable: c.telemetry_enable,
                        role:             ROLE_CHAT,
                        display_name:     c.display_name,
                        display_name_len: c.display_name_len,
                    };
                    match config.upsert_contact(new_contact) {
                        Ok(outcome) => {
                            log::info!(
                                "admin_server: ADD_CONTACT ({}) pub_hash=0x{:02x} telemetry={} name_len={}",
                                match outcome {
                                    ContactUpsert::Updated => "updated",
                                    ContactUpsert::Added => "added",
                                },
                                c.pubkey[0], c.telemetry_enable, c.display_name_len
                            );
                            persist_or_rollback(config, nvs_partition, out, ConfigKind::Contact)?;
                        }
                        Err(ContactListFull) => {
                            return send_error(out, err::CONTACT_LIST_FULL, b"contact list full");
                        }
                    }
                }
                Err(e) => {
                    log::warn!("admin_server: ADD_CONTACT decode: {:?}", e);
                    return send_error(out, err::DECODE_ERROR, b"add_contact decode error");
                }
            }
        }
        // ── UPDATE_CONTACT ───────────────────────────────────────────────────
        // In-place update of an existing contact's telemetry and/or display
        // name, keyed by full pubkey; all unselected fields (pubkey, role,
        // room extras, ...) are preserved. Persisted to NVS (skipped when
        // unchanged). A telemetry change is applied LIVE to the shared
        // PolicyFilter on successful persist before RSP_OK, so the telemetry
        // gate changes immediately rather than at the next reboot.
        FRAME_UPDATE_CONTACT => {
            match update_admin::handle_update_contact(config, payload) {
                UpdateContactOutcome::Updated { applied, previous } => {
                    log::info!(
                        "admin_server: UPDATE_CONTACT pub_hash=0x{:02x} telemetry={:?} name_len={:?}",
                        applied.pubkey[0],
                        applied.telemetry_enable,
                        applied.display_name_len,
                    );
                    if persist_contact_update(config, nvs_partition, out, previous)? {
                        if let Some(telemetry) = applied.telemetry_enable {
                            apply_live_telemetry(policy, &applied.pubkey, telemetry);
                        }
                    }
                }
                UpdateContactOutcome::Unchanged(applied) => {
                    log::info!(
                        "admin_server: UPDATE_CONTACT pub_hash=0x{:02x} — unchanged, skipping NVS write",
                        applied.pubkey[0],
                    );
                    if let Some(telemetry) = applied.telemetry_enable {
                        apply_live_telemetry(policy, &applied.pubkey, telemetry);
                    }
                    send_ok(out)?;
                }
                UpdateContactOutcome::NotFound => {
                    return send_error(out, err::CONTACT_NOT_FOUND, b"contact not found");
                }
                UpdateContactOutcome::DecodeError => {
                    log::warn!("admin_server: UPDATE_CONTACT decode error");
                    return send_error(out, err::DECODE_ERROR, b"update_contact decode error");
                }
            }
        }
        // ── DEL_CONTACT ──────────────────────────────────────────────────────
        FRAME_DEL_CONTACT => {
            match decode_del_contact(payload) {
                Ok(d) => {
                    let cnt = config.contact_count as usize;
                    match config.contacts[..cnt].iter().position(|c| c.pubkey == d.pubkey) {
                        Some(idx) => {
                            for j in idx..cnt - 1 {
                                config.contacts[j] = config.contacts[j + 1];
                            }
                            config.contact_count -= 1;
                            log::info!("admin_server: DEL_CONTACT pub_hash=0x{:02x}", d.pubkey[0]);
                            persist_or_rollback(config, nvs_partition, out, ConfigKind::Contact)?;
                            // Erase this contact's inbound replay-guard state
                            // too — otherwise a future contact that happens
                            // to collide on the same pub_hash byte would
                            // silently inherit a stale high-water mark/ring
                            // (see `inbound_replay_store::delete_inbound_replay_state`'s doc).
                            crate::inbound_replay_store::delete_inbound_replay_state(
                                nvs_partition.clone(),
                                d.pubkey[0],
                            );
                        }
                        None => return send_error(out, err::CONTACT_NOT_FOUND, b"contact not found"),
                    }
                }
                Err(e) => {
                    log::warn!("admin_server: DEL_CONTACT decode: {:?}", e);
                    return send_error(out, err::DECODE_ERROR, b"del_contact decode error");
                }
            }
        }
        // ── UPDATE_CHANNEL ───────────────────────────────────────────────────
        // Rename an existing channel in place by full 32-byte secret; secret,
        // key_len, and primary/default flag are preserved. Persisted to NVS
        // (skipped when unchanged).
        FRAME_UPDATE_CHANNEL => {
            match update_admin::handle_update_channel(config, payload) {
                UpdateChannelOutcome::Updated {
                    name_len, previous, ..
                } => {
                    log::info!(
                        "admin_server: UPDATE_CHANNEL name_len={} — updated",
                        name_len,
                    );
                    persist_channel_update(config, nvs_partition, out, previous)?;
                }
                UpdateChannelOutcome::Unchanged { name_len, .. } => {
                    log::info!(
                        "admin_server: UPDATE_CHANNEL name_len={} — unchanged, skipping NVS write",
                        name_len,
                    );
                    send_ok(out)?;
                }
                UpdateChannelOutcome::NotFound => {
                    return send_error(out, err::CHANNEL_NOT_FOUND, b"channel not found");
                }
                UpdateChannelOutcome::DecodeError => {
                    log::warn!("admin_server: UPDATE_CHANNEL decode error");
                    return send_error(out, err::DECODE_ERROR, b"update_channel decode error");
                }
            }
        }
        // ── ADD_CHANNEL ──────────────────────────────────────────────────────
        // Idempotent UPSERT keyed on the channel secret (its cryptographic
        // identity), then persist the whole blob to NVS.  A known key updates
        // the existing entry in place (rename / refresh primary; count
        // unchanged) — re-adding the same channel no longer stacks duplicates.
        // A new key appends.  `upsert_channel` enforces the at-most-one-primary
        // invariant.  The next QUERY_CHANNELS / QUERY_STATUS reflects it
        // immediately — this is the path that previously fell through to the
        // unknown-frame arm and made `meshcadet add-channel` time out against a
        // provisioned device.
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
                    match config.upsert_channel(new_channel) {
                        Ok(outcome) => {
                            log::info!(
                                "admin_server: ADD_CHANNEL ({}) hash=0x{:02x} key_len={} primary={} name_len={}",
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
                            persist_or_rollback(config, nvs_partition, out, ConfigKind::Channel)?;
                        }
                        Err(ChannelListFull) => {
                            return send_error(out, err::CHANNEL_LIST_FULL, b"channel list full");
                        }
                    }
                }
                Err(e) => {
                    log::warn!("admin_server: ADD_CHANNEL decode: {:?}", e);
                    return send_error(out, err::DECODE_ERROR, b"add_channel decode error");
                }
            }
        }
        // ── DEL_CHANNEL ──────────────────────────────────────────────────────
        // Removal goes through the shared `config_store::remove_channel`, the
        // ONE compaction implementation (ADR-0019 §D3 layer 2): it shifts the
        // list down AND promotes deterministically when the removed entry was
        // the default (successor, else predecessor), so a delete can never
        // leave a non-empty channel list with no default.  It returns the
        // removed entry so this arm can log its on-air hash without re-finding
        // it, and the promoted default so the next boot's `channels: …` line
        // is already explained in the log.
        FRAME_DEL_CHANNEL => {
            match decode_del_channel(payload) {
                Ok(d) => match config.remove_channel(&d.secret) {
                    Ok(removed) => {
                        let hash = channel_hash_var(
                            &removed.secret[..removed.key_len_resolved()],
                        );
                        let default = match config.default_channel() {
                            Some(ch) => format!(
                                "0x{:02x}",
                                channel_hash_var(&ch.secret[..ch.key_len_resolved()])
                            ),
                            None => "none (no channels)".to_string(),
                        };
                        log::info!(
                            "admin_server: DEL_CHANNEL hash=0x{:02x} — default is now {}",
                            hash, default,
                        );
                        persist_or_rollback(config, nvs_partition, out, ConfigKind::Channel)?;
                    }
                    Err(ChannelNotFound) => {
                        return send_error(out, err::CHANNEL_NOT_FOUND, b"channel not found")
                    }
                },
                Err(e) => {
                    log::warn!("admin_server: DEL_CHANNEL decode: {:?}", e);
                    return send_error(out, err::DECODE_ERROR, b"del_channel decode error");
                }
            }
        }
        // ── QUERY_ROOMS ──────────────────────────────────────────────────────
        // Stream every configured room-server contact (index-ordered within the
        // room list, not the overall contact list) as RSP_ROOM frames,
        // terminated by RSP_ROOMS_DONE — mirrors QUERY_CONTACTS/QUERY_CHANNELS'
        // streaming pattern. `room_admin::handle_query_rooms` (firmware-core,
        // host-tested) builds the encoded (frame_type, payload) pairs; this
        // arm only owns the serial write. The guest password never enters a
        // response: `RspRoomPayload` has no password field by construction.
        FRAME_QUERY_ROOMS => {
            log::info!("admin_server: QUERY_ROOMS — {} room(s)", config.room_count);
            for (frame_type, room_payload) in room_admin::handle_query_rooms(config) {
                send_frame(out, frame_type, &room_payload)?;
            }
        }
        // ── QUERY_LOCK ───────────────────────────────────────────────────────
        // The host CLI's `lock-status` command / the web provisioner's lock
        // panel. Unlike every `QUERY_*` arm above, this reads a store this
        // thread does NOT own (`mc_rts`, via `runtime_settings_store::load`)
        // fresh on every call rather than a boot-time snapshot: the on-device
        // admin menu can change `lock_flags`/`lock_timeout_s` directly
        // (phase 8 of the screen-lock campaign), bypassing this thread
        // entirely, so a cached copy here would go stale. This is a READ —
        // the single-writer invariant this file's module doc states is about
        // WRITES (this thread never calls `runtime_settings_store::save`).
        // `pin_set` comes from the separate `mc_lock` store this thread DOES
        // own (see `FRAME_SET_LOCK_PIN` below); the PIN bytes themselves are
        // never read back onto the wire — only whether one is configured.
        FRAME_QUERY_LOCK => {
            let notif_defaults = (config.notif_defaults.visual, config.notif_defaults.audible);
            let settings = crate::runtime_settings_store::load(nvs_partition.clone(), notif_defaults)
                .unwrap_or_else(|e| {
                    log::warn!(
                        "admin_server: QUERY_LOCK — runtime_settings_store::load failed: {:?}; \
                         reporting defaults",
                        e,
                    );
                    crate::pin_menu::RuntimeSettings::default_enabled()
                });
            let (_lock_pin, lock_pin_len) = crate::lock_store::load(nvs_partition.clone());
            log::info!(
                "admin_server: QUERY_LOCK — lock_flags=0x{:02x} lock_timeout_s={} pin_set={}",
                settings.lock_flags, settings.lock_timeout_s, lock_pin_len > 0,
            );
            let rsp = RspLockPayload {
                lock_flags: settings.lock_flags,
                lock_timeout_s: settings.lock_timeout_s,
                pin_set: lock_pin_len > 0,
            };
            let mut pbuf = [0u8; 8];
            let plen = encode_rsp_lock(&rsp, &mut pbuf);
            send_frame(out, FRAME_RSP_LOCK, &pbuf[..plen])?;
        }
        // ── QUERY_REGION ─────────────────────────────────────────────────────
        // ADR-0015 D2/D5: `meshcadet status` and the web provisioner's status
        // panel read the region back through this dedicated pair rather than a
        // trailing `RSP_STATUS` field. Before this arm existed the frame fell
        // through to the unknown-frame arm below, which sends NO reply at all,
        // so the host hung until its retry deadline expired.
        //
        // The name is read FRESH from the store on every call (no boot-time
        // copy in this thread): `SET_REGION` below persists immediately, so
        // flash is the single source of truth, and a second cached copy could
        // only go stale. Same "read the owning store live" posture as
        // `FRAME_QUERY_LOCK` above — and, like it, this is a READ, so the
        // `mc_rts` single-writer invariant this file documents is untouched
        // (this store is `admin_server`'s own).
        FRAME_QUERY_REGION => {
            let (name, name_len) = match crate::region_store::load_name(nvs_partition.clone()) {
                Ok(v) => v,
                Err(e) => {
                    log::error!("admin_server: QUERY_REGION — region_store::load_name failed: {:?}", e);
                    return send_error(out, err::STORAGE_ERROR, b"region store read failed");
                }
            };
            let mut pbuf = [0u8; 1 + MAX_REGION_NAME_LEN];
            match region_admin::handle_query_region(&name[..name_len as usize], &mut pbuf) {
                QueryRegionOutcome::Encoded(plen) => {
                    log::info!("admin_server: QUERY_REGION — name_len={}", name_len);
                    send_frame(out, FRAME_RSP_REGION, &pbuf[..plen])?;
                }
                QueryRegionOutcome::StoredNameUnusable(e) => {
                    // Fail-closed surfacing (ADR-0015 D4): the device is
                    // emitting nothing at all right now, and the status surface
                    // must say so instead of printing a name that cannot be
                    // keyed.
                    log::error!(
                        "admin_server: QUERY_REGION — stored region name unusable: {:?} — \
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
        // A dedicated query/response pair (ADR-0002), not another field on the
        // frozen `RspStatusPayload` — same posture as `QUERY_LOCK`/`QUERY_REGION`
        // above. The slug is the one compile-time board model fact both servers
        // share (`firmware_core::board::BoardId::slug`), which the image's
        // `esp_app_desc.version` guard ties to the descriptor — so the board a
        // provisioner reports is the board the flasher wrote. This arm exists so
        // the answer does not change once provisioning completes; a firmware
        // that predates the frame emits NO reply here (the unknown-frame arm
        // below), which is exactly why the host/browser probes with a short
        // budget and degrades to "unknown" instead of stalling.
        FRAME_QUERY_DEVICE_INFO => {
            let board = crate::board_pins::BOARD;
            let mut pbuf = [0u8; RSP_DEVICE_INFO_PAYLOAD_LEN];
            match device_info::encode_response(board, &mut pbuf) {
                Ok(plen) => {
                    log::info!(
                        "admin_server: QUERY_DEVICE_INFO — board={}",
                        board.board_id().slug()
                    );
                    send_frame(out, FRAME_RSP_DEVICE_INFO, &pbuf[..plen])?;
                }
                Err(e) => {
                    log::error!("admin_server: QUERY_DEVICE_INFO encode failed: {:?}", e);
                    return send_error(out, err::INTERNAL, b"device-info encode failed");
                }
            }
        }
        // ── QUERY_NOTIF_DEFAULTS ────────────────────────────────────────────
        // The read half of the `SET_NOTIF_DEFAULTS` arm above. Until this arm
        // existed the pair did not exist at all, so the web provisioner could
        // only ever WRITE the defaults and had to render both checkboxes
        // unchecked — which reads as "the device has both off" even when it
        // does not.
        //
        // Source of truth: `config.notif_defaults`, the very field the
        // `SET_NOTIF_DEFAULTS` arm above mutates and persists to NVS before it
        // replies `RSP_OK` — so a write followed by a query in the SAME USB
        // session returns exactly what was written, and after a reboot it
        // returns what `main.rs` loaded from the persisted blob. (See
        // `firmware_core::notif_admin`'s symmetry test.)
        //
        // Deliberately NOT read from `mc_rts` (`runtime_settings_store`): that
        // store holds the user's LIVE toggles seeded from these defaults, not
        // the defaults themselves, and its sole writer is the UI thread (see
        // this file's module doc). Unlike `QUERY_LOCK`'s live store, this
        // config field is this thread's own and never changes behind it.
        //
        // Same optional-frame posture as `QUERY_DEVICE_INFO`: firmware that
        // predates this arm emits no reply (the unknown-frame arm below), so a
        // client probes with a short budget and reports "unknown" rather than
        // pretending both flags are off.
        FRAME_QUERY_NOTIF_DEFAULTS => {
            let defaults = config.notif_defaults;
            log::info!(
                "admin_server: QUERY_NOTIF_DEFAULTS visual={} audible={}",
                defaults.visual, defaults.audible
            );
            let mut pbuf = [0u8; 2];
            let plen = notif_admin::encode_response(defaults.visual, defaults.audible, &mut pbuf);
            send_frame(out, FRAME_RSP_NOTIF_DEFAULTS, &pbuf[..plen])?;
        }
        // ── ADD_ROOM ─────────────────────────────────────────────────────────
        // Upsert a room-server contact keyed on its pubkey: `room_admin::handle_add_room`
        // (firmware-core, host-tested — see the M1 gap-fix doc there) decodes
        // the payload and upserts both the `Contact` (forced to `ROLE_ROOM`)
        // and its `RoomExtra` (guest password; fresh session state — a re-add
        // always resets `sync_since`/`permissions`/`out_path`, matching the
        // full-replace semantics ADD_CONTACT/ADD_CHANNEL already have for
        // every other field). This is the path that previously fell through
        // to the unknown-frame arm and left `meshcadet add-room` hanging to
        // the host's retry limit with no reply at all — the M1 gate's finding.
        //
        // FINDING D (deep-review pass 2): `RoomExtra`'s reset above is not the
        // whole story — `main.rs`'s dispatcher loop resumes a room's session
        // from `room_session::load_room_session`'s *dedicated* `mc_room` NVS
        // blob in preference to this freshly reset `RoomExtra` seed
        // (`load_room_session(..).unwrap_or(seed)`). Left alone, that stale
        // blob would shadow this reset at the next boot — a stale
        // `sync_since` drops backlog, a stale `out_path` is a dead route, and
        // a stale `permissions` outlives a password rotation. A re-add is
        // documented above as a full replace, so the dedicated store must be
        // erased here too, keyed by the same pub_hash byte the arm already
        // reads below.
        //
        // FINDING G (deep-review pass 3): the erase below runs ONLY after
        // `persist_or_rollback` reports the config edit actually landed —
        // erasing first and persisting second would leave the erase
        // un-rolled-back if the persist then failed (`persist_or_rollback`'s
        // own doc). The erase's DURABILITY across a live, un-rebooted
        // `room_runtime` entry (main.rs) is a separate mechanism —
        // `room_session::delete_room_session`'s erase-epoch bump, consumed by
        // every `save_room_session` call that room's runtime makes
        // afterward.
        //
        // GUEST PASSWORD DISCIPLINE (ADR-0001 §4): the password crosses the
        // USB link in the clear by design, but it is never logged, echoed, or
        // placed in an error message here — the log line below deliberately
        // omits it, matching every other credential-bearing frame in this file.
        FRAME_ADD_ROOM => {
            match room_admin::handle_add_room(config, payload) {
                AddRoomOutcome::Added | AddRoomOutcome::Updated => {
                    // payload[0] is the pubkey's first byte per AddRoomPayload's
                    // wire layout (`pubkey(32) | ...`, protocol::provisioning
                    // doc) — same pub_hash convention ADD_CONTACT/ADD_CHANNEL
                    // log, just read directly off the raw bytes since this arm
                    // never decodes the payload itself (that now lives in
                    // room_admin::handle_add_room).
                    let hash = payload.first().copied().unwrap_or(0);
                    log::info!("admin_server: ADD_ROOM pub_hash=0x{:02x}", hash);
                    // See FINDING D/G comments above: a re-add is a full
                    // replace, so the dedicated session store must not be
                    // left to shadow the reset RoomExtra seed at the next
                    // boot — but only once the reset itself is durable.
                    if persist_or_rollback(config, nvs_partition, out, ConfigKind::Room)? {
                        if let Err(e) = room_session::delete_room_session(nvs_partition.clone(), hash) {
                            log::warn!(
                                "admin_server: room_session erase failed for room 0x{:02x}: {:?}",
                                hash,
                                e
                            );
                        }
                    }
                }
                AddRoomOutcome::ListFull => {
                    return send_error(out, err::CONTACT_LIST_FULL, b"contact list full");
                }
                AddRoomOutcome::DecodeError => {
                    log::warn!("admin_server: ADD_ROOM decode error");
                    return send_error(out, err::DECODE_ERROR, b"add_room decode error");
                }
            }
        }
        // ── UPDATE_ROOM ──────────────────────────────────────────────────────
        // Rename an existing room-server contact in place by pubkey; role,
        // guest password, and learned RoomExtra state are preserved.
        FRAME_UPDATE_ROOM => {
            match update_admin::handle_update_room(config, payload) {
                UpdateRoomOutcome::Updated {
                    pubkey,
                    name_len,
                    previous,
                } => {
                    log::info!(
                        "admin_server: UPDATE_ROOM pub_hash=0x{:02x} name_len={} — updated",
                        pubkey[0],
                        name_len,
                    );
                    persist_contact_update(config, nvs_partition, out, previous)?;
                }
                UpdateRoomOutcome::Unchanged { pubkey, name_len } => {
                    log::info!(
                        "admin_server: UPDATE_ROOM pub_hash=0x{:02x} name_len={} — unchanged, skipping NVS write",
                        pubkey[0],
                        name_len,
                    );
                    send_ok(out)?;
                }
                UpdateRoomOutcome::NotFound => {
                    return send_error(out, err::CONTACT_NOT_FOUND, b"room not found");
                }
                UpdateRoomOutcome::DecodeError => {
                    log::warn!("admin_server: UPDATE_ROOM decode error");
                    return send_error(out, err::DECODE_ERROR, b"update_room decode error");
                }
            }
        }
        // ── DEL_ROOM ─────────────────────────────────────────────────────────
        // Remove a room-server contact: `room_admin::handle_del_room` deletes
        // both the `Contact` entry AND its paired `RoomExtra`
        // (`ProvisionedConfig::remove_room`), leaving every neighbouring
        // contact/channel untouched.
        //
        // FINDING D (deep-review pass 2): also erase this room's dedicated
        // `mc_room` session-store blob (see the ADD_ROOM arm's comment for the
        // full mechanism) — otherwise a FUTURE room added later that happens
        // to collide on this same 1-byte pubkey hash (1-in-256) would silently
        // resume the deleted room's watermark/route/permission at boot.
        //
        // FINDING G (deep-review pass 3): erase only after the persist below
        // durably lands, and see the ADD_ROOM arm's FINDING G comment for how
        // that erase itself survives a live, un-rebooted `room_runtime` entry
        // for this same room (the FINDING E gap immediately below).
        //
        // FINDING E (deep-review pass 2, reboot-required MVP — mirrors the
        // CLEAR_HISTORY DESIGN DECISION above): this arm mutates only this
        // thread's `ProvisionedConfig` and the two NVS blobs above. The
        // dispatcher loop's `room_runtime: Vec<RoomRuntime>` (`main.rs`) is
        // built ONCE at boot from the loaded config and is never pruned at
        // runtime — this thread has no handle into it, same "no cross-thread
        // live-mutation channel exists yet" limit CLEAR_HISTORY's comment
        // documents for the UI thread. Concretely: until the next reboot, the
        // device keeps logging in to, keep-aliving, ACKing pushes from, and
        // appending history for a room the admin just explicitly deleted —
        // an ACTIVE on-air consequence, not just a passive stale-allowlist
        // one (contrast a deleted plain CONTACT/CHANNEL, which the dispatcher
        // never proactively talks to on its own). `RSP_OK` here only promises
        // the config/NVS state is gone; `host::del_room`'s caller prints the
        // "reboot required to stop talking to this room" notice — never
        // silently.
        FRAME_DEL_ROOM => {
            match room_admin::handle_del_room(config, payload) {
                DelRoomOutcome::Removed => {
                    // payload[0] is the pubkey's first byte per DelRoomPayload's
                    // wire layout (`pubkey(32)`) — see the ADD_ROOM arm's comment.
                    let hash = payload.first().copied().unwrap_or(0);
                    log::info!("admin_server: DEL_ROOM pub_hash=0x{:02x}", hash);
                    // FINDING G: erase only after the removal is durable —
                    // see `persist_or_rollback`'s doc and the ADD_ROOM arm's
                    // matching comment above.
                    if persist_or_rollback(config, nvs_partition, out, ConfigKind::Room)? {
                        if let Err(e) = room_session::delete_room_session(nvs_partition.clone(), hash) {
                            log::warn!(
                                "admin_server: room_session erase failed for room 0x{:02x}: {:?}",
                                hash,
                                e
                            );
                        }
                    }
                }
                DelRoomOutcome::NotFound => {
                    return send_error(out, err::CONTACT_NOT_FOUND, b"room not found");
                }
                DelRoomOutcome::DecodeError => {
                    log::warn!("admin_server: DEL_ROOM decode error");
                    return send_error(out, err::DECODE_ERROR, b"del_room decode error");
                }
            }
        }
        // ── SET_NOTIF_DEFAULTS / SET_PIN ──────────────────────────────────────
        // The host CLI's `set-notif-defaults` and `set-pin` / `reset-pin`
        // commands.  Like the edit frames above these used to fall through to
        // the unknown-frame arm and hang the host (no reply emitted).
        // `reset-pin` in particular is a documented recovery flow against a
        // *provisioned* device (host/src/main.rs), so the runtime server must
        // answer SET_PIN.  Each mutates the live config and persists the whole
        // blob immediately — same model as ADD_*/DEL_*.
        //
        // (Formerly also handled `FRAME_SET_RADIO_PRESET` and `FRAME_SET_LOCKS`
        // here — both retired as dead host commands with no firmware consumer,
        // per an audit of every host command's actual firmware usage.)
        FRAME_SET_NOTIF_DEFAULTS => {
            match decode_set_notif_defaults(payload) {
                Ok(n) => {
                    let incoming = NotifDefaults { visual: n.visual, audible: n.audible };
                    if !admin_set::notif_defaults_changed(&config.notif_defaults, &incoming) {
                        // A host retry of the same frame must not rewrite the
                        // whole config blob: same `RSP_OK` reply, no flash wear.
                        log::info!(
                            "admin_server: SET_NOTIF_DEFAULTS — unchanged \
                             (visual={} audible={}), skipping NVS write",
                            n.visual, n.audible
                        );
                        send_ok(out)?;
                    } else {
                        config.notif_defaults = incoming;
                        log::info!(
                            "admin_server: SET_NOTIF_DEFAULTS visual={} audible={}",
                            n.visual, n.audible
                        );
                        persist_setting(config, nvs_partition, out)?;
                    }
                }
                Err(e) => {
                    log::warn!("admin_server: SET_NOTIF_DEFAULTS decode: {:?}", e);
                    return send_error(out, err::DECODE_ERROR, b"set_notif_defaults decode error");
                }
            }
        }
        FRAME_SET_PIN => {
            match decode_set_pin(payload) {
                Ok(p) => {
                    if !admin_set::admin_pin_changed(
                        &config.pin,
                        config.pin_len,
                        &p.pin,
                        p.pin_len,
                    ) {
                        // Never log the PIN itself, only its length — the
                        // unchanged case is still a no-op flash-wise.
                        log::info!(
                            "admin_server: SET_PIN len={} — unchanged, skipping NVS write",
                            p.pin_len
                        );
                        send_ok(out)?;
                    } else {
                        config.pin     = p.pin;
                        config.pin_len = p.pin_len;
                        log::info!("admin_server: SET_PIN len={}", p.pin_len);
                        persist_setting(config, nvs_partition, out)?;
                    }
                }
                Err(e) => {
                    log::warn!("admin_server: SET_PIN decode: {:?}", e);
                    return send_error(out, err::DECODE_ERROR, b"set_pin decode error");
                }
            }
        }
        // ── SET_LOCK_PIN ─────────────────────────────────────────────────────
        // The host CLI's `set-lock-pin`/`reset-lock-pin` commands and the web
        // provisioner's lock-PIN field — distinct PIN from SET_PIN's admin PIN
        // above, stored in its own dedicated `mc_lock` NVS namespace rather
        // than `ProvisionedConfig` (D2; see `lock_store.rs`'s module doc for
        // the full reasoning). `decode_set_lock_pin` has already enforced the
        // exactly-`LOCK_PIN_LEN`-ASCII-digit shape (`ProvError::LockPinInvalid`
        // otherwise) — this arm trusts that and owns the NVS write + ack.
        // The PIN itself is never logged, mirroring the guest-password
        // discipline the ADD_ROOM arm above documents.
        //
        // LIVE FORWARD (deep-review pass 1, F1): after the NVS write lands,
        // also forward `UiEvent::LockPinChanged` to the UI thread — mirrors
        // `FRAME_SET_LOCK_CONFIG` below, except this store has no
        // single-writer conflict (`admin_server` already owns `mc_lock`
        // outright), so the forward is purely "make the live copy match what
        // was just persisted," not a delegation of the write itself. Before
        // this forward existed, the UI thread's `stored_lock_pin` only ever
        // updated at boot (`BootSeed::lock_pin`), so a `set-lock-pin` in the
        // same USB session as a subsequent `lock-config --enable` locked the
        // device against a PIN the running UI thread had never seen — locked
        // out until power-cycle — and `reset-lock-pin` against an
        // already-locked device silently failed to unlock it (the live
        // comparison in `trip_lock`/unlock-attempt code still ran against the
        // stale boot-time PIN). A forward failure (UI queue full/disconnected)
        // does NOT fail this request — the NVS write already durably
        // succeeded and will still take effect at the next boot via
        // `BootSeed`, same as before this fix; only the live-forward
        // convenience is lost, logged as a warning rather than surfaced as
        // `RSP_ERROR` to the host (unlike `FORWARD_ERROR` below, where
        // nothing was persisted at all).
        FRAME_SET_LOCK_PIN => {
            match decode_set_lock_pin(payload) {
                Ok(p) => {
                    // Idempotent persist (see this file's "Idempotent `SET_*`
                    // persistence" doc): a retried `set-lock-pin` with the same
                    // digits must not rewrite `mc_lock`. The live UI forward
                    // below still runs either way — it is idempotent and this
                    // thread owns `mc_lock` outright, so the forward is the
                    // "make the live copy match what is stored" step, not the
                    // write itself. `lock_store::load` degrades a read fault to
                    // "no PIN set" (logged there), which fails toward WRITING
                    // rather than silently skipping a requested change.
                    let (stored_pin, stored_len) = crate::lock_store::load(nvs_partition.clone());
                    if admin_set::lock_pin_changed(&stored_pin, stored_len, &p.pin) {
                        match crate::lock_store::save(
                            nvs_partition.clone(),
                            &p.pin,
                            LOCK_PIN_LEN as u8,
                        ) {
                            Ok(()) => log::info!("admin_server: SET_LOCK_PIN — stored"),
                            Err(e) => {
                                log::error!("admin_server: SET_LOCK_PIN — NVS save failed: {:?}", e);
                                return send_error(out, err::STORAGE_ERROR, b"NVS save failed");
                            }
                        }
                    } else {
                        log::info!(
                            "admin_server: SET_LOCK_PIN — unchanged (PIN already stored), \
                             skipping NVS write"
                        );
                    }
                    if !send_or_count(
                        evt_tx,
                        UiEvent::LockPinChanged {
                            lock_pin: p.pin,
                            lock_pin_len: LOCK_PIN_LEN as u8,
                        },
                        evt_dropped,
                    ) {
                        log::warn!(
                            "admin_server: SET_LOCK_PIN — UiEvent queue full/disconnected \
                             ({} dropped so far); the stored PIN stands, live UI update skipped \
                             (takes effect at next boot)",
                            *evt_dropped,
                        );
                    }
                    send_ok(out)?;
                }
                Err(e) => {
                    log::warn!("admin_server: SET_LOCK_PIN decode: {:?}", e);
                    return send_error(out, err::DECODE_ERROR, b"set_lock_pin decode error");
                }
            }
        }
        // ── SET_LOCK_CONFIG ──────────────────────────────────────────────────
        // The host CLI's `lock-config --enable/--disable --timeout` and the
        // web provisioner's lock enable/timeout controls.
        //
        // HARD CONSTRAINT (screen-lock plan D2 — see this file's module doc):
        // this thread must NOT write `mc_rts`. Forward the new flags/timeout
        // to the UI thread instead, over the `evt_tx` clone this thread was
        // spawned with; `UiRuntime::handle_event`'s `UiEvent::LockConfigChanged`
        // arm applies it via `pin_menu::apply_menu_action` and persists
        // through the existing `UiCommand::PersistRuntimeSettings` path,
        // asynchronously, on the UI thread's own schedule.
        //
        // ACK ASYMMETRY (documented per this mission's scope): `RSP_OK` here
        // means "accepted and forwarded," NOT "persisted" — unlike every
        // other `SET_*` arm in this file, where `RSP_OK` follows a completed
        // NVS write. A `try_send` failure (the UI event queue is full, or the
        // UI thread is gone) is surfaced as `RSP_ERROR(FORWARD_ERROR)` rather
        // than swallowed — a dropped forward must never look like an
        // accepted change to the host.
        //
        // LOCKOUT FENCE (layer 3): an ENABLE bit is refused here, BEFORE the
        // forward, when `mc_lock` holds no screen-lock PIN. The lock screen
        // verifies against that PIN and the admin PIN deliberately does not
        // unlock it, so `lock-config --enable` with no PIN would produce a
        // device whose lock screen nothing can satisfy — the field incident
        // this fix exists for. A lockout must not be reachable from a script
        // either, so the refusal is a real `RSP_ERROR(LOCK_PIN_REQUIRED)` the
        // host CLI prints (`device returned error 9: ...`), never a silent
        // no-op. `--disable` sends `lock_flags = 0`, which has no enable bit,
        // so the recovery path is untouched — including on a device already
        // in the inconsistent state.
        FRAME_SET_LOCK_CONFIG => {
            match decode_set_lock_config(payload) {
                Ok(cfg) => {
                    if cfg.lock_flags & LOCK_SCREEN_ENABLE != 0 {
                        let (_lock_pin, lock_pin_len) =
                            crate::lock_store::load(nvs_partition.clone());
                        if lock_pin_len == 0 {
                            log::warn!(
                                "admin_server: SET_LOCK_CONFIG — REFUSING to enable the screen \
                                 lock: no lock PIN is stored (lock_pin_len=0). The lock screen \
                                 cannot be satisfied without one; run `set-lock-pin` first."
                            );
                            return send_error(
                                out,
                                err::LOCK_PIN_REQUIRED,
                                b"screen-lock PIN not set; run set-lock-pin first",
                            );
                        }
                    }
                    let sent = send_or_count(
                        evt_tx,
                        UiEvent::LockConfigChanged {
                            lock_flags: cfg.lock_flags,
                            lock_timeout_s: cfg.lock_timeout_s,
                        },
                        evt_dropped,
                    );
                    if sent {
                        log::info!(
                            "admin_server: SET_LOCK_CONFIG — forwarded to UI thread \
                             (lock_flags=0x{:02x} lock_timeout_s={})",
                            cfg.lock_flags, cfg.lock_timeout_s,
                        );
                        send_ok(out)?;
                    } else {
                        log::warn!(
                            "admin_server: SET_LOCK_CONFIG — UiEvent queue full/disconnected \
                             ({} dropped so far); NOT forwarded",
                            *evt_dropped,
                        );
                        return send_error(
                            out,
                            err::FORWARD_ERROR,
                            b"lock config not forwarded to UI thread",
                        );
                    }
                }
                Err(e) => {
                    log::warn!("admin_server: SET_LOCK_CONFIG decode: {:?}", e);
                    return send_error(out, err::DECODE_ERROR, b"set_lock_config decode error");
                }
            }
        }
        // ── SET_DEVICE_NAME ──────────────────────────────────────────────────
        // The host CLI's `identity --set-name` command. Persists straight to
        // the identity store (`mc_id`/`name`) — unlike SET_PIN/SET_NOTIF_DEFAULTS
        // this is not part of `ProvisionedConfig`, so there is no config blob
        // to re-persist; only the in-thread mirror + the identity-store write.
        FRAME_SET_DEVICE_NAME => {
            match decode_set_device_name(payload) {
                Ok(n) => {
                    // Idempotent persist — compare against the in-thread mirror,
                    // which is loaded from this same store at boot and updated
                    // on every successful write, so it IS the current stored
                    // value (and the value QUERY_STATUS reports).
                    if !admin_set::name_changed(
                        &device_name[..],
                        *device_name_len,
                        &n.name,
                        n.name_len,
                    ) {
                        log::info!(
                            "admin_server: SET_DEVICE_NAME len={} — unchanged, skipping NVS write",
                            n.name_len
                        );
                        send_ok(out)?;
                    } else {
                        match crate::identity_store::set_name(nvs_partition.clone(), &n.name[..n.name_len as usize]) {
                            Ok(()) => {
                                *device_name = n.name;
                                *device_name_len = n.name_len;
                                log::info!("admin_server: SET_DEVICE_NAME len={}", n.name_len);
                                send_ok(out)?;
                            }
                            Err(e) => {
                                log::error!("admin_server: identity_store::set_name failed: {:?}", e);
                                return send_error(out, err::STORAGE_ERROR, b"NVS save failed");
                            }
                        }
                    }
                }
                Err(e) => {
                    log::warn!("admin_server: SET_DEVICE_NAME decode: {:?}", e);
                    return send_error(out, err::DECODE_ERROR, b"set_device_name decode error");
                }
            }
        }
        // ── SET_REGION ───────────────────────────────────────────────────────
        // The host CLI's `set-region --name/--clear` and the web provisioner's
        // region field. Persists straight to the dedicated `mc_region` store —
        // like `SET_DEVICE_NAME` above, not like the `ProvisionedConfig`-backed
        // arms: the region is a node-level on-air setting, deliberately NOT
        // part of the provisioning blob (ADR-0015 D2; `region_store`'s module
        // doc has the full reasoning: folding it in would cost a `CFG_VERSION`
        // bump and drag both host-side blob decoders along).
        //
        // WHEN IT TAKES EFFECT: immediately on flash (`RSP_OK` follows a
        // completed NVS write, same ack semantics as `SET_DEVICE_NAME`), but on
        // air only at the NEXT BOOT. The emission scope is derived exactly once
        // at boot and held by the radio loop (`firmware_core::region_scope`),
        // and it must stay that way: a live switch would apply a new transport
        // code to a payload already in the TX queue, and a frame's `code0` has
        // to remain byte-identical across its retries. This mirrors every other
        // boot-snapshotted setting in this firmware (channels, contacts, radio
        // preset) and `FRAME_DEL_ROOM`'s own reboot-required posture.
        //
        // NO live UI forward: there is deliberately no on-device region control
        // (ADR-0015 D2), so unlike `SET_LOCK_PIN`/`SET_LOCK_CONFIG` there is no
        // live consumer to notify.
        //
        // Validation, the `$`-private rejection, over-length refusal (never
        // truncation), and "empty name = clear" are decided in `region_admin`
        // (firmware-core, host-tested); this arm owns the NVS write + ack only.
        FRAME_SET_REGION => {
            match region_admin::handle_set_region(payload) {
                SetRegionOutcome::Apply(v) => {
                    // Idempotent persist (see this file's "Idempotent `SET_*`
                    // persistence" doc): read the stored name fresh and skip
                    // the write when the validated frame changes nothing.
                    // `load_name` needs no cached copy — this arm is rare. A
                    // read FAILURE must not suppress the write (that would
                    // silently drop a requested change): log it and persist,
                    // which is the path that reports a real STORAGE_ERROR.
                    let stored = crate::region_store::load_name(nvs_partition.clone());
                    let unchanged = match &stored {
                        Ok((stored_name, stored_len)) => !admin_set::name_changed(
                            stored_name,
                            *stored_len,
                            &v.name,
                            v.name_len,
                        ),
                        Err(e) => {
                            log::warn!(
                                "admin_server: SET_REGION — could not read the stored region \
                                 ({:?}); persisting the requested change",
                                e
                            );
                            false
                        }
                    };
                    if unchanged {
                        log::info!(
                            "admin_server: SET_REGION len={} — unchanged, skipping NVS write",
                            v.name_len
                        );
                        send_ok(out)?;
                    } else {
                        match crate::region_store::save(nvs_partition.clone(), &v.name, v.name_len) {
                            Ok(()) => {
                                log::info!(
                                    "admin_server: SET_REGION len={} — stored (takes effect on air \
                                     at the next boot)",
                                    v.name_len,
                                );
                                send_ok(out)?;
                            }
                            Err(e) => {
                                log::error!("admin_server: SET_REGION — region_store::save failed: {:?}", e);
                                return send_error(out, err::STORAGE_ERROR, b"NVS save failed");
                            }
                        }
                    }
                }
                SetRegionOutcome::PrivateUnsupported => {
                    log::warn!(
                        "admin_server: SET_REGION — private ($) region refused (no upstream \
                         private keystore)",
                    );
                    return send_error(
                        out,
                        err::REGION_INVALID,
                        b"private ($) regions are unsupported; use a public region name",
                    );
                }
                SetRegionOutcome::InvalidName(e) => {
                    log::warn!("admin_server: SET_REGION — invalid region name: {:?}", e);
                    return send_error(
                        out,
                        err::REGION_INVALID,
                        b"invalid region name (1-31 chars: '-', '#', digits, 'A' and above)",
                    );
                }
                SetRegionOutcome::DecodeError => {
                    log::warn!("admin_server: SET_REGION decode error");
                    return send_error(out, err::DECODE_ERROR, b"set_region decode error");
                }
            }
        }
        // ── EXPORT_CONFIG ────────────────────────────────────────────────────
        // Read-only/idempotent canonical `.mcbk` stream. The identity seed is
        // never read: only `identity.pubkey` is passed as informational source
        // metadata. Streams contiguous RSP_CONFIG_CHUNK frames then
        // RSP_CONFIG_DONE. Logs lengths/counts only, never backup bytes.
        FRAME_EXPORT_CONFIG => {
            match crate::config_backup_store::build_live_backup_bytes(
                nvs_partition,
                identity.pubkey,
                &*device_name,
                *device_name_len,
                &*config,
            ) {
                Ok(mut bytes) => {
                    let total_len = bytes.len() as u16;
                    let content_len = bytes.len().saturating_sub(firmware_core::config_backup::BACKUP_CRC_LEN);
                    let crc = firmware_core::config_backup::crc32(&bytes[..content_len]);
                    let mut offset = 0usize;
                    let mut chunks = 0usize;
                    for chunk in bytes.chunks(MAX_CONFIG_CHUNK_DATA_LEN) {
                        let mut pbuf = [0u8; MAX_CONFIG_CHUNK_PAYLOAD_LEN];
                        let plen = encode_rsp_config_chunk(offset as u16, chunk, &mut pbuf)
                            .map_err(|e| anyhow::anyhow!("encode config chunk: {:?}", e))?;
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
                        "admin_server: EXPORT_CONFIG — {} bytes in {} chunk(s) (contacts={} channels={} rooms={})",
                        total_len,
                        chunks,
                        config.contact_count,
                        config.channel_count,
                        config.room_count,
                    );
                }
                Err(crate::config_backup_store::LiveBackupError::Invalid(e)) => {
                    log::warn!("admin_server: EXPORT_CONFIG — live config invalid: {}", e);
                    return send_error(out, err::CONFIG_INVALID, b"config backup invalid");
                }
                Err(crate::config_backup_store::LiveBackupError::Storage(e)) => {
                    log::error!("admin_server: EXPORT_CONFIG — storage read failed: {}", e);
                    return send_error(out, err::STORAGE_ERROR, b"config backup read failed");
                }
            }
        }
        // ── IMPORT_CONFIG_BEGIN / CHUNK / COMMIT / ABORT ────────────────────
        // Shared pure state machine in firmware_core::config_backup. No flash
        // write happens before COMMIT; on COMMIT the canonical backup blob is
        // written to the NVS journal as the single commit point, then RSP_OK,
        // 250 ms USB drain, and return `done` so the caller reboots. Log lines
        // carry offsets/lengths/errors only, never staging bytes.
        FRAME_IMPORT_CONFIG_BEGIN
        | FRAME_IMPORT_CONFIG_CHUNK
        | FRAME_IMPORT_CONFIG_COMMIT
        | FRAME_IMPORT_CONFIG_ABORT => {
            use firmware_core::config_backup::ImportFrameAction;
            match firmware_core::config_backup::handle_import_frame(import_session, frame_type, payload) {
                ImportFrameAction::ReplyOk => {
                    if frame_type == FRAME_IMPORT_CONFIG_ABORT {
                        log::info!("admin_server: IMPORT_CONFIG ABORT — staging cleared");
                    } else if frame_type == FRAME_IMPORT_CONFIG_BEGIN {
                        log::info!(
                            "admin_server: IMPORT_CONFIG BEGIN — version={} total_len={} staged={}",
                            firmware_core::config_backup::BACKUP_VERSION,
                            import_session.expected_total_len(),
                            import_session.staged_len(),
                        );
                    } else {
                        log::info!(
                            "admin_server: IMPORT_CONFIG CHUNK — staged={}/{}",
                            import_session.staged_len(),
                            import_session.expected_total_len(),
                        );
                    }
                    send_ok(out)?;
                }
                ImportFrameAction::RejectConfigInvalid => {
                    log::warn!("admin_server: config import rejected (invalid) — session cleared");
                    return send_error(out, err::CONFIG_INVALID, b"config backup invalid");
                }
                ImportFrameAction::RejectConfigSequence => {
                    log::warn!("admin_server: config import rejected (sequence) — session cleared");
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
                                "admin_server: IMPORT_CONFIG COMMIT — journal {} ({} bytes; contacts={} channels={} rooms={})",
                                if wrote { "written" } else { "already present" },
                                bytes_len,
                                contact_count,
                                channel_count,
                                room_count,
                            );
                            send_ok(out)?;
                            // USB-DRAIN GUARD: give the RSP_OK bytes time to
                            // reach the host before the caller reboots.
                            esp_idf_hal::delay::FreeRtos::delay_ms(250);
                            *done = true;
                        }
                        Err(e) => {
                            log::error!(
                                "admin_server: IMPORT_CONFIG journal write failed: {:?}",
                                e
                            );
                            return send_error(out, err::STORAGE_ERROR, b"NVS journal write failed");
                        }
                    }
                }
            }
        }
        // ── COMMIT_PROVISIONING ──────────────────────────────────────────────
        // The host CLI's `commit` command.  On a provisioned device every edit
        // already persists immediately, so on the wire commit is a
        // confirmation: re-persist the live config and acknowledge with
        // RSP_OK.  This is the direct fix for the HIL "commit → timeout
        // (accumulated 0 bytes)" symptom — commit previously fell through to
        // the unknown-frame arm, which logs at debug and sends NO response, so
        // the host blocked until its retry deadline and reported a 0-byte
        // timeout.
        //
        // WHY THIS STAYS UNCONDITIONAL (unlike every other persisting
        // `SET_*` arm — see this file's "Idempotent `SET_*` persistence"
        // doc): commit has no incoming value to compare, and its entire
        // contract is "make flash match the live config NOW".  That is the
        // host's one repair path when live and flash have diverged (e.g. an
        // earlier whole-blob persist failed on a full/degraded NVS while the
        // in-memory edit already stood — `persist_setting`/`persist_or_rollback`
        // deliberately keep the live edit on failure).  An unchanged-value
        // skip would only be able to compare live-vs-live and would therefore
        // always skip, silently turning commit into a no-op precisely when an
        // operator needs it to force a re-sync.  Commit is an explicit,
        // operator-initiated command, so paying one flash write on an explicit
        // request is correct; the redundant *automatic* re-sends the page made
        // during the history-export capture were a client retry-pacing defect
        // (fixed in the page), not grounds to weaken commit's contract.
        //
        // Unlike the first-boot `provisioning_server`, we do NOT reboot: the
        // device is already provisioned and actively running the radio/UI, so a
        // reboot would needlessly drop the mesh link (and risk losing the RSP_OK
        // to a reset/USB-drain race).
        FRAME_COMMIT_PROVISIONING => {
            log::info!("admin_server: COMMIT_PROVISIONING — re-persisting live config (no reboot)");
            persist_setting(config, nvs_partition, out)?;
        }
        FRAME_EXPORT_HISTORY => {
            // Lock the shared history store so this multi-op NVS read
            // sequence is mutually excluded with main-thread appends,
            // honouring the module-level mutex discipline. `uptime_ms` is
            // the esp_timer monotonic clock the rest of the tree times with.
            let started_ms = crate::uptime_ms();
            let result: Option<Result<u8, esp_idf_svc::sys::EspError>> = {
                // `mut`/`ref mut`: unlike the retired NVS store (whose
                // `EspNvs` handle was cheaply `Arc`-cloned per call, so reads
                // only ever needed `&self`), the flash store's `EspPartition`
                // read/write/erase calls all take `&mut self` (real hardware
                // I/O, not a shared handle) — this is a mechanical adjustment
                // for the new store, not a change to the export handler's
                // frame semantics (still oldest-first entries, same
                // FRAME_RSP_HISTORY_ENTRY wire shape).
                let mut guard = history
                    .lock()
                    .expect("HISTORY mutex poisoned in admin_server");
                match guard.as_mut() {
                    Some(store) => Some(store.export_entries(|idx, entry, is_ours| {
                        let mut pbuf = [0u8; MAX_RSP_HISTORY_ENTRY_PAYLOAD + 1];
                        let plen = encode_rsp_history_entry(idx, entry, is_ours, &mut pbuf);
                        if let Err(e) = send_frame(out, FRAME_RSP_HISTORY_ENTRY, &pbuf[..plen]) {
                            log::warn!("admin_server: write HISTORY_ENTRY failed: {}", e);
                        }
                    })),
                    None => None,
                }
                // guard drops here, releasing the mutex before the terminator.
            };
            let elapsed_ms = crate::uptime_ms().saturating_sub(started_ms);
            // Log the failing case HERE (one line naming which case it was):
            // `decide_export` consumes the result, and with it the error detail.
            match &result {
                None => log::error!(
                    "admin_server: EXPORT_HISTORY — HISTORY store not initialised; \
                     replying STORAGE_ERROR"
                ),
                Some(Err(e)) => log::error!(
                    "admin_server: EXPORT_HISTORY — export_entries failed: {:?}; \
                     replying STORAGE_ERROR",
                    e
                ),
                Some(Ok(_)) => {}
            }
            // The terminator carries the outcome: DONE only for a COMPLETED
            // export (including a genuinely empty one — `Ok(0)` is the one
            // truthful DONE-with-no-entries). A store that is absent or
            // unreadable gets `RSP_ERROR(STORAGE_ERROR)` instead, exactly as
            // `CLEAR_HISTORY` handles its own store-unavailable/erase-failed
            // cases, so a host can tell "no history" from "history
            // unreadable" (the ambiguity that made the field capture
            // undiagnosable). The host's `export_history` already bails with
            // the device's message on RSP_ERROR, so this is actionable there.
            match history_admin::decide_export(result) {
                ExportOutcome::Done { entries } => {
                    log::info!(
                        "admin_server: EXPORT_HISTORY — {} entries in {} ms",
                        entries,
                        elapsed_ms
                    );
                    send_frame(out, FRAME_RSP_HISTORY_DONE, &[])?;
                }
                ExportOutcome::StoreUnavailable => {
                    send_error(out, err::STORAGE_ERROR, b"history store not initialised")?;
                }
                ExportOutcome::ReadFailed => {
                    send_error(out, err::STORAGE_ERROR, b"history export failed")?;
                }
            }
        }
        // ── CLEAR_HISTORY ─────────────────────────────────────────────────────
        // The host CLI's `clear-history` command. Erases every sector of every
        // conversation region on the flash-backed `mc_hist` store — ALL DM and
        // channel history, both directions — via `HistoryStore::clear_all`
        // (built on the same `erase_sector` primitive every other
        // flash-mutating path in that store already uses). Same mutex
        // discipline as `FRAME_EXPORT_HISTORY`: the multi-sector erase
        // sequence is mutually excluded with main-thread appends.
        //
        // DESIGN DECISION (reboot-required MVP, not a live in-memory clear):
        // this handler has no reach into `ui::UiRuntime`'s `messages`/`unread`
        // maps — those are owned by the main/UI thread, and this thread only
        // holds the `HISTORY` mutex + the provisioned config, not a UI handle.
        // Wiring a live cross-thread UI-clear channel is a larger change than
        // this fix scopes; a reboot re-hydrates the UI from the
        // now-empty store via the existing boot-hydrate path (main.rs), the
        // same "takes effect on next boot" contract every other runtime
        // provisioning edit already has (ADD_CONTACT/ADD_CHANNEL/etc.) — see
        // the `CLEAR_HISTORY` amendment in ADR-0002. `RSP_OK` here only
        // promises the flash erase completed; the host CLI's own output is
        // what tells the user a reboot is needed to see empty history on
        // screen.
        FRAME_CLEAR_HISTORY => {
            // Same lock-then-release-before-reply shape as FRAME_EXPORT_HISTORY:
            // the multi-sector erase is mutually excluded with main-thread
            // appends, but the guard is dropped before the ack is written so
            // the reply path never blocks other HISTORY consumers.
            let mut guard = history
                .lock()
                .expect("HISTORY mutex poisoned in admin_server");
            let outcome = match guard.as_mut() {
                Some(store) => Some(store.clear_all()),
                None => None,
            };
            drop(guard);
            match outcome {
                Some(Ok(())) => {
                    log::info!("admin_server: CLEAR_HISTORY — all conversation history erased");
                    send_ok(out)?;
                }
                Some(Err(e)) => {
                    log::error!("admin_server: CLEAR_HISTORY erase failed: {:?}", e);
                    send_error(out, err::STORAGE_ERROR, b"history erase failed")?;
                }
                None => {
                    // Should not happen post-boot (HISTORY is populated before
                    // this thread is spawned — see main.rs) but fail safe
                    // rather than panic if it ever does.
                    log::error!("admin_server: CLEAR_HISTORY — HISTORY store not initialised");
                    send_error(out, err::STORAGE_ERROR, b"history store not initialised")?;
                }
            }
        }
        other => {
            log::debug!("admin_server: unknown frame type 0x{:02X}", other);
        }
    }
    Ok(())
}

/// Which list a just-applied edit touched — used only to roll the in-memory
/// `count` back by one if the NVS persist fails, so the live config never
/// diverges from what is actually on flash.
enum ConfigKind {
    Contact,
    Channel,
    /// An `ADD_ROOM`/`DEL_ROOM` edit. A room is also a contact —
    /// `ProvisionedConfig::upsert_room`/`remove_room` always move
    /// `contact_count` AND `room_count` together, by exactly one each — so
    /// unlike `Contact`/`Channel` this rollback decrements BOTH counters,
    /// keeping the pair in lockstep. Leaving `room_count` untouched here
    /// would strand a `RoomExtra` slot that `room_extra`'s pubkey lookup
    /// could still find after its paired `Contact` was rolled back out of
    /// `contact_count` (an add), or leave it one too high after a delete —
    /// either way a phantom-room desync this mirrors-but-extends the
    /// existing single-counter discipline to avoid.
    Room,
}

/// Apply a contact telemetry change to the shared runtime `PolicyFilter`
/// under its mutex. Called only after the NVS persist succeeded (or on an
/// idempotent unchanged request), so a failed persist never changes live
/// behavior. A missing contact (e.g. added at runtime after boot but not in
/// the boot-time policy snapshot) is logged, not treated as a fatal error.
fn apply_live_telemetry(
    policy: &std::sync::Mutex<PolicyFilter>,
    pubkey: &[u8; 32],
    telemetry_enable: bool,
) {
    let mut guard = match policy.lock() {
        Ok(g) => g,
        Err(e) => {
            log::warn!("admin_server: POLICY mutex poisoned — applying telemetry update anyway");
            e.into_inner()
        }
    };
    if !guard.set_telemetry(pubkey, telemetry_enable) {
        log::warn!(
            "admin_server: UPDATE_CONTACT pub_hash=0x{:02x} not in live policy snapshot — \
             persisted, but the live telemetry gate was unchanged",
            pubkey[0],
        );
    }
}

/// Persist the config blob after an update to an existing contact (or room)
/// entry, replying `RSP_OK` on success. On NVS failure, restores the complete
/// previous `Contact` record in memory (so live queries keep matching flash),
/// replies `RSP_ERROR(STORAGE_ERROR)`, and returns `Ok(false)` — the caller
/// must not apply the telemetry change live in that case.
fn persist_contact_update(
    config: &mut ProvisionedConfig,
    nvs_partition: &EspNvsPartition<NvsDefault>,
    out: &mut impl Write,
    previous: Contact,
) -> anyhow::Result<bool> {
    match crate::config_store::save_provisioned_config(nvs_partition.clone(), config) {
        Ok(()) => {
            send_ok(out)?;
            Ok(true)
        }
        Err(e) => {
            log::error!("admin_server: NVS save failed: {:?}", e);
            let cnt = config.contact_count as usize;
            if let Some(idx) = config.contacts[..cnt]
                .iter()
                .position(|c| c.pubkey == previous.pubkey)
            {
                config.contacts[idx] = previous;
            }
            send_error(out, err::STORAGE_ERROR, b"NVS save failed")?;
            Ok(false)
        }
    }
}

/// Persist the config blob after renaming an existing channel, replying
/// `RSP_OK` on success. On NVS failure, restores the complete previous
/// `Channel` record in memory, replies `RSP_ERROR(STORAGE_ERROR)`, and returns
/// `Ok(false)`.
fn persist_channel_update(
    config: &mut ProvisionedConfig,
    nvs_partition: &EspNvsPartition<NvsDefault>,
    out: &mut impl Write,
    previous: Channel,
) -> anyhow::Result<bool> {
    match crate::config_store::save_provisioned_config(nvs_partition.clone(), config) {
        Ok(()) => {
            send_ok(out)?;
            Ok(true)
        }
        Err(e) => {
            log::error!("admin_server: NVS save failed: {:?}", e);
            let cnt = config.channel_count as usize;
            if let Some(idx) = config.channels[..cnt]
                .iter()
                .position(|c| c.secret == previous.secret)
            {
                config.channels[idx] = previous;
            }
            send_error(out, err::STORAGE_ERROR, b"NVS save failed")?;
            Ok(false)
        }
    }
}

/// Persist the whole config blob to NVS after an in-memory edit.
///
/// On success, replies `RSP_OK` and returns `Ok(true)`.  On NVS failure, rolls
/// the just-applied edit's list count back by one (so the in-memory view
/// matches what is durably stored), replies `RSP_ERROR(STORAGE_ERROR)` — the
/// host then knows the edit did not take — and returns `Ok(false)`.  Add/del
/// both move the count by exactly one entry, so a single decrement restores
/// the pre-edit count; the stale entry beyond `count` is never read.
///
/// The `bool` lets a caller gate a FURTHER, irreversible action on the persist
/// actually having landed — e.g. `ADD_ROOM`/`DEL_ROOM` erasing the paired
/// `mc_room` session-store blob only once this config edit is durable (see
/// those arms' call sites): erasing first and persisting second would leave
/// the erase un-rolled-back if the persist then failed, silently violating
/// this same function's own "in-memory view matches what is durably stored"
/// invariant for that companion store.
fn persist_or_rollback(
    config: &mut ProvisionedConfig,
    nvs_partition: &EspNvsPartition<NvsDefault>,
    out: &mut impl Write,
    kind: ConfigKind,
) -> anyhow::Result<bool> {
    match crate::config_store::save_provisioned_config(nvs_partition.clone(), config) {
        Ok(()) => {
            send_ok(out)?;
            Ok(true)
        }
        Err(e) => {
            log::error!("admin_server: NVS save failed: {:?}", e);
            // Note: a delete has already shifted entries down; we cannot fully
            // un-shift, but the count rollback keeps the in-memory view sized to
            // the persisted blob.  This only matters if NVS is failing, which is
            // already a degraded state requiring reprovisioning.
            match kind {
                ConfigKind::Contact => {
                    config.contact_count = config.contact_count.saturating_sub(1);
                }
                ConfigKind::Channel => {
                    config.channel_count = config.channel_count.saturating_sub(1);
                }
                ConfigKind::Room => {
                    config.contact_count = config.contact_count.saturating_sub(1);
                    config.room_count = config.room_count.saturating_sub(1);
                }
            }
            send_error(out, err::STORAGE_ERROR, b"NVS save failed")?;
            Ok(false)
        }
    }
}

/// Persist the live config to NVS after a scalar-setting edit (`SET_*`) or a
/// `COMMIT`, then reply `RSP_OK` / `RSP_ERROR(STORAGE_ERROR)`.
///
/// Unlike [`persist_or_rollback`], the `SET_*` / `COMMIT` paths change a scalar
/// field (radio preset, notif defaults, PIN, lock flags) or nothing at all
/// (commit), so there is no list `count` to roll back on failure — the
/// in-memory edit simply stands and the host is told the durable write did not
/// take.  An NVS failure here is already a degraded state requiring
/// reprovisioning; the in-memory/flash divergence is a scalar field, not a
/// count that would desync the `QUERY_*` enumerations.
fn persist_setting(
    config: &ProvisionedConfig,
    nvs_partition: &EspNvsPartition<NvsDefault>,
    out: &mut impl Write,
) -> anyhow::Result<()> {
    match crate::config_store::save_provisioned_config(nvs_partition.clone(), config) {
        Ok(()) => send_ok(out),
        Err(e) => {
            log::error!("admin_server: NVS save failed: {:?}", e);
            send_error(out, err::STORAGE_ERROR, b"NVS save failed").map(|_| ())
        }
    }
}

// ── Response helpers ──────────────────────────────────────────────────────────

/// Encode and write one complete frame, then **flush immediately**.
///
/// This is the single delivery primitive for every admin_server response —
/// single-frame replies (`RSP_OK`/`RSP_ERROR`) *and* every frame of a streamed
/// enumeration (`RSP_CONTACT`/`RSP_CHANNEL`/`RSP_HISTORY_ENTRY` + their `DONE`
/// terminators).  It mirrors `provisioning_server::send_frame` byte-for-byte.
///
/// READ-PATH/WRITE-PATH SYMMETRY (the list-channels defect this fixes): the
/// receive side already bypasses VFS line discipline (`usb_serial_jtag_read_bytes`)
/// because binary frames carry no newline.  The transmit side goes through Rust's
/// `std::io::Stdout`, which is *always* a `LineWriter` — so binary frames (no
/// `\n`) are held in its buffer until an explicit `flush()`.  The streaming
/// query handlers used to `write_all` every frame and `flush()` only once at the
/// end, batching the whole enumeration into the LineWriter before a single
/// flush.  The single-frame replies (`send_ok`/`send_error`) and the
/// provisioning_server's streams flush per frame and are reliable; the batched
/// streams were not, which is exactly why `list-channels` could come back empty
/// on-device while `status` (and `add-channel`'s `RSP_OK`) worked — and why host
/// tests (in-memory transport, no LineWriter, no USB-JTAG) never caught it.
/// Flushing per frame makes the streamed enumeration use the identical, proven
/// delivery discipline as the single-frame replies.
///
/// 64-BYTE-MULTIPLE USB-PACKET HAZARD (audited, this mission — see
/// `protocol::provisioning::frame_needs_usb_packet_split`'s doc comment and
/// test module for the full audit and the reachable frame types/inputs that
/// hit it; not the current connect-wedge defect, and NOT device-verified —
/// this crate is xtensa-only and this container has no Xtensa toolchain).
/// If the encoded frame's total length lands on an exact multiple of the
/// USB full-speed max packet size (64 bytes), the final byte is written (and
/// flushed) as its own separate call so the last USB packet the frame
/// produces is always short, never a bare multiple that leaves the host
/// waiting for a terminating short/zero-length packet that never comes.
fn send_frame(out: &mut impl Write, frame_type: u8, payload: &[u8]) -> anyhow::Result<()> {
    let mut frame_buf = [0u8; 512];
    let n = encode_frame(frame_type, payload, &mut frame_buf);
    // Hold the shared serial-TX lock across the whole frame (write + flush) so a
    // concurrent ESP-IDF log line from the radio/UI threads cannot interleave
    // mid-frame and corrupt the host's parse. The C logger takes this same lock
    // via the serial_console vprintf hook, so logs only ever land BETWEEN frames
    // (which the host resync-on-MAGIC parser already tolerates). This is the
    // list-channels "no channels configured" corruption fix. No logging happens
    // inside this critical section, so the lock never nests.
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

fn send_ok(out: &mut impl Write) -> anyhow::Result<()> {
    send_frame(out, FRAME_RSP_OK, &[])
}

fn send_error(out: &mut impl Write, code: u8, msg: &[u8]) -> anyhow::Result<()> {
    let mut payload_buf = [0u8; 128];
    let plen = encode_rsp_error(code, msg, &mut payload_buf);
    send_frame(out, FRAME_RSP_ERROR, &payload_buf[..plen])
}

/// Rate-limited warning for host bytes that arrived but did not decode to a
/// valid frame.
///
/// The first event logs immediately; later events are counted and summarised
/// at most once per `firmware_core::serial_rx::UNDECODABLE_RX_LOG_INTERVAL_MS`.
/// The sample is redacted when it can contain a channel-secret frame (same
/// policy as `provisioning_server`'s raw-RX diagnostic). Called for a bad
/// CRC/magic mismatch, an oversized length candidate, leading non-magic bytes
/// discarded during resync, and a partial frame dropped when the buffer fills.
fn log_undecodable_rx(
    window: &mut firmware_core::serial_rx::UndecodableRxWindow,
    discarded_bytes: u32,
    candidate: &[u8],
) {
    let Some(summary) = window.record(crate::uptime_ms(), discarded_bytes, candidate) else {
        return;
    };

    if summary.redacted() {
        log::warn!(
            "admin_server: undecodable host RX: {} byte(s) discarded in {} event(s); \
             first bytes: [redacted: channel-secret frame]",
            summary.bytes(),
            summary.events(),
        );
        return;
    }

    let mut hex_buf = [0u8; firmware_core::serial_rx::RX_SAMPLE_BYTES * 2];
    let hex = firmware_core::serial_rx::hex_lower_into(summary.sample(), &mut hex_buf)
        .unwrap_or("?");
    if hex.is_empty() {
        log::warn!(
            "admin_server: undecodable host RX: {} byte(s) discarded in {} event(s); \
             first bytes: (none)",
            summary.bytes(),
            summary.events(),
        );
    } else {
        log::warn!(
            "admin_server: undecodable host RX: {} byte(s) discarded in {} event(s); \
             first bytes: {}",
            summary.bytes(),
            summary.events(),
            hex,
        );
    }
}

/// Find the index of the first byte that could start a `PROV_MAGIC` sequence.
/// Returns `buf.len()` if no candidate start is found.
fn find_magic_start(buf: &[u8]) -> usize {
    let m0 = PROV_MAGIC[0];
    let m1 = PROV_MAGIC[1];
    if buf.len() < 2 {
        return 0; // not enough bytes to tell yet
    }
    if buf[0] == m0 && buf[1] == m1 {
        return 0; // already synced
    }
    for i in 1..buf.len() {
        if buf[i] == m0 {
            // Possible start — check if the next byte (if present) matches.
            if i + 1 < buf.len() {
                if buf[i + 1] == m1 {
                    return i;
                }
                // Next byte doesn't match — skip past it.
            } else {
                return i; // only one byte peeked; might still be a start
            }
        }
    }
    buf.len() // no candidate found; discard everything
}
