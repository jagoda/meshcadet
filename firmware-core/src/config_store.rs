// SPDX-License-Identifier: GPL-3.0-only
//! Provisioning config store — blob codec + capacity-checked structs.
//!
//! This module is the pure byte-slice codec (`serialize_config`/
//! `deserialize_config`) plus every provisioned-config struct
//! (`Contact`/`Channel`/`RoomExtra`/`ProvisionedConfig`) and their upsert/
//! lookup helpers. The `EspNvs` read/write wrapper (`is_provisioned`/
//! `load_provisioned_config`/`save_provisioned_config`) stays in
//! `firmware::config_store` — it needs a real NVS partition — and
//! re-exports this module via `pub use firmware_core::config_store::*;` so
//! its tests execute under `cargo test --workspace` (this crate is a
//! detached, cross-compiled workspace — see `Cargo.toml`'s doc comment — so
//! a `#[cfg(test)]` block written there would type-check but never run).
//! See `docs/adr/0005-firmware-core-extraction.md`.
//!
//! # NVS layout (firmware side)
//!
//! | Namespace | Key          | Type  | Contents                               |
//! |-----------|--------------|-------|----------------------------------------|
//! | `mc_cfg`  | `prov`       | u8    | 0 = unprovisioned, 1 = provisioned    |
//! | `mc_cfg`  | `cfg_blob`   | blob  | Serialised `ProvisionedConfig` binary  |
//!
//! # Serialisation format (internal, version-tagged)
//!
//! Current version `0x03` (bumped from `0x02` when room-server contacts —
//! `role` + room extras — were added):
//!
//! ```text
//! byte 0       version = 0x03
//! byte 1       contact_count  (0–MAX_CONTACTS)
//! byte 2       channel_count  (0–MAX_CHANNELS)
//! byte 3       lock_flags     (bitfield, see LOCK_* in protocol::provisioning)
//! byte 4       pin_len        (0 ⇒ no PIN set)
//! bytes 5–20   pin            (MAX_PIN_LEN bytes, zero-padded)
//! byte 21      notif_visual   (0/1)
//! byte 22      notif_audible  (0/1)
//! bytes 23–26  radio_freq_hz  (little-endian u32)
//! byte 27      radio_bw_code
//! byte 28      radio_sf
//! byte 29      radio_cr
//! byte 30      radio_tx_power_dbm
//! byte 31      room_count     (0–MAX_CONTACTS; ADDED in v0x03)
//! — for each contact (contact_count × CONTACT_ENTRY_LEN bytes): —
//!   bytes +0..+31   pubkey (32)
//!   byte  +32       telemetry_enable
//!   byte  +33       role            (0 = chat, 3 = room; ADDED in v0x03)
//!   byte  +34       display_name_len
//!   bytes +35..+66  display_name (MAX_NAME_LEN, zero-padded)
//! — for each channel (channel_count × CHANNEL_ENTRY_LEN bytes, unchanged since v0x02): —
//!   bytes +0..+31   secret (32)
//!   byte  +32       key_len (16 or 32)
//!   byte  +33       primary
//!   byte  +34       name_len
//!   bytes +35..+66  name (MAX_NAME_LEN, zero-padded)
//! — for each room (room_count × ROOM_EXTRA_ENTRY_LEN bytes; ADDED in v0x03): —
//!   bytes +0..+31    pubkey (32) — the room's identity; keys this entry to
//!                    its `Contact` (NOT a positional/array-index link — see
//!                    `RoomExtra`'s own doc comment for why)
//!   byte  +32        guest_password_len
//!   bytes +33..+48   guest_password (MAX_LOGIN_PASSWORD_LEN, zero-padded)
//!   bytes +49..+52   sync_since (little-endian u32)
//!   byte  +53        permissions (raw `protocol::room::RoomPermission` byte)
//!   byte  +54        out_path_len
//!   bytes +55..+118  out_path (MAX_PATH_SIZE, zero-padded)
//! ```
//!
//! # Forward migration (v0x02 → v0x03)
//!
//! A v0x02 blob (pre-room-server) has no `role` byte on its contact entries,
//! no `room_count` header byte, and no room section at all. [`deserialize_config`]
//! recognises `CFG_VERSION_V2` and loads it losslessly: every contact and
//! channel intact, every contact's `role` defaulted to [`ROLE_CHAT`], zero
//! rooms. A provisioned device in the field is never bricked, wiped, or
//! silently reset to unprovisioned by this firmware upgrade — the very next
//! [`save_config`]/`save_provisioned_config` call persists it forward as a
//! full v0x03 blob. There is deliberately no v0x01 migration path (that
//! predates the current codebase's channel `key_len` field and was already
//! a hard reprovisioning boundary before this mission).
//!
//! # Validation at the storage boundary (reject-and-fall-back)
//!
//! NVS is not a trusted input. A power loss mid-write, a partially written
//! record, an older/newer build of this same firmware, or plain bit rot can
//! leave a `cfg_blob` whose *bytes* are stale or malformed while its version
//! byte still reads `0x03`. [`deserialize_config_checked`] therefore treats
//! every byte of a record as hostile and is a **total** function over any
//! input:
//!
//! - counts are validated against their capacities ([`MAX_CONTACTS`],
//!   [`MAX_CHANNELS`]) *and* against `room_count <= contact_count`;
//! - the implied record length (`header + Σ count×stride`) is computed with
//!   checked arithmetic and validated against the ACTUAL buffer length
//!   before any entry byte is read;
//! - every per-entry length field (`display_name_len`, `name_len`,
//!   `pin_len`, `guest_password_len`, `out_path_len`) is validated against
//!   the fixed array it slices, and every selector field (`key_len`,
//!   `role`, `permissions`) against the values this firmware understands;
//! - all reads go through a bounds-checked cursor, so no indexing can panic
//!   even if the arithmetic above were ever wrong.
//!
//! Any inconsistency is a [`ConfigReject`]: the caller logs the offending
//! field (its `Display` impl names it) and treats the device as
//! UNPROVISIONED — never a half-loaded config, never a panic (a panic on this
//! path is a boot loop on `panic = "abort"` firmware).
//!
//! The write side is the mirror image: [`serialize_config`] clamps counts and
//! normalises length/selector fields, so a `ProvisionedConfig` corrupted *in
//! memory* can neither be written past `MAX_BLOB_LEN` nor persist a value
//! this module's own loader would reject.
//!
//! # Blob size budget
//!
//! `MAX_BLOB_LEN` = `CFG_HEADER_LEN + MAX_CONTACTS×CONTACT_ENTRY_LEN +
//! MAX_CHANNELS×CHANNEL_ENTRY_LEN + MAX_CONTACTS×ROOM_EXTRA_ENTRY_LEN` = `32 +
//! 16×67 + 8×67 + 16×119` = **3544 bytes**, well within a 24 KB NVS partition.
//! `room_count` is capacity-bounded by `MAX_CONTACTS` (every room is also a
//! contact — see [`ProvisionedConfig::upsert_room`]), so the worst case
//! (every configured contact is a room) is the figure budgeted above; there
//! is no separate `MAX_ROOMS` constant to keep in sync.

use protocol::constants::MAX_PATH_SIZE;
use protocol::room::{RoomPermission, MAX_LOGIN_PASSWORD_LEN};

// ── Capacity limits ───────────────────────────────────────────────────────────

/// Maximum number of provisioned contacts.
pub const MAX_CONTACTS: usize = 16;

/// Maximum number of provisioned channels.
pub const MAX_CHANNELS: usize = 8;

/// Maximum byte length of a contact display name or channel name.
pub const MAX_NAME_LEN: usize = 32;

/// Maximum byte length of the PIN.
pub const MAX_PIN_LEN: usize = 16;

// ── Contact role (mirrors MeshCore's advert node-type nibble; see `Contact::role`) ──

/// A plain chat contact — the zero value, so a v0x02 blob (which has no
/// `role` byte at all) migrates every existing contact to this role for
/// free, just by zero-filling. Deliberately NOT `1` (upstream's advert
/// node-type nibble uses `1 = chat`) — see the module doc's migration
/// section for why `0` has to mean "chat" here.
pub const ROLE_CHAT: u8 = 0;
/// A room-server contact. Reuses upstream's advert node-type nibble value
/// (`3 = room server`) directly — see `docs/adr/0002-provisioning-wire-format.md`
/// §7 — so this byte can be passed straight through as the `type=` value of
/// a room's `meshcore://contact/add` URI with no translation.
pub const ROLE_ROOM: u8 = 3;

// ── Default locked radio preset (ADR-0001) ────────────────────────────────────

/// Default radio frequency in Hz: 910.525 MHz.
pub const DEFAULT_FREQ_HZ: u32 = 910_525_000;
/// Default bandwidth code: 0 = 62.5 kHz.
pub const DEFAULT_BW_CODE: u8 = 0;
/// Default spreading factor: SF7.
pub const DEFAULT_SF: u8 = 7;
/// Default coding rate: 1 = 4/5.
pub const DEFAULT_CR: u8 = 1;
/// Default TX power: +22 dBm (SX1262 maximum, matching the deployed mesh).
pub const DEFAULT_TX_POWER_DBM: u8 = 22;

// ── Serialisation constants ───────────────────────────────────────────────────

/// Current blob format version — bumped from `0x02` when room-server
/// contacts (`role` + room extras) were added.
pub const CFG_VERSION: u8 = 0x03;
/// Pre-room-server blob format version. [`deserialize_config`] still accepts
/// this for the forward migration — see the module doc's "Forward migration"
/// section.
pub const CFG_VERSION_V2: u8 = 0x02;

const CFG_HEADER_LEN: usize = 32;
const CFG_HEADER_LEN_V2: usize = 31; // pre-`room_count` header (v0x02)
const CONTACT_ENTRY_LEN: usize = 67; // pubkey(32) + telemetry(1) + role(1) + name_len(1) + name(32)
const CONTACT_ENTRY_LEN_V2: usize = 66; // pre-`role` byte (v0x02)
const CHANNEL_ENTRY_LEN: usize = 67; // secret(32) + key_len(1) + primary(1) + name_len(1) + name(32); unchanged since v0x02
/// pubkey(32) + pw_len(1) + pw(MAX_LOGIN_PASSWORD_LEN=16) + sync_since(4) +
/// permissions(1) + out_path_len(1) + out_path(MAX_PATH_SIZE=64) = 119.
const ROOM_EXTRA_ENTRY_LEN: usize = 32 + 1 + MAX_LOGIN_PASSWORD_LEN + 4 + 1 + 1 + MAX_PATH_SIZE;

/// See the module doc's "Blob size budget" section for the full breakdown.
pub const MAX_BLOB_LEN: usize = CFG_HEADER_LEN
    + MAX_CONTACTS * CONTACT_ENTRY_LEN
    + MAX_CHANNELS * CHANNEL_ENTRY_LEN
    + MAX_CONTACTS * ROOM_EXTRA_ENTRY_LEN; // = 3544 bytes

// ── Config structs ────────────────────────────────────────────────────────────

/// A provisioned contact entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Contact {
    /// Ed25519 public key (32 bytes).
    pub pubkey: [u8; 32],
    /// Whether this contact may pull our GPS telemetry.
    pub telemetry_enable: bool,
    /// [`ROLE_CHAT`] or [`ROLE_ROOM`]. A room-role contact's room-specific
    /// state (guest password, `sync_since`, `permissions`, `out_path`) lives
    /// in the paired [`RoomExtra`] entry, looked up by `pubkey` — see
    /// [`ProvisionedConfig::room_extra`].
    pub role: u8,
    /// UTF-8 display name, zero-padded to `MAX_NAME_LEN`.
    pub display_name: [u8; MAX_NAME_LEN],
    /// Actual byte length of `display_name` (0 ⇒ use 1-byte hash as label).
    pub display_name_len: u8,
}

impl Contact {
    /// 1-byte routing hash for this contact: `pubkey[0]`.
    pub fn pub_hash(&self) -> u8 {
        self.pubkey[0]
    }

    /// Whether this contact is a room server (`role == ROLE_ROOM`) — the
    /// one-field predicate a Contacts-tab filter / Groups-tab union needs.
    pub fn is_room(&self) -> bool {
        self.role == ROLE_ROOM
    }
}

/// A provisioned channel entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Channel {
    /// 32-byte symmetric channel secret.
    /// For 128-bit channels, only bytes `[0..16]` carry the secret;
    /// bytes `[16..32]` are zero-padded.
    pub secret: [u8; 32],
    /// Number of significant secret bytes: 16 (128-bit) or 32 (256-bit).
    ///
    /// Selects the channel-hash computation:
    /// - `16`: `SHA-256(secret[0..16])[0]`
    /// - `32`: `SHA-256(secret)[0]`
    pub key_len: u8,
    /// If `true`, this channel is the **default**: the channel compose opens
    /// on. Legacy name kept on the wire and in NVS (ADR-0019 §D3) — it is a
    /// preference, not a gate: every provisioned channel transmits and
    /// decrypts, and nothing on the radio path consults this flag.
    pub primary: bool,
    /// UTF-8 channel name, zero-padded to `MAX_NAME_LEN`.
    pub name: [u8; MAX_NAME_LEN],
    /// Actual byte length of `name`.
    pub name_len: u8,
}

impl Channel {
    /// The significant secret length (16 or 32) to actually use when hashing
    /// or indexing `secret` — clamps a malformed/corrupted raw `key_len` byte
    /// to one of the two supported widths, defensively.
    ///
    /// `protocol::decode_add_channel` rejects an out-of-range `key_len` at
    /// the wire boundary, so a freshly-provisioned `Channel` can never carry
    /// one — but this
    /// entry's `key_len` can also arrive via `deserialize_config` loading a
    /// legacy or corrupted NVS blob (see this module's own doc: `key_len`
    /// has been a raw persisted byte since `v0x02`, with no decode-path
    /// guard of its own). Every call site that turns `key_len` into a slice
    /// bound on `secret` (`channel_hash_var(&secret[..key_len])` in both
    /// `provisioning_server.rs` and `admin_server.rs`) MUST go through this
    /// method rather than casting `key_len` directly, matching the clamp
    /// `firmware_core::channel_set::ChannelSet::from_config` applies to the
    /// radio TX/RX path — an unclamped cast is exactly the "malformed
    /// NVS blob → out-of-bounds slice → panic → device reboot" defect fixed
    /// at the wire layer (`decode_add_channel`); this is the same fix
    /// applied at the persistence-layer boundary too, so a corrupted blob
    /// can't reopen it.
    pub fn key_len_resolved(&self) -> usize {
        if self.key_len == 16 {
            16
        } else {
            32
        }
    }
}

/// Room-specific persisted state for a `role == ROLE_ROOM` contact.
///
/// Keyed by [`pubkey`](Self::pubkey), NOT a positional index into
/// `ProvisionedConfig::contacts` — a contact delete/reorder (e.g.
/// `FRAME_DEL_CONTACT`'s existing compaction shift in `admin_server.rs`/
/// `provisioning_server.rs`) must never desync this from its owning contact,
/// which a parallel fixed-index array would risk. [`ProvisionedConfig::upsert_room`]
/// / [`ProvisionedConfig::remove_room`] / [`ProvisionedConfig::room_extra`] /
/// [`ProvisionedConfig::room_extra_mut`] are the only ways this list should
/// be mutated or read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RoomExtra {
    /// The room's Ed25519 public key — links this entry to its `Contact`.
    pub pubkey: [u8; 32],
    /// UTF-8 guest password, zero-padded to `MAX_LOGIN_PASSWORD_LEN`. Crosses
    /// the USB link in the clear (ADR-0001 §4: the cable is the
    /// authentication) — never logged, echoed, or placed in an error message.
    pub guest_password: [u8; MAX_LOGIN_PASSWORD_LEN],
    /// Actual byte length of `guest_password`.
    pub guest_password_len: u8,
    /// Persisted sync watermark: posts with `post_ts <= sync_since` have
    /// already been delivered. MUST survive reboot — see the module doc.
    pub sync_since: u32,
    /// Raw `protocol::room::RoomPermission` byte last granted at login. See
    /// [`Self::permission`] for the decoded form.
    pub permissions: u8,
    /// Learned mesh-route path to the room server, zero-padded to
    /// `MAX_PATH_SIZE`. Empty (`out_path_len == 0`) until a login or
    /// keep-alive response has taught the device a path.
    pub out_path: [u8; MAX_PATH_SIZE],
    /// Actual byte length of `out_path` (0 ⇒ no path learned yet).
    pub out_path_len: u8,
}

impl RoomExtra {
    /// An empty/unset room extras slot — array-fill sentinel, never a live
    /// room (see `ProvisionedConfig::room_extras`' `room_count`-bounded
    /// prefix invariant).
    pub const EMPTY: Self = Self {
        pubkey: [0u8; 32],
        guest_password: [0u8; MAX_LOGIN_PASSWORD_LEN],
        guest_password_len: 0,
        sync_since: 0,
        permissions: 0,
        out_path: [0u8; MAX_PATH_SIZE],
        out_path_len: 0,
    };

    /// The decoded permission role — see [`RoomPermission::from_u8`].
    pub fn permission(&self) -> RoomPermission {
        RoomPermission::from_u8(self.permissions)
    }
}

/// Outcome of [`ProvisionedConfig::upsert_channel`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChannelUpsert {
    /// An existing channel with the same secret was updated in place
    /// (count unchanged).
    Updated,
    /// A new channel was appended (count incremented by one).
    Added,
}

/// Returned by [`ProvisionedConfig::upsert_channel`] when a genuinely new key
/// cannot be appended because the channel list is at [`MAX_CHANNELS`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChannelListFull;

/// Returned by [`ProvisionedConfig::remove_channel`] when no channel with the
/// given secret exists. No mutation has happened on this error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChannelNotFound;

/// Returned by [`ProvisionedConfig::update_contact`] when no contact with the
/// given full pubkey exists. No mutation has happened on this error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ContactNotFound;

/// Returned by [`ProvisionedConfig::update_room_name`] when no room-role
/// contact with the given pubkey exists. No mutation has happened on this
/// error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RoomNotFound;

/// Outcome of [`ProvisionedConfig::update_contact`] /
/// [`ProvisionedConfig::update_room_name`]. `Updated` carries the complete
/// previous `Contact` record so the caller can roll it back atomically if the
/// NVS persist fails.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContactUpdateOutcome {
    /// At least one requested field changed; the previous record is returned
    /// for rollback-on-persist-failure.
    Updated { previous: Contact },
    /// Every requested field already had the requested value; no mutation.
    Unchanged,
}

/// Outcome of [`ProvisionedConfig::update_channel_name`]. `Updated` carries
/// the complete previous `Channel` record for rollback-on-persist-failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChannelUpdateOutcome {
    /// The channel name changed; the previous record is returned for
    /// rollback-on-persist-failure.
    Updated { previous: Channel },
    /// The channel already had that name; no mutation.
    Unchanged,
}

/// Outcome of [`ProvisionedConfig::upsert_contact`] / [`ProvisionedConfig::upsert_room`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContactUpsert {
    /// An existing contact with the same pubkey was updated in place
    /// (telemetry flag / role / display name refreshed; count unchanged).
    Updated,
    /// A new contact was appended (count incremented by one).
    Added,
}

/// Returned by [`ProvisionedConfig::upsert_contact`] / [`ProvisionedConfig::upsert_room`]
/// when a genuinely new contact cannot be appended because the contact list
/// is at [`MAX_CONTACTS`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ContactListFull;

/// Radio modem preset parameters.
///
/// The default values match the locked ADR-0001 preset.
#[derive(Clone, Copy, Debug)]
pub struct RadioPreset {
    /// Center frequency in Hz.
    pub freq_hz: u32,
    /// Bandwidth code: 0=62.5 kHz, 1=125 kHz, 2=250 kHz, 3=500 kHz.
    pub bw_code: u8,
    /// Spreading factor (5–12).
    pub sf: u8,
    /// Coding rate: 1=4/5, 2=4/6, 3=4/7, 4=4/8.
    pub cr: u8,
    /// TX power in dBm (0–22 for SX1262).
    pub tx_power_dbm: u8,
}

impl Default for RadioPreset {
    fn default() -> Self {
        Self {
            freq_hz: DEFAULT_FREQ_HZ,
            bw_code: DEFAULT_BW_CODE,
            sf: DEFAULT_SF,
            cr: DEFAULT_CR,
            tx_power_dbm: DEFAULT_TX_POWER_DBM,
        }
    }
}

/// Notification default settings.
#[derive(Clone, Copy, Debug)]
pub struct NotifDefaults {
    /// Visual notification (screen flash / LED) enabled by default.
    pub visual: bool,
    /// Audible notification (buzzer / speaker) enabled by default.
    pub audible: bool,
}

impl Default for NotifDefaults {
    fn default() -> Self {
        Self {
            visual: true,
            audible: true,
        }
    }
}

/// The full provisioned configuration persisted to flash.
///
/// Returned by `load_provisioned_config` when the device has been
/// provisioned. Written by `save_provisioned_config` at the end of a
/// provisioning session.
#[derive(Clone, Debug)]
pub struct ProvisionedConfig {
    pub contacts: [Contact; MAX_CONTACTS],
    pub contact_count: u8,
    pub channels: [Channel; MAX_CHANNELS],
    pub channel_count: u8,
    /// Room-specific extras, keyed by pubkey — see [`RoomExtra`]'s doc
    /// comment. The live prefix is `room_extras[..room_count]`.
    pub room_extras: [RoomExtra; MAX_CONTACTS],
    pub room_count: u8,
    pub radio_preset: RadioPreset,
    pub notif_defaults: NotifDefaults,
    /// UTF-8 PIN, zero-padded to `MAX_PIN_LEN`.
    pub pin: [u8; MAX_PIN_LEN],
    /// Actual byte length of the PIN (0 ⇒ PIN lock disabled).
    pub pin_len: u8,
    /// Feature-lock flags; see `LOCK_*` in `protocol::provisioning`.
    pub lock_flags: u8,
}

impl ProvisionedConfig {
    /// An empty config: zero contacts, zero channels, zero rooms, default
    /// radio/notif settings, no PIN, no locks. Used as the admin-server
    /// fallback when a provisioned device's config blob is missing or fails
    /// to load — the server still answers queries (reporting zero entries)
    /// and accepts edits rather than hanging the host.
    pub fn empty() -> Self {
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
        Self {
            contacts: [null_contact; MAX_CONTACTS],
            contact_count: 0,
            channels: [null_channel; MAX_CHANNELS],
            channel_count: 0,
            room_extras: [RoomExtra::EMPTY; MAX_CONTACTS],
            room_count: 0,
            radio_preset: RadioPreset::default(),
            notif_defaults: NotifDefaults::default(),
            pin: [0u8; MAX_PIN_LEN],
            pin_len: 0,
            lock_flags: 0,
        }
    }

    /// Return the channel whose stored `primary` flag is set — the RAW flag
    /// read (ADR-0019 §D3).
    ///
    /// This is deliberately not the semantic "default" the rest of the system
    /// asks for: a legacy/corrupted blob can carry no flag at all. Callers
    /// that want *the* default must use [`Self::default_channel`], which
    /// falls back to the first entry; the flag is only a marker for the
    /// write paths (`upsert_channel`/`remove_channel`) and the boot log.
    pub fn primary_channel(&self) -> Option<&Channel> {
        let count = self.channel_count as usize;
        self.channels[..count].iter().find(|ch| ch.primary)
    }

    /// The **default channel**: the `primary`-flagged entry, else the first
    /// provisioned entry, else `None` (ADR-0019 §D3 layer 3).
    ///
    /// This is the semantic "default" — "the channel compose opens on" — and
    /// the one source of truth for it: `ChannelSet::default_hash()` derives
    /// from this function, so the dispatcher's notion of the default and the
    /// UI's cannot drift. The `else first` arm is the defensive repair for a
    /// legacy or corrupted blob whose flag was already lost; the live paths
    /// keep the flag set (`upsert_channel`/`remove_channel` promote, and
    /// `load_provisioned_config` normalises in memory at boot).
    ///
    /// It has no on-air effect: every provisioned channel sends and receives
    /// (ADR-0019 §D1/§D2), and this value only decides which channel compose
    /// opens on. `None` means no channel is provisioned, so GRP_TXT is
    /// unreachable — never fall back to a placeholder secret (the
    /// `meshcadet-grptxt-rx-open-on-published-test-channel-secret` defect).
    pub fn default_channel(&self) -> Option<&Channel> {
        self.primary_channel().or_else(|| {
            let count = self.channel_count as usize;
            self.channels[..count].first()
        })
    }

    /// Repair the "exactly one default whenever ≥1 channel exists" invariant
    /// in memory (ADR-0019 §D3): if the list is non-empty and no entry carries
    /// `primary`, entry 0 becomes the default. Returns whether anything changed.
    ///
    /// Idempotent, and a no-op for a list that already has a default — an
    /// `upsert(primary=false)` on a non-default channel therefore leaves the
    /// existing default alone. The caller decides whether to persist; the boot
    /// path (`firmware::config_store::load_provisioned_config`) deliberately
    /// does NOT, so a legacy blob is normalised for this boot only and the
    /// next save persists it
    /// (one NVS write, at a point an admin edit was already writing).
    ///
    /// There is no "no default" operation: unsetting the default is expressed
    /// by nominating another channel (`add-channel --primary`), which the
    /// at-most-one demotion + this repair turn into a move.
    pub fn repair_default_channel(&mut self) -> bool {
        let count = self.channel_count as usize;
        if count == 0 || self.primary_channel().is_some() {
            return false;
        }
        self.channels[0].primary = true;
        true
    }

    /// Insert or update a channel, keyed on its `secret` (the channel's
    /// cryptographic identity — the on-air `channel_hash` derives from the
    /// secret, so the secret IS the channel; the name is just a mutable label).
    ///
    /// Idempotent upsert semantics (the shared add-channel core used by both
    /// the runtime `admin_server` and the first-boot `provisioning_server`):
    ///
    /// - **Known key → update in place.** If a channel with the same `secret`
    ///   already exists, that entry is refreshed (name, `key_len`, `primary`)
    ///   and `channel_count` is left UNCHANGED. Re-adding a known key with a
    ///   different name therefore RENAMES the existing channel rather than
    ///   stacking a cryptographically-identical duplicate.
    /// - **New key → append.** An unseen secret is appended normally; returns
    ///   [`ChannelUpsert::Added`]. Returns `Err(ChannelListFull)` only when a
    ///   genuinely new key would overflow [`MAX_CHANNELS`] (a known-key update
    ///   never fails on capacity, since it consumes no new slot).
    ///
    /// **Exactly-one-default invariant** (ADR-0019 §D3 layer 1). When the
    /// inserted/updated channel has `primary == true`, every other channel is
    /// demoted first; and after the entry is placed, a non-empty list with no
    /// default is repaired by promoting entry 0 (see
    /// [`Self::repair_default_channel`]). So:
    ///
    /// - an upsert with `primary == true` moves the default to that channel;
    /// - an upsert with `primary == false` on a non-default channel leaves the
    ///   existing default untouched;
    /// - an upsert with `primary == false` on the *current* default moves the
    ///   default to the first channel rather than clearing it — there is no
    ///   "no default" operation (unset it by nominating another channel).
    ///
    /// The caller is responsible for persisting the mutated config to NVS so
    /// the dedup survives reboot.
    pub fn upsert_channel(&mut self, ch: Channel) -> Result<ChannelUpsert, ChannelListFull> {
        let cnt = self.channel_count as usize;
        let existing = self.channels[..cnt]
            .iter()
            .position(|c| c.secret == ch.secret);

        // Capacity only constrains a genuinely new key; an in-place update
        // reuses the matched slot and can never overflow.
        if existing.is_none() && cnt >= MAX_CHANNELS {
            return Err(ChannelListFull);
        }

        // Enforce at-most-one-primary: demote every existing channel before
        // placing this one if it claims the primary slot.
        if ch.primary {
            for c in self.channels[..cnt].iter_mut() {
                c.primary = false;
            }
        }

        let outcome = match existing {
            Some(idx) => {
                self.channels[idx] = ch;
                ChannelUpsert::Updated
            }
            None => {
                self.channels[cnt] = ch;
                self.channel_count += 1;
                ChannelUpsert::Added
            }
        };

        // Enforce at-least-one-primary. A no-op whenever a default exists, so
        // this is a repair for the `primary == false`-on-the-default case (and
        // for a legacy in-memory list), never a behaviour change for a healthy
        // list (ADR-0019 §D3).
        self.repair_default_channel();

        Ok(outcome)
    }

    /// Remove the channel whose `secret` matches, shifting later entries left
    /// so the list stays dense, and promote deterministically if the removed
    /// entry was the default (ADR-0019 §D3 layer 2, §D6).
    ///
    /// Promotion rule: the entry that took the vacated slot — index
    /// `min(removed_idx, new_count - 1)` in the compacted list — becomes the
    /// default. That is the removed entry's successor, or its predecessor when
    /// the last entry was removed. Removing a non-default channel leaves the
    /// existing default alone; removing the last channel returns to the
    /// zero-channel state (`default_channel() == None`).
    ///
    /// Returns the removed entry (so the caller can log its hash) or
    /// `Err(ChannelNotFound)`, in which case the config is untouched — not a
    /// corrupted count. This is the ONE compaction implementation shared by
    /// `admin_server`, `provisioning_server` and the staging mirror's own
    /// `del_channel`; the caller persists the mutated config.
    pub fn remove_channel(&mut self, secret: &[u8; 32]) -> Result<Channel, ChannelNotFound> {
        let cnt = self.channel_count as usize;
        let idx = self.channels[..cnt]
            .iter()
            .position(|c| &c.secret == secret)
            .ok_or(ChannelNotFound)?;
        let removed = self.channels[idx];

        for j in idx..cnt - 1 {
            self.channels[j] = self.channels[j + 1];
        }
        self.channel_count -= 1;

        if removed.primary {
            let new_cnt = self.channel_count as usize;
            if new_cnt > 0 {
                self.channels[idx.min(new_cnt - 1)].primary = true;
            }
        }

        // Defensive: a legacy list that arrived with no default at all is
        // repaired here too, so no removal path can leave zero defaults on a
        // non-empty list (the boot repair normally covers this).
        self.repair_default_channel();

        Ok(removed)
    }

    /// Update an existing channel's display name in place, keyed on its full
    /// 32-byte `secret` (the same unambiguous identity `ADD_CHANNEL`/`DEL_CHANNEL`
    /// use). Preserves the secret, `key_len`, and `primary`/default flag —
    /// only `name` / `name_len` can change, and the default-channel invariant
    /// is untouched.
    ///
    /// `name` is clamped defensively to [`MAX_NAME_LEN`] bytes; the protocol
    /// update decoder already rejects over-length or non-UTF-8 names before
    /// this method is called. An empty slice clears the stored name.
    ///
    /// Returns [`ChannelUpdateOutcome::Unchanged`] when the semantic name
    /// prefix already matches, so an idempotent host retry can skip an NVS
    /// flash write while still replying `RSP_OK`.
    pub fn update_channel_name(
        &mut self,
        secret: &[u8; 32],
        name: &[u8],
    ) -> Result<ChannelUpdateOutcome, ChannelNotFound> {
        let cnt = self.channel_count as usize;
        let idx = self.channels[..cnt]
            .iter()
            .position(|c| &c.secret == secret)
            .ok_or(ChannelNotFound)?;
        let len = name.len().min(MAX_NAME_LEN);
        let mut padded = [0u8; MAX_NAME_LEN];
        padded[..len].copy_from_slice(&name[..len]);
        let current = &self.channels[idx];
        let same = current.name_len as usize == len && current.name[..len] == padded[..len];
        if same {
            return Ok(ChannelUpdateOutcome::Unchanged);
        }
        let previous = *current;
        self.channels[idx].name = padded;
        self.channels[idx].name_len = len as u8;
        Ok(ChannelUpdateOutcome::Updated { previous })
    }

    /// Update an existing contact's display name and/or telemetry gate in
    /// place, keyed on its full 32-byte `pubkey`. Only the fields passed as
    /// `Some` are touched; `pubkey`, `role`, and every other field (including
    /// a room's paired [`RoomExtra`]) are preserved exactly.
    ///
    /// `display_name` is clamped defensively to [`MAX_NAME_LEN`] bytes; the
    /// protocol update decoder already rejects over-length or non-UTF-8 names.
    /// An empty slice clears the stored name. Returns
    /// [`ContactUpdateOutcome::Unchanged`] when every requested field already
    /// matches, so idempotent retries can skip the NVS write.
    pub fn update_contact(
        &mut self,
        pubkey: &[u8; 32],
        telemetry_enable: Option<bool>,
        display_name: Option<&[u8]>,
    ) -> Result<ContactUpdateOutcome, ContactNotFound> {
        let cnt = self.contact_count as usize;
        let idx = self.contacts[..cnt]
            .iter()
            .position(|c| &c.pubkey == pubkey)
            .ok_or(ContactNotFound)?;
        let current = self.contacts[idx];
        let mut next = current;

        if let Some(telemetry) = telemetry_enable {
            next.telemetry_enable = telemetry;
        }
        if let Some(name) = display_name {
            let len = name.len().min(MAX_NAME_LEN);
            let mut padded = [0u8; MAX_NAME_LEN];
            padded[..len].copy_from_slice(&name[..len]);
            next.display_name = padded;
            next.display_name_len = len as u8;
        }

        if next.telemetry_enable == current.telemetry_enable
            && next.display_name_len == current.display_name_len
            && next.display_name[..next.display_name_len as usize]
                == current.display_name[..current.display_name_len as usize]
        {
            return Ok(ContactUpdateOutcome::Unchanged);
        }
        self.contacts[idx] = next;
        Ok(ContactUpdateOutcome::Updated { previous: current })
    }

    /// Rename an existing room-server contact in place, keyed on its full
    /// 32-byte `pubkey`. Requires the matching contact entry to carry
    /// `role == ROLE_ROOM`; chat contacts are not rooms and return
    /// [`RoomNotFound`]. Preserves the room's role, paired [`RoomExtra`]
    /// (guest password, sync watermark, permissions, learned path), and every
    /// other contact field.
    pub fn update_room_name(
        &mut self,
        pubkey: &[u8; 32],
        name: &[u8],
    ) -> Result<ContactUpdateOutcome, RoomNotFound> {
        let cnt = self.contact_count as usize;
        let idx = self.contacts[..cnt]
            .iter()
            .position(|c| &c.pubkey == pubkey && c.role == ROLE_ROOM)
            .ok_or(RoomNotFound)?;
        let len = name.len().min(MAX_NAME_LEN);
        let mut padded = [0u8; MAX_NAME_LEN];
        padded[..len].copy_from_slice(&name[..len]);
        let current = self.contacts[idx];
        if current.display_name_len as usize == len && current.display_name[..len] == padded[..len]
        {
            return Ok(ContactUpdateOutcome::Unchanged);
        }
        self.contacts[idx].display_name = padded;
        self.contacts[idx].display_name_len = len as u8;
        Ok(ContactUpdateOutcome::Updated { previous: current })
    }

    /// Insert or update a contact, keyed on its full 32-byte `pubkey` (the
    /// contact's cryptographic identity).
    ///
    /// A known pubkey updates the existing entry in place (telemetry flag,
    /// role, and display name refreshed; count unchanged) — re-adding the
    /// same contact no longer stacks duplicates. A new pubkey appends.
    ///
    /// Note this can also flip an existing room's `role` back to
    /// [`ROLE_CHAT`] if called with a plain contact sharing a room's pubkey
    /// (e.g. the `FRAME_ADD_CONTACT` path) — same "last write wins" semantics
    /// this upsert already has for every other field. Prefer [`Self::upsert_room`]
    /// for room contacts, which forces `role` and keeps the paired
    /// [`RoomExtra`] in sync.
    ///
    /// # Why upsert, not append
    ///
    /// The dispatcher's [`PolicyFilter`](protocol::policy::PolicyFilter) and its
    /// telemetry gate (`PolicyFilter::telemetry_enabled` / `contact_pubkey`) are
    /// **first-match-wins** over the contact list.  An appended duplicate would
    /// leave the STALE first entry shadowing the refreshed one — so enabling
    /// telemetry by re-adding a contact would silently fail (the exact
    /// pull-telemetry HIL defect).  Upsert keyed on pubkey is the invariant that
    /// keeps the stored flag and the enforced gate in agreement.  Mirrors
    /// [`upsert_channel`](Self::upsert_channel).
    pub fn upsert_contact(&mut self, c: Contact) -> Result<ContactUpsert, ContactListFull> {
        let cnt = self.contact_count as usize;
        let existing = self.contacts[..cnt]
            .iter()
            .position(|x| x.pubkey == c.pubkey);

        // Capacity only constrains a genuinely new contact; an in-place update
        // reuses the matched slot and can never overflow.
        if existing.is_none() && cnt >= MAX_CONTACTS {
            return Err(ContactListFull);
        }

        match existing {
            Some(idx) => {
                self.contacts[idx] = c;
                Ok(ContactUpsert::Updated)
            }
            None => {
                self.contacts[cnt] = c;
                self.contact_count += 1;
                Ok(ContactUpsert::Added)
            }
        }
    }

    /// Insert or update a room-server contact: upserts the `Contact` entry
    /// (forcing `role = ROLE_ROOM` regardless of what `contact.role` was set
    /// to) AND its paired [`RoomExtra`] (forcing `extra.pubkey =
    /// contact.pubkey`), keyed by pubkey in both lists.
    ///
    /// Capacity is bounded solely by [`MAX_CONTACTS`] (via the inner
    /// `upsert_contact` call) — there is no separate room-capacity check,
    /// since `room_count` can never exceed `contact_count` (every room this
    /// method ever adds is also added as a contact in the same call).
    pub fn upsert_room(
        &mut self,
        mut contact: Contact,
        mut extra: RoomExtra,
    ) -> Result<ContactUpsert, ContactListFull> {
        contact.role = ROLE_ROOM;
        extra.pubkey = contact.pubkey;
        let outcome = self.upsert_contact(contact)?;

        let cnt = self.room_count as usize;
        match self.room_extras[..cnt]
            .iter()
            .position(|r| r.pubkey == extra.pubkey)
        {
            Some(idx) => self.room_extras[idx] = extra,
            None => {
                // Always in-bounds: room_count <= contact_count <= MAX_CONTACTS,
                // and upsert_contact above already returned Err on a genuinely
                // new contact that would overflow MAX_CONTACTS.
                self.room_extras[cnt] = extra;
                self.room_count += 1;
            }
        }
        Ok(outcome)
    }

    /// Remove a room: its [`RoomExtra`] entry AND its `Contact` entry (a
    /// room's identity IS its contact entry). Returns whether a contact with
    /// this pubkey was found and removed (mirrors `FRAME_DEL_CONTACT`'s
    /// compaction-shift semantics for both lists).
    pub fn remove_room(&mut self, pubkey: &[u8; 32]) -> bool {
        let rcnt = self.room_count as usize;
        if let Some(idx) = self.room_extras[..rcnt]
            .iter()
            .position(|r| &r.pubkey == pubkey)
        {
            for j in idx..rcnt - 1 {
                self.room_extras[j] = self.room_extras[j + 1];
            }
            self.room_count -= 1;
        }

        let ccnt = self.contact_count as usize;
        match self.contacts[..ccnt]
            .iter()
            .position(|c| &c.pubkey == pubkey)
        {
            Some(idx) => {
                for j in idx..ccnt - 1 {
                    self.contacts[j] = self.contacts[j + 1];
                }
                self.contact_count -= 1;
                true
            }
            None => false,
        }
    }

    /// Look up a room's extras by pubkey, if one is configured.
    pub fn room_extra(&self, pubkey: &[u8; 32]) -> Option<&RoomExtra> {
        let cnt = self.room_count as usize;
        self.room_extras[..cnt].iter().find(|r| &r.pubkey == pubkey)
    }

    /// Mutable lookup — the primitive later session logic uses to persist
    /// learned `sync_since` / `permissions` / `out_path` back to this config
    /// (the caller is responsible for then persisting the mutated
    /// `ProvisionedConfig` to NVS, same contract as every other field here).
    pub fn room_extra_mut(&mut self, pubkey: &[u8; 32]) -> Option<&mut RoomExtra> {
        let cnt = self.room_count as usize;
        self.room_extras[..cnt]
            .iter_mut()
            .find(|r| &r.pubkey == pubkey)
    }

    // NOTE: this type intentionally has no `contact_by_hash` / `is_known_contact`
    // / `telemetry_enabled_for` query helpers. The live allowlist and telemetry
    // gate are `protocol::policy::PolicyFilter::contact_pubkey` /
    // `PolicyFilter::telemetry_enabled`, populated from this config's contact
    // list at boot (see `main.rs::run()`) — that is the single enforced gate.
    // A second, unused implementation of the same lookup here would be a
    // redundant source of truth that could silently drift from the enforced
    // one; deleted rather than kept as dead code.
}

// ── Serialisation helpers ─────────────────────────────────────────────────────

/// Serialise `config` as a current-version (`CFG_VERSION`) blob into `out`.
/// Returns the number of bytes written, or `0` if `out` is shorter than
/// [`MAX_BLOB_LEN`] (see [`serialize_config_into`]).
///
/// # Totality (write side)
///
/// Unlike the raw struct-to-bytes copy this used to be, this function is
/// TOTAL over `cfg`'s field *values*: every count is clamped to its capacity
/// and every length/selector field is normalised to something the reader
/// ([`deserialize_config_checked`]) accepts. So a `ProvisionedConfig` that
/// was corrupted *in memory* (or populated by a future/older writer) can
/// never serialise past `MAX_BLOB_LEN`, and can never produce a blob that the
/// next boot's loader rejects. Repair-on-write is the mirror of
/// reject-on-read: this store never re-persists a value its own loader would
/// refuse, so one bad record cannot survive a re-save.
pub fn serialize_config(cfg: &ProvisionedConfig, out: &mut [u8]) -> usize {
    serialize_config_into(cfg, out).unwrap_or(0)
}

/// Fallible form of [`serialize_config`]: `None` only when `out` is shorter
/// than [`MAX_BLOB_LEN`]. Callers that must distinguish "cannot encode" from
/// "encoded zero bytes" should use this one.
pub fn serialize_config_into(cfg: &ProvisionedConfig, out: &mut [u8]) -> Option<usize> {
    // This guard is what makes every fixed offset below provably in bounds:
    // MAX_BLOB_LEN is exactly the largest layout the clamped counts can
    // produce (see the module doc's "Blob size budget").
    if out.len() < MAX_BLOB_LEN {
        return None;
    }

    let contact_count = (cfg.contact_count as usize).min(MAX_CONTACTS);
    let channel_count = (cfg.channel_count as usize).min(MAX_CHANNELS);
    // `room_count > contact_count` breaks the "every room is also a contact"
    // invariant the reader rejects; clamp rather than persist it.
    let room_count = (cfg.room_count as usize).min(contact_count);

    out[0] = CFG_VERSION;
    out[1] = contact_count as u8;
    out[2] = channel_count as u8;
    out[3] = cfg.lock_flags;
    out[4] = cfg.pin_len.min(MAX_PIN_LEN as u8);
    out[5..5 + MAX_PIN_LEN].copy_from_slice(&cfg.pin);
    out[5 + MAX_PIN_LEN] = cfg.notif_defaults.visual as u8;
    out[5 + MAX_PIN_LEN + 1] = cfg.notif_defaults.audible as u8;
    out[23..27].copy_from_slice(&cfg.radio_preset.freq_hz.to_le_bytes());
    out[27] = cfg.radio_preset.bw_code;
    out[28] = cfg.radio_preset.sf;
    out[29] = cfg.radio_preset.cr;
    out[30] = cfg.radio_preset.tx_power_dbm;
    out[31] = room_count as u8;

    let mut off = CFG_HEADER_LEN;
    for c in &cfg.contacts[..contact_count] {
        out[off..off + 32].copy_from_slice(&c.pubkey);
        out[off + 32] = c.telemetry_enable as u8;
        // Normalise the role to a value the reader accepts (an unknown role
        // byte is a rejection there; writing one back would be a self-inflicted
        // unbootable blob).
        out[off + 33] = if c.role == ROLE_ROOM {
            ROLE_ROOM
        } else {
            ROLE_CHAT
        };
        out[off + 34] = c.display_name_len.min(MAX_NAME_LEN as u8);
        out[off + 35..off + CONTACT_ENTRY_LEN].copy_from_slice(&c.display_name);
        off += CONTACT_ENTRY_LEN;
    }
    for ch in &cfg.channels[..channel_count] {
        out[off..off + 32].copy_from_slice(&ch.secret);
        // The reader accepts only the two real widths; `key_len_resolved` is
        // the same clamp every on-air consumer already uses.
        out[off + 32] = ch.key_len_resolved() as u8;
        out[off + 33] = ch.primary as u8;
        out[off + 34] = ch.name_len.min(MAX_NAME_LEN as u8);
        out[off + 35..off + CHANNEL_ENTRY_LEN].copy_from_slice(&ch.name);
        off += CHANNEL_ENTRY_LEN;
    }
    for r in &cfg.room_extras[..room_count] {
        out[off..off + 32].copy_from_slice(&r.pubkey);
        out[off + 32] = r.guest_password_len.min(MAX_LOGIN_PASSWORD_LEN as u8);
        out[off + 33..off + 33 + MAX_LOGIN_PASSWORD_LEN].copy_from_slice(&r.guest_password);
        let p = off + 33 + MAX_LOGIN_PASSWORD_LEN;
        out[p..p + 4].copy_from_slice(&r.sync_since.to_le_bytes());
        // An out-of-range permission byte is read as `Admin` by
        // `RoomPermission::from_u8`'s catch-all arm (it masks the low 2 bits),
        // i.e. a corrupted byte could grant posting rights. Persist Guest
        // instead — least privilege, and a value the reader accepts.
        out[p + 4] = if r.permissions <= RoomPermission::Admin as u8 {
            r.permissions
        } else {
            RoomPermission::Guest as u8
        };
        out[p + 5] = r.out_path_len.min(MAX_PATH_SIZE as u8);
        out[p + 6..p + 6 + MAX_PATH_SIZE].copy_from_slice(&r.out_path);
        off += ROOM_EXTRA_ENTRY_LEN;
    }
    Some(off)
}

// ── Malformed-blob rejection ──────────────────────────────────────────────────

/// Why a stored provisioning blob was refused.
///
/// [`deserialize_config_checked`] returns one of these instead of a
/// `ProvisionedConfig`. The boot path logs it — naming the offending field —
/// and treats the device as UNPROVISIONED. Every variant is a *clean*
/// outcome: no input byte sequence can panic this module, and no returned
/// `ProvisionedConfig` can carry a length/count/selector field outside the
/// capacity of the array it indexes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfigReject {
    /// Zero-length record — not even a version byte.
    Empty,
    /// Version byte is neither [`CFG_VERSION`] nor [`CFG_VERSION_V2`].
    /// Includes `0xFF` (erased flash) and every unknown/newer/older version
    /// (v0x01 included) — a clean rejection, never an attempt at guessing.
    UnknownVersion(u8),
    /// The record is shorter than the layout its own count fields imply.
    /// `need` = minimum length implied by those counts, `have` = actual.
    Truncated { need: usize, have: usize },
    /// `count × entry_len` (or the running total) overflowed `usize`.
    /// Unreachable with today's `u8` counts; kept because the arithmetic is
    /// checked, so widening a count field later cannot silently reintroduce
    /// the class.
    SizeOverflow,
    /// `contact_count > MAX_CONTACTS`.
    ContactCount(u8),
    /// `channel_count > MAX_CHANNELS`.
    ChannelCount(u8),
    /// `room_count > MAX_CONTACTS`.
    RoomCount(u8),
    /// `room_count > contact_count` — every room is also a contact (see
    /// [`ProvisionedConfig::upsert_room`]), so this breaks the invariant.
    RoomsExceedContacts { rooms: u8, contacts: u8 },
    /// `pin_len > MAX_PIN_LEN`.
    PinLen(u8),
    /// A contact's `display_name_len` exceeds the `[u8; MAX_NAME_LEN]` array
    /// it slices — the unchecked-length class this validation closes.
    DisplayNameLen { contact: usize, len: u8 },
    /// A contact's `role` is neither [`ROLE_CHAT`] nor [`ROLE_ROOM`].
    ContactRole { contact: usize, role: u8 },
    /// A channel's `key_len` is neither 16 nor 32.
    ChannelKeyLen { channel: usize, key_len: u8 },
    /// A channel's `name_len` exceeds the `[u8; MAX_NAME_LEN]` array it
    /// slices — same class as [`Self::DisplayNameLen`].
    ChannelNameLen { channel: usize, len: u8 },
    /// A room's `guest_password_len` exceeds `MAX_LOGIN_PASSWORD_LEN`.
    GuestPasswordLen { room: usize, len: u8 },
    /// A room's `out_path_len` exceeds `MAX_PATH_SIZE`.
    OutPathLen { room: usize, len: u8 },
    /// A room's `permissions` byte is not a `RoomPermission` value.
    RoomPermissions { room: usize, raw: u8 },
}

impl core::fmt::Display for ConfigReject {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match *self {
            Self::Empty => write!(f, "record is empty (0 bytes)"),
            Self::UnknownVersion(v) => write!(
                f,
                "version byte 0x{v:02x} is neither 0x{CFG_VERSION:02x} nor 0x{CFG_VERSION_V2:02x}"
            ),
            Self::Truncated { need, have } => write!(
                f,
                "truncated record: header counts imply at least {need} bytes, record is {have}"
            ),
            Self::SizeOverflow => write!(f, "count × entry length overflows usize"),
            Self::ContactCount(n) => {
                write!(f, "field contact_count = {n} exceeds MAX_CONTACTS ({MAX_CONTACTS})")
            }
            Self::ChannelCount(n) => {
                write!(f, "field channel_count = {n} exceeds MAX_CHANNELS ({MAX_CHANNELS})")
            }
            Self::RoomCount(n) => {
                write!(f, "field room_count = {n} exceeds MAX_CONTACTS ({MAX_CONTACTS})")
            }
            Self::RoomsExceedContacts { rooms, contacts } => write!(
                f,
                "field room_count = {rooms} exceeds contact_count = {contacts}"
            ),
            Self::PinLen(n) => {
                write!(f, "field pin_len = {n} exceeds MAX_PIN_LEN ({MAX_PIN_LEN})")
            }
            Self::DisplayNameLen { contact, len } => write!(
                f,
                "field contacts[{contact}].display_name_len = {len} exceeds MAX_NAME_LEN ({MAX_NAME_LEN})"
            ),
            Self::ContactRole { contact, role } => write!(
                f,
                "field contacts[{contact}].role = {role} is neither ROLE_CHAT nor ROLE_ROOM"
            ),
            Self::ChannelKeyLen { channel, key_len } => write!(
                f,
                "field channels[{channel}].key_len = {key_len} is neither 16 nor 32"
            ),
            Self::ChannelNameLen { channel, len } => write!(
                f,
                "field channels[{channel}].name_len = {len} exceeds MAX_NAME_LEN ({MAX_NAME_LEN})"
            ),
            Self::GuestPasswordLen { room, len } => write!(
                f,
                "field room_extras[{room}].guest_password_len = {len} exceeds MAX_LOGIN_PASSWORD_LEN ({MAX_LOGIN_PASSWORD_LEN})"
            ),
            Self::OutPathLen { room, len } => write!(
                f,
                "field room_extras[{room}].out_path_len = {len} exceeds MAX_PATH_SIZE ({MAX_PATH_SIZE})"
            ),
            Self::RoomPermissions { room, raw } => write!(
                f,
                "field room_extras[{room}].permissions = {raw} is not a RoomPermission value (0..=3)"
            ),
        }
    }
}

// ── Bounds-checked byte reader ───────────────────────────────────────────────
//
// Every read in the two blob parsers goes through this cursor instead of
// indexing `blob[..]`. `take` is the single place a length/offset can fail,
// and it fails by returning `None` (mapped to `ConfigReject::Truncated`), so
// no arithmetic in this module can panic or read past the record — regardless
// of what the count/offset/length bytes say.

struct Reader<'a> {
    buf: &'a [u8],
    off: usize,
}

impl<'a> Reader<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, off: 0 }
    }

    /// Consume (and return) the next `n` bytes, or `None` if the record is
    /// shorter than that. `checked_add` so a bogus offset cannot wrap.
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let end = self.off.checked_add(n)?;
        let slice = self.buf.get(self.off..end)?;
        self.off = end;
        Some(slice)
    }

    fn u8(&mut self) -> Option<u8> {
        Some(*self.take(1)?.first()?)
    }

    fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.take(N)?.try_into().ok()
    }

    fn u32_le(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.array::<4>()?))
    }
}

/// `header_len + Σ count_i × entry_len_i`, with checked arithmetic — the
/// "count × stride" overflow the storage layer must never be able to wrap.
fn expected_len(header_len: usize, sections: &[(usize, usize)]) -> Option<usize> {
    let mut total = header_len;
    for &(count, entry_len) in sections {
        total = total.checked_add(count.checked_mul(entry_len)?)?;
    }
    Some(total)
}

fn require_len(blob: &[u8], need: usize) -> Result<(), ConfigReject> {
    if blob.len() < need {
        Err(ConfigReject::Truncated {
            need,
            have: blob.len(),
        })
    } else {
        Ok(())
    }
}

/// Deserialise a config blob, dispatching on its version byte, and report
/// *why* a record was refused.
///
/// Accepts [`CFG_VERSION`] (current, room-aware) and [`CFG_VERSION_V2`]
/// (pre-room-server, migrated losslessly — see the module doc's "Forward
/// migration" section). Everything else — unknown, newer, older (v0x01),
/// erased (`0xFF`) — is [`ConfigReject::UnknownVersion`]: a clean rejection,
/// never a partial load.
///
/// On success the returned `ProvisionedConfig` satisfies, for every entry it
/// claims:
///
/// - every count ≤ its array capacity ([`MAX_CONTACTS`] / [`MAX_CHANNELS`]),
/// - `room_count ≤ contact_count`,
/// - `display_name_len` / `name_len` ≤ [`MAX_NAME_LEN`],
/// - `pin_len` ≤ [`MAX_PIN_LEN`],
/// - `guest_password_len` ≤ `MAX_LOGIN_PASSWORD_LEN`,
/// - `out_path_len` ≤ `MAX_PATH_SIZE`,
/// - `key_len` ∈ {16, 32},
/// - `role` ∈ {[`ROLE_CHAT`], [`ROLE_ROOM`]},
/// - `permissions` ≤ `RoomPermission::Admin`.
///
/// Those are exactly the invariants the boot path's consumers (name
/// rendering, channel hashing, PIN compare, room routing) previously assumed
/// without checking — see this module's "Validation at the storage boundary"
/// doc section.
pub fn deserialize_config_checked(blob: &[u8]) -> Result<ProvisionedConfig, ConfigReject> {
    match *blob.first().ok_or(ConfigReject::Empty)? {
        CFG_VERSION => deserialize_v3(blob),
        CFG_VERSION_V2 => deserialize_v2_migrate(blob),
        other => Err(ConfigReject::UnknownVersion(other)),
    }
}

/// Deserialise a config blob, discarding the rejection reason. Retained for
/// callers (and tests) that only care whether a record is loadable; the boot
/// path uses [`deserialize_config_checked`] so it can log the offending
/// field.
pub fn deserialize_config(blob: &[u8]) -> Option<ProvisionedConfig> {
    deserialize_config_checked(blob).ok()
}

fn null_contact() -> Contact {
    Contact {
        pubkey: [0u8; 32],
        telemetry_enable: false,
        role: ROLE_CHAT,
        display_name: [0u8; MAX_NAME_LEN],
        display_name_len: 0,
    }
}

fn null_channel() -> Channel {
    Channel {
        secret: [0u8; 32],
        key_len: 32,
        primary: false,
        name: [0u8; MAX_NAME_LEN],
        name_len: 0,
    }
}

/// Shared header-field parse for both blob versions — identical byte
/// offsets `[3..31]` in both v0x02 and v0x03 (only `byte 31` `room_count` is
/// v0x03-only, read by the caller). Returns `(contact_count,
/// channel_count, Header)`; `None` means the record ended early.
struct Header {
    lock_flags: u8,
    pin_len: u8,
    pin: [u8; MAX_PIN_LEN],
    notif_visual: bool,
    notif_audible: bool,
    radio_preset: RadioPreset,
}

fn read_common_header(r: &mut Reader<'_>) -> Option<(u8, u8, Header)> {
    let _version = r.u8()?;
    let contact_count = r.u8()?;
    let channel_count = r.u8()?;
    let lock_flags = r.u8()?;
    let pin_len = r.u8()?;
    let pin = r.array::<MAX_PIN_LEN>()?;
    let notif_visual = r.u8()? != 0;
    let notif_audible = r.u8()? != 0;
    let freq_hz = r.u32_le()?;
    let bw_code = r.u8()?;
    let sf = r.u8()?;
    let cr = r.u8()?;
    let tx_power_dbm = r.u8()?;
    Some((
        contact_count,
        channel_count,
        Header {
            lock_flags,
            pin_len,
            pin,
            notif_visual,
            notif_audible,
            radio_preset: RadioPreset {
                freq_hz,
                bw_code,
                sf,
                cr,
                tx_power_dbm,
            },
        },
    ))
}

/// Upper bound on a `role` byte this firmware understands.
fn role_is_known(role: u8) -> bool {
    role == ROLE_CHAT || role == ROLE_ROOM
}

/// Upper bound on what `RoomPermission::from_u8` can mean. Anything above
/// `Admin` is masked down to a *real* role by that function's catch-all arm,
/// so a corrupted byte could grant posting rights — reject instead.
fn permission_is_known(raw: u8) -> bool {
    raw <= RoomPermission::Admin as u8
}

fn deserialize_v3(blob: &[u8]) -> Result<ProvisionedConfig, ConfigReject> {
    require_len(blob, CFG_HEADER_LEN)?;

    let mut r = Reader::new(blob);
    let (contact_count, channel_count, header) =
        read_common_header(&mut r).ok_or(ConfigReject::Truncated {
            need: CFG_HEADER_LEN,
            have: blob.len(),
        })?;
    let room_count = r.u8().ok_or(ConfigReject::Truncated {
        need: CFG_HEADER_LEN,
        have: blob.len(),
    })?;

    // ── Validate every count against capacity BEFORE trusting the layout ──
    if contact_count as usize > MAX_CONTACTS {
        return Err(ConfigReject::ContactCount(contact_count));
    }
    if channel_count as usize > MAX_CHANNELS {
        return Err(ConfigReject::ChannelCount(channel_count));
    }
    if room_count as usize > MAX_CONTACTS {
        return Err(ConfigReject::RoomCount(room_count));
    }
    if room_count > contact_count {
        return Err(ConfigReject::RoomsExceedContacts {
            rooms: room_count,
            contacts: contact_count,
        });
    }
    if header.pin_len as usize > MAX_PIN_LEN {
        return Err(ConfigReject::PinLen(header.pin_len));
    }

    // ── Validate the counts against the ACTUAL record length ──────────────
    let need = expected_len(
        CFG_HEADER_LEN,
        &[
            (contact_count as usize, CONTACT_ENTRY_LEN),
            (channel_count as usize, CHANNEL_ENTRY_LEN),
            (room_count as usize, ROOM_EXTRA_ENTRY_LEN),
        ],
    )
    .ok_or(ConfigReject::SizeOverflow)?;
    require_len(blob, need)?;

    let truncated = ConfigReject::Truncated {
        need,
        have: blob.len(),
    };

    let mut contacts = [null_contact(); MAX_CONTACTS];
    let mut channels = [null_channel(); MAX_CHANNELS];
    let mut room_extras = [RoomExtra::EMPTY; MAX_CONTACTS];

    for (i, c) in contacts.iter_mut().take(contact_count as usize).enumerate() {
        let pubkey = r.array::<32>().ok_or(truncated)?;
        let telemetry_enable = r.u8().ok_or(truncated)? != 0;
        let role = r.u8().ok_or(truncated)?;
        let display_name_len = r.u8().ok_or(truncated)?;
        let display_name = r.array::<MAX_NAME_LEN>().ok_or(truncated)?;
        if !role_is_known(role) {
            return Err(ConfigReject::ContactRole { contact: i, role });
        }
        if display_name_len as usize > MAX_NAME_LEN {
            return Err(ConfigReject::DisplayNameLen {
                contact: i,
                len: display_name_len,
            });
        }
        *c = Contact {
            pubkey,
            telemetry_enable,
            role,
            display_name,
            display_name_len,
        };
    }
    for (i, ch) in channels.iter_mut().take(channel_count as usize).enumerate() {
        let secret = r.array::<32>().ok_or(truncated)?;
        let key_len = r.u8().ok_or(truncated)?;
        let primary = r.u8().ok_or(truncated)? != 0;
        let name_len = r.u8().ok_or(truncated)?;
        let name = r.array::<MAX_NAME_LEN>().ok_or(truncated)?;
        if key_len != 16 && key_len != 32 {
            return Err(ConfigReject::ChannelKeyLen {
                channel: i,
                key_len,
            });
        }
        if name_len as usize > MAX_NAME_LEN {
            return Err(ConfigReject::ChannelNameLen {
                channel: i,
                len: name_len,
            });
        }
        *ch = Channel {
            secret,
            key_len,
            primary,
            name,
            name_len,
        };
    }
    for (i, extra) in room_extras.iter_mut().take(room_count as usize).enumerate() {
        let pubkey = r.array::<32>().ok_or(truncated)?;
        let guest_password_len = r.u8().ok_or(truncated)?;
        let guest_password = r.array::<MAX_LOGIN_PASSWORD_LEN>().ok_or(truncated)?;
        let sync_since = r.u32_le().ok_or(truncated)?;
        let permissions = r.u8().ok_or(truncated)?;
        let out_path_len = r.u8().ok_or(truncated)?;
        let out_path = r.array::<MAX_PATH_SIZE>().ok_or(truncated)?;
        if guest_password_len as usize > MAX_LOGIN_PASSWORD_LEN {
            return Err(ConfigReject::GuestPasswordLen {
                room: i,
                len: guest_password_len,
            });
        }
        if !permission_is_known(permissions) {
            return Err(ConfigReject::RoomPermissions {
                room: i,
                raw: permissions,
            });
        }
        if out_path_len as usize > MAX_PATH_SIZE {
            return Err(ConfigReject::OutPathLen {
                room: i,
                len: out_path_len,
            });
        }
        *extra = RoomExtra {
            pubkey,
            guest_password,
            guest_password_len,
            sync_since,
            permissions,
            out_path,
            out_path_len,
        };
    }

    Ok(ProvisionedConfig {
        contacts,
        // Both were bounds-checked against MAX_CONTACTS/MAX_CHANNELS above, so
        // the narrowing casts are exact.
        contact_count,
        channels,
        channel_count,
        room_extras,
        room_count,
        radio_preset: header.radio_preset,
        notif_defaults: NotifDefaults {
            visual: header.notif_visual,
            audible: header.notif_audible,
        },
        pin: header.pin,
        pin_len: header.pin_len,
        lock_flags: header.lock_flags,
    })
}

/// Migrate a pre-room-server (`CFG_VERSION_V2`) blob: every contact and
/// channel intact, `role` defaulted to [`ROLE_CHAT`] (there is no `role`
/// byte at this version — every contact was implicitly chat-only), zero
/// rooms. See the module doc's "Forward migration" section.
fn deserialize_v2_migrate(blob: &[u8]) -> Result<ProvisionedConfig, ConfigReject> {
    require_len(blob, CFG_HEADER_LEN_V2)?;

    let mut r = Reader::new(blob);
    let (contact_count, channel_count, header) =
        read_common_header(&mut r).ok_or(ConfigReject::Truncated {
            need: CFG_HEADER_LEN_V2,
            have: blob.len(),
        })?;

    if contact_count as usize > MAX_CONTACTS {
        return Err(ConfigReject::ContactCount(contact_count));
    }
    if channel_count as usize > MAX_CHANNELS {
        return Err(ConfigReject::ChannelCount(channel_count));
    }
    if header.pin_len as usize > MAX_PIN_LEN {
        return Err(ConfigReject::PinLen(header.pin_len));
    }

    let need = expected_len(
        CFG_HEADER_LEN_V2,
        &[
            (contact_count as usize, CONTACT_ENTRY_LEN_V2),
            (channel_count as usize, CHANNEL_ENTRY_LEN),
        ],
    )
    .ok_or(ConfigReject::SizeOverflow)?;
    require_len(blob, need)?;

    let truncated = ConfigReject::Truncated {
        need,
        have: blob.len(),
    };

    let mut contacts = [null_contact(); MAX_CONTACTS];
    let mut channels = [null_channel(); MAX_CHANNELS];

    for (i, c) in contacts.iter_mut().take(contact_count as usize).enumerate() {
        let pubkey = r.array::<32>().ok_or(truncated)?;
        let telemetry_enable = r.u8().ok_or(truncated)? != 0;
        // v0x02 has no `role` byte: `display_name_len` sits where v0x03's
        // `role` does. `CONTACT_ENTRY_LEN_V2` (66) == 67 − 1 encodes that.
        let display_name_len = r.u8().ok_or(truncated)?;
        let display_name = r.array::<MAX_NAME_LEN>().ok_or(truncated)?;
        if display_name_len as usize > MAX_NAME_LEN {
            return Err(ConfigReject::DisplayNameLen {
                contact: i,
                len: display_name_len,
            });
        }
        *c = Contact {
            pubkey,
            telemetry_enable,
            role: ROLE_CHAT,
            display_name,
            display_name_len,
        };
    }
    for (i, ch) in channels.iter_mut().take(channel_count as usize).enumerate() {
        let secret = r.array::<32>().ok_or(truncated)?;
        let key_len = r.u8().ok_or(truncated)?;
        let primary = r.u8().ok_or(truncated)? != 0;
        let name_len = r.u8().ok_or(truncated)?;
        let name = r.array::<MAX_NAME_LEN>().ok_or(truncated)?;
        if key_len != 16 && key_len != 32 {
            return Err(ConfigReject::ChannelKeyLen {
                channel: i,
                key_len,
            });
        }
        if name_len as usize > MAX_NAME_LEN {
            return Err(ConfigReject::ChannelNameLen {
                channel: i,
                len: name_len,
            });
        }
        *ch = Channel {
            secret,
            key_len,
            primary,
            name,
            name_len,
        };
    }

    Ok(ProvisionedConfig {
        contacts,
        contact_count,
        channels,
        channel_count,
        room_extras: [RoomExtra::EMPTY; MAX_CONTACTS],
        room_count: 0,
        radio_preset: header.radio_preset,
        notif_defaults: NotifDefaults {
            visual: header.notif_visual,
            audible: header.notif_audible,
        },
        pin: header.pin,
        pin_len: header.pin_len,
        lock_flags: header.lock_flags,
    })
}

// ── Tests ─────────────────────────────────────────────────────────────────────
//
// Pure functions over byte slices and in-memory structs — no NVS/hardware
// required. These EXECUTE under `cargo test --workspace` (this module lives
// in `firmware-core`, a root-workspace member).
#[cfg(test)]
mod tests {
    use super::*;

    fn contact(pubkey_byte: u8, role: u8, name: &[u8]) -> Contact {
        let mut display_name = [0u8; MAX_NAME_LEN];
        display_name[..name.len()].copy_from_slice(name);
        Contact {
            pubkey: [pubkey_byte; 32],
            telemetry_enable: pubkey_byte.is_multiple_of(2),
            role,
            display_name,
            display_name_len: name.len() as u8,
        }
    }

    trait TestSeedName {
        fn seed_name(&self) -> &[u8];
    }
    impl TestSeedName for Contact {
        fn seed_name(&self) -> &[u8] {
            let len = (self.display_name_len as usize).min(self.display_name.len());
            &self.display_name[..len]
        }
    }
    impl TestSeedName for Channel {
        fn seed_name(&self) -> &[u8] {
            let len = (self.name_len as usize).min(self.name.len());
            &self.name[..len]
        }
    }

    fn channel(secret_byte: u8, primary: bool, name: &[u8]) -> Channel {
        let mut n = [0u8; MAX_NAME_LEN];
        n[..name.len()].copy_from_slice(name);
        Channel {
            secret: [secret_byte; 32],
            key_len: 32,
            primary,
            name: n,
            name_len: name.len() as u8,
        }
    }

    // ── ProvisionedConfig in-memory size (stack-budget regression guard) ────
    //
    // `firmware/src/main.rs`'s `admin_server`/`prov_server` thread spawns pick
    // their `.stack_size(...)` partly from this struct's in-memory size (it is
    // moved/boxed onto those threads' stacks/heaps — see
    // `admin_server::run`'s and `provisioning_server::run`'s doc comments).
    // A prior stack-size bump was arithmetic'd from a WRONG ~1.6 KiB estimate
    // (half the real ~3.5 KiB) and caused a boot-time `pthread`-task stack
    // overflow (`boot-pthread-stack-overflow-fix` mission) before the owning
    // struct was moved to the heap. Pinning the exact size here means any
    // future field addition to `Contact`/`Channel`/`RoomExtra`/
    // `ProvisionedConfig` fails this test loudly instead of silently
    // shrinking whatever stack headroom the heap-move fix bought back —
    // update the constant AND re-check the two spawn sites' stack budgets
    // together, never just one.
    #[test]
    fn provisioned_config_size_is_pinned() {
        assert_eq!(std::mem::size_of::<Contact>(), 67);
        assert_eq!(std::mem::size_of::<Channel>(), 67);
        assert_eq!(std::mem::size_of::<RoomExtra>(), 120);
        assert_eq!(
            std::mem::size_of::<ProvisionedConfig>(),
            3560,
            "ProvisionedConfig size changed — re-check the admin_server/prov_server \
             thread stack budgets in firmware/src/main.rs (both now heap-allocate \
             this struct, but the heap allocation itself still needs to fit, and \
             the doc comments at each spawn site cite this exact figure)",
        );
    }

    // ── MAX_BLOB_LEN budget ──────────────────────────────────────────────────

    #[test]
    fn max_blob_len_matches_documented_budget_and_fits_nvs_partition() {
        assert_eq!(MAX_BLOB_LEN, 32 + 16 * 67 + 8 * 67 + 16 * 119);
        assert_eq!(MAX_BLOB_LEN, 3544);
        const NVS_PARTITION_BUDGET: usize = 24 * 1024;
        const {
            assert!(
                MAX_BLOB_LEN < NVS_PARTITION_BUDGET,
                "v0x03 blob must fit the 24 KB NVS partition"
            );
        }
    }

    // ── v0x03 roundtrip (contacts + channels + rooms) ───────────────────────

    #[test]
    fn v3_roundtrip_preserves_contacts_channels_and_rooms() {
        let mut cfg = ProvisionedConfig::empty();
        cfg.upsert_contact(contact(0x11, ROLE_CHAT, b"Alice"))
            .unwrap();
        cfg.upsert_channel(channel(0x22, true, b"family")).unwrap();

        let room_pubkey = [0x33u8; 32];
        let mut guest_password = [0u8; MAX_LOGIN_PASSWORD_LEN];
        guest_password[..7].copy_from_slice(b"hunter2");
        let mut out_path = [0u8; MAX_PATH_SIZE];
        out_path[..2].copy_from_slice(&[0xAA, 0xBB]);
        cfg.upsert_room(
            contact(
                0x33, ROLE_CHAT, /* forced to ROLE_ROOM regardless */
                b"Lobby",
            ),
            RoomExtra {
                pubkey: room_pubkey,
                guest_password,
                guest_password_len: 7,
                sync_since: 42,
                permissions: RoomPermission::ReadWrite as u8,
                out_path,
                out_path_len: 2,
            },
        )
        .unwrap();

        let mut blob = [0u8; MAX_BLOB_LEN];
        let n = serialize_config(&cfg, &mut blob);
        let restored = deserialize_config(&blob[..n]).expect("v3 blob must deserialize");

        assert_eq!(restored.contact_count, 2, "chat contact + room contact");
        assert_eq!(restored.channel_count, 1);
        assert_eq!(restored.room_count, 1);

        let chat = restored.contacts[..restored.contact_count as usize]
            .iter()
            .find(|c| c.pubkey == [0x11; 32])
            .unwrap();
        assert_eq!(chat.role, ROLE_CHAT);
        assert!(!chat.is_room());

        let room = restored.contacts[..restored.contact_count as usize]
            .iter()
            .find(|c| c.pubkey == [0x33; 32])
            .unwrap();
        assert_eq!(room.role, ROLE_ROOM, "upsert_room must force ROLE_ROOM");
        assert!(room.is_room());

        let extra = restored
            .room_extra(&room_pubkey)
            .expect("room extra must persist");
        assert_eq!(extra.guest_password_len, 7);
        assert_eq!(&extra.guest_password[..7], b"hunter2");
        assert_eq!(extra.sync_since, 42);
        assert_eq!(extra.permission(), RoomPermission::ReadWrite);
        assert_eq!(extra.out_path_len, 2);
        assert_eq!(&extra.out_path[..2], &[0xAA, 0xBB]);
    }

    // ── default channel: exactly one whenever ≥1 channel exists ─────────────
    //
    // ADR-0019 §D3 layer 3 / §D6: `default_channel()` is the semantic default
    // (primary, else first, else None) and the single source of truth the
    // dispatcher's `ChannelSet::default_hash()` derives from. The historical
    // defect this pins: a one-channel config could be left with ZERO defaults
    // by `upsert(primary=false)`, and both delete paths dropped the flag with
    // the removed row.

    #[test]
    fn default_channel_is_none_for_an_empty_config() {
        let cfg = ProvisionedConfig::empty();
        assert_eq!(cfg.channel_count, 0);
        assert!(cfg.default_channel().is_none());
        assert!(
            cfg.primary_channel().is_none(),
            "the raw flag read is also None"
        );
    }

    #[test]
    fn default_channel_is_the_flagged_entry_even_when_it_is_not_first() {
        let mut cfg = ProvisionedConfig::empty();
        cfg.upsert_channel(channel(0x11, false, b"first")).unwrap();
        cfg.upsert_channel(channel(0x22, true, b"default")).unwrap();
        assert_eq!(
            cfg.default_channel().map(|ch| ch.secret[0]),
            Some(0x22),
            "the default-flagged channel must win over insertion order"
        );
    }

    #[test]
    fn default_channel_falls_back_to_the_first_entry_for_a_legacy_unflagged_list() {
        // Simulate a legacy/corrupted blob already in memory: entries exist,
        // no flag is set. `default_channel()` must still name a channel (the
        // defensive `else first` arm) rather than reporting none.
        let mut cfg = ProvisionedConfig::empty();
        cfg.upsert_channel(channel(0x11, true, b"first")).unwrap();
        cfg.upsert_channel(channel(0x22, false, b"second")).unwrap();
        for ch in cfg.channels[..cfg.channel_count as usize].iter_mut() {
            ch.primary = false;
        }
        assert!(cfg.primary_channel().is_none(), "raw flag read sees none");
        assert_eq!(
            cfg.default_channel().map(|ch| ch.secret[0]),
            Some(0x11),
            "a list with no flag falls back to entry 0, never to None"
        );
    }

    // ── promotion on upsert (ADR-0019 §D3 layer 1) ──────────────────────────

    #[test]
    fn upsert_channel_promotes_entry_zero_when_the_list_had_no_default() {
        let mut cfg = ProvisionedConfig::empty();
        // `primary: false` on the FIRST entry: at-most-one is satisfied (zero)
        // but at-least-one is not — upsert must repair it in place.
        cfg.upsert_channel(channel(0x10, false, b"family")).unwrap();
        assert_eq!(cfg.channel_count, 1);
        assert!(
            cfg.channels[0].primary,
            "the sole channel must become the default — the invariant forbids \
             a non-empty list with zero defaults"
        );
        assert_eq!(cfg.channels[0].secret[0], 0x10, "the promotion is in place");
    }

    #[test]
    fn upsert_channel_non_default_leaves_the_existing_default_alone() {
        let mut cfg = ProvisionedConfig::empty();
        cfg.upsert_channel(channel(0x10, true, b"family")).unwrap();
        cfg.upsert_channel(channel(0x20, false, b"scouts")).unwrap();
        // Re-upsert the non-default one (a rename) — the default must not move.
        cfg.upsert_channel(channel(0x20, false, b"scouts-renamed"))
            .unwrap();
        assert!(cfg.channels[0].primary, "entry 0 stays the default");
        assert!(!cfg.channels[1].primary);
        assert_eq!(cfg.default_channel().map(|ch| ch.secret[0]), Some(0x10));
    }

    #[test]
    fn upsert_channel_with_primary_moves_the_default_to_the_target() {
        let mut cfg = ProvisionedConfig::empty();
        cfg.upsert_channel(channel(0x10, true, b"family")).unwrap();
        cfg.upsert_channel(channel(0x20, false, b"scouts")).unwrap();
        cfg.upsert_channel(channel(0x20, true, b"scouts")).unwrap();
        assert!(!cfg.channels[0].primary, "the old default is demoted");
        assert!(
            cfg.channels[1].primary,
            "the nominated channel is the default"
        );
        assert_eq!(
            cfg.channels[..2].iter().filter(|c| c.primary).count(),
            1,
            "exactly one default"
        );
    }

    #[test]
    fn upsert_channel_demoting_the_only_channel_keeps_entry_zero_as_default() {
        // §D3 spells this out: there is no "no default" operation. Upserting
        // the current default with `primary=false` and nominating nothing moves
        // the default to the first channel rather than clearing it.
        let mut cfg = ProvisionedConfig::empty();
        cfg.upsert_channel(channel(0x10, true, b"family")).unwrap();
        cfg.upsert_channel(channel(0x20, false, b"scouts")).unwrap();
        cfg.upsert_channel(channel(0x10, false, b"family")).unwrap();
        assert_eq!(
            cfg.channels[..2].iter().filter(|c| c.primary).count(),
            1,
            "one default must survive the demotion"
        );
        assert!(cfg.channels[0].primary, "it lands on entry 0");
        assert!(!cfg.channels[1].primary);
    }

    // ── promotion on removal (ADR-0019 §D3 layer 2 / §D6) ───────────────────

    #[test]
    fn remove_channel_default_promotes_its_successor() {
        let mut cfg = ProvisionedConfig::empty();
        cfg.upsert_channel(channel(0x10, true, b"family")).unwrap();
        cfg.upsert_channel(channel(0x20, false, b"scouts")).unwrap();
        cfg.upsert_channel(channel(0x30, false, b"mesh")).unwrap();

        let removed = cfg.remove_channel(&[0x10u8; 32]).unwrap();
        assert_eq!(removed.secret[0], 0x10);
        assert_eq!(cfg.channel_count, 2);
        assert_eq!(cfg.channels[0].secret[0], 0x20, "successor shifted down");
        assert_eq!(cfg.channels[1].secret[0], 0x30);
        assert!(
            cfg.channels[0].primary,
            "the entry that took the vacated slot becomes the default"
        );
        assert_eq!(
            cfg.channels[..2].iter().filter(|c| c.primary).count(),
            1,
            "exactly one default remains — never a dangling one"
        );
    }

    #[test]
    fn remove_channel_last_entry_promotes_its_predecessor() {
        let mut cfg = ProvisionedConfig::empty();
        cfg.upsert_channel(channel(0x10, false, b"family")).unwrap();
        cfg.upsert_channel(channel(0x20, true, b"scouts")).unwrap();

        cfg.remove_channel(&[0x20u8; 32]).unwrap();
        assert_eq!(cfg.channel_count, 1);
        assert!(
            cfg.channels[0].primary,
            "removing the last entry promotes its predecessor"
        );
        assert_eq!(cfg.default_channel().map(|ch| ch.secret[0]), Some(0x10));
    }

    #[test]
    fn remove_channel_non_default_leaves_the_default_alone() {
        let mut cfg = ProvisionedConfig::empty();
        cfg.upsert_channel(channel(0x10, true, b"family")).unwrap();
        cfg.upsert_channel(channel(0x20, false, b"scouts")).unwrap();
        cfg.remove_channel(&[0x20u8; 32]).unwrap();
        assert_eq!(cfg.channel_count, 1);
        assert!(cfg.channels[0].primary, "entry 0 is still the default");
        assert_eq!(cfg.default_channel().map(|ch| ch.secret[0]), Some(0x10));
    }

    #[test]
    fn remove_channel_unknown_secret_is_an_error_and_preserves_the_list() {
        let mut cfg = ProvisionedConfig::empty();
        cfg.upsert_channel(channel(0x10, true, b"family")).unwrap();
        cfg.upsert_channel(channel(0x20, false, b"scouts")).unwrap();

        assert_eq!(
            cfg.remove_channel(&[0xEEu8; 32]).unwrap_err(),
            ChannelNotFound,
            "an unknown secret is a no-op error, not a corrupted count"
        );
        assert_eq!(cfg.channel_count, 2, "count must not move on error");
        assert!(cfg.channels[0].primary, "default untouched");
        assert_eq!(cfg.channels[1].secret[0], 0x20, "entries untouched");
    }

    #[test]
    fn remove_channel_last_channel_returns_to_the_zero_state() {
        let mut cfg = ProvisionedConfig::empty();
        cfg.upsert_channel(channel(0x10, true, b"family")).unwrap();
        cfg.remove_channel(&[0x10u8; 32]).unwrap();
        assert_eq!(cfg.channel_count, 0);
        assert!(cfg.default_channel().is_none());
        assert!(cfg.primary_channel().is_none());
    }

    // ── boot repair (ADR-0019 §D3 layer 3, called by load_provisioned_config) ─

    #[test]
    fn repair_default_channel_promotes_entry_zero_and_is_idempotent() {
        let mut cfg = ProvisionedConfig::empty();
        cfg.upsert_channel(channel(0x10, true, b"family")).unwrap();
        cfg.upsert_channel(channel(0x20, false, b"scouts")).unwrap();
        // Simulate a legacy blob: no flag survived.
        for ch in cfg.channels[..2].iter_mut() {
            ch.primary = false;
        }

        assert!(
            cfg.repair_default_channel(),
            "a non-empty list with no default must be repaired"
        );
        assert!(cfg.channels[0].primary, "entry 0 becomes the default");
        assert!(!cfg.channels[1].primary);
        assert!(
            !cfg.repair_default_channel(),
            "a second call is a no-op — repair is idempotent"
        );

        // An already-healthy list is never touched, wherever its default is.
        let mut healthy = ProvisionedConfig::empty();
        healthy
            .upsert_channel(channel(0x10, false, b"family"))
            .unwrap();
        healthy
            .upsert_channel(channel(0x20, true, b"scouts"))
            .unwrap();
        assert!(!healthy.repair_default_channel());
        assert!(healthy.channels[1].primary, "the existing choice is kept");
    }

    #[test]
    fn repair_default_channel_is_a_no_op_on_an_empty_list() {
        let mut cfg = ProvisionedConfig::empty();
        assert!(!cfg.repair_default_channel());
        assert_eq!(cfg.channel_count, 0);
    }

    /// DEFECT GUARD:
    /// `Channel::key_len_resolved` is the defense-in-depth clamp for a
    /// `key_len` byte arriving via a legacy/corrupted persisted blob rather
    /// than a decode-path-validated `ADD_CHANNEL` frame. Every possible raw
    /// byte value (0..=255) must resolve to exactly 16 or 32, and slicing a
    /// 32-byte `secret` with the resolved length must never panic —
    /// `protocol::decode_add_channel`'s own wire-level rejection (see that
    /// crate's `decode_add_channel_rejects_invalid_key_len`) covers freshly
    /// provisioned channels; this covers every OTHER path `key_len` can
    /// reach a `Channel` through.
    #[test]
    fn channel_key_len_resolved_is_always_16_or_32_for_any_raw_byte() {
        for raw in 0u8..=255 {
            let ch = Channel {
                secret: [0xAB; 32],
                key_len: raw,
                primary: false,
                name: [0u8; MAX_NAME_LEN],
                name_len: 0,
            };
            let resolved = ch.key_len_resolved();
            assert!(
                resolved == 16 || resolved == 32,
                "key_len_resolved({raw}) = {resolved}, must be 16 or 32"
            );
            // The actual downstream operation every call site performs —
            // must never panic regardless of the raw byte.
            let _ = &ch.secret[..resolved];
        }
    }

    #[test]
    fn upsert_room_is_idempotent_keyed_on_pubkey() {
        let mut cfg = ProvisionedConfig::empty();
        let pubkey = [0x44u8; 32];
        cfg.upsert_room(
            contact(0x44, ROLE_CHAT, b"Lobby"),
            RoomExtra {
                sync_since: 1,
                ..RoomExtra::EMPTY
            },
        )
        .unwrap();
        cfg.upsert_room(
            contact(0x44, ROLE_CHAT, b"Lobby Renamed"),
            RoomExtra {
                sync_since: 99,
                ..RoomExtra::EMPTY
            },
        )
        .unwrap();

        assert_eq!(
            cfg.contact_count, 1,
            "re-adding the same room must not stack"
        );
        assert_eq!(cfg.room_count, 1);
        assert_eq!(cfg.room_extra(&pubkey).unwrap().sync_since, 99);
    }

    #[test]
    fn remove_room_deletes_both_contact_and_extra() {
        let mut cfg = ProvisionedConfig::empty();
        let pubkey = [0x55u8; 32];
        cfg.upsert_contact(contact(0x11, ROLE_CHAT, b"Alice"))
            .unwrap();
        cfg.upsert_room(contact(0x55, ROLE_CHAT, b"Lobby"), RoomExtra::EMPTY)
            .unwrap();
        assert_eq!(cfg.contact_count, 2);
        assert_eq!(cfg.room_count, 1);

        assert!(cfg.remove_room(&pubkey));
        assert_eq!(cfg.contact_count, 1, "only the chat contact remains");
        assert_eq!(cfg.room_count, 0);
        assert!(cfg.room_extra(&pubkey).is_none());
        assert!(!cfg.remove_room(&pubkey), "already removed");
    }

    #[test]
    fn room_extra_mut_persists_learned_state() {
        let mut cfg = ProvisionedConfig::empty();
        let pubkey = [0x66u8; 32];
        cfg.upsert_room(contact(0x66, ROLE_CHAT, b"Lobby"), RoomExtra::EMPTY)
            .unwrap();

        let extra = cfg.room_extra_mut(&pubkey).expect("room must exist");
        extra.sync_since = 1234;
        extra.out_path_len = 3;
        extra.out_path[..3].copy_from_slice(&[1, 2, 3]);

        assert_eq!(cfg.room_extra(&pubkey).unwrap().sync_since, 1234);
        assert_eq!(cfg.room_extra(&pubkey).unwrap().out_path_len, 3);
    }

    // ── update_contact / update_channel_name / update_room_name ─────────────

    #[test]
    fn update_contact_telemetry_only_preserves_name_role_and_neighbours() {
        let mut cfg = ProvisionedConfig::empty();
        cfg.upsert_contact(contact(0x11, ROLE_CHAT, b"Alice"))
            .unwrap();
        cfg.upsert_contact(contact(0x22, ROLE_CHAT, b"Bob"))
            .unwrap();
        let before = cfg.contacts[0];

        let outcome = cfg.update_contact(&[0x11; 32], Some(true), None).unwrap();
        assert!(matches!(
            outcome,
            ContactUpdateOutcome::Updated { previous } if previous == before
        ));
        let updated = cfg.contacts[0];
        assert!(updated.telemetry_enable, "telemetry flag changed");
        assert_eq!(updated.display_name_len, before.display_name_len);
        assert_eq!(updated.display_name, before.display_name, "name preserved");
        assert_eq!(updated.pubkey, before.pubkey);
        assert_eq!(updated.role, before.role);
        assert_eq!(cfg.contact_count, 2);
        assert_eq!(cfg.contacts[1], contact(0x22, ROLE_CHAT, b"Bob"));
    }

    #[test]
    fn update_contact_name_only_preserves_telemetry_and_can_clear() {
        let mut cfg = ProvisionedConfig::empty();
        let mut original = contact(0x11, ROLE_CHAT, b"Alice");
        original.telemetry_enable = true;
        cfg.upsert_contact(original).unwrap();

        cfg.update_contact(&[0x11; 32], None, Some(b"Alice Renamed"))
            .unwrap();
        assert!(cfg.contacts[0].telemetry_enable);
        assert_eq!(cfg.contacts[0].seed_name(), b"Alice Renamed");

        cfg.update_contact(&[0x11; 32], None, Some(&[])).unwrap();
        assert_eq!(cfg.contacts[0].display_name_len, 0);
        assert!(cfg.contacts[0].telemetry_enable);
        assert_eq!(cfg.contacts[0].pubkey, [0x11; 32]);
    }

    #[test]
    fn update_contact_is_idempotent_and_rejects_unknown_pubkey() {
        let mut cfg = ProvisionedConfig::empty();
        cfg.upsert_contact(contact(0x11, ROLE_CHAT, b"Alice"))
            .unwrap();
        let telemetry = cfg.contacts[0].telemetry_enable;
        assert_eq!(
            cfg.update_contact(&[0x11; 32], Some(telemetry), Some(b"Alice"))
                .unwrap(),
            ContactUpdateOutcome::Unchanged
        );
        assert_eq!(
            cfg.update_contact(&[0xEE; 32], Some(true), Some(b"Nope"))
                .unwrap_err(),
            ContactNotFound
        );
        assert_eq!(cfg.contact_count, 1);
        assert_eq!(cfg.contacts[0], contact(0x11, ROLE_CHAT, b"Alice"));
    }

    #[test]
    fn update_contact_roundtrips_through_the_config_blob() {
        let mut cfg = ProvisionedConfig::empty();
        cfg.upsert_contact(contact(0x11, ROLE_CHAT, b"Alice"))
            .unwrap();
        cfg.update_contact(&[0x11; 32], Some(true), Some(b"Alice Updated"))
            .unwrap();

        let mut blob = [0u8; MAX_BLOB_LEN];
        let n = serialize_config(&cfg, &mut blob);
        let restored = deserialize_config(&blob[..n]).expect("updated config must round-trip");
        assert!(restored.contacts[0].telemetry_enable);
        assert_eq!(restored.contacts[0].seed_name(), b"Alice Updated");
    }

    #[test]
    fn update_channel_name_preserves_secret_key_len_and_default_flag() {
        let mut cfg = ProvisionedConfig::empty();
        let secret = [0x22u8; 32];
        let mut original = channel(0x22, true, b"family");
        original.key_len = 16;
        cfg.upsert_channel(original).unwrap();
        let before = cfg.channels[0];

        let outcome = cfg.update_channel_name(&secret, b"family-renamed").unwrap();
        assert!(matches!(
            outcome,
            ChannelUpdateOutcome::Updated { previous } if previous == before
        ));
        assert_eq!(cfg.channels[0].secret, secret, "secret/key preserved");
        assert_eq!(cfg.channels[0].key_len, 16, "key_len preserved");
        assert!(cfg.channels[0].primary, "default flag preserved");
        assert_eq!(cfg.channels[0].seed_name(), b"family-renamed");
        assert_eq!(cfg.channel_count, 1);

        // Idempotent and unknown-secret cases.
        assert_eq!(
            cfg.update_channel_name(&secret, b"family-renamed").unwrap(),
            ChannelUpdateOutcome::Unchanged
        );
        assert_eq!(
            cfg.update_channel_name(&[0xEE; 32], b"nope").unwrap_err(),
            ChannelNotFound
        );
    }

    #[test]
    fn update_channel_name_roundtrips_through_the_config_blob() {
        let mut cfg = ProvisionedConfig::empty();
        cfg.upsert_channel(channel(0x22, false, b"family")).unwrap();
        cfg.update_channel_name(&[0x22; 32], b"renamed").unwrap();
        let mut blob = [0u8; MAX_BLOB_LEN];
        let n = serialize_config(&cfg, &mut blob);
        let restored = deserialize_config(&blob[..n]).unwrap();
        assert_eq!(restored.channels[0].seed_name(), b"renamed");
        assert_eq!(restored.channels[0].secret, [0x22; 32]);
    }

    #[test]
    fn update_room_name_preserves_role_credentials_and_room_extras() {
        let mut cfg = ProvisionedConfig::empty();
        cfg.upsert_contact(contact(0x11, ROLE_CHAT, b"Alice"))
            .unwrap();
        let room_pubkey = [0x55u8; 32];
        let mut extra = RoomExtra::EMPTY;
        extra.pubkey = room_pubkey;
        extra.guest_password[..7].copy_from_slice(b"hunter2");
        extra.guest_password_len = 7;
        extra.sync_since = 1234;
        extra.permissions = RoomPermission::ReadWrite as u8;
        extra.out_path[..3].copy_from_slice(&[0xAA, 0xBB, 0xCC]);
        extra.out_path_len = 3;
        cfg.upsert_room(contact(0x55, ROLE_ROOM, b"Lobby"), extra)
            .unwrap();
        let before_contact = cfg.contacts[1];
        let before_extra = *cfg.room_extra(&room_pubkey).unwrap();

        let outcome = cfg
            .update_room_name(&room_pubkey, b"Lobby Renamed")
            .unwrap();
        assert!(matches!(
            outcome,
            ContactUpdateOutcome::Updated { previous } if previous == before_contact
        ));
        assert_eq!(cfg.contacts[1].role, ROLE_ROOM, "role preserved");
        assert_eq!(cfg.contacts[1].pubkey, room_pubkey);
        assert_eq!(cfg.contacts[1].seed_name(), b"Lobby Renamed");
        assert_eq!(*cfg.room_extra(&room_pubkey).unwrap(), before_extra);
        assert_eq!(cfg.contacts[0], contact(0x11, ROLE_CHAT, b"Alice"));

        // A chat contact is not a room; an unknown pubkey is not a room.
        assert_eq!(
            cfg.update_room_name(&[0x11; 32], b"Nope").unwrap_err(),
            RoomNotFound
        );
        assert_eq!(
            cfg.update_room_name(&[0xEE; 32], b"Nope").unwrap_err(),
            RoomNotFound
        );
        assert_eq!(
            cfg.update_room_name(&room_pubkey, b"Lobby Renamed")
                .unwrap(),
            ContactUpdateOutcome::Unchanged
        );
    }

    #[test]
    fn update_room_name_roundtrips_through_the_config_blob() {
        let mut cfg = ProvisionedConfig::empty();
        let room_pubkey = [0x55u8; 32];
        let mut extra = RoomExtra::EMPTY;
        extra.pubkey = room_pubkey;
        extra.guest_password[..2].copy_from_slice(b"pw");
        extra.guest_password_len = 2;
        extra.sync_since = 7;
        cfg.upsert_room(contact(0x55, ROLE_ROOM, b"Lobby"), extra)
            .unwrap();
        cfg.update_room_name(&room_pubkey, b"Lobby New").unwrap();

        let mut blob = [0u8; MAX_BLOB_LEN];
        let n = serialize_config(&cfg, &mut blob);
        let restored = deserialize_config(&blob[..n]).unwrap();
        assert_eq!(restored.contacts[0].seed_name(), b"Lobby New");
        assert_eq!(restored.contacts[0].role, ROLE_ROOM);
        let restored_extra = restored.room_extra(&room_pubkey).unwrap();
        assert_eq!(restored_extra.guest_password_len, 2);
        assert_eq!(&restored_extra.guest_password[..2], b"pw");
        assert_eq!(restored_extra.sync_since, 7);
    }

    // ── v0x02 → v0x03 forward migration (mandatory, lossless) ───────────────

    /// Hand-builds a legacy v0x02 blob byte-for-byte (mirroring the pre-room
    /// serialisation this migration replaces) rather than calling
    /// `serialize_config` (which only ever emits the current version) — this
    /// is the acceptance test that a real device's flash blob, written by
    /// old firmware, still loads.
    fn build_v2_blob(
        contacts: &[([u8; 32], bool, &[u8])],
        channels: &[([u8; 32], u8, bool, &[u8])],
    ) -> Vec<u8> {
        const HEADER_V2: usize = 31;
        const CONTACT_V2: usize = 66;
        const CHANNEL_V2: usize = 67;
        let mut blob =
            vec![0u8; HEADER_V2 + contacts.len() * CONTACT_V2 + channels.len() * CHANNEL_V2];
        blob[0] = CFG_VERSION_V2;
        blob[1] = contacts.len() as u8;
        blob[2] = channels.len() as u8;
        blob[3] = 0x07; // lock_flags — proves it survives migration
        blob[4] = 4; // pin_len
        blob[5..9].copy_from_slice(b"1234");
        blob[21] = 1; // notif_visual
        blob[22] = 0; // notif_audible
        blob[23..27].copy_from_slice(&915_000_000u32.to_le_bytes());
        blob[27] = 1; // bw_code
        blob[28] = 9; // sf
        blob[29] = 2; // cr
        blob[30] = 17; // tx_power_dbm

        let mut off = HEADER_V2;
        for (pubkey, telemetry, name) in contacts {
            blob[off..off + 32].copy_from_slice(pubkey);
            blob[off + 32] = *telemetry as u8;
            blob[off + 33] = name.len() as u8;
            blob[off + 34..off + 34 + name.len()].copy_from_slice(name);
            off += CONTACT_V2;
        }
        for (secret, key_len, primary, name) in channels {
            blob[off..off + 32].copy_from_slice(secret);
            blob[off + 32] = *key_len;
            blob[off + 33] = *primary as u8;
            blob[off + 34] = name.len() as u8;
            blob[off + 35..off + 35 + name.len()].copy_from_slice(name);
            off += CHANNEL_V2;
        }
        blob
    }

    #[test]
    fn v2_blob_migrates_losslessly_every_contact_and_channel_intact_zero_rooms() {
        let contacts: [([u8; 32], bool, &[u8]); 2] =
            [([0x11; 32], true, b"Alice"), ([0x22; 32], false, b"Bob")];
        let channels: [([u8; 32], u8, bool, &[u8]); 1] = [([0x33; 32], 32, true, b"family")];
        let v2_blob = build_v2_blob(&contacts, &channels);

        let restored = deserialize_config(&v2_blob).expect("v0x02 blob must migrate, not brick");

        assert_eq!(restored.contact_count, 2, "no data loss on contacts");
        assert_eq!(restored.channel_count, 1, "no data loss on channels");
        assert_eq!(restored.room_count, 0, "v0x02 predates rooms entirely");

        assert_eq!(restored.contacts[0].pubkey, [0x11; 32]);
        assert!(restored.contacts[0].telemetry_enable);
        assert_eq!(
            restored.contacts[0].role, ROLE_CHAT,
            "role defaults to chat"
        );
        assert_eq!(
            &restored.contacts[0].display_name[..5],
            b"Alice",
            "display name intact"
        );

        assert_eq!(restored.contacts[1].pubkey, [0x22; 32]);
        assert!(!restored.contacts[1].telemetry_enable);
        assert_eq!(restored.contacts[1].role, ROLE_CHAT);

        assert_eq!(restored.channels[0].secret, [0x33; 32]);
        assert_eq!(restored.channels[0].key_len, 32);
        assert!(restored.channels[0].primary);
        assert_eq!(&restored.channels[0].name[..6], b"family");

        // Non-contact/channel header fields also survive.
        assert_eq!(restored.lock_flags, 0x07);
        assert_eq!(restored.pin_len, 4);
        assert_eq!(&restored.pin[..4], b"1234");
        assert!(restored.notif_defaults.visual);
        assert!(!restored.notif_defaults.audible);
        assert_eq!(restored.radio_preset.freq_hz, 915_000_000);

        // The device still reads as provisioned: a config this function
        // returns `Some(..)` for IS the "provisioned" signal one layer up
        // (`load_provisioned_config` only returns `None` on a missing/corrupt
        // blob) — migrating, not rejecting, is what keeps that true.
    }

    #[test]
    fn v2_blob_then_resave_upgrades_to_v3_on_next_write() {
        let contacts: [([u8; 32], bool, &[u8]); 1] = [([0x11; 32], true, b"Alice")];
        let v2_blob = build_v2_blob(&contacts, &[]);
        let migrated = deserialize_config(&v2_blob).unwrap();

        let mut resaved = [0u8; MAX_BLOB_LEN];
        let n = serialize_config(&migrated, &mut resaved);
        assert_eq!(
            resaved[0], CFG_VERSION,
            "next save persists forward as v0x03"
        );

        let reloaded = deserialize_config(&resaved[..n]).unwrap();
        assert_eq!(reloaded.contact_count, 1);
        assert_eq!(reloaded.contacts[0].role, ROLE_CHAT);
        assert_eq!(reloaded.room_count, 0);
    }

    #[test]
    fn unsupported_v1_blob_is_rejected() {
        let mut blob = [0u8; 31];
        blob[0] = 0x01;
        assert!(deserialize_config(&blob).is_none());
    }

    #[test]
    fn corrupt_blob_with_more_rooms_than_contacts_is_rejected() {
        let cfg = ProvisionedConfig::empty();
        let mut blob = [0u8; MAX_BLOB_LEN];
        let n = serialize_config(&cfg, &mut blob);
        // Forge room_count > contact_count (both zero here, so claim 1 room).
        let mut forged = blob[..n].to_vec();
        forged[31] = 1;
        assert!(deserialize_config(&forged).is_none());
        // Sanity: the untouched blob still deserializes fine.
        assert!(deserialize_config(&blob[..n]).is_some());
    }

    #[test]
    fn truncated_blob_is_rejected() {
        let cfg = ProvisionedConfig::empty();
        let mut blob = [0u8; MAX_BLOB_LEN];
        let n = serialize_config(&cfg, &mut blob);
        assert!(deserialize_config(&blob[..n - 1]).is_none());
    }
    // ── Malformed-record rejection (the storage boundary is hostile input) ──
    //
    // NVS content is not trusted: a power loss mid-write, a partially written
    // record, an older/newer build of this firmware, or bit rot can leave a
    // `cfg_blob` whose version byte still reads `0x03` while its bytes are
    // stale. The contract of every test below: a malformed record is REFUSED
    // with a reason naming the offending field — never a panic (a panic on
    // this path is a boot loop on `panic = "abort"` firmware) and never a
    // `ProvisionedConfig` carrying a length/count outside the array it
    // indexes.

    /// Byte offsets inside a v0x03 blob, for forging malformed records.
    mod off {
        use super::{CFG_HEADER_LEN, CHANNEL_ENTRY_LEN, CONTACT_ENTRY_LEN, ROOM_EXTRA_ENTRY_LEN};
        pub const CONTACT0: usize = CFG_HEADER_LEN;
        pub const CONTACT0_ROLE: usize = CONTACT0 + 33;
        pub const CONTACT0_NAME_LEN: usize = CONTACT0 + 34;
        const fn channel0_from(contacts: usize) -> usize {
            CONTACT0 + contacts * CONTACT_ENTRY_LEN
        }
        pub const fn channel(contacts: usize, i: usize) -> usize {
            channel0_from(contacts) + i * CHANNEL_ENTRY_LEN
        }
        pub const CHANNEL0_KEY_LEN: usize = 32;
        pub const CHANNEL0_NAME_LEN: usize = 34;
        pub const fn room(contacts: usize, channels: usize, i: usize) -> usize {
            channel0_from(contacts) + channels * CHANNEL_ENTRY_LEN + i * ROOM_EXTRA_ENTRY_LEN
        }
        pub const ROOM_PW_LEN: usize = 32;
        pub const ROOM_SYNC_SINCE: usize = 49;
        pub const ROOM_PERMISSIONS: usize = 53;
        pub const ROOM_OUT_PATH_LEN: usize = 54;
    }

    /// A one-contact / one-channel / one-room config — every section present,
    /// so a forged byte anywhere in the layout is meaningful.
    fn populated_config() -> ProvisionedConfig {
        let mut cfg = ProvisionedConfig::empty();
        cfg.upsert_contact(contact(0x11, ROLE_CHAT, b"Alice"))
            .unwrap();
        cfg.upsert_channel(channel(0x22, true, b"family")).unwrap();
        let mut guest_password = [0u8; MAX_LOGIN_PASSWORD_LEN];
        guest_password[..7].copy_from_slice(b"hunter2");
        let mut out_path = [0u8; MAX_PATH_SIZE];
        out_path[..2].copy_from_slice(&[0xAA, 0xBB]);
        cfg.upsert_room(
            contact(0x33, ROLE_CHAT, b"Lobby"),
            RoomExtra {
                guest_password,
                guest_password_len: 7,
                sync_since: 42,
                permissions: RoomPermission::ReadWrite as u8,
                out_path,
                out_path_len: 2,
                ..RoomExtra::EMPTY
            },
        )
        .unwrap();
        cfg.pin_len = 4;
        cfg.pin[..4].copy_from_slice(b"1234");
        cfg
    }

    /// The canonical bytes of `populated_config()`.
    fn populated_blob() -> Vec<u8> {
        let mut blob = vec![0u8; MAX_BLOB_LEN];
        let n = serialize_config(&populated_config(), &mut blob);
        blob.truncate(n);
        blob
    }

    /// Why a malformed record was refused (panics the test if it loads).
    fn reject(blob: &[u8]) -> ConfigReject {
        deserialize_config_checked(blob).expect_err("malformed record must be rejected")
    }

    /// Every invariant `deserialize_config_checked` promises on success. Used
    /// by the corruption sweep: whatever `Some`/`Ok` a hostile record
    /// produces must satisfy all of these, so the boot path's slice bounds
    /// (`display_name[..len]`, `secret[..key_len]`, ...) can never overrun.
    fn assert_lengths_are_in_bounds(cfg: &ProvisionedConfig) {
        assert!(cfg.contact_count as usize <= MAX_CONTACTS);
        assert!(cfg.channel_count as usize <= MAX_CHANNELS);
        assert!(cfg.room_count as usize <= MAX_CONTACTS);
        assert!(cfg.room_count <= cfg.contact_count);
        assert!(cfg.pin_len as usize <= MAX_PIN_LEN);
        for c in cfg.contacts[..cfg.contact_count as usize].iter() {
            assert!(
                c.display_name_len as usize <= c.display_name.len(),
                "accepted contact display_name_len {} > {}",
                c.display_name_len,
                c.display_name.len()
            );
            assert!(c.role == ROLE_CHAT || c.role == ROLE_ROOM);
        }
        for ch in cfg.channels[..cfg.channel_count as usize].iter() {
            assert!(
                ch.name_len as usize <= ch.name.len(),
                "accepted channel name_len {} > {}",
                ch.name_len,
                ch.name.len()
            );
            assert!(ch.key_len == 16 || ch.key_len == 32);
            // The exact expression every on-air/hash consumer performs.
            let _ = &ch.secret[..ch.key_len as usize];
        }
        for r in cfg.room_extras[..cfg.room_count as usize].iter() {
            assert!(r.guest_password_len as usize <= r.guest_password.len());
            assert!(r.out_path_len as usize <= r.out_path.len());
            assert!(r.permissions <= RoomPermission::Admin as u8);
            let _ = &r.guest_password[..r.guest_password_len as usize];
            let _ = &r.out_path[..r.out_path_len as usize];
        }
        let _ = &cfg.pin[..cfg.pin_len as usize];
    }

    #[test]
    fn malformed_zero_length_record_is_rejected_not_panicked() {
        assert_eq!(
            reject(&[]),
            ConfigReject::Empty,
            "a zero-length record has no version byte — reject, never panic"
        );
        assert!(deserialize_config(&[]).is_none());
    }

    #[test]
    fn malformed_all_ff_record_is_rejected_as_unknown_version() {
        // Exactly what a freshly-erased `/dev/nvs` region (or a torn write)
        // reads back as. Must never be mistaken for a loadable config.
        let blob = [0xFFu8; MAX_BLOB_LEN];
        assert_eq!(reject(&blob), ConfigReject::UnknownVersion(0xFF));
        assert!(deserialize_config(&blob).is_none());
    }

    #[test]
    fn malformed_unknown_newer_and_legacy_version_bytes_are_rejected() {
        let base = populated_blob();
        for version in [0x00u8, 0x01, 0x04, 0x05, 0x7F, 0xFE, 0xFF] {
            let mut forged = base.clone();
            forged[0] = version;
            assert_eq!(
                reject(&forged),
                ConfigReject::UnknownVersion(version),
                "version byte 0x{version:02x} must be a clean rejection, \
                 not a guess at a layout"
            );
        }
        // The two accepted versions still load.
        assert!(deserialize_config_checked(&base).is_ok());
    }

    #[test]
    fn malformed_oversized_counts_are_rejected() {
        let base = populated_blob();

        let mut forged = base.clone();
        forged[1] = MAX_CONTACTS as u8 + 1;
        assert_eq!(
            reject(&forged),
            ConfigReject::ContactCount(MAX_CONTACTS as u8 + 1)
        );

        let mut forged = base.clone();
        forged[2] = MAX_CHANNELS as u8 + 1;
        assert_eq!(
            reject(&forged),
            ConfigReject::ChannelCount(MAX_CHANNELS as u8 + 1)
        );

        let mut forged = base.clone();
        forged[31] = MAX_CONTACTS as u8 + 1;
        assert_eq!(
            reject(&forged),
            ConfigReject::RoomCount(MAX_CONTACTS as u8 + 1)
        );

        // All-255 count bytes: every field reports its own maximum, no panic.
        let mut forged = base.clone();
        forged[1] = 0xFF;
        forged[2] = 0xFF;
        forged[31] = 0xFF;
        assert_eq!(reject(&forged), ConfigReject::ContactCount(0xFF));
    }

    #[test]
    fn malformed_room_count_above_contact_count_is_rejected_naming_the_field() {
        let mut forged = populated_blob();
        // populated_config() has 2 contacts and 1 room: asking for 3 rooms
        // breaks "every room is also a contact".
        forged[31] = 3;
        let err = deserialize_config_checked(&forged).expect_err("must reject");
        assert_eq!(
            err,
            ConfigReject::RoomsExceedContacts {
                rooms: 3,
                contacts: 2
            }
        );
        assert!(
            err.to_string().contains("room_count"),
            "the rejection must name the offending field: {err}"
        );
    }

    /// THE defect this validation closes: `display_name_len` is a stored `u8`
    /// used directly as a slice bound on a 32-byte array by every consumer
    /// (`main.rs`'s boot loader, `admin_server`, `provisioning_server`). A
    /// stale record carrying `0xFF` here is a 255-byte view of a 32-byte
    /// field — previously an unchecked slice (panic → boot loop), now a
    /// named rejection.
    #[test]
    fn malformed_oversized_contact_display_name_len_is_rejected_naming_the_field() {
        for len in [MAX_NAME_LEN as u8 + 1, 64, 0x80, 0xFF] {
            let mut forged = populated_blob();
            forged[off::CONTACT0_NAME_LEN] = len;
            let err = deserialize_config_checked(&forged)
                .expect_err("a display_name_len past its 32-byte array must be refused");
            assert_eq!(err, ConfigReject::DisplayNameLen { contact: 0, len });
            let msg = err.to_string();
            assert!(
                msg.contains("display_name_len") && msg.contains("contacts[0]"),
                "the rejection must name the field and entry: {msg}"
            );
        }
        // The maximum legal value is still accepted.
        let mut ok = populated_blob();
        ok[off::CONTACT0_NAME_LEN] = MAX_NAME_LEN as u8;
        assert!(deserialize_config_checked(&ok).is_ok());
    }

    #[test]
    fn malformed_oversized_channel_name_len_is_rejected_naming_the_field() {
        for len in [MAX_NAME_LEN as u8 + 1, 0xFF] {
            let mut forged = populated_blob();
            forged[off::channel(2, 0) + off::CHANNEL0_NAME_LEN] = len;
            let err = deserialize_config_checked(&forged).expect_err("must reject");
            assert_eq!(err, ConfigReject::ChannelNameLen { channel: 0, len });
            assert!(
                err.to_string().contains("name_len"),
                "the rejection must name the field: {err}"
            );
        }
    }

    #[test]
    fn malformed_oversized_pin_len_is_rejected_not_panicked() {
        let mut forged = populated_blob();
        forged[4] = MAX_PIN_LEN as u8 + 1;
        let err = deserialize_config_checked(&forged).expect_err("must reject");
        assert_eq!(err, ConfigReject::PinLen(MAX_PIN_LEN as u8 + 1));
        assert!(err.to_string().contains("pin_len"));
    }

    #[test]
    fn malformed_unknown_contact_role_is_rejected() {
        for role in [1u8, 2, 4, 0xFF] {
            let mut forged = populated_blob();
            forged[off::CONTACT0_ROLE] = role;
            let err = deserialize_config_checked(&forged).expect_err("must reject");
            assert_eq!(err, ConfigReject::ContactRole { contact: 0, role });
        }
    }

    #[test]
    fn malformed_unknown_channel_key_len_is_rejected() {
        for key_len in [0u8, 1, 15, 17, 31, 33, 0xFF] {
            let mut forged = populated_blob();
            forged[off::channel(2, 0) + off::CHANNEL0_KEY_LEN] = key_len;
            let err = deserialize_config_checked(&forged).expect_err("must reject");
            assert_eq!(
                err,
                ConfigReject::ChannelKeyLen {
                    channel: 0,
                    key_len
                }
            );
        }
    }

    #[test]
    fn malformed_room_length_fields_and_permissions_are_rejected() {
        // populated_config() has 2 contacts + 1 channel, so its room section
        // starts after both.
        let room0 = off::room(2, 1, 0);

        let mut forged = populated_blob();
        forged[room0 + off::ROOM_PW_LEN] = MAX_LOGIN_PASSWORD_LEN as u8 + 1;
        assert_eq!(
            reject(&forged),
            ConfigReject::GuestPasswordLen {
                room: 0,
                len: MAX_LOGIN_PASSWORD_LEN as u8 + 1
            }
        );

        let mut forged = populated_blob();
        forged[room0 + off::ROOM_OUT_PATH_LEN] = MAX_PATH_SIZE as u8 + 1;
        assert_eq!(
            reject(&forged),
            ConfigReject::OutPathLen {
                room: 0,
                len: MAX_PATH_SIZE as u8 + 1
            }
        );

        // A permissions byte above `Admin` is masked down to a *real* role by
        // `RoomPermission::from_u8` — i.e. a corrupted byte could grant
        // posting rights. Reject rather than silently adopt it.
        for raw in [4u8, 0x07, 0x80, 0xFF] {
            let mut forged = populated_blob();
            forged[room0 + off::ROOM_PERMISSIONS] = raw;
            assert_eq!(
                reject(&forged),
                ConfigReject::RoomPermissions { room: 0, raw }
            );
        }
        // `sync_since` is a free-form u32 watermark: any value is loadable.
        let mut any_ts = populated_blob();
        any_ts[room0 + off::ROOM_SYNC_SINCE..room0 + off::ROOM_SYNC_SINCE + 4]
            .copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(deserialize_config_checked(&any_ts).is_ok());
    }

    #[test]
    fn malformed_truncated_record_is_rejected_at_every_length() {
        let full = populated_blob();
        for len in 0..full.len() {
            assert!(
                deserialize_config_checked(&full[..len]).is_err(),
                "a {len}-byte prefix of a {}-byte record must be rejected",
                full.len()
            );
        }
        assert!(deserialize_config_checked(&full).is_ok());
    }

    /// The "count × stride" class: a header whose counts imply far more bytes
    /// than the record actually holds. Today's counts are `u8` (so `usize`
    /// multiplication cannot overflow), but the length check must still be
    /// against the REAL buffer, not against the counts' own plausibility.
    #[test]
    fn malformed_count_times_stride_past_the_end_is_rejected_not_indexed() {
        let mut forged = populated_blob();
        // Claim the maximum of every section in a record that only holds one
        // of each: the implied layout is MAX_BLOB_LEN, the record is ~300 B.
        forged[1] = MAX_CONTACTS as u8;
        forged[2] = MAX_CHANNELS as u8;
        forged[31] = MAX_CONTACTS as u8;
        let err = deserialize_config_checked(&forged).expect_err("must reject");
        match err {
            ConfigReject::Truncated { need, have } => {
                assert_eq!(need, MAX_BLOB_LEN);
                assert!(have < need);
            }
            other => panic!("expected Truncated, got {other:?}"),
        }

        // Same class, header-only record (counts say 16 contacts, buffer holds
        // only the 32-byte header).
        let mut header_only = populated_blob();
        header_only.truncate(CFG_HEADER_LEN);
        header_only[1] = 1;
        header_only[2] = 0;
        header_only[31] = 0;
        let err = deserialize_config_checked(&header_only).expect_err("must reject");
        assert!(matches!(err, ConfigReject::Truncated { .. }), "{err:?}");
    }

    /// An "offset past the end" of one entry's fixed arrays cannot be
    /// distinguished from a length field (this format stores no explicit
    /// offsets), so exercise the nearest real shape: a record truncated
    /// mid-room-section, where the room entry's own offsets fall past the
    /// buffer. Must be a clean `Truncated`, never an index panic.
    #[test]
    fn malformed_record_truncated_mid_room_entry_is_rejected() {
        let full = populated_blob();
        let room0 = off::room(2, 1, 0);
        for cut in room0 + 1..full.len() {
            assert!(
                deserialize_config_checked(&full[..cut]).is_err(),
                "cut at {cut} (room entry starts at {room0}) must be rejected"
            );
        }
    }

    /// Property sweep: every single-byte corruption of a valid record is
    /// either refused or yields a config whose every length/count field is
    /// within the capacity of the array it indexes. No input panics.
    #[test]
    fn malformed_single_byte_corruption_never_yields_a_bad_length() {
        let base = populated_blob();
        for i in 0..base.len() {
            for value in [0x00u8, 0x01, 0x40, 0x7F, 0x80, 0xFF] {
                let mut forged = base.clone();
                if forged[i] == value {
                    continue;
                }
                forged[i] = value;
                match deserialize_config_checked(&forged) {
                    Ok(cfg) => {
                        assert_lengths_are_in_bounds(&cfg);
                    }
                    Err(reason) => {
                        // Rejections must always be able to name a field.
                        assert!(!reason.to_string().is_empty());
                    }
                }
            }
        }
    }

    /// The write side is the mirror of the read side: a `ProvisionedConfig`
    /// whose `u8` fields were corrupted *in memory* (or set by a future
    /// writer) must still serialise into a bounded blob that the loader
    /// ACCEPTS — never an over-long write, never a self-inflicted
    /// unbootable record.
    #[test]
    fn serialize_repairs_out_of_range_fields_instead_of_persisting_them() {
        let mut cfg = populated_config();
        cfg.contact_count = 200;
        cfg.channel_count = 200;
        cfg.room_count = 200;
        cfg.pin_len = 99;
        cfg.contacts[0].display_name_len = 0xFF;
        cfg.contacts[0].role = 0x42;
        cfg.channels[0].key_len = 3;
        cfg.channels[0].name_len = 0xFF;
        cfg.room_extras[0].guest_password_len = 0xFF;
        cfg.room_extras[0].out_path_len = 0xFF;
        cfg.room_extras[0].permissions = 0xFF;

        let mut blob = [0u8; MAX_BLOB_LEN];
        let n = serialize_config(&cfg, &mut blob);
        assert_eq!(
            n, MAX_BLOB_LEN,
            "clamped counts must fill exactly the budget"
        );

        let restored = deserialize_config_checked(&blob[..n])
            .expect("a repaired record must be loadable by this same firmware");
        assert_eq!(restored.contact_count, MAX_CONTACTS as u8);
        assert_eq!(restored.channel_count, MAX_CHANNELS as u8);
        assert_eq!(
            restored.room_count, MAX_CONTACTS as u8,
            "room_count is clamped to the (clamped) contact_count"
        );
        assert_eq!(restored.pin_len, MAX_PIN_LEN as u8);
        assert_eq!(restored.contacts[0].display_name_len, MAX_NAME_LEN as u8);
        assert_eq!(
            restored.contacts[0].role, ROLE_CHAT,
            "unknown role normalises"
        );
        assert_eq!(restored.channels[0].key_len, 32, "key_len_resolved clamp");
        assert_eq!(restored.channels[0].name_len, MAX_NAME_LEN as u8);
        assert_eq!(
            restored.room_extras[0].guest_password_len,
            MAX_LOGIN_PASSWORD_LEN as u8
        );
        assert_eq!(restored.room_extras[0].out_path_len, MAX_PATH_SIZE as u8);
        assert_eq!(
            restored.room_extras[0].permissions,
            RoomPermission::Guest as u8,
            "an out-of-range permission must persist as least privilege, not Admin"
        );
        assert_lengths_are_in_bounds(&restored);
    }

    #[test]
    fn serialize_refuses_a_short_buffer_without_panicking() {
        let cfg = populated_config();
        for len in [0usize, 1, CFG_HEADER_LEN, MAX_BLOB_LEN - 1] {
            let mut short = vec![0u8; len];
            assert_eq!(
                serialize_config_into(&cfg, &mut short),
                None,
                "a {len}-byte buffer cannot hold a {MAX_BLOB_LEN}-byte blob"
            );
            assert_eq!(serialize_config(&cfg, &mut short), 0);
            assert!(short.iter().all(|&b| b == 0), "nothing may be written");
        }
        let mut exact = [0u8; MAX_BLOB_LEN];
        let written = serialize_config_into(&cfg, &mut exact).expect("a full-size buffer encodes");
        assert!(written <= MAX_BLOB_LEN);
        assert_eq!(written, populated_blob().len());
    }

    /// The v0x02 migration path gets the same hostile-input treatment: a
    /// short/garbled legacy record is rejected (device falls back to
    /// unprovisioned) rather than half-migrated.
    #[test]
    fn v2_malformed_record_is_rejected_at_every_length_and_never_panics() {
        let contacts: [([u8; 32], bool, &[u8]); 1] = [([0x11; 32], true, b"Alice")];
        let channels: [([u8; 32], u8, bool, &[u8]); 1] = [([0x33; 32], 32, true, b"family")];
        let full = build_v2_blob(&contacts, &channels);
        for len in 0..full.len() {
            assert!(
                deserialize_config_checked(&full[..len]).is_err(),
                "a {len}-byte v0x02 prefix must be rejected"
            );
        }
        assert!(deserialize_config_checked(&full).is_ok());

        // Stale v0x02 length fields: display name (offset 33 within a 66-byte
        // entry) and channel key_len/name_len.
        const CONTACT0_V2: usize = CFG_HEADER_LEN_V2;
        let mut forged = full.clone();
        forged[CONTACT0_V2 + 33] = 0xFF;
        assert_eq!(
            reject(&forged),
            ConfigReject::DisplayNameLen {
                contact: 0,
                len: 0xFF
            }
        );

        let mut forged = full.clone();
        forged[CONTACT0_V2 + CONTACT_ENTRY_LEN_V2 + 32] = 7;
        assert_eq!(
            reject(&forged),
            ConfigReject::ChannelKeyLen {
                channel: 0,
                key_len: 7
            }
        );

        let mut forged = full.clone();
        forged[CONTACT0_V2 + CONTACT_ENTRY_LEN_V2 + 34] = 0xFF;
        assert_eq!(
            reject(&forged),
            ConfigReject::ChannelNameLen {
                channel: 0,
                len: 0xFF
            }
        );

        // Oversized v0x02 counts.
        let mut forged = full.clone();
        forged[1] = 0xFF;
        assert_eq!(reject(&forged), ConfigReject::ContactCount(0xFF));
        let mut forged = full.clone();
        forged[2] = 0xFF;
        assert_eq!(reject(&forged), ConfigReject::ChannelCount(0xFF));
    }

    /// A migrated v0x02 record is itself loadable-once-more after a re-save
    /// (the upgrade is not a one-way trip that the loader could then refuse).
    #[test]
    fn v2_migration_result_round_trips_through_v3() {
        let contacts: [([u8; 32], bool, &[u8]); 1] = [([0x44; 32], true, b"Bob")];
        let v2 = build_v2_blob(&contacts, &[]);
        let migrated = deserialize_config_checked(&v2).expect("v0x02 must migrate");
        assert_lengths_are_in_bounds(&migrated);

        let mut blob = [0u8; MAX_BLOB_LEN];
        let n = serialize_config(&migrated, &mut blob);
        let reloaded = deserialize_config_checked(&blob[..n]).expect("re-save must reload");
        assert_eq!(reloaded.contact_count, 1);
        assert_eq!(&reloaded.contacts[0].display_name[..3], b"Bob");
        assert_lengths_are_in_bounds(&reloaded);
    }
}
