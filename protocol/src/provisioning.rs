// SPDX-License-Identifier: GPL-3.0-only
//! USB-serial provisioning wire protocol.
//!
//! Shared by the MeshCadet firmware and the admin host CLI (`host/`). Defines
//! every frame type, the encode/decode functions, and all payload structures.
//! See `docs/adr/0002-provisioning-wire-format.md` for the format rationale.
//!
//! # Frame layout (ADR-0002)
//!
//! ```text
//! byte 0-1  MAGIC        = 0x4D 0x43  ("MC")
//! byte 2    frame_type   = FrameType constant
//! byte 3-4  payload_len  = little-endian u16 (bytes in the payload field)
//! byte 5..  payload      = payload_len bytes (frame-type specific)
//! last 2    crc16        = CRC-16/ARC over bytes [0 .. 5+payload_len]
//! ```
//!
//! Total overhead: 7 bytes per frame.  Maximum payload: 65 535 bytes (in
//! practice every provisioning message fits in under 100 bytes).
//!
//! # Security model
//!
//! Provisioning is gated on **physical USB possession** (charter ADR-0001 §4).
//! No transport-layer encryption is applied to the provisioning channel: the
//! cable IS the authentication.  The CRC catches accidental corruption; it is
//! not a MAC.
//!
//! # no_std compatibility
//!
//! This module is `no_std` (the protocol crate sets `#![cfg_attr(not(test), no_std)]`).
//! All payloads are encoded into/decoded from caller-supplied byte slices; no
//! heap allocation is used.

use crate::constants::MAX_PATH_SIZE;
use crate::room::MAX_LOGIN_PASSWORD_LEN;

// ── Constants ────────────────────────────────────────────────────────────────

/// Frame synchronisation magic bytes ("MC").
pub const PROV_MAGIC: [u8; 2] = [0x4D, 0x43];

/// Overhead bytes in every frame: magic(2) + type(1) + len(2) + crc(2).
pub const FRAME_OVERHEAD: usize = 7;

/// Maximum name length for contact display names and channel names (bytes).
pub const MAX_NAME_LEN: usize = 32;

/// Maximum PIN length (bytes / UTF-8 code units).
pub const MAX_PIN_LEN: usize = 16;

/// Maximum error message length in an RspError payload.
pub const MAX_ERR_MSG_LEN: usize = 64;

/// Maximum data bytes carried in one config-import/export chunk payload.
/// Chunking exists because the device RX buffers are intentionally small;
/// keeping this at 128 leaves the full chunk payload at 131 bytes — well
/// below the 512-byte server receive buffers while still moving the worst
/// case (2533-byte backup) in 20 frames.
pub const MAX_CONFIG_CHUNK_DATA_LEN: usize = 128;

/// Fixed chunk payload header: `offset(2 LE) | data_len(1)`.
pub const CONFIG_CHUNK_HEADER_LEN: usize = 3;

/// Maximum config chunk payload: `CONFIG_CHUNK_HEADER_LEN +
/// MAX_CONFIG_CHUNK_DATA_LEN` (131 bytes). Shared by FRAME_IMPORT_CONFIG_CHUNK
/// and FRAME_RSP_CONFIG_CHUNK.
pub const MAX_CONFIG_CHUNK_PAYLOAD_LEN: usize = CONFIG_CHUNK_HEADER_LEN + MAX_CONFIG_CHUNK_DATA_LEN;

/// Payload length of `FRAME_IMPORT_CONFIG_BEGIN`: version(1) | total_len(2 LE)
/// | crc32(4 LE).
pub const IMPORT_CONFIG_BEGIN_PAYLOAD_LEN: usize = 7;

/// Payload length of `FRAME_RSP_CONFIG_DONE`: total_len(2 LE) | crc32(4 LE) |
/// version(1).
pub const RSP_CONFIG_DONE_PAYLOAD_LEN: usize = 7;

/// RSP_ERROR code shared by both firmware servers: an import request carried
/// malformed/unsupported data, or a COMMIT failed full backup validation.
pub const ERR_CONFIG_INVALID: u8 = 0x0B;

/// RSP_ERROR code shared by both firmware servers: a config-import frame
/// arrived out of sequence (missing BEGIN, gap/overlap/overrun chunk, or
/// COMMIT without a complete staged backup).
pub const ERR_CONFIG_SEQUENCE: u8 = 0x0C;

/// Maximum room guest-password length this codec will encode — reuses
/// [`crate::room::MAX_LOGIN_PASSWORD_LEN`] (the `simple_room_server` login
/// codec's own limit, NUL byte included) rather than redeclaring it, so the
/// provisioning wire format and the room login wire format can never drift
/// out of sync on this number.
pub const MAX_ROOM_PASSWORD_LEN: usize = MAX_LOGIN_PASSWORD_LEN;

/// Maximum learned mesh-route path length carried in an `RspRoom` payload —
/// reuses [`crate::constants::MAX_PATH_SIZE`] (the wire path-field ceiling),
/// again to keep a single source of truth.
pub const MAX_ROOM_PATH_LEN: usize = MAX_PATH_SIZE;

/// Maximum region-name length carried in a region frame (bytes). Reuses
/// [`crate::region::REGION_NAME_MAX`], the upstream `RegionEntry::name[31]`
/// ceiling, so the provisioning wire format and the on-air region codec can
/// never drift on this number.
pub const MAX_REGION_NAME_LEN: usize = crate::region::REGION_NAME_MAX;

/// Fixed width of the board-slug field in an [`RspDeviceInfoPayload`] (bytes).
///
/// The field is zero-padded to this width so the frame size never depends on
/// the slug's length: a future slug longer than this is a decode-side concern
/// (a protocol-version bump), not a wire-layout change. The current slugs —
/// `tdeck-plus` (10 bytes) and `heltec-v4` (9 bytes) — leave room to spare.
pub const MAX_BOARD_SLUG_LEN: usize = 16;

/// Total encoded length of an [`RspDeviceInfoPayload`]: `board_len(1) |
/// board(16) | protocol_version(1) | flags(1)`.
pub const RSP_DEVICE_INFO_PAYLOAD_LEN: usize = 1 + MAX_BOARD_SLUG_LEN + 1 + 1;

/// The device-info protocol version a current device reports in
/// [`RspDeviceInfoPayload::protocol_version`].
///
/// Version 1 is the initial contract: fixed-width board slug + protocol
/// version + capability flags. It is the version of THIS payload's semantics,
/// not of the provisioning frame format itself (ADR-0002's framing and every
/// pre-existing frame are unchanged by the device-info pair).
pub const DEVICE_INFO_PROTOCOL_VERSION: u8 = 1;

/// [`RspDeviceInfoPayload::flags`] bit: this build drives a display panel
/// (`BoardVariant::panel_profile().is_some()`).
pub const DEVICE_INFO_FLAG_HAS_DISPLAY: u8 = 0x01;

/// [`RspDeviceInfoPayload::flags`] bit: text entry is a fitted physical
/// keyboard rather than the on-screen one (`BoardVariant::text_entry()`).
pub const DEVICE_INFO_FLAG_PHYSICAL_KEYBOARD: u8 = 0x02;

/// [`RspDeviceInfoPayload::flags`] bit: the expansion kit's buzzer is fitted
/// (`BoardVariant::buzzer_fitted()`).
pub const DEVICE_INFO_FLAG_BUZZER: u8 = 0x04;

// ── Screen-lock constants (docs/adr/0013-screen-lock-policy-layer.md, D1/D2/D6) ─
//
// These are the wire-level pieces of the screen-lock policy layer: frame
// opcodes and payload shapes below, plus the flag bits and timeout bounds
// here. The lock *state machine* (idle→lock decision, brute-force backoff,
// persistence) is firmware/firmware-core scope, not this crate's — see the
// `meshcadet-screen-lock` campaign plan.

/// Fixed length of the lock PIN, in ASCII-digit bytes. Unlike
/// [`MAX_PIN_LEN`] (the admin PIN's variable-length ceiling), the lock PIN
/// is always exactly this many digits — see [`decode_set_lock_pin`], which
/// enforces both the length and the ASCII-digit-only content as a
/// decode-path rejection (not a UI-layer check).
pub const LOCK_PIN_LEN: usize = 4;

/// `lock_flags` bit 0 — the lock enable/disable toggle. Device-editable from
/// all three configuration surfaces (on-device admin menu, web provisioner,
/// host CLI) via [`FRAME_SET_LOCK_CONFIG`].
pub const LOCK_SCREEN_ENABLE: u8 = 0x01;

/// `lock_flags` bit 1 — provisioner-forbids-on-device-disable. **Defined and
/// documented as reserved; behaviour is NOT shipped.** See the screen-lock
/// plan's D6: the marginal control is judged near-zero (the admin menu is
/// already gated behind a *different* PIN than the lock), so this bit is
/// wired into the wire contract now, at zero cost, without implementing any
/// enforcement this campaign. A future child may ship the behaviour.
pub const LOCK_NO_DEVICE_DISABLE: u8 = 0x02;

/// Minimum accepted `lock_timeout_s` (seconds of idle time before the lock
/// trips). The single source of truth all three configuration surfaces
/// clamp against — see the screen-lock plan's D1.
pub const LOCK_TIMEOUT_MIN_S: u16 = 15;

/// Maximum accepted `lock_timeout_s`.
pub const LOCK_TIMEOUT_MAX_S: u16 = 3600;

/// Default `lock_timeout_s` (5 minutes) applied when the lock is enabled
/// without an explicit timeout.
pub const LOCK_TIMEOUT_DEFAULT_S: u16 = 300;

// ── Frame type constants ─────────────────────────────────────────────────────
//
// 0x01–0x7F  host → device (commands)
// 0x80–0xFF  device → host (responses)

/// Query device provisioning status.  Payload: empty.
pub const FRAME_QUERY_STATUS: u8 = 0x01;

/// Query the device's configured contacts (streamed enumeration).  Payload: empty.
///
/// The device replies with N × [`FRAME_RSP_CONTACT`] then
/// [`FRAME_RSP_CONTACTS_DONE`], mirroring the history-export streaming pattern.
pub const FRAME_QUERY_CONTACTS: u8 = 0x02;

/// Query the device's configured channels (streamed enumeration).  Payload: empty.
///
/// The device replies with N × [`FRAME_RSP_CHANNEL`] then
/// [`FRAME_RSP_CHANNELS_DONE`].
pub const FRAME_QUERY_CHANNELS: u8 = 0x03;

/// Ask the device to build and return its self-advert "biz card"
/// (see [`crate::advert::build_self_advert_card`]).  Payload: `u32` LE host
/// unix time — this is a USB-only, host-driven path with no dependence on
/// GPS or the GPS shield's own battery-backed RTC (see
/// `firmware::admin_server`'s `FRAME_QUERY_ADVERT` handler doc), so the
/// device stamps the card with this host-supplied value instead.  The
/// device replies [`FRAME_RSP_ADVERT`].
pub const FRAME_QUERY_ADVERT: u8 = 0x04;

/// Query the device's configured room-server contacts (streamed enumeration).
/// Payload: empty.
///
/// The device replies with N × [`FRAME_RSP_ROOM`] then
/// [`FRAME_RSP_ROOMS_DONE`], mirroring [`FRAME_QUERY_CONTACTS`] /
/// [`FRAME_QUERY_CHANNELS`]'s streaming pattern. A room is also a contact
/// (`role == ROLE_ROOM` — see `firmware_core::config_store`), but this query
/// is scoped to rooms only so a room-management UI doesn't have to filter
/// the full contact enumeration client-side.
pub const FRAME_QUERY_ROOMS: u8 = 0x05;

/// Query the device's current screen-lock configuration and PIN-set state.
/// Payload: empty. The device replies [`FRAME_RSP_LOCK`]. Deliberately a
/// dedicated query/response pair rather than folding lock state into
/// [`FRAME_QUERY_STATUS`]/[`RspStatusPayload`] — see that struct's doc
/// comment for why it stays frozen.
pub const FRAME_QUERY_LOCK: u8 = 0x06;

/// Query the device's configured MeshCore region name. Payload: empty. The
/// device replies [`FRAME_RSP_REGION`] (empty name = no region configured).
/// Deliberately a dedicated query/response pair rather than a new field on
/// the frozen [`RspStatusPayload`] / a trailing-field bump of it — mirrors
/// [`FRAME_QUERY_LOCK`]'s shape and keeps the region contract independently
/// versionable.
pub const FRAME_QUERY_REGION: u8 = 0x07;

/// Query the device's compile-time board identity. Payload: empty. Both
/// firmware servers reply [`FRAME_RSP_DEVICE_INFO`] — the unprovisioned
/// `provisioning_server` and the provisioned `admin_server` alike.
///
/// Deliberately a dedicated query/response pair rather than a new field on
/// the frozen [`RspStatusPayload`] (ADR-0002 §3), mirroring
/// [`FRAME_QUERY_LOCK`]/[`FRAME_QUERY_REGION`]. Two consequences follow from
/// that choice and are part of this frame's contract:
///
/// - The reply is OPTIONAL. Firmware that predates this frame answers silence
///   once provisioned (`admin_server`'s unknown-frame arm emits no reply), so
///   a host must probe with a short budget and degrade to "unknown" rather
///   than treating silence as a failed session.
/// - The board slug is the SAME string the image carries in
///   `esp_app_desc.version` (the web flasher's per-board identity), so a
///   provisioner can report the board the user actually flashed.
pub const FRAME_QUERY_DEVICE_INFO: u8 = 0x08;

/// Query the device's CURRENT notification defaults (visual + audible).
/// Payload: empty. The device replies [`FRAME_RSP_NOTIF_DEFAULTS`], whose
/// payload is [`NotifDefaultsPayload`] — the *identical* `visual(1) |
/// audible(1)` encoding [`FRAME_SET_NOTIF_DEFAULTS`] carries, decoded by the
/// same function.
///
/// Read-back counterpart to [`FRAME_SET_NOTIF_DEFAULTS`], which was
/// write-only: a provisioner could push defaults but never display the ones
/// already stored, so its checkboxes always started unchecked.
///
/// Code allocation: `0x09` is the next free command code — the query block
/// runs `0x01..=0x08` (`STATUS`, `CONTACTS`, `CHANNELS`, `ADVERT`, `ROOMS`,
/// `LOCK`, `REGION`, `DEVICE_INFO`) with nothing at `0x09`; the next command
/// after that is `0x10` (`ADD_CONTACT`).
///
/// Deliberately a dedicated query/response pair rather than a new field on
/// the frozen [`RspStatusPayload`] (ADR-0002 §3), mirroring
/// [`FRAME_QUERY_LOCK`]/[`FRAME_QUERY_REGION`]/[`FRAME_QUERY_DEVICE_INFO`].
/// Like the device-info pair, the reply is OPTIONAL for a host to ask for:
/// firmware that predates this frame answers silence once provisioned
/// (`admin_server`'s unknown-frame arm emits no reply), so a client must
/// probe with a short budget and degrade to "unknown" rather than treating
/// silence as a failed session — never as "both flags are off".
pub const FRAME_QUERY_NOTIF_DEFAULTS: u8 = 0x09;

/// Add a contact entry.
pub const FRAME_ADD_CONTACT: u8 = 0x10;
/// Delete a contact entry by pubkey.
pub const FRAME_DEL_CONTACT: u8 = 0x11;
/// Update an existing contact in place, keyed by pubkey. Payload:
/// [`UpdateContactPayload`] — `pubkey(32) | flags(1) | [telemetry(1)] |
/// [name_len(1) | name(N)]`. `flags` is a bitmask of
/// [`CONTACT_UPDATE_TELEMETRY`] / [`CONTACT_UPDATE_NAME`]; unselected fields
/// are preserved unchanged. The update never appends a contact and never
/// changes `role` or room extras.
pub const FRAME_UPDATE_CONTACT: u8 = 0x12;

/// Bit for [`UpdateContactPayload::update_flags`]: apply `telemetry_enable`.
pub const CONTACT_UPDATE_TELEMETRY: u8 = 0x01;
/// Bit for [`UpdateContactPayload::update_flags`]: apply `display_name`
/// (zero-length clears the display name).
pub const CONTACT_UPDATE_NAME: u8 = 0x02;

/// Add (or replace) a channel entry.
pub const FRAME_ADD_CHANNEL: u8 = 0x20;
/// Delete a channel entry by its full 32-byte secret.
pub const FRAME_DEL_CHANNEL: u8 = 0x21;

/// Add (or replace) a room-server contact: a contact entry with
/// `role == ROLE_ROOM` plus its room-specific extras (guest password;
/// `sync_since`/`permissions`/`out_path` are learned at runtime, not
/// host-supplied — see ADR-0002 §7). Numbered to continue the `ADD_CHANNEL`/
/// `DEL_CHANNEL` (`0x20`/`0x21`) add/del-entity sequence rather than
/// reusing/aliasing `ADD_CONTACT`, since a room's provisioning-time payload
/// (guest password) has no chat-contact equivalent.
pub const FRAME_ADD_ROOM: u8 = 0x22;
/// Delete a room-server contact (its contact entry AND room extras) by pubkey.
pub const FRAME_DEL_ROOM: u8 = 0x23;
/// Rename an existing channel in place, keyed by its full 32-byte secret.
/// Payload: [`UpdateChannelPayload`] — `secret(32) | name_len(1) | name(N)`.
/// Preserves the channel secret, `key_len`, and the `primary`/default flag.
/// An empty name clears the display name.
pub const FRAME_UPDATE_CHANNEL: u8 = 0x24;
/// Rename an existing room-server contact in place, keyed by pubkey. Payload:
/// [`UpdateRoomPayload`] — `pubkey(32) | name_len(1) | name(N)`. Preserves
/// the room's role, guest password, learned session extras, and every other
/// contact field. An empty name clears the display name.
pub const FRAME_UPDATE_ROOM: u8 = 0x25;

// NOTE: 0x30 (formerly FRAME_SET_RADIO_PRESET) and 0x60 (formerly
// FRAME_SET_LOCKS) are retired frame types, removed after an audit found
// neither had a
// firmware consumer: the radio preset is a hard-locked ADR-0001 interop
// requirement (Radio::init() never reads a config value), and no code
// anywhere branched on the lock-flag bits. Do not reuse these byte values for
// new frame types without re-auditing for the same reasons.

/// Set notification defaults (visual + audible flags).
pub const FRAME_SET_NOTIF_DEFAULTS: u8 = 0x40;

/// Set the admin PIN.
pub const FRAME_SET_PIN: u8 = 0x50;

/// Set the device's display name (persisted via the identity/NVS store, not
/// the provisioning config blob — a device name is a property of the node's
/// identity, and applies immediately regardless of provisioned state).
pub const FRAME_SET_DEVICE_NAME: u8 = 0x51;

/// Set the screen-lock PIN. Payload: [`SetLockPinPayload`] — a fixed
/// [`LOCK_PIN_LEN`]-byte ASCII-digit PIN, distinct from the admin PIN
/// ([`FRAME_SET_PIN`]). Rejected at the decode path (see
/// [`decode_set_lock_pin`]) if the payload is not exactly [`LOCK_PIN_LEN`]
/// bytes or contains any non-ASCII-digit byte — 4-digit enforcement is a
/// decode-path invariant, not a UI-layer check.
pub const FRAME_SET_LOCK_PIN: u8 = 0x52;

/// Set the screen-lock enable flag(s) and idle timeout. Payload:
/// [`SetLockConfigPayload`]. Writable from all three configuration surfaces
/// (on-device admin menu, web provisioner, host CLI); host/provisioner
/// writes are forwarded from the frame handler to the UI thread rather than
/// persisted directly (the `mc_rts` single-writer invariant — see the
/// screen-lock plan's D2). `RSP_OK` for this frame means "accepted and
/// forwarded", not "persisted" — persistence completes asynchronously.
pub const FRAME_SET_LOCK_CONFIG: u8 = 0x53;

/// Set (or clear) the device's MeshCore region name. Payload:
/// [`SetRegionPayload`] — a length-prefixed name, at most
/// [`MAX_REGION_NAME_LEN`] bytes; an empty name clears the region. The name
/// is validated at the decode path against upstream `RegionMap`'s character
/// rules and the v1 private-region rejection (leading `$`). Region scoping is
/// configured **only** via the host CLI and web provisioner — there is no
/// on-device UI control by design (ADR-0015).
pub const FRAME_SET_REGION: u8 = 0x54;

/// Commit: mark provisioning complete and persist config to flash.
/// Payload: empty.  Device reboots after responding RspOk.
pub const FRAME_COMMIT_PROVISIONING: u8 = 0x70;

/// Response: command accepted.  Payload: empty.
pub const FRAME_RSP_OK: u8 = 0x80;
/// Response: command rejected.  Payload: RspErrorPayload.
pub const FRAME_RSP_ERROR: u8 = 0x81;
/// Response: device status (answer to QueryStatus).
pub const FRAME_RSP_STATUS: u8 = 0x82;
/// Response: device public identity (pubkey + pub_hash).
pub const FRAME_RSP_IDENTITY: u8 = 0x83;
/// Request: host asks device to stream conversation history.
pub const FRAME_EXPORT_HISTORY: u8 = 0x71;
/// Request: host asks device to erase ALL persisted conversation history (both
/// DM contacts and channels, both directions — every `HistoryEntry` regardless
/// of `is_ours`). Payload: empty. Device replies `RSP_OK` on success or
/// `RSP_ERROR` on a flash/NVS failure — mirrors `FRAME_COMMIT_PROVISIONING`'s
/// empty-payload / single-ack shape rather than the streamed `FRAME_EXPORT_HISTORY`
/// pattern, since there is nothing to enumerate back to the host.
///
/// DESIGN DECISION: the clear
/// takes effect on the flash-backed `mc_hist` store immediately, but the
/// live in-memory UI state (`ui::UiRuntime`'s `messages`/`unread` maps,
/// owned by the main thread) is NOT touched by this frame — only
/// `admin_server`'s thread (which owns the `HISTORY` mutex) handles it, and
/// it has no channel back to the UI thread's state today. A reboot re-hydrates
/// the UI from the now-empty store (see `main.rs`'s boot-hydrate step), which
/// is the existing, already-documented pattern for every other runtime edit in
/// this protocol (`ADD_CONTACT`/`ADD_CHANNEL`/etc. also only take full effect
/// after a reboot — see their host CLI "note: reboot the device..." messages).
/// The host CLI's `clear-history` output tells the user a reboot is needed.
pub const FRAME_CLEAR_HISTORY: u8 = 0x72;
/// Request: host asks the device to export its complete logical device config
/// as a canonical `.mcbk` backup, streamed as `FRAME_RSP_CONFIG_CHUNK` frames
/// followed by `FRAME_RSP_CONFIG_DONE`. Payload: empty. Read-only/idempotent —
/// safe to retry. The Ed25519 identity seed/private key is never part of the
/// export (only the public key as informational source metadata); message
/// history, learned room sessions, replay state, battery/GPS/advert runtime
/// state are also excluded. See ADR-0020.
pub const FRAME_EXPORT_CONFIG: u8 = 0x73;
/// Request: start a config-import session. Payload:
/// `version(1) | total_len(2 LE) | crc32(4 LE)` (the canonical backup's
/// version, total length, and CRC-32). Validates version/length bounds and
/// resets any prior session. Replies `RSP_OK` or `RSP_ERROR(CONFIG_INVALID)`.
pub const FRAME_IMPORT_CONFIG_BEGIN: u8 = 0x74;
/// Request: stage one contiguous chunk of the backup. Payload:
/// `offset(2 LE) | data_len(1) | data(data_len)` with `data_len` in `1..=128`
/// and total payload `<= 131` bytes. Replies `RSP_OK` or
/// `RSP_ERROR(CONFIG_SEQUENCE)` on a gap/overlap/overrun; an exact retry of
/// already-staged bytes is idempotently accepted. See ADR-0020.
pub const FRAME_IMPORT_CONFIG_CHUNK: u8 = 0x75;
/// Request: validate the fully staged backup (exact length + CRC-32 + strict
/// schema/semantics), write it to the NVS journal `mc_bak/pending` as the
/// single commit point, reply `RSP_OK`, and reboot to apply atomically on
/// boot. Payload: empty.
pub const FRAME_IMPORT_CONFIG_COMMIT: u8 = 0x76;
/// Request: abort and clear the in-progress import staging/session. Payload:
/// empty. Replies `RSP_OK` (idempotent when no session exists).
pub const FRAME_IMPORT_CONFIG_ABORT: u8 = 0x77;
/// Response: one history entry in a streamed export sequence.
pub const FRAME_RSP_HISTORY_ENTRY: u8 = 0x84;
/// Response: terminal frame of a history export stream (no payload).
pub const FRAME_RSP_HISTORY_DONE: u8 = 0x85;
/// Response: one contact entry in a streamed contact enumeration.
pub const FRAME_RSP_CONTACT: u8 = 0x86;
/// Response: terminal frame of a contact enumeration stream (no payload).
pub const FRAME_RSP_CONTACTS_DONE: u8 = 0x87;
/// Response: one channel entry in a streamed channel enumeration.
pub const FRAME_RSP_CHANNEL: u8 = 0x88;
/// Response: terminal frame of a channel enumeration stream (no payload).
pub const FRAME_RSP_CHANNELS_DONE: u8 = 0x89;
/// Response: answer to [`FRAME_QUERY_ADVERT`].  Payload: the raw self-advert
/// card bytes, verbatim (see [`crate::advert::build_self_advert_card`]).
/// The frame's own 2-byte `payload_len` already carries the card length, so
/// there is deliberately no inner length field — decode with
/// [`decode_frame`] and treat the whole payload slice as the card.
pub const FRAME_RSP_ADVERT: u8 = 0x8A;
/// Response: one room-server contact in a streamed room enumeration
/// (answer to [`FRAME_QUERY_ROOMS`]). The guest password is deliberately
/// NOT echoed back — same precedent as [`FRAME_RSP_CHANNEL`] not echoing the
/// channel secret: it is credential material the host already knows (it
/// supplied it via [`FRAME_ADD_ROOM`]), and keeping it off every response
/// keeps the "no log/echo/error line ever carries the password" invariant
/// mechanical rather than call-site-discipline-dependent.
pub const FRAME_RSP_ROOM: u8 = 0x8B;
/// Response: terminal frame of a room enumeration stream (no payload).
pub const FRAME_RSP_ROOMS_DONE: u8 = 0x8C;
/// Response: answer to [`FRAME_QUERY_LOCK`]. Payload: [`RspLockPayload`].
/// The PIN itself is deliberately NOT echoed back — same precedent as
/// [`FRAME_RSP_ROOM`] not echoing the guest password — only whether one is
/// currently set.
pub const FRAME_RSP_LOCK: u8 = 0x8D;

/// Response: answer to [`FRAME_QUERY_REGION`]. Payload:
/// [`RspRegionPayload`] — the configured name, or an empty name when no
/// region is configured. Never echoes a derived key: the name is the only
/// provisioning-time value, and both host and browser derive the key with
/// [`crate::region::region_key`].
pub const FRAME_RSP_REGION: u8 = 0x8E;

/// Response: answer to [`FRAME_QUERY_DEVICE_INFO`]. Payload:
/// [`RspDeviceInfoPayload`] — the static board slug the image itself carries
/// in `esp_app_desc.version`, a device-info protocol version, and capability
/// flags. Always the full [`RSP_DEVICE_INFO_PAYLOAD_LEN`] bytes, whatever the
/// slug's length. (0x8E is `RSP_REGION`; 0x8F was the next free response code
/// when this pair was added — [`FRAME_RSP_NOTIF_DEFAULTS`] (0x90) now
/// follows it.)
pub const FRAME_RSP_DEVICE_INFO: u8 = 0x8F;

/// Response: answer to [`FRAME_QUERY_NOTIF_DEFAULTS`]. Payload:
/// [`NotifDefaultsPayload`] — `visual(1) | audible(1)`, the same encoding
/// [`FRAME_SET_NOTIF_DEFAULTS`] carries (see [`encode_rsp_notif_defaults`],
/// which delegates to [`encode_set_notif_defaults`] so the two can never
/// drift). Both firmware servers answer: `admin_server` from the live
/// `ProvisionedConfig` it also writes on `SET_NOTIF_DEFAULTS` (the config-store
/// struct in `firmware-core`), and `provisioning_server` from the staged config
/// a `SET_NOTIF_DEFAULTS` in the same session updated.
///
/// Code allocation: `0x90` is the next free response code — the response
/// block runs contiguously `0x80..=0x8F`, ending at
/// [`FRAME_RSP_DEVICE_INFO`], and nothing else claims `0x90`.
pub const FRAME_RSP_NOTIF_DEFAULTS: u8 = 0x90;

/// Response: one chunk of a streamed `FRAME_EXPORT_CONFIG` backup. Payload:
/// `offset(2 LE) | data_len(1) | data(data_len)` — the same layout as
/// `FRAME_IMPORT_CONFIG_CHUNK`, at most 131 bytes. Contains secret material
/// (channel secrets, room guest passwords, PINs): never log/print these bytes.
pub const FRAME_RSP_CONFIG_CHUNK: u8 = 0x91;

/// Response: terminal frame of a streamed config export. Payload:
/// `total_len(2 LE) | crc32(4 LE) | version(1)` — verified against the
/// assembled chunks and the backup's own CRC before the host accepts it.
pub const FRAME_RSP_CONFIG_DONE: u8 = 0x92;

// ── Error type ────────────────────────────────────────────────────────────────

/// Errors from provisioning frame encode/decode operations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProvError {
    /// Buffer is too short for a complete frame or payload.
    TruncatedFrame,
    /// Frame does not begin with `PROV_MAGIC`.
    BadMagic,
    /// CRC-16 check failed (corrupted frame).
    CrcMismatch,
    /// Payload is shorter than required for this frame type.
    TruncatedPayload,
    /// A name field exceeds `MAX_NAME_LEN`.
    NameTooLong,
    /// A name field contains bytes that are not valid UTF-8. The `UPDATE_*`
    /// frames validate display names at the decode boundary so a malformed
    /// rename cannot persist bytes the renderers would have to lossily
    /// replace.
    NameInvalidUtf8,
    /// The PIN exceeds `MAX_PIN_LEN`.
    PinTooLong,
    /// A room guest password exceeds `MAX_ROOM_PASSWORD_LEN`.
    PasswordTooLong,
    /// A room `out_path` field exceeds `MAX_ROOM_PATH_LEN`.
    PathTooLong,
    /// A `SET_LOCK_PIN` payload is not exactly `LOCK_PIN_LEN` bytes, or
    /// contains a byte that is not an ASCII digit (`b'0'..=b'9'`).
    LockPinInvalid,
    /// A region name is empty where one is required, too long, contains a
    /// byte outside upstream `RegionMap::is_name_char`, or starts with `$`
    /// (an upstream private region, whose keystore is unimplemented — v1
    /// deliberately rejects it rather than provisioning a name that can
    /// never derive a key).
    RegionNameInvalid,
    /// A board slug is longer than [`MAX_BOARD_SLUG_LEN`] or is not valid
    /// UTF-8. The slug is the same string the image carries in
    /// `esp_app_desc.version`, so an unrepresentable one is a build defect,
    /// not a runtime condition the device should paper over.
    BoardSlugInvalid,
    /// An `ADD_CHANNEL` payload's `key_len` byte is neither 16 nor 32 — the
    /// only two channel-secret widths this protocol supports. Rejected at
    /// decode rather than trusted downstream: every consumer indexes the
    /// 32-byte `secret` array with `key_len` (`channel_hash_var(&secret[..
    /// key_len])`), so an unvalidated out-of-range value is a slice-bounds
    /// panic waiting to happen the first time the channel is hashed or
    /// logged.
    KeyLenInvalid,
    /// An `UPDATE_CONTACT` flags byte is zero or carries an unknown bit.
    ContactUpdateFlagsInvalid,
    /// A config-chunk payload is malformed: zero data bytes, more than
    /// [`MAX_CONFIG_CHUNK_DATA_LEN`] data bytes, or a data length that
    /// disagrees with the payload length.
    ConfigChunkInvalid,
}

// ── Payload structs ───────────────────────────────────────────────────────────

/// Payload for `FRAME_ADD_CONTACT`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AddContactPayload {
    /// Ed25519 public key (32 bytes) — the contact identity.
    pub pubkey: [u8; 32],
    /// Whether this contact may pull telemetry (GPS fix) from us.
    pub telemetry_enable: bool,
    /// UTF-8 display name, padded with zeros to `MAX_NAME_LEN`.
    pub display_name: [u8; MAX_NAME_LEN],
    /// Actual byte length of `display_name` (0 ⇒ use pub_hash as label).
    pub display_name_len: u8,
}

/// Payload for `FRAME_DEL_CONTACT`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DelContactPayload {
    /// Full Ed25519 public key of the contact to remove.
    pub pubkey: [u8; 32],
}

/// Payload for `FRAME_UPDATE_CONTACT`.
///
/// Wire layout (variable, depending on `update_flags`):
/// `pubkey(32) | update_flags(1) | [telemetry_enable(1)] | [name_len(1) | name(name_len)]`.
/// Fields whose flag bit is not set are absent on the wire and left
/// unchanged in the stored contact; the corresponding struct fields below
/// hold their defaults (`false` / `0`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UpdateContactPayload {
    /// Full Ed25519 public key of the existing contact to update.
    pub pubkey: [u8; 32],
    /// Bitmask of [`CONTACT_UPDATE_TELEMETRY`] / [`CONTACT_UPDATE_NAME`].
    pub update_flags: u8,
    /// New telemetry flag; meaningful only when `CONTACT_UPDATE_TELEMETRY` is set.
    pub telemetry_enable: bool,
    /// UTF-8 display name, zero-padded to `MAX_NAME_LEN`; meaningful only
    /// when `CONTACT_UPDATE_NAME` is set (length 0 clears the name).
    pub display_name: [u8; MAX_NAME_LEN],
    /// Actual byte length of `display_name`.
    pub display_name_len: u8,
}

/// Payload for `FRAME_UPDATE_CHANNEL`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UpdateChannelPayload {
    /// Full 32-byte channel secret identifying the existing channel.
    pub secret: [u8; 32],
    /// UTF-8 channel name, zero-padded to `MAX_NAME_LEN`.
    pub name: [u8; MAX_NAME_LEN],
    /// Actual byte length of `name` (0 ⇒ clear the stored name).
    pub name_len: u8,
}

/// Payload for `FRAME_UPDATE_ROOM`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UpdateRoomPayload {
    /// Full Ed25519 public key of the existing room-server contact.
    pub pubkey: [u8; 32],
    /// UTF-8 display name, zero-padded to `MAX_NAME_LEN`.
    pub name: [u8; MAX_NAME_LEN],
    /// Actual byte length of `name` (0 ⇒ clear the stored name).
    pub name_len: u8,
}

/// Payload for `FRAME_ADD_CHANNEL`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AddChannelPayload {
    /// Symmetric channel secret (32 bytes).
    /// For 128-bit channels only bytes `[0..16]` carry the secret;
    /// bytes `[16..32]` are zero-padded.
    pub secret: [u8; 32],
    /// Number of secret bytes that are significant: 16 (128-bit) or 32 (256-bit).
    ///
    /// The device uses this to select the correct channel-hash computation:
    /// - `16`: `SHA-256(secret[0..16])[0]`
    /// - `32`: `SHA-256(secret)[0]`
    pub key_len: u8,
    /// If `true`, this channel is the primary (default) outgoing channel.
    pub primary: bool,
    /// UTF-8 channel name, padded with zeros to `MAX_NAME_LEN`.
    pub name: [u8; MAX_NAME_LEN],
    /// Actual byte length of `name`.
    pub name_len: u8,
}

/// Payload for `FRAME_DEL_CHANNEL`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DelChannelPayload {
    /// Full 32-byte channel secret identifying the channel to remove.
    pub secret: [u8; 32],
}

/// Payload for `FRAME_ADD_ROOM`.
///
/// Only the fields the host actually supplies at provisioning time: the
/// room's identity (pubkey), its guest password, and a display name.
/// `sync_since`, `permissions`, and `out_path` are runtime-learned state, not
/// host-supplied — they have no place in this payload (see ADR-0002 §7).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AddRoomPayload {
    /// Ed25519 public key (32 bytes) — the room server's identity.
    pub pubkey: [u8; 32],
    /// UTF-8 guest password, padded with zeros to `MAX_ROOM_PASSWORD_LEN`.
    pub guest_password: [u8; MAX_ROOM_PASSWORD_LEN],
    /// Actual byte length of `guest_password`.
    pub guest_password_len: u8,
    /// UTF-8 display name, padded with zeros to `MAX_NAME_LEN`.
    pub name: [u8; MAX_NAME_LEN],
    /// Actual byte length of `name` (0 ⇒ use pub_hash as label).
    pub name_len: u8,
}

/// Payload for `FRAME_DEL_ROOM`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DelRoomPayload {
    /// Full Ed25519 public key of the room to remove.
    pub pubkey: [u8; 32],
}

/// Payload for `FRAME_SET_NOTIF_DEFAULTS` and `FRAME_RSP_NOTIF_DEFAULTS`.
///
/// One struct, one encoding, both directions: the query answer IS the write
/// payload, so "what I just set" and "what the device reports" cannot
/// disagree about shape.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NotifDefaultsPayload {
    /// Enable visual notifications (screen flash / LED) on message receipt.
    pub visual: bool,
    /// Enable audible notifications (buzzer / speaker) on message receipt.
    pub audible: bool,
}

/// Payload for `FRAME_SET_PIN`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SetPinPayload {
    /// UTF-8 PIN bytes, padded with zeros to `MAX_PIN_LEN`.
    pub pin: [u8; MAX_PIN_LEN],
    /// Actual byte length of the PIN (0 ⇒ PIN not set / PIN lock disabled).
    pub pin_len: u8,
}

/// Payload for `FRAME_SET_DEVICE_NAME`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SetDeviceNamePayload {
    /// UTF-8 device display name, padded with zeros to `MAX_NAME_LEN`.
    pub name: [u8; MAX_NAME_LEN],
    /// Actual byte length of `name` (0 ⇒ clear the stored name).
    pub name_len: u8,
}

/// Payload for `FRAME_SET_LOCK_PIN`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SetLockPinPayload {
    /// The lock PIN — always exactly `LOCK_PIN_LEN` ASCII-digit bytes after
    /// a successful [`decode_set_lock_pin`].
    pub pin: [u8; LOCK_PIN_LEN],
}

/// Payload for `FRAME_SET_LOCK_CONFIG`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SetLockConfigPayload {
    /// Bitfield: see [`LOCK_SCREEN_ENABLE`] / [`LOCK_NO_DEVICE_DISABLE`].
    pub lock_flags: u8,
    /// Idle-timeout seconds before the lock trips. Not clamped by this
    /// decode function — clamping to `LOCK_TIMEOUT_MIN_S..=LOCK_TIMEOUT_MAX_S`
    /// is a firmware-core concern (the single source of truth all three
    /// configuration surfaces share — see the screen-lock plan's D1), not a
    /// wire-decode concern.
    pub lock_timeout_s: u16,
}

/// Payload for `FRAME_RSP_LOCK` (response to `FRAME_QUERY_LOCK`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RspLockPayload {
    /// Bitfield: see [`LOCK_SCREEN_ENABLE`] / [`LOCK_NO_DEVICE_DISABLE`].
    pub lock_flags: u8,
    /// Current idle-timeout seconds.
    pub lock_timeout_s: u16,
    /// `true` if a lock PIN is currently stored on the device. The PIN
    /// itself is never echoed back (see `FRAME_RSP_LOCK`'s doc comment).
    pub pin_set: bool,
}

/// Payload for `FRAME_SET_REGION`.
///
/// Wire layout: `name_len(1) | name(name_len)`. `name_len == 0` clears the
/// configured region. The same shape as `FRAME_SET_DEVICE_NAME` but with a
/// 31-byte ceiling and decode-path character/private-region validation,
/// because an invalid region silently changes on-air reach rather than just
/// a display label.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SetRegionPayload {
    /// UTF-8 region name, zero-padded to [`MAX_REGION_NAME_LEN`].
    pub name: [u8; MAX_REGION_NAME_LEN],
    /// Actual byte length of `name` (0 ⇒ clear the configured region).
    pub name_len: u8,
}

/// Payload for `FRAME_RSP_REGION` (response to `FRAME_QUERY_REGION`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RspRegionPayload {
    /// UTF-8 region name, zero-padded to [`MAX_REGION_NAME_LEN`].
    pub name: [u8; MAX_REGION_NAME_LEN],
    /// Actual byte length of `name` (0 ⇒ no region configured).
    pub name_len: u8,
}

/// Payload for `FRAME_RSP_DEVICE_INFO` (response to `FRAME_QUERY_DEVICE_INFO`).
///
/// Wire layout: `board_len(1) | board(16) | protocol_version(1) | flags(1)`
/// — always [`RSP_DEVICE_INFO_PAYLOAD_LEN`] (19) bytes, fixed-width for any
/// slug length. `board` is zero-padded past `board_len`.
///
/// The board slug is **the same string** as the image's
/// `esp_app_desc.version` (see `xtask::board_slug` and
/// `xtask::app_desc`): one source of truth, so "which board is this" cannot
/// be answered two different ways by the flasher and the provisioner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RspDeviceInfoPayload {
    /// UTF-8 board slug (`tdeck-plus`, `heltec-v4`, …), zero-padded to
    /// [`MAX_BOARD_SLUG_LEN`].
    pub board: [u8; MAX_BOARD_SLUG_LEN],
    /// Actual byte length of `board` (0 ⇒ the device reported no slug).
    pub board_len: u8,
    /// Device-info payload semantics the device speaks — see
    /// [`DEVICE_INFO_PROTOCOL_VERSION`].
    pub protocol_version: u8,
    /// Bitfield of `DEVICE_INFO_FLAG_*` capability bits. Unknown bits are
    /// ignored by decoders (never rejected), so a future flag is a compatible
    /// addition.
    pub flags: u8,
}

impl RspDeviceInfoPayload {
    /// Build a payload from a slug, zero-padding the fixed-width field.
    ///
    /// Fails closed on a slug longer than [`MAX_BOARD_SLUG_LEN`] or not valid
    /// UTF-8, rather than truncating it to something that names the wrong
    /// board.
    pub fn new(board: &[u8], protocol_version: u8, flags: u8) -> Result<Self, ProvError> {
        if board.len() > MAX_BOARD_SLUG_LEN {
            return Err(ProvError::BoardSlugInvalid);
        }
        if core::str::from_utf8(board).is_err() {
            return Err(ProvError::BoardSlugInvalid);
        }
        let mut padded = [0u8; MAX_BOARD_SLUG_LEN];
        padded[..board.len()].copy_from_slice(board);
        Ok(Self {
            board: padded,
            board_len: board.len() as u8,
            protocol_version,
            flags,
        })
    }

    /// The reported board slug as a string slice (empty when none was
    /// reported). [`RspDeviceInfoPayload::new`]/`decode_rsp_device_info`
    /// already guaranteed the significant bytes are UTF-8.
    pub fn board_slug(&self) -> &str {
        let len = core::cmp::min(self.board_len as usize, MAX_BOARD_SLUG_LEN);
        core::str::from_utf8(&self.board[..len]).unwrap_or("")
    }
}

/// Payload for `FRAME_RSP_STATUS` (response to `FRAME_QUERY_STATUS`).
///
/// The `gps_*` fields mirror the on-device admin-menu GPS status view
/// (read-only: fix state, coordinates + age, clock-sync state + age) so the
/// host `status` command surfaces the same three facts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RspStatusPayload {
    /// `true` if the device has been provisioned (CommitProvisioning was completed).
    pub provisioned: bool,
    /// Device's Ed25519 public key (32 bytes).
    pub pubkey: [u8; 32],
    /// Number of provisioned contacts (0 if unprovisioned).
    pub contact_count: u8,
    /// Number of provisioned channels (0 if unprovisioned).
    pub channel_count: u8,
    /// `true` if the GPS driver has ever obtained a fix since boot.
    pub gps_has_fix: bool,
    /// Latitude in units of 1e-7 degrees. Only meaningful when `gps_has_fix`.
    pub gps_lat_e7: i32,
    /// Longitude in units of 1e-7 degrees. Only meaningful when `gps_has_fix`.
    pub gps_lon_e7: i32,
    /// Seconds since the cached fix was captured. Only meaningful when `gps_has_fix`.
    pub gps_fix_age_secs: u32,
    /// `true` if the system clock has been set from a valid GPS date+time
    /// sentence ($GPRMC/$GNRMC) since boot.
    pub gps_clock_synced: bool,
    /// Seconds since the system clock was last synced from GPS. Only
    /// meaningful when `gps_clock_synced`.
    pub gps_clock_sync_age_secs: u32,
    /// Battery charge percentage, `0..=100`. Mirrors the same
    /// `battery::BatteryStatus` the radio telemetry RESPONSE and the
    /// admin-menu screen read — see that firmware module's docs for how it
    /// is derived (ADC voltage divider; no fuel-gauge IC on this board). `0`
    /// before the first ADC sample / on an unprovisioned device (battery ADC
    /// not yet initialised at that boot stage).
    pub battery_percent: u8,
    /// `true` if the battery is inferred to be charging. See
    /// `battery::BatteryStatus` docs (firmware) for the inference mechanism
    /// and its limits — this is a best-effort derived signal, not a direct
    /// hardware read.
    pub battery_charging: bool,
    /// Last live (post-divider, averaged) ADC millivolt reading —
    /// diagnostic-only field added for the 2026-07-05 ADC-calibration
    /// investigation (see firmware `battery` module docs' "raw_mv" section).
    /// Unlike `battery_percent`, this is NOT frozen while charging: it always
    /// reflects the current live voltage, so it can be compared directly
    /// against a multimeter reading or the charge-status LED. `0` before the
    /// first ADC sample / on an unprovisioned device.
    pub battery_raw_mv: u16,
    /// Last known non-charge-inflated ("resting") millivolt reading — the
    /// same frozen basis `battery_percent` is derived from, but as raw
    /// millivolts rather than a lossy-rounded percentage (see firmware
    /// `battery` module docs' "held_raw_mv" section). Added for the
    /// full-anchor-and-held-raw-exposure work (2026-07-05): because USB
    /// carries both the host CLI UART and charge power on this board, any
    /// live CLI read of `battery_raw_mv` is necessarily taken while the
    /// charger's contaminated rail is on the pin. This field is instead
    /// frozen the instant charging starts (same latch as `battery_percent`),
    /// so reading it after a brief unplug/replug cycle (to re-attach the
    /// CLI) surfaces the true pre-charge pack voltage, contamination-free.
    /// `0` before the first ADC sample / on an unprovisioned device.
    pub battery_held_raw_mv: u16,
    /// Coarse battery bucket, `0..=4` — the same shape as
    /// `firmware_core::ui::battery_indicator::level_to_indicator_level`'s
    /// output (`Unknown=0`, `Charging=1`, `Low=2`, `Partial=3`, `Full=4`).
    /// This is the SAME gated value the on-device header indicator and
    /// admin-menu `L:` row show — `Unknown` until this boot's first
    /// peak-hold window has closed (see firmware `battery` module docs'
    /// "Boot-settled display gate" section), not a live, possibly
    /// boot-sagged bucket. Added alongside `battery_confirmed` (below) to
    /// close the wire-level gap left by
    /// `meshcadet-battery-unknown-until-window-settles`: without this pair,
    /// a host/companion client reading only `battery_percent` cannot tell
    /// "still settling" from "genuinely low." On a legacy payload that
    /// predates this field (`payload.len() < 61`), `decode_rsp_status`
    /// derives this from `battery_percent`/`battery_charging` via
    /// approximate percent-domain analogs of firmware-core's
    /// `LEVEL_LOW_PARTIAL_MV`/`LEVEL_PARTIAL_FULL_MV` thresholds, so an old
    /// device continues to render its real bucket rather than being
    /// misread as permanently unsettled — see `decode_rsp_status`'s own doc.
    pub battery_level: u8,
    /// `true` once THIS boot's first peak-hold window has closed and
    /// `battery_level`/`battery_percent` are a trustworthy read rather than
    /// a boot-time seed that can sag below its true bucket. Deliberately
    /// NOT the firmware `BatteryStatus::confirmed` NVS-trust latch — that
    /// flag is already `true` at construction on any device with persisted
    /// flash history (see firmware `battery` module docs' "Boot-settled
    /// display gate" section, "trap" note), which would silently defeat the
    /// exact settling-vs-low distinction this field exists to make — the
    /// general failure shape is reusing a differently-scoped "confirmed"
    /// flag as the gate for something it was never meant to gate, when
    /// that flag is already latched true for an unrelated reason. `false`
    /// on an unprovisioned
    /// device (no ADC sample taken yet) and on a legacy pre-field payload
    /// decode default is `true` (see `battery_level`'s doc) — an old
    /// firmware predates the settling gate entirely, so its one reading is
    /// the only one there is.
    pub battery_confirmed: bool,
}

/// Payload for `FRAME_RSP_IDENTITY`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RspIdentityPayload {
    /// Device's Ed25519 public key (32 bytes).
    pub pubkey: [u8; 32],
    /// 1-byte routing hash = `pubkey[0]`.
    pub pub_hash: u8,
    /// UTF-8 device display name, zero-padded to `MAX_NAME_LEN`.
    pub device_name: [u8; MAX_NAME_LEN],
    /// Actual byte length of `device_name` (0 ⇒ no name set; callers fall
    /// back to a pub_hash-derived label).
    pub device_name_len: u8,
}

/// Payload for `FRAME_RSP_CONTACT` (one entry in a contact enumeration).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RspContactPayload {
    /// 0-based index of this contact in the device's configured list.
    pub index: u8,
    /// Contact Ed25519 public key (32 bytes) — the contact identity.
    pub pubkey: [u8; 32],
    /// Whether this contact may pull our GPS telemetry.
    pub telemetry_enable: bool,
    /// UTF-8 display name, zero-padded to `MAX_NAME_LEN`.
    pub display_name: [u8; MAX_NAME_LEN],
    /// Actual byte length of `display_name` (0 ⇒ use pub_hash as label).
    pub display_name_len: u8,
}

/// Payload for `FRAME_RSP_CHANNEL` (one entry in a channel enumeration).
///
/// The 32-byte channel secret is intentionally **not** echoed back: it is
/// symmetric key material, and the on-air `channel_hash` (1-byte identifier)
/// plus the name are sufficient to verify "matching what was provisioned".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RspChannelPayload {
    /// 0-based index of this channel in the device's configured list.
    pub index: u8,
    /// 1-byte on-air channel hash identifier (`SHA-256(secret[..key_len])[0]`).
    pub channel_hash: u8,
    /// Number of significant secret bytes: 16 (128-bit) or 32 (256-bit).
    pub key_len: u8,
    /// If `true`, this channel is the primary (default) outgoing channel.
    pub primary: bool,
    /// UTF-8 channel name, zero-padded to `MAX_NAME_LEN`.
    pub name: [u8; MAX_NAME_LEN],
    /// Actual byte length of `name`.
    pub name_len: u8,
}

/// Payload for `FRAME_RSP_ROOM` (one entry in a room enumeration).
///
/// The guest password is intentionally **not** echoed back — see
/// [`FRAME_RSP_ROOM`]'s doc comment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RspRoomPayload {
    /// 0-based index of this room in the device's configured list.
    pub index: u8,
    /// Room server's Ed25519 public key (32 bytes) — the room identity.
    pub pubkey: [u8; 32],
    /// Persisted sync watermark: posts with `post_ts <= sync_since` have
    /// already been delivered to this device (see `protocol::room`'s
    /// `sync_since` docs).
    pub sync_since: u32,
    /// Raw `protocol::room::RoomPermission` byte last granted at login
    /// (`RoomPermission::from_u8` decodes it).
    pub permissions: u8,
    /// Learned mesh-route path to the room server, zero-padded to
    /// `MAX_ROOM_PATH_LEN`. Empty (`out_path_len == 0`) until a login or
    /// keep-alive response has taught the device a path.
    pub out_path: [u8; MAX_ROOM_PATH_LEN],
    /// Actual byte length of `out_path` (0 ⇒ no path learned yet).
    pub out_path_len: u8,
    /// UTF-8 display name, zero-padded to `MAX_NAME_LEN`.
    pub name: [u8; MAX_NAME_LEN],
    /// Actual byte length of `name`.
    pub name_len: u8,
}

/// Payload for `FRAME_IMPORT_CONFIG_BEGIN`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImportConfigBeginPayload {
    /// `.mcbk` schema version the host intends to send.
    pub version: u8,
    /// Exact total backup length in bytes (including header and CRC trailer).
    pub total_len: u16,
    /// CRC-32 (IEEE) over the backup bytes excluding the 4-byte CRC trailer.
    pub crc32: u32,
}

/// Payload for `FRAME_IMPORT_CONFIG_CHUNK` and `FRAME_RSP_CONFIG_CHUNK`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConfigChunkPayload {
    /// Byte offset into the backup (contiguous from 0).
    pub offset: u16,
    /// Number of significant bytes in `data` (`1..=MAX_CONFIG_CHUNK_DATA_LEN`).
    pub data_len: u8,
    /// Chunk bytes, zero-padded to `MAX_CONFIG_CHUNK_DATA_LEN`.
    pub data: [u8; MAX_CONFIG_CHUNK_DATA_LEN],
}

/// Payload for `FRAME_RSP_CONFIG_DONE`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RspConfigDonePayload {
    /// Total bytes the device streamed (matches the backup's header length).
    pub total_len: u16,
    /// CRC-32 (IEEE) of the streamed backup bytes excluding its last 4 bytes.
    pub crc32: u32,
    /// `.mcbk` schema version of the streamed backup.
    pub version: u8,
}

/// Payload for `FRAME_RSP_ERROR`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RspErrorPayload {
    /// Error code (application-defined; 0 = generic error).
    pub error_code: u8,
    /// UTF-8 error message, padded with zeros to `MAX_ERR_MSG_LEN`.
    pub msg: [u8; MAX_ERR_MSG_LEN],
    /// Actual byte length of `msg`.
    pub msg_len: u8,
}

// ── Frame-level encode / decode ───────────────────────────────────────────────

/// Encode a provisioning frame into `out`.
///
/// Writes `MAGIC | frame_type | len_lo | len_hi | payload | crc_lo | crc_hi`.
/// Returns the total number of bytes written (= `FRAME_OVERHEAD + payload.len()`).
///
/// `out` must be at least `FRAME_OVERHEAD + payload.len()` bytes.
pub fn encode_frame(frame_type: u8, payload: &[u8], out: &mut [u8]) -> usize {
    let plen = payload.len();
    out[0] = PROV_MAGIC[0];
    out[1] = PROV_MAGIC[1];
    out[2] = frame_type;
    out[3] = (plen & 0xFF) as u8;
    out[4] = ((plen >> 8) & 0xFF) as u8;
    if plen > 0 {
        out[5..5 + plen].copy_from_slice(payload);
    }
    let crc = crc16(&out[..5 + plen]);
    out[5 + plen] = (crc & 0xFF) as u8;
    out[5 + plen + 1] = ((crc >> 8) & 0xFF) as u8;
    FRAME_OVERHEAD + plen
}

/// USB full-speed bulk endpoints (this device's USB-Serial-JTAG peripheral
/// included) use a 64-byte max packet size.
const USB_FS_MAX_PACKET_SIZE: usize = 64;

/// Whether a `total_len`-byte frame (i.e. `FRAME_OVERHEAD + payload.len()`,
/// [`encode_frame`]'s return value) lands on an EXACT multiple of the USB
/// full-speed max packet size (64 bytes) and therefore needs its final byte
/// written as a separate transfer to guarantee the last USB packet is short.
///
/// 64-BYTE-MULTIPLE FRAME HAZARD (audited across this protocol's reply
/// frame builders; not the current connect-wedge defect — see
/// `docs/provisioning-connect-verification-kit.md`): a USB bulk transfer
/// whose total length is an exact multiple of the endpoint's max packet
/// size needs a following short (or zero-length) packet to signal
/// completion; without one, the host can wait for more data rather than
/// treating the transfer as done. MeshCore's own firmware tracker documents
/// exactly this class delaying/timing out a device-info reply on first
/// connect (`OffbandMesh/meshcore-firmware#1093`). Several reply frame
/// builders in this protocol can reach an exact 64- or 128-byte total for a
/// reachable input — `RSP_STATUS` (68 bytes, fixed) is NOT one of them, but
/// e.g. `RSP_IDENTITY` at a 23-character device name, or `RSP_ADVERT` at an
/// 18-character device name, are (see this function's test module for the
/// full audited list, pinned as regression tests).
///
/// UPSTREAM CAVEAT, carried forward, not resolved: MeshCore's own fix for
/// this class is on hold — `OffbandMesh/meshcore-firmware#1093` reports it
/// "on hold after review found a regression" — so it has not shipped
/// upstream. This port's fix (`send_frame`'s split write+flush at the
/// boundary, in `firmware/src/admin_server.rs` and
/// `firmware/src/provisioning_server.rs`) is a different implementation and
/// is not known to share that regression, but it has not been proven not to
/// either: this crate is xtensa-only and no Xtensa toolchain is available to
/// device-verify it in every environment this fix has been developed in.
/// Watch for a regression in this class (a reply that arrives truncated, or
/// the host waiting past a seemingly-complete reply) if similar symptoms
/// appear post-deploy.
///
/// This is a pure, host-testable predicate deliberately factored out of
/// `send_frame` (`firmware/src/admin_server.rs` /
/// `firmware/src/provisioning_server.rs`, both xtensa-only and therefore
/// compile-unverified in this container — see those files' own doc
/// comments) so the boundary condition itself can be exercised and pinned
/// on host, even though the actual split-write fix that consumes it cannot.
pub fn frame_needs_usb_packet_split(total_len: usize) -> bool {
    total_len > 0 && total_len.is_multiple_of(USB_FS_MAX_PACKET_SIZE)
}

/// Decode a provisioning frame from `buf`.
///
/// On success, returns `(frame_type, payload_slice)` where `payload_slice` is a
/// sub-slice of `buf` (zero-copy).
///
/// On failure:
/// - `BadMagic` — `buf` does not start with `PROV_MAGIC`.
/// - `TruncatedFrame` — `buf` is too short for the complete frame.
/// - `CrcMismatch` — the trailing CRC-16 does not match.
pub fn decode_frame(buf: &[u8]) -> Result<(u8, &[u8]), ProvError> {
    if buf.len() < FRAME_OVERHEAD {
        return Err(ProvError::TruncatedFrame);
    }
    if buf[0] != PROV_MAGIC[0] || buf[1] != PROV_MAGIC[1] {
        return Err(ProvError::BadMagic);
    }
    let frame_type = buf[2];
    let plen = buf[3] as usize | ((buf[4] as usize) << 8);
    let total = FRAME_OVERHEAD + plen;
    if buf.len() < total {
        return Err(ProvError::TruncatedFrame);
    }
    let crc_expected = buf[5 + plen] as u16 | ((buf[5 + plen + 1] as u16) << 8);
    let crc_actual = crc16(&buf[..5 + plen]);
    if crc_actual != crc_expected {
        return Err(ProvError::CrcMismatch);
    }
    Ok((frame_type, &buf[5..5 + plen]))
}

// ── Payload encode functions ──────────────────────────────────────────────────

/// Encode an `AddContact` payload.  Returns bytes written.
///
/// Wire layout: `pubkey(32) | telemetry_enable(1) | name_len(1) | name(name_len)`
pub fn encode_add_contact(
    pubkey: &[u8; 32],
    telemetry_enable: bool,
    display_name: &[u8],
    out: &mut [u8],
) -> usize {
    let name_len = display_name.len().min(MAX_NAME_LEN);
    out[0..32].copy_from_slice(pubkey);
    out[32] = telemetry_enable as u8;
    out[33] = name_len as u8;
    out[34..34 + name_len].copy_from_slice(&display_name[..name_len]);
    34 + name_len
}

/// Encode a `QueryAdvert` payload.  Returns bytes written (always 4).
///
/// Wire layout: `host_unix_time(4 LE)`
pub fn encode_query_advert(host_unix_time: u32, out: &mut [u8]) -> usize {
    out[0..4].copy_from_slice(&host_unix_time.to_le_bytes());
    4
}

/// Encode a `DelContact` payload.  Returns bytes written (always 32).
///
/// Wire layout: `pubkey(32)`
pub fn encode_del_contact(pubkey: &[u8; 32], out: &mut [u8]) -> usize {
    out[0..32].copy_from_slice(pubkey);
    32
}

/// Validate an update frame's display name (<= [`MAX_NAME_LEN`] bytes and
/// valid UTF-8). Shared by encode and decode so both sides reject the same
/// malformed payloads rather than silently truncating or persisting bad bytes.
fn validate_update_name(name: &[u8]) -> Result<(), ProvError> {
    if name.len() > MAX_NAME_LEN {
        return Err(ProvError::NameTooLong);
    }
    if core::str::from_utf8(name).is_err() {
        return Err(ProvError::NameInvalidUtf8);
    }
    Ok(())
}

/// Encode an `UpdateContact` payload. Returns bytes written.
///
/// Wire layout: `pubkey(32) | update_flags(1) | [telemetry_enable(1)] |
/// [name_len(1) | name(name_len)]` — the telemetry byte is present iff
/// `telemetry_enable` is `Some`, and the length-prefixed name is present iff
/// `display_name` is `Some` (an empty slice clears the name). At least one
/// field must be supplied.
pub fn encode_update_contact(
    pubkey: &[u8; 32],
    telemetry_enable: Option<bool>,
    display_name: Option<&[u8]>,
    out: &mut [u8],
) -> Result<usize, ProvError> {
    let mut flags = 0u8;
    if telemetry_enable.is_some() {
        flags |= CONTACT_UPDATE_TELEMETRY;
    }
    if let Some(name) = display_name {
        validate_update_name(name)?;
        flags |= CONTACT_UPDATE_NAME;
    }
    if flags == 0 {
        return Err(ProvError::ContactUpdateFlagsInvalid);
    }
    out[0..32].copy_from_slice(pubkey);
    out[32] = flags;
    let mut off = 33;
    if let Some(telemetry) = telemetry_enable {
        out[off] = telemetry as u8;
        off += 1;
    }
    if let Some(name) = display_name {
        out[off] = name.len() as u8;
        off += 1;
        out[off..off + name.len()].copy_from_slice(name);
        off += name.len();
    }
    Ok(off)
}

/// Encode an `UpdateChannel` payload. Returns bytes written.
///
/// Wire layout: `secret(32) | name_len(1) | name(name_len)` — an empty name
/// clears the channel's display name while preserving the secret, `key_len`,
/// and default/primary flag.
pub fn encode_update_channel(
    secret: &[u8; 32],
    name: &[u8],
    out: &mut [u8],
) -> Result<usize, ProvError> {
    validate_update_name(name)?;
    out[0..32].copy_from_slice(secret);
    out[32] = name.len() as u8;
    out[33..33 + name.len()].copy_from_slice(name);
    Ok(33 + name.len())
}

/// Encode an `UpdateRoom` payload. Returns bytes written.
///
/// Wire layout: `pubkey(32) | name_len(1) | name(name_len)` — an empty name
/// clears the room's display name while preserving its role, guest password,
/// room extras, and every other contact field.
pub fn encode_update_room(
    pubkey: &[u8; 32],
    name: &[u8],
    out: &mut [u8],
) -> Result<usize, ProvError> {
    validate_update_name(name)?;
    out[0..32].copy_from_slice(pubkey);
    out[32] = name.len() as u8;
    out[33..33 + name.len()].copy_from_slice(name);
    Ok(33 + name.len())
}

/// Encode an `AddChannel` payload.  Returns bytes written.
///
/// Wire layout: `secret(32) | key_len(1) | primary(1) | name_len(1) | name(name_len)`
///
/// `key_len` must be 16 (128-bit channel) or 32 (256-bit channel).
pub fn encode_add_channel(
    secret: &[u8; 32],
    key_len: u8,
    primary: bool,
    name: &[u8],
    out: &mut [u8],
) -> usize {
    let name_len = name.len().min(MAX_NAME_LEN);
    out[0..32].copy_from_slice(secret);
    out[32] = key_len;
    out[33] = primary as u8;
    out[34] = name_len as u8;
    out[35..35 + name_len].copy_from_slice(&name[..name_len]);
    35 + name_len
}

/// Encode a `DelChannel` payload.  Returns bytes written (always 32).
///
/// Wire layout: `secret(32)`
pub fn encode_del_channel(secret: &[u8; 32], out: &mut [u8]) -> usize {
    out[0..32].copy_from_slice(secret);
    32
}

/// Encode an `AddRoom` payload.  Returns bytes written.
///
/// Wire layout: `pubkey(32) | guest_password_len(1) | guest_password(N) |
/// name_len(1) | name(M)`
pub fn encode_add_room(
    pubkey: &[u8; 32],
    guest_password: &[u8],
    name: &[u8],
    out: &mut [u8],
) -> usize {
    let pw_len = guest_password.len().min(MAX_ROOM_PASSWORD_LEN);
    let name_len = name.len().min(MAX_NAME_LEN);
    out[0..32].copy_from_slice(pubkey);
    out[32] = pw_len as u8;
    out[33..33 + pw_len].copy_from_slice(&guest_password[..pw_len]);
    let name_off = 33 + pw_len;
    out[name_off] = name_len as u8;
    out[name_off + 1..name_off + 1 + name_len].copy_from_slice(&name[..name_len]);
    name_off + 1 + name_len
}

/// Encode a `DelRoom` payload.  Returns bytes written (always 32).
///
/// Wire layout: `pubkey(32)` — identical shape to [`encode_del_contact`],
/// reused directly rather than re-implemented.
pub fn encode_del_room(pubkey: &[u8; 32], out: &mut [u8]) -> usize {
    encode_del_contact(pubkey, out)
}

/// Encode a `SetNotifDefaults` payload.  Returns bytes written (always 2).
///
/// Wire layout: `visual(1) | audible(1)`
pub fn encode_set_notif_defaults(visual: bool, audible: bool, out: &mut [u8]) -> usize {
    out[0] = visual as u8;
    out[1] = audible as u8;
    2
}

/// Encode an `RspNotifDefaults` payload (answer to
/// [`FRAME_QUERY_NOTIF_DEFAULTS`]).  Returns bytes written (always 2).
///
/// Wire layout: `visual(1) | audible(1)` — literally [`encode_set_notif_defaults`]
/// delegated, not re-implemented: the read-back and the write it echoes are
/// one encoding by construction.
pub fn encode_rsp_notif_defaults(payload: &NotifDefaultsPayload, out: &mut [u8]) -> usize {
    encode_set_notif_defaults(payload.visual, payload.audible, out)
}

/// Encode a `SetPin` payload.  Returns bytes written.
///
/// Wire layout: `pin_len(1) | pin(pin_len)`
pub fn encode_set_pin(pin: &[u8], out: &mut [u8]) -> usize {
    let pin_len = pin.len().min(MAX_PIN_LEN);
    out[0] = pin_len as u8;
    out[1..1 + pin_len].copy_from_slice(&pin[..pin_len]);
    1 + pin_len
}

/// Encode a `SetDeviceName` payload.  Returns bytes written.
///
/// Wire layout: `name_len(1) | name(name_len)`
pub fn encode_set_device_name(name: &[u8], out: &mut [u8]) -> usize {
    let name_len = name.len().min(MAX_NAME_LEN);
    out[0] = name_len as u8;
    out[1..1 + name_len].copy_from_slice(&name[..name_len]);
    1 + name_len
}

/// Encode a `SetLockPin` payload.  Returns bytes written (always `LOCK_PIN_LEN`).
///
/// Wire layout: `pin(LOCK_PIN_LEN)`.
///
/// Unlike [`encode_set_pin`] (which accepts up to `MAX_PIN_LEN` arbitrary
/// bytes and silently truncates), this takes a fixed-size `[u8; LOCK_PIN_LEN]`
/// — there is no length to truncate. Content validation (ASCII-digit-only)
/// is a decode-path concern; see [`decode_set_lock_pin`].
pub fn encode_set_lock_pin(pin: &[u8; LOCK_PIN_LEN], out: &mut [u8]) -> usize {
    out[0..LOCK_PIN_LEN].copy_from_slice(pin);
    LOCK_PIN_LEN
}

/// Encode a `SetLockConfig` payload.  Returns bytes written (always 3).
///
/// Wire layout: `lock_flags(1) | lock_timeout_s(2 LE)`
pub fn encode_set_lock_config(lock_flags: u8, lock_timeout_s: u16, out: &mut [u8]) -> usize {
    out[0] = lock_flags;
    out[1..3].copy_from_slice(&lock_timeout_s.to_le_bytes());
    3
}

/// Encode an `RspLock` payload.  Returns bytes written (always 4).
///
/// Wire layout: `lock_flags(1) | lock_timeout_s(2 LE) | pin_set(1)`
pub fn encode_rsp_lock(payload: &RspLockPayload, out: &mut [u8]) -> usize {
    out[0] = payload.lock_flags;
    out[1..3].copy_from_slice(&payload.lock_timeout_s.to_le_bytes());
    out[3] = payload.pin_set as u8;
    4
}

/// Encode a `SetRegion` payload.  Returns bytes written.
///
/// Wire layout: `name_len(1) | name(name_len)`. An empty `name` is the
/// explicit clear command and is accepted; any non-empty name is validated
/// with [`crate::region::validate_region_name`] (fail closed rather than
/// sending a name the device will reject or a private region it cannot key).
pub fn encode_set_region(name: &[u8], out: &mut [u8]) -> Result<usize, ProvError> {
    if !name.is_empty() {
        crate::region::validate_region_name(name).map_err(|_| ProvError::RegionNameInvalid)?;
    }
    out[0] = name.len() as u8;
    out[1..1 + name.len()].copy_from_slice(name);
    Ok(1 + name.len())
}

/// Encode an `RspRegion` payload.  Returns bytes written.
///
/// Wire layout: `name_len(1) | name(name_len)`. An empty name is valid (no
/// region configured).
pub fn encode_rsp_region(name: &[u8], out: &mut [u8]) -> Result<usize, ProvError> {
    if !name.is_empty() {
        crate::region::validate_region_name(name).map_err(|_| ProvError::RegionNameInvalid)?;
    }
    out[0] = name.len() as u8;
    out[1..1 + name.len()].copy_from_slice(name);
    Ok(1 + name.len())
}

/// Encode a `RspDeviceInfo` payload.  Returns bytes written (always
/// [`RSP_DEVICE_INFO_PAYLOAD_LEN`]).
///
/// Wire layout: `board_len(1) | board(16) | protocol_version(1) | flags(1)`.
/// The board field is copied verbatim and zero-padded to its fixed width, so
/// every device-info frame has the same length regardless of board.
pub fn encode_rsp_device_info(
    payload: &RspDeviceInfoPayload,
    out: &mut [u8],
) -> Result<usize, ProvError> {
    if payload.board_len as usize > MAX_BOARD_SLUG_LEN {
        return Err(ProvError::BoardSlugInvalid);
    }
    out[0] = payload.board_len;
    out[1..1 + MAX_BOARD_SLUG_LEN].copy_from_slice(&payload.board);
    out[1 + MAX_BOARD_SLUG_LEN] = payload.protocol_version;
    out[2 + MAX_BOARD_SLUG_LEN] = payload.flags;
    Ok(RSP_DEVICE_INFO_PAYLOAD_LEN)
}

/// Encode an `RspStatus` payload.  Returns bytes written (always 59).
///
/// Wire layout: `provisioned(1) | pubkey(32) | contact_count(1) | channel_count(1) |
/// gps_has_fix(1) | gps_lat_e7(4 LE) | gps_lon_e7(4 LE) | gps_fix_age_secs(4 LE) |
/// gps_clock_synced(1) | gps_clock_sync_age_secs(4 LE) | battery_percent(1) |
/// battery_charging(1) | battery_raw_mv(2 LE) | battery_held_raw_mv(2 LE)`
pub fn encode_rsp_status(payload: &RspStatusPayload, out: &mut [u8]) -> usize {
    out[0] = payload.provisioned as u8;
    out[1..33].copy_from_slice(&payload.pubkey);
    out[33] = payload.contact_count;
    out[34] = payload.channel_count;
    out[35] = payload.gps_has_fix as u8;
    out[36..40].copy_from_slice(&payload.gps_lat_e7.to_le_bytes());
    out[40..44].copy_from_slice(&payload.gps_lon_e7.to_le_bytes());
    out[44..48].copy_from_slice(&payload.gps_fix_age_secs.to_le_bytes());
    out[48] = payload.gps_clock_synced as u8;
    out[49..53].copy_from_slice(&payload.gps_clock_sync_age_secs.to_le_bytes());
    out[53] = payload.battery_percent;
    out[54] = payload.battery_charging as u8;
    out[55..57].copy_from_slice(&payload.battery_raw_mv.to_le_bytes());
    out[57..59].copy_from_slice(&payload.battery_held_raw_mv.to_le_bytes());
    out[59] = payload.battery_level;
    out[60] = payload.battery_confirmed as u8;
    61
}

/// Encode an `RspIdentity` payload.  Returns bytes written.
///
/// Wire layout: `pubkey(32) | pub_hash(1) | name_len(1) | name(name_len)`
pub fn encode_rsp_identity(pubkey: &[u8; 32], device_name: &[u8], out: &mut [u8]) -> usize {
    let name_len = device_name.len().min(MAX_NAME_LEN);
    out[0..32].copy_from_slice(pubkey);
    out[32] = pubkey[0]; // pub_hash = pubkey[0]
    out[33] = name_len as u8;
    out[34..34 + name_len].copy_from_slice(&device_name[..name_len]);
    34 + name_len
}

/// Encode an `RspContact` payload.  Returns bytes written.
///
/// Wire layout: `index(1) | pubkey(32) | telemetry(1) | name_len(1) | name(name_len)`
///
/// Maximum size: `35 + MAX_NAME_LEN` (67 bytes), within the host's per-frame
/// payload guard (`MAX_RSP_HISTORY_ENTRY_PAYLOAD` = 72).
pub fn encode_rsp_contact(
    index: u8,
    pubkey: &[u8; 32],
    telemetry_enable: bool,
    name: &[u8],
    out: &mut [u8],
) -> usize {
    let name_len = name.len().min(MAX_NAME_LEN);
    out[0] = index;
    out[1..33].copy_from_slice(pubkey);
    out[33] = telemetry_enable as u8;
    out[34] = name_len as u8;
    out[35..35 + name_len].copy_from_slice(&name[..name_len]);
    35 + name_len
}

/// Encode an `RspChannel` payload.  Returns bytes written.
///
/// Wire layout: `index(1) | channel_hash(1) | key_len(1) | primary(1) | name_len(1) | name(name_len)`
///
/// Maximum size: `5 + MAX_NAME_LEN` (37 bytes).
pub fn encode_rsp_channel(
    index: u8,
    channel_hash: u8,
    key_len: u8,
    primary: bool,
    name: &[u8],
    out: &mut [u8],
) -> usize {
    let name_len = name.len().min(MAX_NAME_LEN);
    out[0] = index;
    out[1] = channel_hash;
    out[2] = key_len;
    out[3] = primary as u8;
    out[4] = name_len as u8;
    out[5..5 + name_len].copy_from_slice(&name[..name_len]);
    5 + name_len
}

/// Encode an `RspRoom` payload.  Returns bytes written.
///
/// Wire layout: `index(1) | pubkey(32) | sync_since(4 LE) | permissions(1) |
/// out_path_len(1) | out_path(P) | name_len(1) | name(N)`
///
/// Maximum size: `40 + MAX_ROOM_PATH_LEN + MAX_NAME_LEN` (136 bytes).
#[allow(clippy::too_many_arguments)]
pub fn encode_rsp_room(
    index: u8,
    pubkey: &[u8; 32],
    sync_since: u32,
    permissions: u8,
    out_path: &[u8],
    name: &[u8],
    out: &mut [u8],
) -> usize {
    let out_path_len = out_path.len().min(MAX_ROOM_PATH_LEN);
    let name_len = name.len().min(MAX_NAME_LEN);
    out[0] = index;
    out[1..33].copy_from_slice(pubkey);
    out[33..37].copy_from_slice(&sync_since.to_le_bytes());
    out[37] = permissions;
    out[38] = out_path_len as u8;
    out[39..39 + out_path_len].copy_from_slice(&out_path[..out_path_len]);
    let name_off = 39 + out_path_len;
    out[name_off] = name_len as u8;
    out[name_off + 1..name_off + 1 + name_len].copy_from_slice(&name[..name_len]);
    name_off + 1 + name_len
}

/// Encode an `ImportConfigBegin` payload. Returns bytes written (always 7).
///
/// Wire layout: `version(1) | total_len(2 LE) | crc32(4 LE)`.
pub fn encode_import_config_begin(
    version: u8,
    total_len: u16,
    crc32: u32,
    out: &mut [u8],
) -> usize {
    out[0] = version;
    out[1..3].copy_from_slice(&total_len.to_le_bytes());
    out[3..7].copy_from_slice(&crc32.to_le_bytes());
    IMPORT_CONFIG_BEGIN_PAYLOAD_LEN
}

/// Encode a config chunk payload (`FRAME_IMPORT_CONFIG_CHUNK` or
/// `FRAME_RSP_CONFIG_CHUNK`). Returns bytes written (`3 + data.len()`).
///
/// Rejects an empty or over-128-byte chunk with `ConfigChunkInvalid` instead
/// of silently truncating — a truncated chunk would corrupt the staged backup.
pub fn encode_config_chunk(offset: u16, data: &[u8], out: &mut [u8]) -> Result<usize, ProvError> {
    if data.is_empty() || data.len() > MAX_CONFIG_CHUNK_DATA_LEN {
        return Err(ProvError::ConfigChunkInvalid);
    }
    out[0..2].copy_from_slice(&offset.to_le_bytes());
    out[2] = data.len() as u8;
    out[3..3 + data.len()].copy_from_slice(data);
    Ok(CONFIG_CHUNK_HEADER_LEN + data.len())
}

/// Encode a `RspConfigChunk` payload. Same layout and limits as
/// [`encode_config_chunk`].
pub fn encode_rsp_config_chunk(
    offset: u16,
    data: &[u8],
    out: &mut [u8],
) -> Result<usize, ProvError> {
    encode_config_chunk(offset, data, out)
}

/// Encode a `RspConfigDone` payload. Returns bytes written (always 7).
///
/// Wire layout: `total_len(2 LE) | crc32(4 LE) | version(1)`.
pub fn encode_rsp_config_done(total_len: u16, crc32: u32, version: u8, out: &mut [u8]) -> usize {
    out[0..2].copy_from_slice(&total_len.to_le_bytes());
    out[2..6].copy_from_slice(&crc32.to_le_bytes());
    out[6] = version;
    RSP_CONFIG_DONE_PAYLOAD_LEN
}

/// Encode an `RspError` payload.  Returns bytes written.
///
/// Wire layout: `error_code(1) | msg_len(1) | msg(msg_len)`
pub fn encode_rsp_error(error_code: u8, msg: &[u8], out: &mut [u8]) -> usize {
    let msg_len = msg.len().min(MAX_ERR_MSG_LEN);
    out[0] = error_code;
    out[1] = msg_len as u8;
    out[2..2 + msg_len].copy_from_slice(&msg[..msg_len]);
    2 + msg_len
}

// ── Payload decode functions ──────────────────────────────────────────────────

/// Decode an `AddContact` payload.
pub fn decode_add_contact(payload: &[u8]) -> Result<AddContactPayload, ProvError> {
    // Minimum: pubkey(32) + telemetry(1) + name_len(1) = 34 bytes
    if payload.len() < 34 {
        return Err(ProvError::TruncatedPayload);
    }
    let mut pubkey = [0u8; 32];
    pubkey.copy_from_slice(&payload[0..32]);
    let telemetry_enable = payload[32] != 0;
    let name_len = payload[33] as usize;
    if name_len > MAX_NAME_LEN {
        return Err(ProvError::NameTooLong);
    }
    if payload.len() < 34 + name_len {
        return Err(ProvError::TruncatedPayload);
    }
    let mut display_name = [0u8; MAX_NAME_LEN];
    display_name[..name_len].copy_from_slice(&payload[34..34 + name_len]);
    Ok(AddContactPayload {
        pubkey,
        telemetry_enable,
        display_name,
        display_name_len: name_len as u8,
    })
}

/// Decode a `QueryAdvert` payload, returning the host unix time.
pub fn decode_query_advert(payload: &[u8]) -> Result<u32, ProvError> {
    if payload.len() < 4 {
        return Err(ProvError::TruncatedPayload);
    }
    Ok(u32::from_le_bytes(payload[0..4].try_into().unwrap()))
}

/// Decode a `DelContact` payload.
pub fn decode_del_contact(payload: &[u8]) -> Result<DelContactPayload, ProvError> {
    if payload.len() < 32 {
        return Err(ProvError::TruncatedPayload);
    }
    let mut pubkey = [0u8; 32];
    pubkey.copy_from_slice(&payload[0..32]);
    Ok(DelContactPayload { pubkey })
}

/// Decode an `UpdateContact` payload.
///
/// Rejects a zero or unknown `update_flags` byte with
/// [`ProvError::ContactUpdateFlagsInvalid`], an over-length name with
/// [`ProvError::NameTooLong`], and non-UTF-8 name bytes with
/// [`ProvError::NameInvalidUtf8`]. Trailing bytes after the selected fields
/// are tolerated like every other decoder in this module.
pub fn decode_update_contact(payload: &[u8]) -> Result<UpdateContactPayload, ProvError> {
    if payload.len() < 33 {
        return Err(ProvError::TruncatedPayload);
    }
    let mut pubkey = [0u8; 32];
    pubkey.copy_from_slice(&payload[0..32]);
    let update_flags = payload[32];
    let known = CONTACT_UPDATE_TELEMETRY | CONTACT_UPDATE_NAME;
    if update_flags == 0 || update_flags & !known != 0 {
        return Err(ProvError::ContactUpdateFlagsInvalid);
    }
    let mut off = 33usize;
    let mut telemetry_enable = false;
    if update_flags & CONTACT_UPDATE_TELEMETRY != 0 {
        if payload.len() < off + 1 {
            return Err(ProvError::TruncatedPayload);
        }
        telemetry_enable = payload[off] != 0;
        off += 1;
    }
    let mut display_name = [0u8; MAX_NAME_LEN];
    let mut display_name_len = 0u8;
    if update_flags & CONTACT_UPDATE_NAME != 0 {
        if payload.len() < off + 1 {
            return Err(ProvError::TruncatedPayload);
        }
        let name_len = payload[off] as usize;
        off += 1;
        if name_len > MAX_NAME_LEN {
            return Err(ProvError::NameTooLong);
        }
        if payload.len() < off + name_len {
            return Err(ProvError::TruncatedPayload);
        }
        let name = &payload[off..off + name_len];
        validate_update_name(name)?;
        display_name[..name_len].copy_from_slice(name);
        display_name_len = name_len as u8;
    }
    Ok(UpdateContactPayload {
        pubkey,
        update_flags,
        telemetry_enable,
        display_name,
        display_name_len,
    })
}

/// Shared decoder for the `id(32) | name_len(1) | name(name_len)` layout used
/// by `UPDATE_CHANNEL` and `UPDATE_ROOM`.
fn decode_update_name_after_id(
    payload: &[u8],
) -> Result<([u8; 32], [u8; MAX_NAME_LEN], u8), ProvError> {
    if payload.len() < 33 {
        return Err(ProvError::TruncatedPayload);
    }
    let mut id = [0u8; 32];
    id.copy_from_slice(&payload[0..32]);
    let name_len = payload[32] as usize;
    if name_len > MAX_NAME_LEN {
        return Err(ProvError::NameTooLong);
    }
    if payload.len() < 33 + name_len {
        return Err(ProvError::TruncatedPayload);
    }
    let name_bytes = &payload[33..33 + name_len];
    validate_update_name(name_bytes)?;
    let mut name = [0u8; MAX_NAME_LEN];
    name[..name_len].copy_from_slice(name_bytes);
    Ok((id, name, name_len as u8))
}

/// Decode an `UpdateChannel` payload.
pub fn decode_update_channel(payload: &[u8]) -> Result<UpdateChannelPayload, ProvError> {
    let (secret, name, name_len) = decode_update_name_after_id(payload)?;
    Ok(UpdateChannelPayload {
        secret,
        name,
        name_len,
    })
}

/// Decode an `UpdateRoom` payload.
pub fn decode_update_room(payload: &[u8]) -> Result<UpdateRoomPayload, ProvError> {
    let (pubkey, name, name_len) = decode_update_name_after_id(payload)?;
    Ok(UpdateRoomPayload {
        pubkey,
        name,
        name_len,
    })
}

/// Decode an `AddChannel` payload.
pub fn decode_add_channel(payload: &[u8]) -> Result<AddChannelPayload, ProvError> {
    // Minimum: secret(32) + key_len(1) + primary(1) + name_len(1) = 35 bytes
    if payload.len() < 35 {
        return Err(ProvError::TruncatedPayload);
    }
    let mut secret = [0u8; 32];
    secret.copy_from_slice(&payload[0..32]);
    let key_len = payload[32];
    if key_len != 16 && key_len != 32 {
        return Err(ProvError::KeyLenInvalid);
    }
    let primary = payload[33] != 0;
    let name_len = payload[34] as usize;
    if name_len > MAX_NAME_LEN {
        return Err(ProvError::NameTooLong);
    }
    if payload.len() < 35 + name_len {
        return Err(ProvError::TruncatedPayload);
    }
    let mut name = [0u8; MAX_NAME_LEN];
    name[..name_len].copy_from_slice(&payload[35..35 + name_len]);
    Ok(AddChannelPayload {
        secret,
        key_len,
        primary,
        name,
        name_len: name_len as u8,
    })
}

/// Decode a `DelChannel` payload.
pub fn decode_del_channel(payload: &[u8]) -> Result<DelChannelPayload, ProvError> {
    if payload.len() < 32 {
        return Err(ProvError::TruncatedPayload);
    }
    let mut secret = [0u8; 32];
    secret.copy_from_slice(&payload[0..32]);
    Ok(DelChannelPayload { secret })
}

/// Decode an `AddRoom` payload.
pub fn decode_add_room(payload: &[u8]) -> Result<AddRoomPayload, ProvError> {
    // Minimum: pubkey(32) + guest_password_len(1) + name_len(1) = 34 bytes
    if payload.len() < 34 {
        return Err(ProvError::TruncatedPayload);
    }
    let mut pubkey = [0u8; 32];
    pubkey.copy_from_slice(&payload[0..32]);
    let pw_len = payload[32] as usize;
    if pw_len > MAX_ROOM_PASSWORD_LEN {
        return Err(ProvError::PasswordTooLong);
    }
    if payload.len() < 33 + pw_len + 1 {
        return Err(ProvError::TruncatedPayload);
    }
    let mut guest_password = [0u8; MAX_ROOM_PASSWORD_LEN];
    guest_password[..pw_len].copy_from_slice(&payload[33..33 + pw_len]);
    let name_off = 33 + pw_len;
    let name_len = payload[name_off] as usize;
    if name_len > MAX_NAME_LEN {
        return Err(ProvError::NameTooLong);
    }
    if payload.len() < name_off + 1 + name_len {
        return Err(ProvError::TruncatedPayload);
    }
    let mut name = [0u8; MAX_NAME_LEN];
    name[..name_len].copy_from_slice(&payload[name_off + 1..name_off + 1 + name_len]);
    Ok(AddRoomPayload {
        pubkey,
        guest_password,
        guest_password_len: pw_len as u8,
        name,
        name_len: name_len as u8,
    })
}

/// Decode a `DelRoom` payload.
pub fn decode_del_room(payload: &[u8]) -> Result<DelRoomPayload, ProvError> {
    let d = decode_del_contact(payload)?;
    Ok(DelRoomPayload { pubkey: d.pubkey })
}

/// Decode a `SetNotifDefaults` payload.
pub fn decode_set_notif_defaults(payload: &[u8]) -> Result<NotifDefaultsPayload, ProvError> {
    if payload.len() < 2 {
        return Err(ProvError::TruncatedPayload);
    }
    Ok(NotifDefaultsPayload {
        visual: payload[0] != 0,
        audible: payload[1] != 0,
    })
}

/// Decode an `RspNotifDefaults` payload (answer to
/// [`FRAME_QUERY_NOTIF_DEFAULTS`]).
///
/// Wire layout: `visual(1) | audible(1)` — [`decode_set_notif_defaults`]
/// delegated, so a value that survived a `SET_NOTIF_DEFAULTS` round trip is
/// byte-identical to the one this returns.
pub fn decode_rsp_notif_defaults(payload: &[u8]) -> Result<NotifDefaultsPayload, ProvError> {
    decode_set_notif_defaults(payload)
}

/// Decode a `SetPin` payload.
pub fn decode_set_pin(payload: &[u8]) -> Result<SetPinPayload, ProvError> {
    if payload.is_empty() {
        return Err(ProvError::TruncatedPayload);
    }
    let pin_len = payload[0] as usize;
    if pin_len > MAX_PIN_LEN {
        return Err(ProvError::PinTooLong);
    }
    if payload.len() < 1 + pin_len {
        return Err(ProvError::TruncatedPayload);
    }
    let mut pin = [0u8; MAX_PIN_LEN];
    pin[..pin_len].copy_from_slice(&payload[1..1 + pin_len]);
    Ok(SetPinPayload {
        pin,
        pin_len: pin_len as u8,
    })
}

/// Decode a `SetDeviceName` payload.
pub fn decode_set_device_name(payload: &[u8]) -> Result<SetDeviceNamePayload, ProvError> {
    if payload.is_empty() {
        return Err(ProvError::TruncatedPayload);
    }
    let name_len = payload[0] as usize;
    if name_len > MAX_NAME_LEN {
        return Err(ProvError::NameTooLong);
    }
    if payload.len() < 1 + name_len {
        return Err(ProvError::TruncatedPayload);
    }
    let mut name = [0u8; MAX_NAME_LEN];
    name[..name_len].copy_from_slice(&payload[1..1 + name_len]);
    Ok(SetDeviceNamePayload {
        name,
        name_len: name_len as u8,
    })
}

/// Decode a `SetLockPin` payload.
///
/// **4-digit enforcement is a decode-path rejection, not a UI check**: any
/// payload that is not exactly `LOCK_PIN_LEN` bytes, or that contains a byte
/// that is not an ASCII digit (`b'0'..=b'9'`), is rejected with
/// `ProvError::LockPinInvalid` — a single error distinguishable from every
/// other `ProvError` variant, covering both the length and content checks.
pub fn decode_set_lock_pin(payload: &[u8]) -> Result<SetLockPinPayload, ProvError> {
    if payload.len() != LOCK_PIN_LEN {
        return Err(ProvError::LockPinInvalid);
    }
    if !payload.iter().all(u8::is_ascii_digit) {
        return Err(ProvError::LockPinInvalid);
    }
    let mut pin = [0u8; LOCK_PIN_LEN];
    pin.copy_from_slice(payload);
    Ok(SetLockPinPayload { pin })
}

/// Decode a `SetLockConfig` payload.
///
/// Does not clamp `lock_timeout_s` to `LOCK_TIMEOUT_MIN_S..=LOCK_TIMEOUT_MAX_S`
/// — see [`SetLockConfigPayload::lock_timeout_s`]'s doc comment.
pub fn decode_set_lock_config(payload: &[u8]) -> Result<SetLockConfigPayload, ProvError> {
    if payload.len() < 3 {
        return Err(ProvError::TruncatedPayload);
    }
    Ok(SetLockConfigPayload {
        lock_flags: payload[0],
        lock_timeout_s: u16::from_le_bytes(payload[1..3].try_into().unwrap()),
    })
}

/// Decode an `RspLock` payload.
pub fn decode_rsp_lock(payload: &[u8]) -> Result<RspLockPayload, ProvError> {
    if payload.len() < 4 {
        return Err(ProvError::TruncatedPayload);
    }
    Ok(RspLockPayload {
        lock_flags: payload[0],
        lock_timeout_s: u16::from_le_bytes(payload[1..3].try_into().unwrap()),
        pin_set: payload[3] != 0,
    })
}

/// Decode a `SetRegion` payload.
///
/// Empty is valid and means "clear". A non-empty name is validated with the
/// same upstream rules as the encoder; an over-length, malformed, or
/// `$`-private name is rejected with [`ProvError::RegionNameInvalid`] rather
/// than accepted into config.
pub fn decode_set_region(payload: &[u8]) -> Result<SetRegionPayload, ProvError> {
    if payload.is_empty() {
        return Err(ProvError::TruncatedPayload);
    }
    let name_len = payload[0] as usize;
    if name_len > MAX_REGION_NAME_LEN {
        return Err(ProvError::RegionNameInvalid);
    }
    if payload.len() < 1 + name_len {
        return Err(ProvError::TruncatedPayload);
    }
    let name_bytes = &payload[1..1 + name_len];
    if !name_bytes.is_empty() {
        crate::region::validate_region_name(name_bytes)
            .map_err(|_| ProvError::RegionNameInvalid)?;
    }
    let mut name = [0u8; MAX_REGION_NAME_LEN];
    name[..name_len].copy_from_slice(name_bytes);
    Ok(SetRegionPayload {
        name,
        name_len: name_len as u8,
    })
}

/// Decode an `RspRegion` payload.
///
/// Empty is valid and means "no region configured". A non-empty name must
/// pass the same validation as [`decode_set_region`].
pub fn decode_rsp_region(payload: &[u8]) -> Result<RspRegionPayload, ProvError> {
    if payload.is_empty() {
        return Err(ProvError::TruncatedPayload);
    }
    let name_len = payload[0] as usize;
    if name_len > MAX_REGION_NAME_LEN {
        return Err(ProvError::RegionNameInvalid);
    }
    if payload.len() < 1 + name_len {
        return Err(ProvError::TruncatedPayload);
    }
    let name_bytes = &payload[1..1 + name_len];
    if !name_bytes.is_empty() {
        crate::region::validate_region_name(name_bytes)
            .map_err(|_| ProvError::RegionNameInvalid)?;
    }
    let mut name = [0u8; MAX_REGION_NAME_LEN];
    name[..name_len].copy_from_slice(name_bytes);
    Ok(RspRegionPayload {
        name,
        name_len: name_len as u8,
    })
}

/// Decode an `RspDeviceInfo` payload.
///
/// Requires the full fixed-width [`RSP_DEVICE_INFO_PAYLOAD_LEN`] (trailing
/// bytes are tolerated, as everywhere else in this module). Rejects a
/// `board_len` past [`MAX_BOARD_SLUG_LEN`] and non-UTF-8 slug bytes with
/// [`ProvError::BoardSlugInvalid`]. `protocol_version`/`flags` are returned
/// verbatim: an unknown version or unknown flag bits are a caller-side
/// interpretation question, never a decode failure.
pub fn decode_rsp_device_info(payload: &[u8]) -> Result<RspDeviceInfoPayload, ProvError> {
    if payload.len() < RSP_DEVICE_INFO_PAYLOAD_LEN {
        return Err(ProvError::TruncatedPayload);
    }
    let board_len = payload[0] as usize;
    if board_len > MAX_BOARD_SLUG_LEN {
        return Err(ProvError::BoardSlugInvalid);
    }
    let mut board = [0u8; MAX_BOARD_SLUG_LEN];
    board.copy_from_slice(&payload[1..1 + MAX_BOARD_SLUG_LEN]);
    if core::str::from_utf8(&board[..board_len]).is_err() {
        return Err(ProvError::BoardSlugInvalid);
    }
    Ok(RspDeviceInfoPayload {
        board,
        board_len: board_len as u8,
        protocol_version: payload[1 + MAX_BOARD_SLUG_LEN],
        flags: payload[2 + MAX_BOARD_SLUG_LEN],
    })
}

/// Approximate percent-domain analog of firmware-core's
/// `battery_level_bucket` (millivolt-domain), used ONLY by
/// [`decode_rsp_status`]'s legacy-payload default for `battery_level`: a
/// pre-`battery_level` firmware has no bucket on the wire at all, so this
/// derives a reasonable one from the `battery_percent`/`battery_charging`
/// pair it does send, rather than reporting a permanent `Unknown`. The two
/// breakpoints are `RESTING_SOC_CURVE`'s own percent readings at
/// firmware-core's `LEVEL_LOW_PARTIAL_MV` (3700 mV -> 20%) and
/// `LEVEL_PARTIAL_FULL_MV` (4000 mV -> 85%) — see that module's docs. No
/// hysteresis (this runs once per decode, not across polls); returns the
/// `level_to_indicator_level` shape directly (`Charging=1`, `Low=2`,
/// `Partial=3`, `Full=4`).
fn legacy_percent_to_battery_level(battery_percent: u8, battery_charging: bool) -> u8 {
    if battery_charging {
        1 // Charging
    } else if battery_percent < 20 {
        2 // Low
    } else if battery_percent < 85 {
        3 // Partial
    } else {
        4 // Full
    }
}

/// Decode an `RspStatus` payload.
///
/// Accepts a legacy 55-byte payload (pre-`battery_raw_mv`), a 57-byte
/// payload (pre-`battery_held_raw_mv`), and a 59-byte payload
/// (pre-`battery_level`/`battery_confirmed`) for backward compatibility with
/// a not-yet-updated firmware/host pairing during a staged rollout:
/// `battery_raw_mv` / `battery_held_raw_mv` each default to `0` when their
/// trailing bytes are absent; `battery_level` defaults to
/// [`legacy_percent_to_battery_level`]'s derivation from
/// `battery_percent`/`battery_charging` and `battery_confirmed` defaults to
/// `true` (an old firmware predates the settling gate entirely, so its one
/// reading is the only one there is — see `RspStatusPayload::battery_level`'s
/// doc) — none of this truncating-errors the whole frame.
pub fn decode_rsp_status(payload: &[u8]) -> Result<RspStatusPayload, ProvError> {
    // provisioned(1) + pubkey(32) + contact_count(1) + channel_count(1) +
    // gps_has_fix(1) + gps_lat_e7(4) + gps_lon_e7(4) + gps_fix_age_secs(4) +
    // gps_clock_synced(1) + gps_clock_sync_age_secs(4) + battery_percent(1) +
    // battery_charging(1) + battery_raw_mv(2) + battery_held_raw_mv(2) +
    // battery_level(1) + battery_confirmed(1)
    // = 61 (59 pre-level/confirmed, 57 pre-held_raw_mv, 55 pre-raw_mv)
    if payload.len() < 55 {
        return Err(ProvError::TruncatedPayload);
    }
    let provisioned = payload[0] != 0;
    let mut pubkey = [0u8; 32];
    pubkey.copy_from_slice(&payload[1..33]);
    let battery_percent = payload[53];
    let battery_charging = payload[54] != 0;
    let battery_raw_mv = if payload.len() >= 57 {
        u16::from_le_bytes(payload[55..57].try_into().unwrap())
    } else {
        0
    };
    let battery_held_raw_mv = if payload.len() >= 59 {
        u16::from_le_bytes(payload[57..59].try_into().unwrap())
    } else {
        0
    };
    let (battery_level, battery_confirmed) = if payload.len() >= 61 {
        (payload[59], payload[60] != 0)
    } else {
        (
            legacy_percent_to_battery_level(battery_percent, battery_charging),
            true,
        )
    };
    Ok(RspStatusPayload {
        provisioned,
        pubkey,
        contact_count: payload[33],
        channel_count: payload[34],
        gps_has_fix: payload[35] != 0,
        gps_lat_e7: i32::from_le_bytes(payload[36..40].try_into().unwrap()),
        gps_lon_e7: i32::from_le_bytes(payload[40..44].try_into().unwrap()),
        gps_fix_age_secs: u32::from_le_bytes(payload[44..48].try_into().unwrap()),
        gps_clock_synced: payload[48] != 0,
        gps_clock_sync_age_secs: u32::from_le_bytes(payload[49..53].try_into().unwrap()),
        battery_percent,
        battery_charging,
        battery_raw_mv,
        battery_held_raw_mv,
        battery_level,
        battery_confirmed,
    })
}

/// Decode an `RspIdentity` payload.
pub fn decode_rsp_identity(payload: &[u8]) -> Result<RspIdentityPayload, ProvError> {
    // Minimum: pubkey(32) + pub_hash(1) + name_len(1) = 34 bytes
    if payload.len() < 34 {
        return Err(ProvError::TruncatedPayload);
    }
    let mut pubkey = [0u8; 32];
    pubkey.copy_from_slice(&payload[0..32]);
    let pub_hash = payload[32];
    let name_len = payload[33] as usize;
    if name_len > MAX_NAME_LEN {
        return Err(ProvError::NameTooLong);
    }
    if payload.len() < 34 + name_len {
        return Err(ProvError::TruncatedPayload);
    }
    let mut device_name = [0u8; MAX_NAME_LEN];
    device_name[..name_len].copy_from_slice(&payload[34..34 + name_len]);
    Ok(RspIdentityPayload {
        pubkey,
        pub_hash,
        device_name,
        device_name_len: name_len as u8,
    })
}

/// Decode an `RspContact` payload.
pub fn decode_rsp_contact(payload: &[u8]) -> Result<RspContactPayload, ProvError> {
    // Minimum: index(1) + pubkey(32) + telemetry(1) + name_len(1) = 35 bytes
    if payload.len() < 35 {
        return Err(ProvError::TruncatedPayload);
    }
    let index = payload[0];
    let mut pubkey = [0u8; 32];
    pubkey.copy_from_slice(&payload[1..33]);
    let telemetry_enable = payload[33] != 0;
    let name_len = payload[34] as usize;
    if name_len > MAX_NAME_LEN {
        return Err(ProvError::NameTooLong);
    }
    if payload.len() < 35 + name_len {
        return Err(ProvError::TruncatedPayload);
    }
    let mut display_name = [0u8; MAX_NAME_LEN];
    display_name[..name_len].copy_from_slice(&payload[35..35 + name_len]);
    Ok(RspContactPayload {
        index,
        pubkey,
        telemetry_enable,
        display_name,
        display_name_len: name_len as u8,
    })
}

/// Decode an `RspChannel` payload.
pub fn decode_rsp_channel(payload: &[u8]) -> Result<RspChannelPayload, ProvError> {
    // Minimum: index(1) + channel_hash(1) + key_len(1) + primary(1) + name_len(1) = 5 bytes
    if payload.len() < 5 {
        return Err(ProvError::TruncatedPayload);
    }
    let index = payload[0];
    let channel_hash = payload[1];
    let key_len = payload[2];
    let primary = payload[3] != 0;
    let name_len = payload[4] as usize;
    if name_len > MAX_NAME_LEN {
        return Err(ProvError::NameTooLong);
    }
    if payload.len() < 5 + name_len {
        return Err(ProvError::TruncatedPayload);
    }
    let mut name = [0u8; MAX_NAME_LEN];
    name[..name_len].copy_from_slice(&payload[5..5 + name_len]);
    Ok(RspChannelPayload {
        index,
        channel_hash,
        key_len,
        primary,
        name,
        name_len: name_len as u8,
    })
}

/// Decode an `RspRoom` payload.
pub fn decode_rsp_room(payload: &[u8]) -> Result<RspRoomPayload, ProvError> {
    // Minimum: index(1) + pubkey(32) + sync_since(4) + permissions(1) +
    // out_path_len(1) = 39 bytes
    if payload.len() < 39 {
        return Err(ProvError::TruncatedPayload);
    }
    let index = payload[0];
    let mut pubkey = [0u8; 32];
    pubkey.copy_from_slice(&payload[1..33]);
    let sync_since = u32::from_le_bytes(payload[33..37].try_into().unwrap());
    let permissions = payload[37];
    let out_path_len = payload[38] as usize;
    if out_path_len > MAX_ROOM_PATH_LEN {
        return Err(ProvError::PathTooLong);
    }
    if payload.len() < 39 + out_path_len {
        return Err(ProvError::TruncatedPayload);
    }
    let mut out_path = [0u8; MAX_ROOM_PATH_LEN];
    out_path[..out_path_len].copy_from_slice(&payload[39..39 + out_path_len]);
    let name_off = 39 + out_path_len;
    if payload.len() < name_off + 1 {
        return Err(ProvError::TruncatedPayload);
    }
    let name_len = payload[name_off] as usize;
    if name_len > MAX_NAME_LEN {
        return Err(ProvError::NameTooLong);
    }
    if payload.len() < name_off + 1 + name_len {
        return Err(ProvError::TruncatedPayload);
    }
    let mut name = [0u8; MAX_NAME_LEN];
    name[..name_len].copy_from_slice(&payload[name_off + 1..name_off + 1 + name_len]);
    Ok(RspRoomPayload {
        index,
        pubkey,
        sync_since,
        permissions,
        out_path,
        out_path_len: out_path_len as u8,
        name,
        name_len: name_len as u8,
    })
}

/// Decode an `ImportConfigBegin` payload.
pub fn decode_import_config_begin(payload: &[u8]) -> Result<ImportConfigBeginPayload, ProvError> {
    if payload.len() < IMPORT_CONFIG_BEGIN_PAYLOAD_LEN {
        return Err(ProvError::TruncatedPayload);
    }
    Ok(ImportConfigBeginPayload {
        version: payload[0],
        total_len: u16::from_le_bytes(payload[1..3].try_into().unwrap()),
        crc32: u32::from_le_bytes(payload[3..7].try_into().unwrap()),
    })
}

/// Decode a config chunk payload (either direction — same layout).
pub fn decode_config_chunk(payload: &[u8]) -> Result<ConfigChunkPayload, ProvError> {
    if payload.len() < CONFIG_CHUNK_HEADER_LEN {
        return Err(ProvError::TruncatedPayload);
    }
    let offset = u16::from_le_bytes(payload[0..2].try_into().unwrap());
    let data_len = payload[2] as usize;
    if data_len == 0 || data_len > MAX_CONFIG_CHUNK_DATA_LEN {
        return Err(ProvError::ConfigChunkInvalid);
    }
    if payload.len() < CONFIG_CHUNK_HEADER_LEN + data_len {
        return Err(ProvError::TruncatedPayload);
    }
    let mut data = [0u8; MAX_CONFIG_CHUNK_DATA_LEN];
    data[..data_len].copy_from_slice(&payload[3..3 + data_len]);
    Ok(ConfigChunkPayload {
        offset,
        data_len: data_len as u8,
        data,
    })
}

/// Decode a `RspConfigChunk` payload. Same layout/validation as
/// [`decode_config_chunk`].
pub fn decode_rsp_config_chunk(payload: &[u8]) -> Result<ConfigChunkPayload, ProvError> {
    decode_config_chunk(payload)
}

/// Decode an `RspConfigDone` payload.
pub fn decode_rsp_config_done(payload: &[u8]) -> Result<RspConfigDonePayload, ProvError> {
    if payload.len() < RSP_CONFIG_DONE_PAYLOAD_LEN {
        return Err(ProvError::TruncatedPayload);
    }
    Ok(RspConfigDonePayload {
        total_len: u16::from_le_bytes(payload[0..2].try_into().unwrap()),
        crc32: u32::from_le_bytes(payload[2..6].try_into().unwrap()),
        version: payload[6],
    })
}

/// Decode an `RspError` payload.
pub fn decode_rsp_error(payload: &[u8]) -> Result<RspErrorPayload, ProvError> {
    if payload.len() < 2 {
        return Err(ProvError::TruncatedPayload);
    }
    let error_code = payload[0];
    let msg_len = payload[1] as usize;
    if msg_len > MAX_ERR_MSG_LEN || payload.len() < 2 + msg_len {
        return Err(ProvError::TruncatedPayload);
    }
    let mut msg = [0u8; MAX_ERR_MSG_LEN];
    msg[..msg_len].copy_from_slice(&payload[2..2 + msg_len]);
    Ok(RspErrorPayload {
        error_code,
        msg,
        msg_len: msg_len as u8,
    })
}

// ── CRC-16/ARC helper ─────────────────────────────────────────────────────────

/// CRC-16/ARC (polynomial 0x8005, reflected; init 0x0000; no final XOR).
///
/// Used for frame integrity only (USB-serial is reliable; this catches
/// accidental byte corruption, NOT adversarial tampering).
fn crc16(data: &[u8]) -> u16 {
    let mut crc: u16 = 0x0000;
    for &byte in data {
        crc ^= byte as u16;
        for _ in 0..8 {
            if crc & 0x0001 != 0 {
                crc = (crc >> 1) ^ 0xA001;
            } else {
                crc >>= 1;
            }
        }
    }
    crc
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    // ── Frame-level roundtrip ────────────────────────────────────────────────

    #[test]
    fn frame_encode_decode_empty_payload() {
        let mut buf = [0u8; 16];
        let n = encode_frame(FRAME_RSP_OK, &[], &mut buf);
        assert_eq!(n, FRAME_OVERHEAD);
        let (ft, payload) = decode_frame(&buf[..n]).unwrap();
        assert_eq!(ft, FRAME_RSP_OK);
        assert!(payload.is_empty());
    }

    #[test]
    fn frame_roundtrip_with_payload() {
        let data = b"hello provisioning";
        let mut buf = [0u8; 64];
        let n = encode_frame(0x99, data, &mut buf);
        assert_eq!(n, FRAME_OVERHEAD + data.len());
        let (ft, payload) = decode_frame(&buf[..n]).unwrap();
        assert_eq!(ft, 0x99);
        assert_eq!(payload, data);
    }

    #[test]
    fn decode_frame_bad_magic() {
        let mut buf = [0u8; 16];
        let n = encode_frame(FRAME_RSP_OK, &[], &mut buf);
        buf[0] = 0xFF; // corrupt magic
        assert_eq!(decode_frame(&buf[..n]), Err(ProvError::BadMagic));
    }

    #[test]
    fn decode_frame_truncated() {
        let mut buf = [0u8; 16];
        let n = encode_frame(FRAME_RSP_OK, &[], &mut buf);
        // Pass only 4 bytes — too short for the 7-byte overhead
        assert_eq!(decode_frame(&buf[..4]), Err(ProvError::TruncatedFrame));
        // Pass n-1 bytes — CRC bytes missing
        assert_eq!(decode_frame(&buf[..n - 1]), Err(ProvError::TruncatedFrame));
    }

    #[test]
    fn decode_frame_crc_mismatch() {
        let mut buf = [0u8; 16];
        let n = encode_frame(FRAME_QUERY_STATUS, &[], &mut buf);
        buf[n - 1] ^= 0xFF; // flip CRC high byte
        assert_eq!(decode_frame(&buf[..n]), Err(ProvError::CrcMismatch));
    }

    // ── AddContact roundtrip ─────────────────────────────────────────────────

    #[test]
    fn add_contact_roundtrip_with_name() {
        let pubkey = [0xABu8; 32];
        let name = b"Alice";
        let mut payload_buf = [0u8; 64];
        let plen = encode_add_contact(&pubkey, true, name, &mut payload_buf);

        let mut frame_buf = [0u8; 128];
        let n = encode_frame(FRAME_ADD_CONTACT, &payload_buf[..plen], &mut frame_buf);
        let (ft, payload) = decode_frame(&frame_buf[..n]).unwrap();
        assert_eq!(ft, FRAME_ADD_CONTACT);

        let contact = decode_add_contact(payload).unwrap();
        assert_eq!(contact.pubkey, pubkey);
        assert!(contact.telemetry_enable);
        assert_eq!(contact.display_name_len, name.len() as u8);
        assert_eq!(&contact.display_name[..name.len()], name);
    }

    #[test]
    fn add_contact_roundtrip_no_name() {
        let pubkey = [0x11u8; 32];
        let mut payload_buf = [0u8; 64];
        let plen = encode_add_contact(&pubkey, false, &[], &mut payload_buf);
        let decoded = decode_add_contact(&payload_buf[..plen]).unwrap();
        assert_eq!(decoded.pubkey, pubkey);
        assert!(!decoded.telemetry_enable);
        assert_eq!(decoded.display_name_len, 0);
    }

    // ── UpdateContact / UpdateChannel / UpdateRoom roundtrip ─────────────────

    #[test]
    fn update_contact_telemetry_only_roundtrip() {
        let pubkey = [0xABu8; 32];
        let mut payload_buf = [0u8; 80];
        let plen = encode_update_contact(&pubkey, Some(true), None, &mut payload_buf).unwrap();
        assert_eq!(plen, 34, "pubkey(32) + flags(1) + telemetry(1)");

        let mut frame_buf = [0u8; 128];
        let n = encode_frame(FRAME_UPDATE_CONTACT, &payload_buf[..plen], &mut frame_buf);
        let (ft, payload) = decode_frame(&frame_buf[..n]).unwrap();
        assert_eq!(ft, FRAME_UPDATE_CONTACT);

        let decoded = decode_update_contact(payload).unwrap();
        assert_eq!(decoded.pubkey, pubkey);
        assert_eq!(decoded.update_flags, CONTACT_UPDATE_TELEMETRY);
        assert!(decoded.telemetry_enable);
        assert_eq!(decoded.display_name_len, 0);
    }

    #[test]
    fn update_contact_name_only_roundtrip_and_empty_clear() {
        let pubkey = [0xACu8; 32];
        let name = "Alice".as_bytes();
        let mut payload_buf = [0u8; 80];
        let plen = encode_update_contact(&pubkey, None, Some(name), &mut payload_buf).unwrap();
        assert_eq!(plen, 33 + 1 + name.len());
        let decoded = decode_update_contact(&payload_buf[..plen]).unwrap();
        assert_eq!(decoded.update_flags, CONTACT_UPDATE_NAME);
        assert!(!decoded.telemetry_enable, "unselected field defaults false");
        assert_eq!(decoded.display_name_len, name.len() as u8);
        assert_eq!(&decoded.display_name[..name.len()], name);

        let plen = encode_update_contact(&pubkey, None, Some(&[]), &mut payload_buf).unwrap();
        assert_eq!(plen, 34, "empty name still carries the length byte");
        let decoded = decode_update_contact(&payload_buf[..plen]).unwrap();
        assert_eq!(
            decoded.display_name_len, 0,
            "empty name clears the display name"
        );
    }

    #[test]
    fn update_contact_name_and_telemetry_roundtrip_with_multibyte_utf8() {
        let pubkey = [0xADu8; 32];
        let name = "Élodie".as_bytes();
        let mut payload_buf = [0u8; 80];
        let plen =
            encode_update_contact(&pubkey, Some(false), Some(name), &mut payload_buf).unwrap();
        let decoded = decode_update_contact(&payload_buf[..plen]).unwrap();
        assert_eq!(
            decoded.update_flags,
            CONTACT_UPDATE_TELEMETRY | CONTACT_UPDATE_NAME
        );
        assert!(!decoded.telemetry_enable);
        assert_eq!(decoded.display_name_len, name.len() as u8);
        assert_eq!(&decoded.display_name[..name.len()], name);
    }

    #[test]
    fn update_contact_encode_rejects_empty_update_long_name_and_invalid_utf8() {
        let pubkey = [0xAEu8; 32];
        let mut buf = [0u8; 80];
        assert_eq!(
            encode_update_contact(&pubkey, None, None, &mut buf),
            Err(ProvError::ContactUpdateFlagsInvalid)
        );
        assert_eq!(
            encode_update_contact(&pubkey, None, Some(&[b'a'; MAX_NAME_LEN + 1]), &mut buf),
            Err(ProvError::NameTooLong)
        );
        assert_eq!(
            encode_update_contact(&pubkey, None, Some(&[0xFF, 0xFE]), &mut buf),
            Err(ProvError::NameInvalidUtf8)
        );
    }

    #[test]
    fn update_contact_decode_rejects_bad_flags_truncation_and_bad_name() {
        let pubkey = [0xAFu8; 32];
        assert_eq!(
            decode_update_contact(&[0u8; 32]),
            Err(ProvError::TruncatedPayload)
        );

        let mut zero_flags = [0u8; 33];
        zero_flags[..32].copy_from_slice(&pubkey);
        zero_flags[32] = 0;
        assert_eq!(
            decode_update_contact(&zero_flags),
            Err(ProvError::ContactUpdateFlagsInvalid)
        );
        let mut unknown_flag = zero_flags;
        unknown_flag[32] = 0x04;
        assert_eq!(
            decode_update_contact(&unknown_flag),
            Err(ProvError::ContactUpdateFlagsInvalid)
        );

        let mut telemetry_missing = [0u8; 33];
        telemetry_missing[..32].copy_from_slice(&pubkey);
        telemetry_missing[32] = CONTACT_UPDATE_TELEMETRY;
        assert_eq!(
            decode_update_contact(&telemetry_missing),
            Err(ProvError::TruncatedPayload)
        );

        let mut too_long = Vec::new();
        too_long.extend_from_slice(&pubkey);
        too_long.push(CONTACT_UPDATE_NAME);
        too_long.push((MAX_NAME_LEN + 1) as u8);
        too_long.extend_from_slice(&[b'a'; MAX_NAME_LEN + 1]);
        assert_eq!(
            decode_update_contact(&too_long),
            Err(ProvError::NameTooLong)
        );

        let mut bad_utf8 = Vec::new();
        bad_utf8.extend_from_slice(&pubkey);
        bad_utf8.push(CONTACT_UPDATE_NAME);
        bad_utf8.push(2);
        bad_utf8.extend_from_slice(&[0xFF, 0xFE]);
        assert_eq!(
            decode_update_contact(&bad_utf8),
            Err(ProvError::NameInvalidUtf8)
        );
    }

    #[test]
    fn update_channel_roundtrip_and_empty_clear() {
        let secret = [0x6Du8; 32];
        let name = b"family";
        let mut payload_buf = [0u8; 80];
        let plen = encode_update_channel(&secret, name, &mut payload_buf).unwrap();
        assert_eq!(plen, 33 + name.len());
        let decoded = decode_update_channel(&payload_buf[..plen]).unwrap();
        assert_eq!(decoded.secret, secret);
        assert_eq!(decoded.name_len, name.len() as u8);
        assert_eq!(&decoded.name[..name.len()], name);

        let plen = encode_update_channel(&secret, &[], &mut payload_buf).unwrap();
        assert_eq!(plen, 33);
        let decoded = decode_update_channel(&payload_buf[..plen]).unwrap();
        assert_eq!(decoded.name_len, 0);
    }

    #[test]
    fn update_channel_rejects_truncation_bad_length_and_bad_utf8() {
        assert_eq!(
            decode_update_channel(&[0u8; 32]),
            Err(ProvError::TruncatedPayload)
        );
        let mut bad_len = vec![0u8; 33];
        bad_len[32] = (MAX_NAME_LEN + 1) as u8;
        assert_eq!(decode_update_channel(&bad_len), Err(ProvError::NameTooLong));
        let mut bad_utf8 = vec![0u8; 35];
        bad_utf8[32] = 2;
        bad_utf8[33] = 0xFF;
        bad_utf8[34] = 0xFE;
        assert_eq!(
            decode_update_channel(&bad_utf8),
            Err(ProvError::NameInvalidUtf8)
        );
        assert_eq!(
            encode_update_channel(&[0u8; 32], &[0xFF], &mut [0u8; 40]),
            Err(ProvError::NameInvalidUtf8)
        );
    }

    #[test]
    fn update_room_roundtrip_and_empty_clear() {
        let pubkey = [0x77u8; 32];
        let name = b"Lobby";
        let mut payload_buf = [0u8; 80];
        let plen = encode_update_room(&pubkey, name, &mut payload_buf).unwrap();
        assert_eq!(plen, 33 + name.len());
        let decoded = decode_update_room(&payload_buf[..plen]).unwrap();
        assert_eq!(decoded.pubkey, pubkey);
        assert_eq!(decoded.name_len, name.len() as u8);
        assert_eq!(&decoded.name[..name.len()], name);

        let plen = encode_update_room(&pubkey, &[], &mut payload_buf).unwrap();
        assert_eq!(plen, 33);
        assert_eq!(
            decode_update_room(&payload_buf[..plen]).unwrap().name_len,
            0
        );
    }

    #[test]
    fn update_room_rejects_truncation_bad_length_and_bad_utf8() {
        assert_eq!(
            decode_update_room(&[0u8; 32]),
            Err(ProvError::TruncatedPayload)
        );
        let mut bad_len = vec![0u8; 33];
        bad_len[32] = (MAX_NAME_LEN + 1) as u8;
        assert_eq!(decode_update_room(&bad_len), Err(ProvError::NameTooLong));
        let mut bad_utf8 = vec![0u8; 35];
        bad_utf8[32] = 2;
        bad_utf8[33] = 0xFF;
        bad_utf8[34] = 0xFE;
        assert_eq!(
            decode_update_room(&bad_utf8),
            Err(ProvError::NameInvalidUtf8)
        );
    }

    #[test]
    fn update_frame_ids_are_new_and_distinct() {
        assert_eq!(FRAME_UPDATE_CONTACT, 0x12);
        assert_eq!(FRAME_UPDATE_CHANNEL, 0x24);
        assert_eq!(FRAME_UPDATE_ROOM, 0x25);
        for (a, b) in [
            (FRAME_UPDATE_CONTACT, FRAME_ADD_CONTACT),
            (FRAME_UPDATE_CONTACT, FRAME_DEL_CONTACT),
            (FRAME_UPDATE_CHANNEL, FRAME_ADD_CHANNEL),
            (FRAME_UPDATE_CHANNEL, FRAME_DEL_CHANNEL),
            (FRAME_UPDATE_CHANNEL, FRAME_ADD_ROOM),
            (FRAME_UPDATE_CHANNEL, FRAME_DEL_ROOM),
            (FRAME_UPDATE_ROOM, FRAME_ADD_ROOM),
            (FRAME_UPDATE_ROOM, FRAME_DEL_ROOM),
            (FRAME_UPDATE_ROOM, FRAME_UPDATE_CHANNEL),
        ] {
            assert_ne!(a, b);
        }
        assert_ne!(FRAME_UPDATE_CONTACT, 0x30);
        assert_ne!(FRAME_UPDATE_CONTACT, 0x60);
    }

    // ── AddChannel roundtrip ─────────────────────────────────────────────────

    #[test]
    fn add_channel_roundtrip_primary() {
        let secret = [0x6Du8; 32]; // 'm' — the HIL test channel secret
        let name = b"family";
        let mut payload_buf = [0u8; 70];
        let plen = encode_add_channel(&secret, 32, true, name, &mut payload_buf);

        let mut frame_buf = [0u8; 128];
        let n = encode_frame(FRAME_ADD_CHANNEL, &payload_buf[..plen], &mut frame_buf);
        let (ft, payload) = decode_frame(&frame_buf[..n]).unwrap();
        assert_eq!(ft, FRAME_ADD_CHANNEL);

        let ch = decode_add_channel(payload).unwrap();
        assert_eq!(ch.secret, secret);
        assert_eq!(ch.key_len, 32);
        assert!(ch.primary);
        assert_eq!(ch.name_len, name.len() as u8);
        assert_eq!(&ch.name[..name.len()], name);
    }

    #[test]
    fn add_channel_roundtrip_128bit_secret() {
        // 16-byte (128-bit) secret: only first 16 bytes significant; last 16 zero-padded.
        let mut secret = [0u8; 32];
        secret[..16].copy_from_slice(&[0xABu8; 16]);
        let name = b"family128";
        let mut payload_buf = [0u8; 70];
        let plen = encode_add_channel(&secret, 16, false, name, &mut payload_buf);

        let mut frame_buf = [0u8; 128];
        let n = encode_frame(FRAME_ADD_CHANNEL, &payload_buf[..plen], &mut frame_buf);
        let (ft, payload) = decode_frame(&frame_buf[..n]).unwrap();
        assert_eq!(ft, FRAME_ADD_CHANNEL);

        let ch = decode_add_channel(payload).unwrap();
        assert_eq!(ch.secret, secret);
        assert_eq!(ch.key_len, 16);
        assert!(!ch.primary);
        assert_eq!(ch.name_len, name.len() as u8);
        assert_eq!(&ch.name[..name.len()], name);
    }

    // ── AddRoom / DelRoom / RspRoom roundtrip (ADR-0002 §7) ──────────────────

    #[test]
    fn add_room_roundtrip_with_password_and_name() {
        let pubkey = [0x5Au8; 32];
        let password = b"hunter2";
        let name = b"Lobby";
        let mut payload_buf = [0u8; 64];
        let plen = encode_add_room(&pubkey, password, name, &mut payload_buf);

        let mut frame_buf = [0u8; 128];
        let n = encode_frame(FRAME_ADD_ROOM, &payload_buf[..plen], &mut frame_buf);
        let (ft, payload) = decode_frame(&frame_buf[..n]).unwrap();
        assert_eq!(ft, FRAME_ADD_ROOM);

        let room = decode_add_room(payload).unwrap();
        assert_eq!(room.pubkey, pubkey);
        assert_eq!(room.guest_password_len, password.len() as u8);
        assert_eq!(&room.guest_password[..password.len()], password);
        assert_eq!(room.name_len, name.len() as u8);
        assert_eq!(&room.name[..name.len()], name);
    }

    #[test]
    fn add_room_roundtrip_empty_password_and_name() {
        let pubkey = [0x5Bu8; 32];
        let mut payload_buf = [0u8; 64];
        let plen = encode_add_room(&pubkey, &[], &[], &mut payload_buf);
        let room = decode_add_room(&payload_buf[..plen]).unwrap();
        assert_eq!(room.pubkey, pubkey);
        assert_eq!(room.guest_password_len, 0);
        assert_eq!(room.name_len, 0);
    }

    #[test]
    fn add_room_password_truncates_to_capacity() {
        let pubkey = [0x5Cu8; 32];
        let long_password = [b'x'; 64];
        let mut payload_buf = [0u8; 128];
        let plen = encode_add_room(&pubkey, &long_password, b"Lobby", &mut payload_buf);
        let room = decode_add_room(&payload_buf[..plen]).unwrap();
        assert_eq!(room.guest_password_len as usize, MAX_ROOM_PASSWORD_LEN);
    }

    #[test]
    fn decode_add_room_rejects_over_length_password() {
        let mut payload = [0u8; 40];
        payload[32] = (MAX_ROOM_PASSWORD_LEN + 1) as u8;
        assert_eq!(decode_add_room(&payload), Err(ProvError::PasswordTooLong));
    }

    #[test]
    fn del_room_roundtrip() {
        let pubkey = [0x5Du8; 32];
        let mut payload_buf = [0u8; 32];
        let plen = encode_del_room(&pubkey, &mut payload_buf);

        let mut frame_buf = [0u8; 64];
        let n = encode_frame(FRAME_DEL_ROOM, &payload_buf[..plen], &mut frame_buf);
        let (ft, payload) = decode_frame(&frame_buf[..n]).unwrap();
        assert_eq!(ft, FRAME_DEL_ROOM);

        let room = decode_del_room(payload).unwrap();
        assert_eq!(room.pubkey, pubkey);
    }

    #[test]
    fn rsp_room_roundtrip_with_path_and_name() {
        let pubkey = [0x5Eu8; 32];
        let out_path = [0x11u8, 0x22, 0x33];
        let name = b"Lobby";
        let mut payload_buf = [0u8; 160];
        let plen = encode_rsp_room(
            2,
            &pubkey,
            0xDEAD_BEEF,
            2,
            &out_path,
            name,
            &mut payload_buf,
        );

        let mut frame_buf = [0u8; 200];
        let n = encode_frame(FRAME_RSP_ROOM, &payload_buf[..plen], &mut frame_buf);
        let (ft, payload) = decode_frame(&frame_buf[..n]).unwrap();
        assert_eq!(ft, FRAME_RSP_ROOM);

        let room = decode_rsp_room(payload).unwrap();
        assert_eq!(room.index, 2);
        assert_eq!(room.pubkey, pubkey);
        assert_eq!(room.sync_since, 0xDEAD_BEEF);
        assert_eq!(room.permissions, 2);
        assert_eq!(room.out_path_len as usize, out_path.len());
        assert_eq!(&room.out_path[..out_path.len()], &out_path[..]);
        assert_eq!(room.name_len, name.len() as u8);
        assert_eq!(&room.name[..name.len()], name);
    }

    #[test]
    fn rsp_room_roundtrip_no_path_yet() {
        // A freshly-added room has no learned out_path until a login/keep-alive
        // response has taught the device one (see RspRoomPayload::out_path_len doc).
        let pubkey = [0x5Fu8; 32];
        let mut payload_buf = [0u8; 160];
        let plen = encode_rsp_room(0, &pubkey, 0, 0, &[], b"New Room", &mut payload_buf);
        let room = decode_rsp_room(&payload_buf[..plen]).unwrap();
        assert_eq!(room.out_path_len, 0);
        assert_eq!(room.sync_since, 0);
    }

    #[test]
    fn decode_rsp_room_rejects_over_length_out_path() {
        let mut payload = [0u8; 40];
        payload[38] = (MAX_ROOM_PATH_LEN + 1) as u8;
        assert_eq!(decode_rsp_room(&payload), Err(ProvError::PathTooLong));
    }

    #[test]
    fn decode_rsp_room_truncated_is_rejected() {
        let payload = [0u8; 38]; // one byte short of the 39-byte minimum
        assert_eq!(decode_rsp_room(&payload), Err(ProvError::TruncatedPayload));
    }

    // ── SetNotifDefaults / Query+RspNotifDefaults roundtrips ─────────────────

    #[test]
    fn set_notif_defaults_roundtrip() {
        let mut payload_buf = [0u8; 8];
        let plen = encode_set_notif_defaults(true, false, &mut payload_buf);
        assert_eq!(plen, 2);
        let decoded = decode_set_notif_defaults(&payload_buf[..plen]).unwrap();
        assert!(decoded.visual);
        assert!(!decoded.audible);
    }

    #[test]
    fn query_notif_defaults_frame_roundtrip() {
        let mut buf = [0u8; 16];
        let n = encode_frame(FRAME_QUERY_NOTIF_DEFAULTS, &[], &mut buf);
        let (ft, payload) = decode_frame(&buf[..n]).unwrap();
        assert_eq!(ft, FRAME_QUERY_NOTIF_DEFAULTS);
        assert!(payload.is_empty());
    }

    #[test]
    fn rsp_notif_defaults_frame_roundtrip() {
        for (visual, audible) in [(true, true), (true, false), (false, true), (false, false)] {
            let mut payload_buf = [0u8; 8];
            let plen = encode_rsp_notif_defaults(
                &NotifDefaultsPayload { visual, audible },
                &mut payload_buf,
            );
            assert_eq!(plen, 2);

            let mut frame_buf = [0u8; 16];
            let n = encode_frame(
                FRAME_RSP_NOTIF_DEFAULTS,
                &payload_buf[..plen],
                &mut frame_buf,
            );
            let (ft, payload) = decode_frame(&frame_buf[..n]).unwrap();
            assert_eq!(ft, FRAME_RSP_NOTIF_DEFAULTS);

            let decoded = decode_rsp_notif_defaults(payload).unwrap();
            assert_eq!(decoded, NotifDefaultsPayload { visual, audible });
        }
    }

    #[test]
    fn rsp_notif_defaults_reuses_the_set_payload_byte_for_byte() {
        // The query answer must not invent a second encoding: encode the same
        // pair both ways and require identical bytes, then decode each with
        // the other's decoder.
        for (visual, audible) in [(true, true), (true, false), (false, true), (false, false)] {
            let mut set_buf = [0u8; 8];
            let set_len = encode_set_notif_defaults(visual, audible, &mut set_buf);
            let mut rsp_buf = [0u8; 8];
            let rsp_len =
                encode_rsp_notif_defaults(&NotifDefaultsPayload { visual, audible }, &mut rsp_buf);
            assert_eq!(set_len, rsp_len);
            assert_eq!(&set_buf[..set_len], &rsp_buf[..rsp_len]);
            assert_eq!(
                decode_rsp_notif_defaults(&set_buf[..set_len])
                    .unwrap()
                    .visual,
                visual
            );
            assert_eq!(
                decode_set_notif_defaults(&rsp_buf[..rsp_len])
                    .unwrap()
                    .audible,
                audible
            );
        }
    }

    #[test]
    fn decode_rsp_notif_defaults_rejects_a_truncated_payload() {
        assert_eq!(
            decode_rsp_notif_defaults(&[]),
            Err(ProvError::TruncatedPayload)
        );
        assert_eq!(
            decode_rsp_notif_defaults(&[1]),
            Err(ProvError::TruncatedPayload)
        );
        // Trailing bytes are tolerated, same convention as every decoder here.
        assert!(decode_rsp_notif_defaults(&[1, 0, 0xFF]).is_ok());
    }

    #[test]
    fn notif_defaults_frame_ids_are_new_and_distinct() {
        assert_eq!(FRAME_QUERY_NOTIF_DEFAULTS, 0x09);
        assert_eq!(FRAME_RSP_NOTIF_DEFAULTS, 0x90);
        // 0x09 is the next free command code after QUERY_DEVICE_INFO (0x08,
        // with the query block running 0x01..=0x08) and 0x90 is the next free
        // response code after RSP_DEVICE_INFO (0x8F, response block
        // 0x80..=0x8F). Check the whole table in both directions.
        for claimed in [
            FRAME_QUERY_STATUS,
            FRAME_QUERY_CONTACTS,
            FRAME_QUERY_CHANNELS,
            FRAME_QUERY_ADVERT,
            FRAME_QUERY_ROOMS,
            FRAME_QUERY_LOCK,
            FRAME_QUERY_REGION,
            FRAME_QUERY_DEVICE_INFO,
            FRAME_ADD_CONTACT,
            FRAME_DEL_CONTACT,
            FRAME_UPDATE_CONTACT,
            FRAME_ADD_CHANNEL,
            FRAME_DEL_CHANNEL,
            FRAME_ADD_ROOM,
            FRAME_DEL_ROOM,
            FRAME_UPDATE_CHANNEL,
            FRAME_UPDATE_ROOM,
            FRAME_SET_NOTIF_DEFAULTS,
            FRAME_SET_PIN,
            FRAME_SET_DEVICE_NAME,
            FRAME_SET_LOCK_PIN,
            FRAME_SET_LOCK_CONFIG,
            FRAME_SET_REGION,
            FRAME_COMMIT_PROVISIONING,
            FRAME_EXPORT_HISTORY,
            FRAME_CLEAR_HISTORY,
            FRAME_RSP_OK,
            FRAME_RSP_ERROR,
            FRAME_RSP_STATUS,
            FRAME_RSP_IDENTITY,
            FRAME_RSP_HISTORY_ENTRY,
            FRAME_RSP_HISTORY_DONE,
            FRAME_RSP_CONTACT,
            FRAME_RSP_CONTACTS_DONE,
            FRAME_RSP_CHANNEL,
            FRAME_RSP_CHANNELS_DONE,
            FRAME_RSP_ADVERT,
            FRAME_RSP_ROOM,
            FRAME_RSP_ROOMS_DONE,
            FRAME_RSP_LOCK,
            FRAME_RSP_REGION,
            FRAME_RSP_DEVICE_INFO,
        ] {
            assert_ne!(claimed, FRAME_QUERY_NOTIF_DEFAULTS);
            assert_ne!(claimed, FRAME_RSP_NOTIF_DEFAULTS);
        }
        // Retired opcodes stay unclaimed (ADR-0002 §3).
        assert_ne!(FRAME_QUERY_NOTIF_DEFAULTS, 0x30);
        assert_ne!(FRAME_QUERY_NOTIF_DEFAULTS, 0x60);
    }

    // ── SetPin roundtrip ─────────────────────────────────────────────────────

    #[test]
    fn set_pin_roundtrip() {
        let pin = b"1234";
        let mut payload_buf = [0u8; 32];
        let plen = encode_set_pin(pin, &mut payload_buf);

        let mut frame_buf = [0u8; 64];
        let n = encode_frame(FRAME_SET_PIN, &payload_buf[..plen], &mut frame_buf);
        let (ft, payload) = decode_frame(&frame_buf[..n]).unwrap();
        assert_eq!(ft, FRAME_SET_PIN);

        let decoded = decode_set_pin(payload).unwrap();
        assert_eq!(decoded.pin_len, 4);
        assert_eq!(&decoded.pin[..4], b"1234");
    }

    // ── RspStatus roundtrip ──────────────────────────────────────────────────

    #[test]
    fn rsp_status_roundtrip() {
        let status = RspStatusPayload {
            provisioned: false,
            pubkey: [0x55u8; 32],
            contact_count: 0,
            channel_count: 0,
            gps_has_fix: false,
            gps_lat_e7: 0,
            gps_lon_e7: 0,
            gps_fix_age_secs: 0,
            gps_clock_synced: false,
            gps_clock_sync_age_secs: 0,
            battery_percent: 0,
            battery_charging: false,
            battery_raw_mv: 0,
            battery_held_raw_mv: 0,
            battery_level: 0,
            battery_confirmed: false,
        };
        let mut payload_buf = [0u8; 64];
        let plen = encode_rsp_status(&status, &mut payload_buf);
        assert_eq!(plen, 61);

        let mut frame_buf = [0u8; 72];
        let n = encode_frame(FRAME_RSP_STATUS, &payload_buf[..plen], &mut frame_buf);
        let (ft, payload) = decode_frame(&frame_buf[..n]).unwrap();
        assert_eq!(ft, FRAME_RSP_STATUS);

        let decoded = decode_rsp_status(payload).unwrap();
        assert!(!decoded.provisioned);
        assert_eq!(decoded.pubkey, [0x55u8; 32]);
        assert_eq!(decoded.contact_count, 0);
        assert_eq!(decoded.channel_count, 0);
        assert!(!decoded.gps_has_fix);
        assert!(!decoded.gps_clock_synced);
        assert_eq!(decoded.battery_percent, 0);
        assert!(!decoded.battery_charging);
        assert_eq!(decoded.battery_raw_mv, 0);
        assert_eq!(decoded.battery_held_raw_mv, 0);
        assert_eq!(decoded.battery_level, 0);
        assert!(!decoded.battery_confirmed);
    }

    #[test]
    fn rsp_status_roundtrip_with_gps_fix_and_sync() {
        let status = RspStatusPayload {
            provisioned: true,
            pubkey: [0xAAu8; 32],
            contact_count: 2,
            channel_count: 1,
            gps_has_fix: true,
            gps_lat_e7: -481_173_000,
            gps_lon_e7: 115_166_667,
            gps_fix_age_secs: 42,
            gps_clock_synced: true,
            gps_clock_sync_age_secs: 300,
            battery_percent: 76,
            battery_charging: true,
            battery_raw_mv: 4142,
            battery_held_raw_mv: 3775,
            battery_level: 1, // Charging
            battery_confirmed: true,
        };
        let mut payload_buf = [0u8; 64];
        let plen = encode_rsp_status(&status, &mut payload_buf);
        assert_eq!(plen, 61);
        let decoded = decode_rsp_status(&payload_buf[..plen]).unwrap();
        assert_eq!(decoded, status);
        assert_eq!(decoded.battery_percent, 76);
        assert!(decoded.battery_charging);
        assert_eq!(decoded.battery_raw_mv, 4142);
        assert_eq!(decoded.battery_held_raw_mv, 3775);
        assert_eq!(decoded.battery_level, 1);
        assert!(decoded.battery_confirmed);
    }

    #[test]
    fn rsp_status_truncated_payload_rejected() {
        let payload_buf = [0u8; 54]; // one byte short of the legacy 55-byte minimum
        assert_eq!(
            decode_rsp_status(&payload_buf),
            Err(ProvError::TruncatedPayload)
        );
    }

    #[test]
    fn rsp_status_legacy_55_byte_payload_decodes_with_zero_raw_mv() {
        // A pre-`battery_raw_mv` 55-byte payload (no trailing raw_mv/
        // held_raw_mv bytes) must still decode — both new fields default to
        // 0 rather than the whole frame being rejected as truncated.
        let status = RspStatusPayload {
            provisioned: true,
            pubkey: [0x11u8; 32],
            contact_count: 1,
            channel_count: 1,
            gps_has_fix: false,
            gps_lat_e7: 0,
            gps_lon_e7: 0,
            gps_fix_age_secs: 0,
            gps_clock_synced: false,
            gps_clock_sync_age_secs: 0,
            battery_percent: 50,
            battery_charging: false,
            battery_raw_mv: 0,
            battery_held_raw_mv: 0,
            battery_level: 4, // sliced off before decode — must not survive (would be Full)
            battery_confirmed: false, // sliced off before decode — must not survive
        };
        let mut payload_buf = [0u8; 64];
        let plen = encode_rsp_status(&status, &mut payload_buf);
        assert_eq!(plen, 61);

        // Truncate to the legacy 55-byte length before decoding.
        let decoded = decode_rsp_status(&payload_buf[..55]).unwrap();
        assert_eq!(decoded.battery_percent, 50);
        assert_eq!(
            decoded.battery_raw_mv, 0,
            "raw_mv absent on the wire must default to 0"
        );
        assert_eq!(
            decoded.battery_held_raw_mv, 0,
            "held_raw_mv absent on the wire must default to 0"
        );
        // 50% not charging falls in the [20, 85) legacy Partial band.
        assert_eq!(
            decoded.battery_level, 3,
            "level/confirmed absent on the wire must derive from percent/charging, not decode zeroed"
        );
        assert!(
            decoded.battery_confirmed,
            "a legacy payload predates the settling gate entirely — its one reading is confirmed"
        );
    }

    #[test]
    fn rsp_status_legacy_57_byte_payload_decodes_with_zero_held_raw_mv() {
        // A pre-`battery_held_raw_mv` 57-byte payload (raw_mv present, held
        // raw_mv trailing bytes absent) must still decode — the new field
        // defaults to 0 rather than the whole frame being rejected.
        let status = RspStatusPayload {
            provisioned: true,
            pubkey: [0x22u8; 32],
            contact_count: 0,
            channel_count: 0,
            gps_has_fix: false,
            gps_lat_e7: 0,
            gps_lon_e7: 0,
            gps_fix_age_secs: 0,
            gps_clock_synced: false,
            gps_clock_sync_age_secs: 0,
            battery_percent: 82,
            battery_charging: false,
            battery_raw_mv: 4180,
            battery_held_raw_mv: 0,
            battery_level: 2, // sliced off before decode — must not survive (would be Low)
            battery_confirmed: false, // sliced off before decode — must not survive
        };
        let mut payload_buf = [0u8; 64];
        let plen = encode_rsp_status(&status, &mut payload_buf);
        assert_eq!(plen, 61);

        // Truncate to the legacy 57-byte length before decoding.
        let decoded = decode_rsp_status(&payload_buf[..57]).unwrap();
        assert_eq!(decoded.battery_percent, 82);
        assert_eq!(decoded.battery_raw_mv, 4180);
        assert_eq!(
            decoded.battery_held_raw_mv, 0,
            "held_raw_mv absent on the wire must default to 0"
        );
        // 82% not charging falls in the [20, 85) legacy Partial band.
        assert_eq!(
            decoded.battery_level, 3,
            "level/confirmed absent on the wire must derive from percent/charging, not decode zeroed"
        );
        assert!(
            decoded.battery_confirmed,
            "a legacy payload predates the settling gate entirely — its one reading is confirmed"
        );
    }

    #[test]
    fn rsp_status_legacy_59_byte_payload_decodes_with_derived_level_and_confirmed_true() {
        // A pre-`battery_level`/`battery_confirmed` 59-byte payload (raw_mv
        // and held_raw_mv present, level/confirmed trailing bytes absent)
        // must still decode — the new fields derive from
        // `battery_percent`/`battery_charging` rather than the whole frame
        // being rejected.
        let status = RspStatusPayload {
            provisioned: true,
            pubkey: [0x33u8; 32],
            contact_count: 0,
            channel_count: 0,
            gps_has_fix: false,
            gps_lat_e7: 0,
            gps_lon_e7: 0,
            gps_fix_age_secs: 0,
            gps_clock_synced: false,
            gps_clock_sync_age_secs: 0,
            battery_percent: 10,
            battery_charging: false,
            battery_raw_mv: 3550,
            battery_held_raw_mv: 3550,
            battery_level: 4, // sliced off before decode — must not survive (would be Full)
            battery_confirmed: false, // sliced off before decode — must not survive
        };
        let mut payload_buf = [0u8; 64];
        let plen = encode_rsp_status(&status, &mut payload_buf);
        assert_eq!(plen, 61);

        // Truncate to the legacy 59-byte length before decoding.
        let decoded = decode_rsp_status(&payload_buf[..59]).unwrap();
        assert_eq!(decoded.battery_percent, 10);
        assert_eq!(decoded.battery_raw_mv, 3550);
        assert_eq!(decoded.battery_held_raw_mv, 3550);
        // 10% not charging falls below the 20% legacy Low/Partial boundary.
        assert_eq!(
            decoded.battery_level, 2,
            "level absent on the wire must derive from percent/charging, not decode zeroed"
        );
        assert!(
            decoded.battery_confirmed,
            "a legacy payload predates the settling gate entirely — its one reading is confirmed"
        );
    }

    #[test]
    fn rsp_status_current_payload_carries_level_and_confirmed_through_unchanged() {
        // A CURRENT (61-byte) payload's explicit battery_level/
        // battery_confirmed must round-trip exactly, not be re-derived from
        // percent/charging the way a legacy payload's absent bytes are.
        let status = RspStatusPayload {
            provisioned: true,
            pubkey: [0x44u8; 32],
            contact_count: 0,
            channel_count: 0,
            gps_has_fix: false,
            gps_lat_e7: 0,
            gps_lon_e7: 0,
            gps_fix_age_secs: 0,
            gps_clock_synced: false,
            gps_clock_sync_age_secs: 0,
            // Deliberately contradicts what the legacy derivation would
            // produce for this percent/charging pair (90% not charging
            // would legacy-derive to Full=4) to prove the explicit byte
            // wins, not a re-derivation.
            battery_percent: 90,
            battery_charging: false,
            battery_raw_mv: 4100,
            battery_held_raw_mv: 4100,
            battery_level: 0, // Unknown — still settling despite a high percent
            battery_confirmed: false,
        };
        let mut payload_buf = [0u8; 64];
        let plen = encode_rsp_status(&status, &mut payload_buf);
        assert_eq!(plen, 61);
        let decoded = decode_rsp_status(&payload_buf[..plen]).unwrap();
        assert_eq!(decoded, status);
        assert_eq!(
            decoded.battery_level, 0,
            "an explicit on-wire level must win over any percent-derived guess"
        );
        assert!(!decoded.battery_confirmed);
    }

    // ── RspIdentity roundtrip ────────────────────────────────────────────────

    #[test]
    fn rsp_identity_roundtrip_no_name() {
        let pubkey = [0xCCu8; 32];
        let mut payload_buf = [0u8; 64];
        let plen = encode_rsp_identity(&pubkey, &[], &mut payload_buf);
        assert_eq!(plen, 34);
        let decoded = decode_rsp_identity(&payload_buf[..plen]).unwrap();
        assert_eq!(decoded.pubkey, pubkey);
        assert_eq!(decoded.pub_hash, 0xCC); // pubkey[0]
        assert_eq!(decoded.device_name_len, 0);
    }

    #[test]
    fn rsp_identity_roundtrip_with_name() {
        let pubkey = [0xCCu8; 32];
        let name = b"My T-Deck Plus";
        let mut payload_buf = [0u8; 96];
        let plen = encode_rsp_identity(&pubkey, name, &mut payload_buf);
        assert_eq!(plen, 34 + name.len());
        let decoded = decode_rsp_identity(&payload_buf[..plen]).unwrap();
        assert_eq!(decoded.pubkey, pubkey);
        assert_eq!(decoded.pub_hash, 0xCC); // pubkey[0]
        assert_eq!(decoded.device_name_len, name.len() as u8);
        assert_eq!(&decoded.device_name[..name.len()], name);
    }

    // ── SetDeviceName roundtrip ──────────────────────────────────────────────

    #[test]
    fn set_device_name_roundtrip() {
        let name = b"Alex's MeshCadet";
        let mut payload_buf = [0u8; 64];
        let plen = encode_set_device_name(name, &mut payload_buf);

        let mut frame_buf = [0u8; 96];
        let n = encode_frame(FRAME_SET_DEVICE_NAME, &payload_buf[..plen], &mut frame_buf);
        let (ft, payload) = decode_frame(&frame_buf[..n]).unwrap();
        assert_eq!(ft, FRAME_SET_DEVICE_NAME);

        let decoded = decode_set_device_name(payload).unwrap();
        assert_eq!(decoded.name_len, name.len() as u8);
        assert_eq!(&decoded.name[..name.len()], name);
    }

    #[test]
    fn set_device_name_empty_clears() {
        let mut payload_buf = [0u8; 8];
        let plen = encode_set_device_name(&[], &mut payload_buf);
        assert_eq!(plen, 1);
        let decoded = decode_set_device_name(&payload_buf[..plen]).unwrap();
        assert_eq!(decoded.name_len, 0);
    }

    #[test]
    fn decode_set_device_name_too_long() {
        let mut payload = [0u8; 40];
        payload[0] = (MAX_NAME_LEN + 1) as u8;
        assert_eq!(
            decode_set_device_name(&payload),
            Err(ProvError::NameTooLong)
        );
    }

    // ── RspError roundtrip ───────────────────────────────────────────────────

    #[test]
    fn rsp_error_roundtrip() {
        let mut payload_buf = [0u8; 128];
        let plen = encode_rsp_error(0x42, b"contact list full", &mut payload_buf);
        let decoded = decode_rsp_error(&payload_buf[..plen]).unwrap();
        assert_eq!(decoded.error_code, 0x42);
        assert_eq!(decoded.msg_len, b"contact list full".len() as u8);
        assert_eq!(
            &decoded.msg[..decoded.msg_len as usize],
            b"contact list full"
        );
    }

    // ── RspContact roundtrip ─────────────────────────────────────────────────

    #[test]
    fn rsp_contact_roundtrip_with_name() {
        let pubkey = [0xA1u8; 32];
        let name = b"Alice";
        let mut payload_buf = [0u8; 80];
        let plen = encode_rsp_contact(2, &pubkey, true, name, &mut payload_buf);
        assert_eq!(plen, 35 + name.len());

        let mut frame_buf = [0u8; 128];
        let n = encode_frame(FRAME_RSP_CONTACT, &payload_buf[..plen], &mut frame_buf);
        let (ft, payload) = decode_frame(&frame_buf[..n]).unwrap();
        assert_eq!(ft, FRAME_RSP_CONTACT);

        let c = decode_rsp_contact(payload).unwrap();
        assert_eq!(c.index, 2);
        assert_eq!(c.pubkey, pubkey);
        assert!(c.telemetry_enable);
        assert_eq!(c.display_name_len, name.len() as u8);
        assert_eq!(&c.display_name[..name.len()], name);
    }

    #[test]
    fn rsp_contact_roundtrip_no_name() {
        let pubkey = [0xB0u8; 32];
        let mut payload_buf = [0u8; 80];
        let plen = encode_rsp_contact(0, &pubkey, false, &[], &mut payload_buf);
        assert_eq!(plen, 35);
        let c = decode_rsp_contact(&payload_buf[..plen]).unwrap();
        assert_eq!(c.index, 0);
        assert!(!c.telemetry_enable);
        assert_eq!(c.display_name_len, 0);
    }

    #[test]
    fn rsp_contact_max_payload_fits_recv_guard() {
        // Worst case (index + pubkey + telemetry + name_len + MAX_NAME_LEN name)
        // must stay within the host recv_frame plen guard.
        let pubkey = [0xCCu8; 32];
        let name = [b'X'; MAX_NAME_LEN];
        let mut payload_buf = [0u8; 80];
        let plen = encode_rsp_contact(15, &pubkey, true, &name, &mut payload_buf);
        assert_eq!(plen, 35 + MAX_NAME_LEN);
        assert!(plen <= crate::history::MAX_RSP_HISTORY_ENTRY_PAYLOAD);
    }

    #[test]
    fn decode_rsp_contact_truncated() {
        assert_eq!(
            decode_rsp_contact(&[0u8; 34]),
            Err(ProvError::TruncatedPayload)
        );
    }

    // ── RspChannel roundtrip ─────────────────────────────────────────────────

    #[test]
    fn rsp_channel_roundtrip_primary() {
        let name = b"family";
        let mut payload_buf = [0u8; 80];
        let plen = encode_rsp_channel(1, 0x6D, 32, true, name, &mut payload_buf);
        assert_eq!(plen, 5 + name.len());

        let mut frame_buf = [0u8; 128];
        let n = encode_frame(FRAME_RSP_CHANNEL, &payload_buf[..plen], &mut frame_buf);
        let (ft, payload) = decode_frame(&frame_buf[..n]).unwrap();
        assert_eq!(ft, FRAME_RSP_CHANNEL);

        let ch = decode_rsp_channel(payload).unwrap();
        assert_eq!(ch.index, 1);
        assert_eq!(ch.channel_hash, 0x6D);
        assert_eq!(ch.key_len, 32);
        assert!(ch.primary);
        assert_eq!(ch.name_len, name.len() as u8);
        assert_eq!(&ch.name[..name.len()], name);
    }

    #[test]
    fn rsp_channel_roundtrip_128bit_no_name() {
        let mut payload_buf = [0u8; 80];
        let plen = encode_rsp_channel(0, 0xAB, 16, false, &[], &mut payload_buf);
        assert_eq!(plen, 5);
        let ch = decode_rsp_channel(&payload_buf[..plen]).unwrap();
        assert_eq!(ch.key_len, 16);
        assert!(!ch.primary);
        assert_eq!(ch.name_len, 0);
    }

    #[test]
    fn decode_rsp_channel_truncated() {
        assert_eq!(
            decode_rsp_channel(&[0u8; 4]),
            Err(ProvError::TruncatedPayload)
        );
    }

    // ── CommitProvisioning frame (empty payload) ─────────────────────────────

    #[test]
    fn commit_provisioning_frame_roundtrip() {
        let mut buf = [0u8; 16];
        let n = encode_frame(FRAME_COMMIT_PROVISIONING, &[], &mut buf);
        let (ft, payload) = decode_frame(&buf[..n]).unwrap();
        assert_eq!(ft, FRAME_COMMIT_PROVISIONING);
        assert!(payload.is_empty());
    }

    // ── ClearHistory frame (empty payload) ───────────────────────────────────

    #[test]
    fn clear_history_frame_roundtrip() {
        let mut buf = [0u8; 16];
        let n = encode_frame(FRAME_CLEAR_HISTORY, &[], &mut buf);
        let (ft, payload) = decode_frame(&buf[..n]).unwrap();
        assert_eq!(ft, FRAME_CLEAR_HISTORY);
        assert!(payload.is_empty());
    }

    #[test]
    fn clear_history_is_additive_distinct_from_existing_frame_types() {
        // Guard against accidental byte-value collision with the retired
        // 0x30/0x60 range or any existing command/response frame type — the
        // ADR-0002 additive-only invariant this frame type must preserve.
        assert_eq!(FRAME_CLEAR_HISTORY, 0x72);
        assert_ne!(FRAME_CLEAR_HISTORY, FRAME_COMMIT_PROVISIONING);
        assert_ne!(FRAME_CLEAR_HISTORY, FRAME_EXPORT_HISTORY);
    }

    // ── QueryAdvert / RspAdvert frames ───────────────────────────────────────

    #[test]
    fn query_advert_frame_roundtrip() {
        let mut payload_buf = [0u8; 4];
        let plen = encode_query_advert(0x6789_ABCD, &mut payload_buf);
        assert_eq!(plen, 4);

        let mut frame_buf = [0u8; 16];
        let n = encode_frame(FRAME_QUERY_ADVERT, &payload_buf[..plen], &mut frame_buf);
        let (ft, payload) = decode_frame(&frame_buf[..n]).unwrap();
        assert_eq!(ft, FRAME_QUERY_ADVERT);
        assert_eq!(decode_query_advert(payload).unwrap(), 0x6789_ABCD);
    }

    #[test]
    fn decode_query_advert_truncated() {
        assert_eq!(
            decode_query_advert(&[0u8; 3]),
            Err(ProvError::TruncatedPayload)
        );
    }

    #[test]
    fn rsp_advert_frame_carries_raw_card_with_no_inner_length_field() {
        // The card bytes ARE the payload verbatim; the frame's own
        // payload_len is the only length field on the wire.
        let card = [0xAAu8; 134];
        let mut frame_buf = [0u8; 160];
        let n = encode_frame(FRAME_RSP_ADVERT, &card, &mut frame_buf);
        let (ft, payload) = decode_frame(&frame_buf[..n]).unwrap();
        assert_eq!(ft, FRAME_RSP_ADVERT);
        assert_eq!(payload, &card[..]);
    }

    #[test]
    fn advert_frame_types_are_the_documented_next_free_ids() {
        assert_eq!(FRAME_QUERY_ADVERT, 0x04);
        assert_eq!(FRAME_RSP_ADVERT, 0x8A);
        assert_ne!(FRAME_QUERY_ADVERT, FRAME_QUERY_STATUS);
        assert_ne!(FRAME_QUERY_ADVERT, FRAME_QUERY_CONTACTS);
        assert_ne!(FRAME_QUERY_ADVERT, FRAME_QUERY_CHANNELS);
        assert_ne!(FRAME_RSP_ADVERT, FRAME_RSP_CHANNELS_DONE);
    }

    // ── Region frames ────────────────────────────────────────────────────────

    #[test]
    fn set_region_roundtrip_bare_and_hash_names() {
        for name in [&b"seattle"[..], b"#seattle"] {
            let mut buf = [0u8; 40];
            let plen = encode_set_region(name, &mut buf).unwrap();
            assert_eq!(plen, 1 + name.len());
            assert_eq!(buf[0], name.len() as u8);
            assert_eq!(&buf[1..plen], name);
            let d = decode_set_region(&buf[..plen]).unwrap();
            assert_eq!(d.name_len as usize, name.len());
            assert_eq!(&d.name[..d.name_len as usize], name);
        }
    }

    #[test]
    fn set_region_empty_payload_is_the_clear_command() {
        let mut buf = [0u8; 4];
        let plen = encode_set_region(b"", &mut buf).unwrap();
        assert_eq!(plen, 1);
        assert_eq!(buf[0], 0);
        let d = decode_set_region(&buf[..plen]).unwrap();
        assert_eq!(d.name_len, 0);
        assert_eq!(d.name, [0u8; MAX_REGION_NAME_LEN]);
    }

    #[test]
    fn set_region_rejects_invalid_names_at_both_codec_ends() {
        for bad in [&b"$secret"[..], b"bad name", b"caf\xc3\xa9 ok"] {
            let mut buf = [0u8; 64];
            assert_eq!(
                encode_set_region(bad, &mut buf),
                Err(ProvError::RegionNameInvalid),
                "encode must reject {bad:?}"
            );
            // Build a wire-legal payload by hand so the DECODE path is
            // exercised independently of the encoder's own guard.
            let mut payload = vec![bad.len() as u8];
            payload.extend_from_slice(bad);
            assert_eq!(
                decode_set_region(&payload),
                Err(ProvError::RegionNameInvalid),
                "decode must reject {bad:?}"
            );
        }
    }

    #[test]
    fn set_region_rejects_overlength_name_bytes() {
        let mut payload = vec![(MAX_REGION_NAME_LEN + 1) as u8];
        payload.extend_from_slice(&[b'A'; MAX_REGION_NAME_LEN + 1]);
        assert_eq!(
            decode_set_region(&payload),
            Err(ProvError::RegionNameInvalid)
        );
        assert_eq!(
            encode_set_region(&[b'A'; MAX_REGION_NAME_LEN + 1], &mut [0u8; 64]),
            Err(ProvError::RegionNameInvalid)
        );
    }

    #[test]
    fn rsp_region_roundtrips_name_and_empty() {
        for name in [&b"bay-area"[..], b""] {
            let mut buf = [0u8; 40];
            let plen = encode_rsp_region(name, &mut buf).unwrap();
            let d = decode_rsp_region(&buf[..plen]).unwrap();
            assert_eq!(d.name_len as usize, name.len());
            assert_eq!(&d.name[..d.name_len as usize], name);
        }
    }

    #[test]
    fn rsp_region_rejects_truncated_and_private_names() {
        assert_eq!(decode_rsp_region(&[]), Err(ProvError::TruncatedPayload));
        assert_eq!(
            decode_rsp_region(&[5, b'a', b'b']),
            Err(ProvError::TruncatedPayload)
        );
        let mut private = vec![7];
        private.extend_from_slice(b"$secret");
        assert_eq!(
            decode_rsp_region(&private),
            Err(ProvError::RegionNameInvalid)
        );
    }

    #[test]
    fn region_frame_ids_are_new_and_distinct() {
        assert_eq!(FRAME_QUERY_REGION, 0x07);
        assert_eq!(FRAME_SET_REGION, 0x54);
        assert_eq!(FRAME_RSP_REGION, 0x8E);
        // 0x30 and 0x60 are retired and must not be reused (ADR-0002 §3).
        assert_ne!(FRAME_SET_REGION, 0x30);
        assert_ne!(FRAME_SET_REGION, 0x60);
    }

    // ── Device-info frames (board slug) ──────────────────────────────────────

    #[test]
    fn device_info_frame_ids_are_new_and_distinct() {
        assert_eq!(FRAME_QUERY_DEVICE_INFO, 0x08);
        assert_eq!(FRAME_RSP_DEVICE_INFO, 0x8F);
        // The command range 0x01..=0x07 is taken and 0x8E is RSP_REGION, so
        // 0x08/0x8F are the next free codes in each direction.
        assert_eq!(FRAME_QUERY_REGION, 0x07);
        assert_eq!(FRAME_RSP_REGION, 0x8E);
        for claimed in [
            FRAME_QUERY_STATUS,
            FRAME_QUERY_CONTACTS,
            FRAME_QUERY_CHANNELS,
            FRAME_QUERY_ADVERT,
            FRAME_QUERY_ROOMS,
            FRAME_QUERY_LOCK,
            FRAME_QUERY_REGION,
            FRAME_ADD_CONTACT,
            FRAME_DEL_CONTACT,
            FRAME_UPDATE_CONTACT,
            FRAME_ADD_CHANNEL,
            FRAME_DEL_CHANNEL,
            FRAME_ADD_ROOM,
            FRAME_DEL_ROOM,
            FRAME_UPDATE_CHANNEL,
            FRAME_UPDATE_ROOM,
            FRAME_SET_NOTIF_DEFAULTS,
            FRAME_SET_PIN,
            FRAME_SET_DEVICE_NAME,
            FRAME_SET_LOCK_PIN,
            FRAME_SET_LOCK_CONFIG,
            FRAME_SET_REGION,
            FRAME_COMMIT_PROVISIONING,
            FRAME_EXPORT_HISTORY,
            FRAME_CLEAR_HISTORY,
            FRAME_RSP_OK,
            FRAME_RSP_ERROR,
            FRAME_RSP_STATUS,
            FRAME_RSP_IDENTITY,
            FRAME_RSP_HISTORY_ENTRY,
            FRAME_RSP_HISTORY_DONE,
            FRAME_RSP_CONTACT,
            FRAME_RSP_CONTACTS_DONE,
            FRAME_RSP_CHANNEL,
            FRAME_RSP_CHANNELS_DONE,
            FRAME_RSP_ADVERT,
            FRAME_RSP_ROOM,
            FRAME_RSP_ROOMS_DONE,
            FRAME_RSP_LOCK,
            FRAME_RSP_REGION,
        ] {
            assert_ne!(claimed, FRAME_QUERY_DEVICE_INFO);
            assert_ne!(claimed, FRAME_RSP_DEVICE_INFO);
        }
        // Retired opcodes stay unclaimed (ADR-0002 §3).
        assert_ne!(FRAME_QUERY_DEVICE_INFO, 0x30);
        assert_ne!(FRAME_QUERY_DEVICE_INFO, 0x60);
    }

    #[test]
    fn rsp_device_info_roundtrips_and_zero_pads() {
        let payload = RspDeviceInfoPayload::new(
            b"heltec-v4",
            DEVICE_INFO_PROTOCOL_VERSION,
            DEVICE_INFO_FLAG_HAS_DISPLAY | DEVICE_INFO_FLAG_BUZZER,
        )
        .expect("9-byte slug fits the fixed field");

        let mut buf = [0xFFu8; 32];
        let plen = encode_rsp_device_info(&payload, &mut buf).unwrap();
        assert_eq!(plen, RSP_DEVICE_INFO_PAYLOAD_LEN);
        assert_eq!(plen, 19, "board_len(1) + board(16) + version(1) + flags(1)");

        // Wire layout: board_len(1) | board(16, zero-padded) | version(1) | flags(1).
        assert_eq!(buf[0], 9);
        assert_eq!(&buf[1..10], b"heltec-v4");
        assert!(
            buf[10..17].iter().all(|&b| b == 0),
            "the board field must be zero-padded past board_len, got {:?}",
            &buf[10..17]
        );
        assert_eq!(buf[17], DEVICE_INFO_PROTOCOL_VERSION);
        assert_eq!(
            buf[18],
            DEVICE_INFO_FLAG_HAS_DISPLAY | DEVICE_INFO_FLAG_BUZZER
        );

        let decoded = decode_rsp_device_info(&buf[..plen]).unwrap();
        assert_eq!(decoded, payload);
        assert_eq!(decoded.board_slug(), "heltec-v4");
        assert_eq!(decoded.board_len as usize, "heltec-v4".len());
    }

    #[test]
    fn rsp_device_info_frame_roundtrip() {
        let payload =
            RspDeviceInfoPayload::new(b"tdeck-plus", DEVICE_INFO_PROTOCOL_VERSION, 0).unwrap();
        let mut pbuf = [0u8; RSP_DEVICE_INFO_PAYLOAD_LEN];
        let plen = encode_rsp_device_info(&payload, &mut pbuf).unwrap();
        let mut fbuf = [0u8; 64];
        let flen = encode_frame(FRAME_RSP_DEVICE_INFO, &pbuf[..plen], &mut fbuf);

        let (ft, body) = decode_frame(&fbuf[..flen]).unwrap();
        assert_eq!(ft, FRAME_RSP_DEVICE_INFO);
        let decoded = decode_rsp_device_info(body).unwrap();
        assert_eq!(decoded.board_slug(), "tdeck-plus");
        assert_eq!(decoded.protocol_version, DEVICE_INFO_PROTOCOL_VERSION);
        assert_eq!(decoded.flags, 0);
    }

    #[test]
    fn rsp_device_info_encodes_a_full_width_slug() {
        let slug = [b'a'; MAX_BOARD_SLUG_LEN];
        let payload = RspDeviceInfoPayload::new(&slug, 1, 0).unwrap();
        let mut buf = [0u8; RSP_DEVICE_INFO_PAYLOAD_LEN];
        let plen = encode_rsp_device_info(&payload, &mut buf).unwrap();
        assert_eq!(buf[0] as usize, MAX_BOARD_SLUG_LEN);
        assert_eq!(&buf[1..1 + MAX_BOARD_SLUG_LEN], &slug[..]);
        assert_eq!(decode_rsp_device_info(&buf[..plen]).unwrap(), payload);
    }

    #[test]
    fn rsp_device_info_keeps_unknown_version_and_flags() {
        // Unknown flags are preserved, never rejected: a future capability bit
        // must be a compatible addition on an older host.
        let payload = RspDeviceInfoPayload::new(b"heltec-v4", 0x7F, 0xFC).unwrap();
        let mut buf = [0u8; RSP_DEVICE_INFO_PAYLOAD_LEN];
        let plen = encode_rsp_device_info(&payload, &mut buf).unwrap();
        let decoded = decode_rsp_device_info(&buf[..plen]).unwrap();
        assert_eq!(decoded.protocol_version, 0x7F);
        assert_eq!(decoded.flags, 0xFC);
        assert_eq!(decoded.board_slug(), "heltec-v4");
    }

    #[test]
    fn rsp_device_info_rejects_overlength_and_malformed_slugs() {
        assert_eq!(
            RspDeviceInfoPayload::new(&[b'a'; MAX_BOARD_SLUG_LEN + 1], 1, 0),
            Err(ProvError::BoardSlugInvalid),
            "a slug longer than the fixed field must fail closed, not truncate"
        );
        assert_eq!(
            RspDeviceInfoPayload::new(&[0xFF, 0xFE], 1, 0),
            Err(ProvError::BoardSlugInvalid)
        );

        // decode: truncated, overlong board_len, non-UTF-8 bytes.
        assert_eq!(
            decode_rsp_device_info(&[0u8; RSP_DEVICE_INFO_PAYLOAD_LEN - 1]),
            Err(ProvError::TruncatedPayload)
        );
        let mut overlong = [0u8; RSP_DEVICE_INFO_PAYLOAD_LEN];
        overlong[0] = (MAX_BOARD_SLUG_LEN + 1) as u8;
        assert_eq!(
            decode_rsp_device_info(&overlong),
            Err(ProvError::BoardSlugInvalid)
        );
        let mut malformed = [0u8; RSP_DEVICE_INFO_PAYLOAD_LEN];
        malformed[0] = 2;
        malformed[1] = 0xFF;
        malformed[2] = 0xFE;
        assert_eq!(
            decode_rsp_device_info(&malformed),
            Err(ProvError::BoardSlugInvalid)
        );

        // The encoder trusts an already-built payload only as far as its
        // board_len; an out-of-range one is refused rather than overrunning.
        let mut bad = RspDeviceInfoPayload::new(b"x", 1, 0).unwrap();
        bad.board_len = (MAX_BOARD_SLUG_LEN + 1) as u8;
        assert_eq!(
            encode_rsp_device_info(&bad, &mut [0u8; RSP_DEVICE_INFO_PAYLOAD_LEN]),
            Err(ProvError::BoardSlugInvalid)
        );
    }

    #[test]
    fn rsp_device_info_tolerates_trailing_bytes_and_empty_slug() {
        // Extra trailing bytes are tolerated (same convention as every other
        // decode in this module), so a future longer payload stays readable.
        let payload = RspDeviceInfoPayload::new(b"", 1, 0).unwrap();
        let mut buf = [0u8; RSP_DEVICE_INFO_PAYLOAD_LEN + 4];
        let plen = encode_rsp_device_info(&payload, &mut buf).unwrap();
        let decoded = decode_rsp_device_info(&buf[..plen + 4]).unwrap();
        assert_eq!(decoded.board_len, 0);
        assert_eq!(decoded.board_slug(), "");
    }

    // ── CRC-16 sanity ────────────────────────────────────────────────────────

    #[test]
    fn crc16_known_answer() {
        // CRC-16/ARC of "123456789" = 0xBB3D
        let crc = crc16(b"123456789");
        assert_eq!(crc, 0xBB3D, "CRC-16/ARC known-answer vector");
    }

    #[test]
    fn crc16_empty_input() {
        assert_eq!(crc16(&[]), 0x0000);
    }

    // ── Error paths ──────────────────────────────────────────────────────────

    #[test]
    fn decode_add_contact_truncated() {
        // Need at least 34 bytes (32 + 1 + 1)
        assert_eq!(
            decode_add_contact(&[0u8; 33]),
            Err(ProvError::TruncatedPayload)
        );
    }

    #[test]
    fn decode_add_channel_name_too_long() {
        let mut payload = [0u8; 70];
        payload[32] = 32; // key_len must be valid (16 or 32) to isolate the name_len check
        payload[34] = (MAX_NAME_LEN + 1) as u8; // name_len > MAX_NAME_LEN (now at byte 34)
        assert_eq!(decode_add_channel(&payload), Err(ProvError::NameTooLong));
    }

    /// DEFECT GUARD:
    /// `key_len` is an attacker/corruption-controlled byte with no on-wire
    /// constraint before this fix — every consumer (`channel_hash_var(&ch.
    /// secret[..ch.key_len as usize])` in `provisioning_server.rs` and
    /// `admin_server.rs`) trusted it as an index into a 32-byte `secret`
    /// array. A malformed `ADD_CHANNEL` frame with `key_len` in `33..=255`
    /// decoded successfully and would panic (index out of bounds) the first
    /// time the firmware tried to hash or log the channel — an
    /// out-of-bounds-slice panic on the firmware's own thread aborts that
    /// task, which on this target means a device reset: the "device
    /// reboots" crash signature the parser's error path is specifically
    /// supposed to prevent (ADR-0002 §6's own unprovisioned-gate contract).
    /// `decode_add_channel` must reject this at the wire boundary — the one
    /// place ALL of ADD_CHANNEL's several downstream consumers can be
    /// protected by a single check — rather than trusting every call site to
    /// clamp it individually (see `Channel::key_len_resolved` in
    /// `firmware-core::config_store` for the belt-and-suspenders defense
    /// against a legacy/corrupted NVS blob bypassing this decode path
    /// entirely).
    #[test]
    fn decode_add_channel_rejects_invalid_key_len() {
        let secret = [0x11u8; 32];
        let name = b"x";
        for &bad_key_len in &[0u8, 1, 15, 17, 31, 33, 200, 255] {
            let mut payload_buf = [0u8; 70];
            let plen = encode_add_channel(&secret, bad_key_len, false, name, &mut payload_buf);
            assert_eq!(
                decode_add_channel(&payload_buf[..plen]),
                Err(ProvError::KeyLenInvalid),
                "key_len={} must be rejected, not silently accepted",
                bad_key_len
            );
        }
        // The two legitimate values must still decode fine.
        for &good_key_len in &[16u8, 32] {
            let mut payload_buf = [0u8; 70];
            let plen = encode_add_channel(&secret, good_key_len, false, name, &mut payload_buf);
            assert!(decode_add_channel(&payload_buf[..plen]).is_ok());
        }
    }

    #[test]
    fn decode_set_pin_too_long() {
        let mut payload = [0u8; 20];
        payload[0] = (MAX_PIN_LEN + 1) as u8; // pin_len > MAX_PIN_LEN
        assert_eq!(decode_set_pin(&payload), Err(ProvError::PinTooLong));
    }

    // ── Screen-lock frames (retired-opcode audit + roundtrips) ───────────────

    #[test]
    fn lock_frame_types_are_the_documented_free_opcodes() {
        // Guards the mission's abort condition: none of the four proposed
        // opcodes may already be claimed, and 0x30/0x60 (retired) must stay
        // untouched by this change.
        assert_eq!(FRAME_QUERY_LOCK, 0x06);
        assert_eq!(FRAME_SET_LOCK_PIN, 0x52);
        assert_eq!(FRAME_SET_LOCK_CONFIG, 0x53);
        assert_eq!(FRAME_RSP_LOCK, 0x8D);
        for claimed in [
            FRAME_QUERY_STATUS,
            FRAME_QUERY_CONTACTS,
            FRAME_QUERY_CHANNELS,
            FRAME_QUERY_ADVERT,
            FRAME_QUERY_ROOMS,
            FRAME_ADD_CONTACT,
            FRAME_DEL_CONTACT,
            FRAME_UPDATE_CONTACT,
            FRAME_ADD_CHANNEL,
            FRAME_DEL_CHANNEL,
            FRAME_ADD_ROOM,
            FRAME_DEL_ROOM,
            FRAME_UPDATE_CHANNEL,
            FRAME_UPDATE_ROOM,
            FRAME_SET_NOTIF_DEFAULTS,
            FRAME_SET_PIN,
            FRAME_SET_DEVICE_NAME,
            FRAME_COMMIT_PROVISIONING,
            FRAME_EXPORT_HISTORY,
            FRAME_CLEAR_HISTORY,
            FRAME_RSP_OK,
            FRAME_RSP_ERROR,
            FRAME_RSP_STATUS,
            FRAME_RSP_IDENTITY,
            FRAME_RSP_HISTORY_ENTRY,
            FRAME_RSP_HISTORY_DONE,
            FRAME_RSP_CONTACT,
            FRAME_RSP_CONTACTS_DONE,
            FRAME_RSP_CHANNEL,
            FRAME_RSP_CHANNELS_DONE,
            FRAME_RSP_ADVERT,
            FRAME_RSP_ROOM,
            FRAME_RSP_ROOMS_DONE,
        ] {
            assert_ne!(claimed, FRAME_QUERY_LOCK);
            assert_ne!(claimed, FRAME_SET_LOCK_PIN);
            assert_ne!(claimed, FRAME_SET_LOCK_CONFIG);
            assert_ne!(claimed, FRAME_RSP_LOCK);
        }
        // The retired opcodes must remain unclaimed by any frame type,
        // the new ones included.
        assert_ne!(FRAME_QUERY_LOCK, 0x30);
        assert_ne!(FRAME_QUERY_LOCK, 0x60);
        assert_ne!(FRAME_SET_LOCK_PIN, 0x30);
        assert_ne!(FRAME_SET_LOCK_PIN, 0x60);
        assert_ne!(FRAME_SET_LOCK_CONFIG, 0x30);
        assert_ne!(FRAME_SET_LOCK_CONFIG, 0x60);
        assert_ne!(FRAME_RSP_LOCK, 0x30);
        assert_ne!(FRAME_RSP_LOCK, 0x60);
    }

    #[test]
    fn lock_flag_and_timeout_constants_match_the_screen_lock_plan() {
        assert_eq!(LOCK_SCREEN_ENABLE, 0x01);
        assert_eq!(LOCK_NO_DEVICE_DISABLE, 0x02);
        assert_eq!(LOCK_TIMEOUT_MIN_S, 15);
        assert_eq!(LOCK_TIMEOUT_MAX_S, 3600);
        assert_eq!(LOCK_TIMEOUT_DEFAULT_S, 300);
        assert!((LOCK_TIMEOUT_MIN_S..=LOCK_TIMEOUT_MAX_S).contains(&LOCK_TIMEOUT_DEFAULT_S));
    }

    #[test]
    fn set_lock_pin_roundtrip() {
        let pin = *b"1234";
        let mut payload_buf = [0u8; 8];
        let plen = encode_set_lock_pin(&pin, &mut payload_buf);
        assert_eq!(plen, LOCK_PIN_LEN);

        let mut frame_buf = [0u8; 16];
        let n = encode_frame(FRAME_SET_LOCK_PIN, &payload_buf[..plen], &mut frame_buf);
        let (ft, payload) = decode_frame(&frame_buf[..n]).unwrap();
        assert_eq!(ft, FRAME_SET_LOCK_PIN);

        let decoded = decode_set_lock_pin(payload).unwrap();
        assert_eq!(decoded.pin, pin);
    }

    #[test]
    fn decode_set_lock_pin_rejects_wrong_length() {
        // Too short.
        assert_eq!(decode_set_lock_pin(b"123"), Err(ProvError::LockPinInvalid));
        // Too long.
        assert_eq!(
            decode_set_lock_pin(b"12345"),
            Err(ProvError::LockPinInvalid)
        );
    }

    #[test]
    fn decode_set_lock_pin_rejects_non_ascii_digit_bytes() {
        assert_eq!(decode_set_lock_pin(b"12a4"), Err(ProvError::LockPinInvalid));
        assert_eq!(
            decode_set_lock_pin(&[0xFFu8, b'1', b'2', b'3']),
            Err(ProvError::LockPinInvalid)
        );
    }

    #[test]
    fn set_lock_config_roundtrip() {
        let mut payload_buf = [0u8; 8];
        let plen = encode_set_lock_config(LOCK_SCREEN_ENABLE, 300, &mut payload_buf);
        assert_eq!(plen, 3);

        let mut frame_buf = [0u8; 16];
        let n = encode_frame(FRAME_SET_LOCK_CONFIG, &payload_buf[..plen], &mut frame_buf);
        let (ft, payload) = decode_frame(&frame_buf[..n]).unwrap();
        assert_eq!(ft, FRAME_SET_LOCK_CONFIG);

        let decoded = decode_set_lock_config(payload).unwrap();
        assert_eq!(decoded.lock_flags, LOCK_SCREEN_ENABLE);
        assert_eq!(decoded.lock_timeout_s, 300);
    }

    #[test]
    fn decode_set_lock_config_truncated() {
        assert_eq!(
            decode_set_lock_config(&[0u8; 2]),
            Err(ProvError::TruncatedPayload)
        );
    }

    #[test]
    fn decode_set_lock_config_does_not_clamp_out_of_range_timeout() {
        // Clamping to LOCK_TIMEOUT_MIN_S..=LOCK_TIMEOUT_MAX_S is firmware-core's
        // job (the single source of truth all three surfaces share), not the
        // wire decoder's — the decoder must pass the raw value through
        // unmodified, even when it is out of the eventual accepted range.
        let out_of_range: u16 = LOCK_TIMEOUT_MAX_S + 1000;
        let mut payload_buf = [0u8; 8];
        let plen = encode_set_lock_config(0, out_of_range, &mut payload_buf);
        let decoded = decode_set_lock_config(&payload_buf[..plen]).unwrap();
        assert_eq!(decoded.lock_timeout_s, out_of_range);
    }

    #[test]
    fn rsp_lock_roundtrip() {
        let status = RspLockPayload {
            lock_flags: LOCK_SCREEN_ENABLE,
            lock_timeout_s: 300,
            pin_set: true,
        };
        let mut payload_buf = [0u8; 8];
        let plen = encode_rsp_lock(&status, &mut payload_buf);
        assert_eq!(plen, 4);

        let mut frame_buf = [0u8; 16];
        let n = encode_frame(FRAME_RSP_LOCK, &payload_buf[..plen], &mut frame_buf);
        let (ft, payload) = decode_frame(&frame_buf[..n]).unwrap();
        assert_eq!(ft, FRAME_RSP_LOCK);

        let decoded = decode_rsp_lock(payload).unwrap();
        assert_eq!(decoded, status);
    }

    #[test]
    fn rsp_lock_roundtrip_disabled_no_pin() {
        let status = RspLockPayload {
            lock_flags: 0,
            lock_timeout_s: LOCK_TIMEOUT_DEFAULT_S,
            pin_set: false,
        };
        let mut payload_buf = [0u8; 8];
        let plen = encode_rsp_lock(&status, &mut payload_buf);
        let decoded = decode_rsp_lock(&payload_buf[..plen]).unwrap();
        assert_eq!(decoded, status);
    }

    #[test]
    fn decode_rsp_lock_truncated() {
        assert_eq!(decode_rsp_lock(&[0u8; 3]), Err(ProvError::TruncatedPayload));
    }

    #[test]
    fn query_lock_frame_roundtrip() {
        let mut buf = [0u8; 16];
        let n = encode_frame(FRAME_QUERY_LOCK, &[], &mut buf);
        let (ft, payload) = decode_frame(&buf[..n]).unwrap();
        assert_eq!(ft, FRAME_QUERY_LOCK);
        assert!(payload.is_empty());
    }

    // ── 64-byte-multiple USB-packet hazard audit (this mission, Task 3) ─────
    //
    // Host-testable pin of `frame_needs_usb_packet_split`'s boundary itself,
    // PLUS every reply frame builder in this protocol that can reach an
    // exact 64- or 128-byte total frame length for a REACHABLE input (i.e.
    // one a real client can actually cause, not merely a value the wire
    // format could theoretically carry). `send_frame`
    // (`firmware/src/admin_server.rs` / `firmware/src/provisioning_server.rs`)
    // is what actually consumes `frame_needs_usb_packet_split` to split the
    // write — that half is xtensa-only and compile-unverified in this
    // container (see those files' own doc comments); this half is the
    // audit trail proving the predicate actually fires for every builder
    // it needs to, on host, without hardware.

    mod usb_packet_boundary {
        use super::*;
        use crate::advert::{build_self_advert_card, MAX_ADVERT_CARD_LEN};
        use crate::history::{HistoryEntry, HistoryMsgType};
        use crate::identity::Identity;

        #[test]
        fn boundary_predicate_flags_exact_multiples_only() {
            assert!(!frame_needs_usb_packet_split(0));
            assert!(!frame_needs_usb_packet_split(1));
            assert!(!frame_needs_usb_packet_split(63));
            assert!(frame_needs_usb_packet_split(64));
            assert!(!frame_needs_usb_packet_split(65));
            assert!(!frame_needs_usb_packet_split(127));
            assert!(frame_needs_usb_packet_split(128));
            assert!(!frame_needs_usb_packet_split(129));
        }

        #[test]
        fn rsp_status_is_68_bytes_and_never_flagged() {
            // Fixed-size payload (61 bytes) — no reachable input varies it.
            // 7 (FRAME_OVERHEAD) + 61 = 68, safely clear of 64/128.
            let payload = RspStatusPayload {
                provisioned: true,
                pubkey: [0u8; 32],
                contact_count: 0,
                channel_count: 0,
                gps_has_fix: false,
                gps_lat_e7: 0,
                gps_lon_e7: 0,
                gps_fix_age_secs: 0,
                gps_clock_synced: false,
                gps_clock_sync_age_secs: 0,
                battery_percent: 0,
                battery_charging: false,
                battery_raw_mv: 0,
                battery_held_raw_mv: 0,
                battery_level: 0,
                battery_confirmed: false,
            };
            let mut buf = [0u8; 128];
            let plen = encode_rsp_status(&payload, &mut buf);
            assert_eq!(FRAME_OVERHEAD + plen, 68);
            assert!(!frame_needs_usb_packet_split(FRAME_OVERHEAD + plen));
        }

        #[test]
        fn rsp_identity_hits_exactly_64_bytes_at_a_23_char_name() {
            // plen = 34 + name_len; total = 41 + name_len. name_len=23 -> 64.
            let pubkey = [0xABu8; 32];
            let name = "a".repeat(23);
            assert_eq!(name.len(), 23);
            let mut buf = [0u8; 128];
            let plen = encode_rsp_identity(&pubkey, name.as_bytes(), &mut buf);
            let total = FRAME_OVERHEAD + plen;
            assert_eq!(
                total, 64,
                "a 23-character device name must land exactly on 64 bytes"
            );
            assert!(frame_needs_usb_packet_split(total));
            // One character short must NOT be flagged — pins the boundary
            // precisely rather than a range.
            let short_name = "a".repeat(22);
            let plen_short = encode_rsp_identity(&pubkey, short_name.as_bytes(), &mut buf);
            assert!(!frame_needs_usb_packet_split(FRAME_OVERHEAD + plen_short));
        }

        #[test]
        fn rsp_contact_hits_exactly_64_bytes_at_a_22_char_name() {
            // plen = 35 + name_len; total = 42 + name_len. name_len=22 -> 64.
            let pubkey = [0xCDu8; 32];
            let name = "a".repeat(22);
            let mut buf = [0u8; 128];
            let plen = encode_rsp_contact(0, &pubkey, true, name.as_bytes(), &mut buf);
            let total = FRAME_OVERHEAD + plen;
            assert_eq!(
                total, 64,
                "a 22-character contact name must land exactly on 64 bytes"
            );
            assert!(frame_needs_usb_packet_split(total));
        }

        #[test]
        fn rsp_channel_max_length_never_reaches_64() {
            // plen = 5 + name_len (name_len <= MAX_NAME_LEN=32); total max =
            // 12 + 32 = 44, structurally clear of 64 — no reachable hazard.
            let name = "a".repeat(MAX_NAME_LEN);
            let mut buf = [0u8; 64];
            let plen = encode_rsp_channel(0, 0, 32, true, name.as_bytes(), &mut buf);
            let total = FRAME_OVERHEAD + plen;
            assert_eq!(total, 44);
            assert!(!frame_needs_usb_packet_split(total));
        }

        #[test]
        fn rsp_room_hits_exactly_64_bytes_at_a_17_char_name_and_no_path() {
            // plen = 40 + out_path_len + name_len; total = 47 + out_path_len
            // + name_len. out_path_len=0, name_len=17 -> 64.
            let pubkey = [0xEFu8; 32];
            let name = "a".repeat(17);
            let mut buf = [0u8; 256];
            let plen = encode_rsp_room(0, &pubkey, 0, 0, &[], name.as_bytes(), &mut buf);
            let total = FRAME_OVERHEAD + plen;
            assert_eq!(
                total, 64,
                "a 17-character room name with no out_path must land exactly on 64 bytes"
            );
            assert!(frame_needs_usb_packet_split(total));
        }

        #[test]
        fn rsp_room_hits_exactly_128_bytes_at_a_learned_out_path_plus_name() {
            // total = 47 + out_path_len + name_len. out_path_len=64 (max,
            // MAX_ROOM_PATH_LEN), name_len=17 -> 128.
            let pubkey = [0x12u8; 32];
            let out_path = [0xAAu8; MAX_ROOM_PATH_LEN];
            let name = "a".repeat(17);
            let mut buf = [0u8; 256];
            let plen = encode_rsp_room(0, &pubkey, 0, 0, &out_path, name.as_bytes(), &mut buf);
            let total = FRAME_OVERHEAD + plen;
            assert_eq!(total, 128, "a full-length learned route path plus a 17-character name must land exactly on 128 bytes");
            assert!(frame_needs_usb_packet_split(total));
        }

        #[test]
        fn rsp_error_hits_exactly_64_bytes_at_a_55_byte_message() {
            // plen = 2 + msg_len; total = 9 + msg_len. msg_len=55 -> 64.
            let msg = "a".repeat(55);
            assert!(msg.len() <= MAX_ERR_MSG_LEN);
            let mut buf = [0u8; 128];
            let plen = encode_rsp_error(1, msg.as_bytes(), &mut buf);
            let total = FRAME_OVERHEAD + plen;
            assert_eq!(
                total, 64,
                "a 55-byte error message must land exactly on 64 bytes"
            );
            assert!(frame_needs_usb_packet_split(total));
        }

        #[test]
        fn rsp_history_entry_hits_exactly_64_bytes_at_a_48_byte_text() {
            // plen = 9 + text_len; total = 16 + text_len. text_len=48 -> 64.
            let text_len = 48u8;
            let mut text = [0u8; crate::history::MAX_HISTORY_TEXT_LEN];
            text[..text_len as usize].fill(b'a');
            let entry = HistoryEntry {
                sender_hash: 0,
                msg_type: HistoryMsgType::Dm,
                timestamp: 0,
                text,
                text_len,
            };
            let mut buf = [0u8; 128];
            let plen = crate::history::encode_rsp_history_entry(0, &entry, false, &mut buf);
            let total = FRAME_OVERHEAD + plen;
            assert_eq!(
                total, 64,
                "a 48-byte history entry text must land exactly on 64 bytes"
            );
            assert!(frame_needs_usb_packet_split(total));
        }

        #[test]
        fn rsp_advert_hits_exactly_128_bytes_at_an_18_char_device_name() {
            // Card length = 102 + 1 (flags) + name_len; total = FRAME_OVERHEAD
            // + card_len = 110 + name_len. name_len=18 -> 128. The card IS
            // the whole RSP_ADVERT payload (no extra envelope) — see
            // `build_self_advert_card`'s module doc comment.
            let identity = Identity::from_seed([0x77u8; 32]);
            let name = "a".repeat(18);
            let mut card = [0u8; MAX_ADVERT_CARD_LEN];
            let card_len = build_self_advert_card(&identity, 0, &name, &mut card);
            let total = FRAME_OVERHEAD + card_len;
            assert_eq!(
                total, 128,
                "an 18-character device name's self-advert card must land exactly on 128 bytes"
            );
            assert!(frame_needs_usb_packet_split(total));
        }
    }
}

#[cfg(test)]
mod config_backup_frame_tests {
    use super::*;

    #[test]
    fn config_frame_ids_are_distinct_and_in_expected_ranges() {
        assert_eq!(FRAME_EXPORT_CONFIG, 0x73);
        assert_eq!(FRAME_IMPORT_CONFIG_BEGIN, 0x74);
        assert_eq!(FRAME_IMPORT_CONFIG_CHUNK, 0x75);
        assert_eq!(FRAME_IMPORT_CONFIG_COMMIT, 0x76);
        assert_eq!(FRAME_IMPORT_CONFIG_ABORT, 0x77);
        assert_eq!(FRAME_RSP_CONFIG_CHUNK, 0x91);
        assert_eq!(FRAME_RSP_CONFIG_DONE, 0x92);
        assert_eq!(ERR_CONFIG_INVALID, 0x0B);
        assert_eq!(ERR_CONFIG_SEQUENCE, 0x0C);
        assert_eq!(MAX_CONFIG_CHUNK_PAYLOAD_LEN, 131);
        assert_eq!(IMPORT_CONFIG_BEGIN_PAYLOAD_LEN, 7);
        assert_eq!(RSP_CONFIG_DONE_PAYLOAD_LEN, 7);
    }

    #[test]
    fn import_begin_roundtrips() {
        let mut buf = [0u8; 16];
        let n = encode_import_config_begin(1, 2533, 0xCBF4_3926, &mut buf);
        assert_eq!(n, 7);
        assert_eq!(&buf[..n], &[1, 0xE5, 0x09, 0x26, 0x39, 0xF4, 0xCB]);
        let d = decode_import_config_begin(&buf[..n]).unwrap();
        assert_eq!(
            d,
            ImportConfigBeginPayload {
                version: 1,
                total_len: 2533,
                crc32: 0xCBF4_3926,
            }
        );
        assert_eq!(
            decode_import_config_begin(&buf[..6]),
            Err(ProvError::TruncatedPayload)
        );
    }

    #[test]
    fn chunk_roundtrips_at_min_and_max_sizes() {
        let mut buf = [0u8; 160];
        for len in [1usize, 128] {
            let data: Vec<u8> = (0..len).map(|i| i as u8).collect();
            let n = encode_config_chunk(0x1234, &data, &mut buf).unwrap();
            assert_eq!(n, 3 + len);
            assert!(n <= MAX_CONFIG_CHUNK_PAYLOAD_LEN);
            assert_eq!(buf[0], 0x34);
            assert_eq!(buf[1], 0x12);
            assert_eq!(buf[2], len as u8);
            let d = decode_config_chunk(&buf[..n]).unwrap();
            assert_eq!(d.offset, 0x1234);
            assert_eq!(d.data_len, len as u8);
            assert_eq!(&d.data[..len], &data[..]);
            assert!(d.data[len..].iter().all(|&b| b == 0));
            // Same layout for the response direction.
            let rd = decode_rsp_config_chunk(&buf[..n]).unwrap();
            assert_eq!(rd, d);
        }
    }

    #[test]
    fn chunk_rejects_empty_oversize_and_truncated() {
        let mut buf = [0u8; 160];
        assert_eq!(
            encode_config_chunk(0, &[], &mut buf),
            Err(ProvError::ConfigChunkInvalid)
        );
        assert_eq!(
            encode_config_chunk(0, &[0u8; 129], &mut buf),
            Err(ProvError::ConfigChunkInvalid)
        );
        assert_eq!(
            decode_config_chunk(&[0, 0, 0]),
            Err(ProvError::ConfigChunkInvalid)
        );
        let mut p = [0u8; 131];
        p[2] = 129;
        assert_eq!(decode_config_chunk(&p), Err(ProvError::ConfigChunkInvalid));
        let mut short = [0u8; 4];
        short[2] = 5;
        assert_eq!(
            decode_config_chunk(&short),
            Err(ProvError::TruncatedPayload)
        );
        assert_eq!(
            decode_config_chunk(&[0, 0]),
            Err(ProvError::TruncatedPayload)
        );
    }

    #[test]
    fn rsp_config_done_roundtrips() {
        let mut buf = [0u8; 16];
        let n = encode_rsp_config_done(0x0102, 0xDEAD_BEEF, 1, &mut buf);
        assert_eq!(n, 7);
        assert_eq!(&buf[..n], &[0x02, 0x01, 0xEF, 0xBE, 0xAD, 0xDE, 1]);
        assert_eq!(
            decode_rsp_config_done(&buf[..n]).unwrap(),
            RspConfigDonePayload {
                total_len: 0x0102,
                crc32: 0xDEAD_BEEF,
                version: 1,
            }
        );
        assert_eq!(
            decode_rsp_config_done(&buf[..6]),
            Err(ProvError::TruncatedPayload)
        );
    }

    #[test]
    fn new_frames_encode_and_decode_through_frame_codec() {
        let mut pbuf = [0u8; 160];
        let mut fbuf = [0u8; 200];
        for ft in [
            FRAME_EXPORT_CONFIG,
            FRAME_IMPORT_CONFIG_BEGIN,
            FRAME_IMPORT_CONFIG_COMMIT,
            FRAME_IMPORT_CONFIG_ABORT,
        ] {
            let n = encode_frame(ft, &[], &mut fbuf);
            let (dec_ft, payload) = decode_frame(&fbuf[..n]).unwrap();
            assert_eq!(dec_ft, ft);
            assert!(payload.is_empty());
        }
        let plen = encode_config_chunk(0, &[0xAB; 128], &mut pbuf).unwrap();
        let n = encode_frame(FRAME_IMPORT_CONFIG_CHUNK, &pbuf[..plen], &mut fbuf);
        assert_eq!(n, 7 + 131);
        let (ft, payload) = decode_frame(&fbuf[..n]).unwrap();
        assert_eq!(ft, FRAME_IMPORT_CONFIG_CHUNK);
        assert_eq!(decode_config_chunk(payload).unwrap().data_len, 128);
    }
}
