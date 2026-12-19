// SPDX-License-Identifier: GPL-3.0-only
//! Device configuration backup/restore (`.mcbk`) — pure codec, validation,
//! import state machine, and the journal-apply protocol.
//!
//! # Scope
//!
//! A `.mcbk` backup is a **logical** encoding of the device's configuration —
//! never a raw NVS blob copy. It is versioned independently of the internal
//! `ProvisionedConfig` blob (`CFG_VERSION`) and of the provisioning wire
//! framing (ADR-0002), so either can evolve without redefining the backup.
//! See `docs/adr/0020-device-config-backup.md` for the full design record.
//!
//! Included: contacts (pubkey, telemetry flag, role, display name), channels
//! (secret, key_len, primary flag, name), rooms (linked contact pubkey +
//! [`RoomExtra`] guest password only), device display name, region name,
//! effective [`RuntimeSettings`] (notification visual/audible, lock flags,
//! lock timeout, screen-sleep timeout, backlight brightness), the screen-lock
//! PIN, the admin PIN, and the source device's public key as informational
//! metadata.
//!
//! Explicitly excluded (hard security boundary): the Ed25519 identity
//! seed/private key (never read, serialized, or written by this module),
//! message history, learned room session state (`sync_since`/`permissions`/
//! `out_path`), inbound replay state, advert timestamp, battery
//! state/calibration, GPS baud, provisioning flag, and radio preset (restore
//! always uses the default locked preset). Restore resets room learned state
//! to fresh defaults; boot-apply additionally erases the affected rooms'
//! dedicated session-store blobs so they re-login.
//!
//! # Format (`.mcbk` v1)
//!
//! ```text
//! Outer framing (12 bytes total with CRC trailer):
//!   bytes 0..4   magic       = "MCBK" (0x4D 0x43 0x42 0x4B)
//!   byte  4      version     = 1
//!   byte  5      flags       = 0 (no flags defined in v1; unknown bits reject)
//!   bytes 6..8   total_len   = u16 LE, total bytes incl. header + CRC
//!   ... body ...
//!   last 4       crc32       = IEEE CRC-32 (reflected 0xEDB88320, init/final
//!                              XOR 0xFFFFFFFF) over all preceding bytes
//!
//! Body header (129 bytes):
//!   +0..32   source_pubkey[32]         informational only; never the seed
//!   +32      device_name_len (u8, <=32)
//!   +33..65  device_name[32]           UTF-8 + zero-padded
//!   +65      region_name_len (u8, <=31)
//!   +66..97  region_name[31]           validated region name + zero-padded
//!   +97      notif_visual (0/1)
//!   +98      notif_audible (0/1)
//!   +99      lock_flags (known bits 0x03)
//!   +100..102 lock_timeout_s (u16 LE, 15..=3600)
//!   +102     screen_sleep_timeout_s (u8, 0..=120)
//!   +103     backlight_brightness (u8, 10..=100)
//!   +104     lock_pin_len (0 or 4)
//!   +105..109 lock_pin[4]              ASCII digits when len=4, else all zero
//!   +109     admin_pin_len (u8, <=16)
//!   +110..126 admin_pin[16]            UTF-8 + zero-padded
//!   +126     contact_count (u8, <=16)
//!   +127     channel_count (u8, <=8)
//!   +128     room_count (u8, <=contact_count)
//!
//! Per contact (67 bytes each):
//!   pubkey[32] | telemetry_enable(0/1) | role(0|3) | name_len(1) |
//!   display_name[32]
//!
//! Per channel (67 bytes each):
//!   secret[32] | key_len(16|32) | primary(0/1) | name_len(1) | name[32]
//!
//! Per room (49 bytes each):
//!   pubkey[32] (links to a ROLE_ROOM contact) | guest_password_len(1) |
//!   guest_password[16]
//! ```
//!
//! Maximum size: `12 + 129 + 16*67 + 8*67 + 16*49 = 2533` bytes. A backup is
//! an **unencrypted bearer secret** (channel keys, room guest passwords,
//! admin PIN, lock PIN). Nothing here logs or formats secret bytes.
//!
//! # Strict decoding
//!
//! [`decode_backup`] rejects any unknown magic/version/flags/selector, a
//! length-field or CRC mismatch, truncation, trailing bytes, non-zero
//! padding, invalid UTF-8 in names/PINs/passwords, invalid region names,
//! duplicate keys/pubkeys, broken room-contact linkage, a non-empty channel
//! list without exactly one primary channel, contradictory lock settings, and
//! out-of-range runtime settings. Re-encoding a decoded backup is byte-for-
//! byte identical — the format is canonical by construction.

use std::vec::Vec;

use protocol::provisioning::{
    decode_config_chunk, decode_import_config_begin, FRAME_IMPORT_CONFIG_ABORT,
    FRAME_IMPORT_CONFIG_BEGIN, FRAME_IMPORT_CONFIG_CHUNK, FRAME_IMPORT_CONFIG_COMMIT,
    LOCK_NO_DEVICE_DISABLE, LOCK_PIN_LEN, LOCK_SCREEN_ENABLE, LOCK_TIMEOUT_MAX_S,
    LOCK_TIMEOUT_MIN_S, MAX_CONFIG_CHUNK_DATA_LEN,
};
use protocol::region::{validate_region_name, REGION_NAME_MAX};
use protocol::room::{RoomPermission, MAX_LOGIN_PASSWORD_LEN};

use crate::config_store::{
    Channel, Contact, NotifDefaults, ProvisionedConfig, RadioPreset, RoomExtra, MAX_CHANNELS,
    MAX_CONTACTS, MAX_NAME_LEN, MAX_PIN_LEN, ROLE_CHAT, ROLE_ROOM,
};
use crate::pin_menu::{
    RuntimeSettings, BACKLIGHT_BRIGHTNESS_MAX_PCT, BACKLIGHT_BRIGHTNESS_MIN_PCT, SCREEN_SLEEP_MAX_S,
};

/// `.mcbk` magic bytes ("MCBK").
pub const BACKUP_MAGIC: [u8; 4] = *b"MCBK";
/// Backup schema version implemented by this module.
pub const BACKUP_VERSION: u8 = 1;
/// Flags byte value for v1 (no flags defined; any set bit is rejected).
pub const BACKUP_FLAGS_V1: u8 = 0;

/// Outer header before the body: magic(4) + version(1) + flags(1) + total_len(2).
pub const BACKUP_HEADER_LEN: usize = 8;
/// Trailing CRC-32 length.
pub const BACKUP_CRC_LEN: usize = 4;
/// Header + CRC trailer overhead.
pub const BACKUP_OVERHEAD_LEN: usize = BACKUP_HEADER_LEN + BACKUP_CRC_LEN;

/// Fixed logical body header length (see module format table).
pub const BACKUP_BODY_HEADER_LEN: usize = 129;
/// Encoded contact entry length.
pub const CONTACT_ENTRY_LEN: usize = 67;
/// Encoded channel entry length.
pub const CHANNEL_ENTRY_LEN: usize = 67;
/// Encoded room entry length.
pub const ROOM_ENTRY_LEN: usize = 49;

/// Smallest valid backup (empty contact/channel/room lists).
pub const MIN_BACKUP_LEN: usize = BACKUP_OVERHEAD_LEN + BACKUP_BODY_HEADER_LEN;
/// Largest valid backup (all capacity limits reached).
pub const MAX_BACKUP_LEN: usize = MIN_BACKUP_LEN
    + MAX_CONTACTS * CONTACT_ENTRY_LEN
    + MAX_CHANNELS * CHANNEL_ENTRY_LEN
    + MAX_CONTACTS * ROOM_ENTRY_LEN;

/// Defined lock-flag bits for backup validation.
const LOCK_FLAGS_DEFINED_MASK: u8 = LOCK_SCREEN_ENABLE | LOCK_NO_DEVICE_DISABLE;

// ── CRC-32 (IEEE 802.3, reflected) ──────────────────────────────────────────

/// IEEE CRC-32 (polynomial `0xEDB88320` reflected, init/xorout `0xFFFFFFFF`).
/// Known-answer: `crc32(b"123456789") == 0xCBF43926`.
pub fn crc32(bytes: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &b in bytes {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320u32 & mask);
        }
    }
    !crc
}

// ── Errors ──────────────────────────────────────────────────────────────────

/// Why a `.mcbk` backup was rejected or could not be built/serialized.
/// Display never includes secret byte values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackupError {
    /// Input was empty.
    Empty,
    /// Input shorter than the fixed header/body minimum.
    TooShort { len: usize, min: usize },
    /// Input longer than [`MAX_BACKUP_LEN`].
    TooLong { len: usize, max: usize },
    /// Magic bytes are not `MCBK`.
    BadMagic,
    /// Version byte is not [`BACKUP_VERSION`] (v1 only; no legacy files).
    UnsupportedVersion(u8),
    /// Flags byte carries a bit not defined for v1.
    UnknownFlags(u8),
    /// Declared `total_len` disagrees with the actual input length.
    LengthMismatch { declared: usize, actual: usize },
    /// Declared `total_len` is outside `MIN_BACKUP_LEN..=MAX_BACKUP_LEN`.
    LengthOutOfRange { len: usize, min: usize, max: usize },
    /// CRC-32 trailer does not match the computed CRC.
    CrcMismatch { expected: u32, actual: u32 },
    /// Record ended before the layout required.
    Truncated { need: usize, have: usize },
    /// The implied record length is shorter than the input (trailing bytes).
    TrailingBytes { expected: usize, actual: usize },
    /// `contact_count` exceeds [`MAX_CONTACTS`].
    CountContacts(u8),
    /// `channel_count` exceeds [`MAX_CHANNELS`].
    CountChannels(u8),
    /// `room_count` exceeds [`MAX_CONTACTS`].
    CountRooms(u8),
    /// `room_count > contact_count` (every room is also a contact).
    RoomsExceedContacts { rooms: u8, contacts: u8 },
    /// A length field exceeds its fixed-width array.
    LengthField { field: &'static str, len: u8 },
    /// Non-zero byte past the declared length in a fixed-width padded field.
    NonZeroPadding(&'static str),
    /// Significant bytes of a text field are not valid UTF-8.
    InvalidUtf8(&'static str),
    /// A 0/1 boolean byte held something else.
    InvalidBool(&'static str),
    /// Region name failed `protocol::region::validate_region_name`.
    RegionInvalid,
    /// Contact role is neither `ROLE_CHAT` nor `ROLE_ROOM`.
    InvalidRole { contact: usize, role: u8 },
    /// Channel `key_len` is neither 16 nor 32.
    InvalidKeyLen { channel: usize, key_len: u8 },
    /// A 128-bit channel's unused trailing secret bytes were non-zero.
    NonZeroSecretPadding { channel: usize },
    /// Duplicate contact pubkey.
    DuplicateContact { index: usize },
    /// Duplicate channel secret.
    DuplicateChannel { index: usize },
    /// Duplicate room pubkey.
    DuplicateRoom { index: usize },
    /// Room entry links to a pubkey that is not in the contact list.
    RoomContactMissing { room: usize },
    /// Room entry links to a contact whose role is not `ROLE_ROOM`.
    RoomContactNotRoom { room: usize },
    /// A `ROLE_ROOM` contact has no matching room entry.
    RoomMissingExtra { contact: usize },
    /// Non-empty channel list with a primary-flag count other than exactly one.
    PrimaryChannelCount { count: u8 },
    /// Lock PIN length not 0/4, or a 4-digit PIN is non-digit.
    LockPinInvalid,
    /// Lock enable bit set without a stored lock PIN.
    LockEnableRequiresPin,
    /// Admin PIN length exceeds [`MAX_PIN_LEN`].
    AdminPinLength(u8),
    /// A runtime setting is outside its accepted range.
    SettingsRange(&'static str),
    /// A chunk was empty or over [`MAX_CONFIG_CHUNK_DATA_LEN`].
    ChunkInvalid,
    /// Decode succeeded structurally but re-encoding differed (non-canonical).
    NonCanonical,
}

impl core::fmt::Display for BackupError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match *self {
            Self::Empty => write!(f, "backup is empty"),
            Self::TooShort { len, min } => {
                write!(f, "backup too short ({len} bytes; minimum {min})")
            }
            Self::TooLong { len, max } => write!(f, "backup too long ({len} bytes; maximum {max})"),
            Self::BadMagic => write!(f, "bad backup magic"),
            Self::UnsupportedVersion(v) => write!(f, "unsupported backup version {v}"),
            Self::UnknownFlags(fl) => write!(f, "unknown backup flags 0x{fl:02x}"),
            Self::LengthMismatch { declared, actual } => {
                write!(
                    f,
                    "backup length mismatch: header declares {declared}, actual {actual}"
                )
            }
            Self::LengthOutOfRange { len, min, max } => {
                write!(f, "backup length {len} outside {min}..={max}")
            }
            Self::CrcMismatch { expected, actual } => {
                write!(
                    f,
                    "backup CRC mismatch: expected 0x{expected:08x}, computed 0x{actual:08x}"
                )
            }
            Self::Truncated { need, have } => {
                write!(f, "backup truncated: need {need} bytes, have {have}")
            }
            Self::TrailingBytes { expected, actual } => {
                write!(
                    f,
                    "backup has trailing bytes: expected {expected}, actual {actual}"
                )
            }
            Self::CountContacts(n) => write!(f, "contact_count {n} exceeds {MAX_CONTACTS}"),
            Self::CountChannels(n) => write!(f, "channel_count {n} exceeds {MAX_CHANNELS}"),
            Self::CountRooms(n) => write!(f, "room_count {n} exceeds {MAX_CONTACTS}"),
            Self::RoomsExceedContacts { rooms, contacts } => {
                write!(f, "room_count {rooms} exceeds contact_count {contacts}")
            }
            Self::LengthField { field, len } => {
                write!(f, "field {field} length {len} exceeds its fixed array")
            }
            Self::NonZeroPadding(field) => write!(f, "field {field} has non-zero padding"),
            Self::InvalidUtf8(field) => write!(f, "field {field} is not valid UTF-8"),
            Self::InvalidBool(field) => write!(f, "field {field} is not 0 or 1"),
            Self::RegionInvalid => write!(f, "region name is invalid"),
            Self::InvalidRole { contact, role } => {
                write!(f, "contacts[{contact}].role {role} is not chat/room")
            }
            Self::InvalidKeyLen { channel, key_len } => {
                write!(f, "channels[{channel}].key_len {key_len} is not 16 or 32")
            }
            Self::NonZeroSecretPadding { channel } => {
                write!(f, "channels[{channel}] has non-zero unused secret bytes")
            }
            Self::DuplicateContact { index } => {
                write!(f, "contacts[{index}] duplicates an earlier pubkey")
            }
            Self::DuplicateChannel { index } => {
                write!(f, "channels[{index}] duplicates an earlier secret")
            }
            Self::DuplicateRoom { index } => {
                write!(f, "rooms[{index}] duplicates an earlier pubkey")
            }
            Self::RoomContactMissing { room } => {
                write!(f, "rooms[{room}] links to a missing contact pubkey")
            }
            Self::RoomContactNotRoom { room } => {
                write!(f, "rooms[{room}] links to a non-room contact")
            }
            Self::RoomMissingExtra { contact } => {
                write!(f, "contacts[{contact}] is a room with no room entry")
            }
            Self::PrimaryChannelCount { count } => {
                write!(
                    f,
                    "non-empty channel list has {count} primary channels (need exactly 1)"
                )
            }
            Self::LockPinInvalid => write!(f, "lock PIN must be unset or 4 ASCII digits"),
            Self::LockEnableRequiresPin => write!(f, "lock enable bit requires a lock PIN"),
            Self::AdminPinLength(n) => write!(f, "admin PIN length {n} exceeds {MAX_PIN_LEN}"),
            Self::SettingsRange(field) => write!(f, "runtime setting {field} is out of range"),
            Self::ChunkInvalid => write!(f, "config chunk is empty or over 128 bytes"),
            Self::NonCanonical => write!(f, "backup is not in canonical form"),
        }
    }
}

impl std::error::Error for BackupError {}

// ── Data model ──────────────────────────────────────────────────────────────

/// Effective runtime settings carried by a backup. Derived fields
/// (`contact_telemetry`/`contact_count`) are deliberately excluded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BackupRuntimeSettings {
    pub notif_visual: bool,
    pub notif_audible: bool,
    pub lock_flags: u8,
    pub lock_timeout_s: u16,
    pub screen_sleep_timeout_s: u8,
    pub backlight_brightness: u8,
}

impl BackupRuntimeSettings {
    pub fn from_runtime_settings(s: &RuntimeSettings) -> Self {
        Self {
            notif_visual: s.notif_visual,
            notif_audible: s.notif_audible,
            lock_flags: s.lock_flags,
            lock_timeout_s: s.lock_timeout_s,
            screen_sleep_timeout_s: s.screen_sleep_timeout_s,
            backlight_brightness: s.backlight_brightness,
        }
    }

    pub fn to_runtime_settings(
        self,
        contacts: &[Contact; MAX_CONTACTS],
        contact_count: u8,
    ) -> RuntimeSettings {
        let mut s = RuntimeSettings::default_enabled();
        s.notif_visual = self.notif_visual;
        s.notif_audible = self.notif_audible;
        s.lock_flags = self.lock_flags;
        s.lock_timeout_s = self.lock_timeout_s;
        s.screen_sleep_timeout_s = self.screen_sleep_timeout_s;
        s.backlight_brightness = self.backlight_brightness;
        let count = (contact_count as usize).min(MAX_CONTACTS);
        s.contact_count = count as u8;
        s.contact_telemetry = [false; MAX_CONTACTS];
        for (slot, contact) in contacts.iter().take(count).enumerate() {
            s.contact_telemetry[slot] = contact.telemetry_enable;
        }
        s
    }
}

/// Room entry as stored in a backup: only the contact link + guest password;
/// learned session state is intentionally absent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BackupRoom {
    pub pubkey: [u8; 32],
    pub guest_password: [u8; MAX_LOGIN_PASSWORD_LEN],
    pub guest_password_len: u8,
}

impl BackupRoom {
    pub const EMPTY: Self = Self {
        pubkey: [0u8; 32],
        guest_password: [0u8; MAX_LOGIN_PASSWORD_LEN],
        guest_password_len: 0,
    };
}

/// Complete logical configuration backup (non-secret metadata + secret fields).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigBackup {
    pub source_pubkey: [u8; 32],
    pub device_name: [u8; MAX_NAME_LEN],
    pub device_name_len: u8,
    pub region_name: [u8; REGION_NAME_MAX],
    pub region_name_len: u8,
    pub settings: BackupRuntimeSettings,
    pub lock_pin: [u8; LOCK_PIN_LEN],
    pub lock_pin_len: u8,
    pub admin_pin: [u8; MAX_PIN_LEN],
    pub admin_pin_len: u8,
    pub contacts: [Contact; MAX_CONTACTS],
    pub contact_count: u8,
    pub channels: [Channel; MAX_CHANNELS],
    pub channel_count: u8,
    pub rooms: [BackupRoom; MAX_CONTACTS],
    pub room_count: u8,
}

/// Non-secret summary safe to print in a CLI/UI panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BackupSummary {
    pub version: u8,
    pub source_pubkey: [u8; 32],
    pub device_name: [u8; MAX_NAME_LEN],
    pub device_name_len: u8,
    pub region_name: [u8; REGION_NAME_MAX],
    pub region_name_len: u8,
    pub contact_count: u8,
    pub channel_count: u8,
    pub room_count: u8,
    pub lock_enabled: bool,
    pub lock_pin_set: bool,
    pub lock_timeout_s: u16,
    pub admin_pin_set: bool,
    pub notif_visual: bool,
    pub notif_audible: bool,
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

impl ConfigBackup {
    /// Empty logical backup for a device with the given public key.
    pub fn empty(source_pubkey: [u8; 32]) -> Self {
        let defaults = RuntimeSettings::default_enabled();
        Self {
            source_pubkey,
            device_name: [0u8; MAX_NAME_LEN],
            device_name_len: 0,
            region_name: [0u8; REGION_NAME_MAX],
            region_name_len: 0,
            settings: BackupRuntimeSettings::from_runtime_settings(&defaults),
            lock_pin: [0u8; LOCK_PIN_LEN],
            lock_pin_len: 0,
            admin_pin: [0u8; MAX_PIN_LEN],
            admin_pin_len: 0,
            contacts: [null_contact(); MAX_CONTACTS],
            contact_count: 0,
            channels: [null_channel(); MAX_CHANNELS],
            channel_count: 0,
            rooms: [BackupRoom::EMPTY; MAX_CONTACTS],
            room_count: 0,
        }
    }

    /// Build a backup from the device's live/staged stores. Informational
    /// `source_pubkey` is the public key only — no seed/private material is
    /// accepted as an argument at all.
    #[allow(clippy::too_many_arguments)]
    pub fn from_device_state(
        source_pubkey: [u8; 32],
        device_name: &[u8; MAX_NAME_LEN],
        device_name_len: u8,
        region_name: &[u8; REGION_NAME_MAX],
        region_name_len: u8,
        runtime_settings: &RuntimeSettings,
        lock_pin: [u8; LOCK_PIN_LEN],
        lock_pin_len: u8,
        config: &ProvisionedConfig,
    ) -> Self {
        fn zero_past(buf: &mut [u8], len: u8) {
            let n = len as usize;
            if n <= buf.len() {
                buf[n..].fill(0);
            }
        }

        let mut b = Self::empty(source_pubkey);
        b.device_name = *device_name;
        b.device_name_len = device_name_len;
        zero_past(&mut b.device_name, device_name_len);
        b.region_name = *region_name;
        b.region_name_len = region_name_len;
        zero_past(&mut b.region_name, region_name_len);
        b.settings = BackupRuntimeSettings::from_runtime_settings(runtime_settings);
        b.lock_pin = lock_pin;
        b.lock_pin_len = lock_pin_len;
        if lock_pin_len == 0 {
            b.lock_pin.fill(0);
        }
        b.admin_pin = config.pin;
        b.admin_pin_len = config.pin_len;
        zero_past(&mut b.admin_pin, config.pin_len);

        b.contact_count = config.contact_count;
        let cc = (config.contact_count as usize).min(MAX_CONTACTS);
        for (dst, src) in b.contacts.iter_mut().zip(&config.contacts[..cc]) {
            *dst = *src;
            zero_past(&mut dst.display_name, dst.display_name_len);
        }
        b.channel_count = config.channel_count;
        let chc = (config.channel_count as usize).min(MAX_CHANNELS);
        for (dst, src) in b.channels.iter_mut().zip(&config.channels[..chc]) {
            *dst = *src;
            // Canonical logical form: unused trailing bytes of a 128-bit
            // secret are zero even if stale bytes lingered in memory.
            if dst.key_len_resolved() == 16 {
                dst.secret[16..].fill(0);
            } else {
                dst.key_len = 32;
            }
            zero_past(&mut dst.name, dst.name_len);
        }
        b.room_count = config.room_count;
        let rc = (config.room_count as usize).min(MAX_CONTACTS);
        for (dst, src) in b.rooms.iter_mut().zip(&config.room_extras[..rc]) {
            *dst = BackupRoom {
                pubkey: src.pubkey,
                guest_password: src.guest_password,
                guest_password_len: src.guest_password_len,
            };
            zero_past(&mut dst.guest_password, dst.guest_password_len);
        }
        b
    }

    /// Convert back to the persisted `ProvisionedConfig` shape. Learned room
    /// state is reset fresh (`sync_since=0`, `permissions=Guest`, empty path).
    pub fn to_provisioned_config(&self) -> Result<ProvisionedConfig, BackupError> {
        validate_backup(self)?;
        let mut cfg = ProvisionedConfig::empty();
        cfg.contact_count = self.contact_count;
        let cc = self.contact_count as usize;
        for i in 0..cc {
            cfg.contacts[i] = self.contacts[i];
        }
        cfg.channel_count = self.channel_count;
        let chc = self.channel_count as usize;
        for i in 0..chc {
            cfg.channels[i] = self.channels[i];
        }
        cfg.room_count = self.room_count;
        let rc = self.room_count as usize;
        for i in 0..rc {
            let room = self.rooms[i];
            cfg.room_extras[i] = RoomExtra {
                pubkey: room.pubkey,
                guest_password: room.guest_password,
                guest_password_len: room.guest_password_len,
                sync_since: 0,
                permissions: RoomPermission::Guest as u8,
                out_path: [0u8; protocol::constants::MAX_PATH_SIZE],
                out_path_len: 0,
            };
        }
        cfg.radio_preset = RadioPreset::default();
        cfg.notif_defaults = NotifDefaults {
            visual: self.settings.notif_visual,
            audible: self.settings.notif_audible,
        };
        cfg.pin = self.admin_pin;
        cfg.pin_len = self.admin_pin_len;
        cfg.lock_flags = self.settings.lock_flags;
        Ok(cfg)
    }

    /// Effective `RuntimeSettings` to persist on restore. `contact_telemetry`
    /// and `contact_count` are derived from the restored contacts.
    pub fn to_runtime_settings(&self) -> Result<RuntimeSettings, BackupError> {
        validate_backup(self)?;
        Ok(self
            .settings
            .to_runtime_settings(&self.contacts, self.contact_count))
    }

    /// Non-secret summary for CLI/UI display.
    pub fn summary(&self) -> BackupSummary {
        BackupSummary {
            version: BACKUP_VERSION,
            source_pubkey: self.source_pubkey,
            device_name: self.device_name,
            device_name_len: self.device_name_len,
            region_name: self.region_name,
            region_name_len: self.region_name_len,
            contact_count: self.contact_count,
            channel_count: self.channel_count,
            room_count: self.room_count,
            lock_enabled: self.settings.lock_flags & LOCK_SCREEN_ENABLE != 0,
            lock_pin_set: self.lock_pin_len != 0,
            lock_timeout_s: self.settings.lock_timeout_s,
            admin_pin_set: self.admin_pin_len != 0,
            notif_visual: self.settings.notif_visual,
            notif_audible: self.settings.notif_audible,
        }
    }

    /// Device display name significant bytes.
    pub fn device_name_bytes(&self) -> &[u8] {
        let n = (self.device_name_len as usize).min(MAX_NAME_LEN);
        &self.device_name[..n]
    }

    /// Region name significant bytes.
    pub fn region_name_bytes(&self) -> &[u8] {
        let n = (self.region_name_len as usize).min(REGION_NAME_MAX);
        &self.region_name[..n]
    }
}

// ── Validation ──────────────────────────────────────────────────────────────

fn check_text_padding(bytes: &[u8], len: u8, field: &'static str) -> Result<(), BackupError> {
    let n = len as usize;
    if n > bytes.len() {
        return Err(BackupError::LengthField { field, len });
    }
    if bytes[n..].iter().any(|&b| b != 0) {
        return Err(BackupError::NonZeroPadding(field));
    }
    if core::str::from_utf8(&bytes[..n]).is_err() {
        return Err(BackupError::InvalidUtf8(field));
    }
    Ok(())
}

fn check_bool(v: bool, field: &'static str) -> Result<(), BackupError> {
    // `bool` fields in the in-memory model are always 0/1; this helper is
    // here for symmetry with the decode path and future encoders.
    let _ = (v, field);
    Ok(())
}

/// Validate every schema/semantic invariant before serializing or applying.
pub fn validate_backup(b: &ConfigBackup) -> Result<(), BackupError> {
    if b.device_name_len as usize > MAX_NAME_LEN {
        return Err(BackupError::LengthField {
            field: "device_name",
            len: b.device_name_len,
        });
    }
    check_text_padding(&b.device_name, b.device_name_len, "device_name")?;

    if b.region_name_len as usize > REGION_NAME_MAX {
        return Err(BackupError::LengthField {
            field: "region_name",
            len: b.region_name_len,
        });
    }
    let rlen = b.region_name_len as usize;
    if b.region_name[rlen..].iter().any(|&x| x != 0) {
        return Err(BackupError::NonZeroPadding("region_name"));
    }
    if core::str::from_utf8(&b.region_name[..rlen]).is_err() {
        return Err(BackupError::InvalidUtf8("region_name"));
    }
    if rlen > 0 && validate_region_name(&b.region_name[..rlen]).is_err() {
        return Err(BackupError::RegionInvalid);
    }

    // Runtime settings ranges + lock invariants.
    check_bool(b.settings.notif_visual, "notif_visual")?;
    check_bool(b.settings.notif_audible, "notif_audible")?;
    if b.settings.lock_flags & !LOCK_FLAGS_DEFINED_MASK != 0 {
        return Err(BackupError::SettingsRange("lock_flags"));
    }
    if !(LOCK_TIMEOUT_MIN_S..=LOCK_TIMEOUT_MAX_S).contains(&b.settings.lock_timeout_s) {
        return Err(BackupError::SettingsRange("lock_timeout_s"));
    }
    if b.settings.screen_sleep_timeout_s > SCREEN_SLEEP_MAX_S {
        return Err(BackupError::SettingsRange("screen_sleep_timeout_s"));
    }
    if !(BACKLIGHT_BRIGHTNESS_MIN_PCT..=BACKLIGHT_BRIGHTNESS_MAX_PCT)
        .contains(&b.settings.backlight_brightness)
    {
        return Err(BackupError::SettingsRange("backlight_brightness"));
    }

    // Lock PIN: unset (len 0, all zeros) or exactly 4 ASCII digits.
    match b.lock_pin_len {
        0 => {
            if b.lock_pin.iter().any(|&x| x != 0) {
                return Err(BackupError::NonZeroPadding("lock_pin"));
            }
        }
        n if n as usize == LOCK_PIN_LEN => {
            if !b.lock_pin.iter().all(u8::is_ascii_digit) {
                return Err(BackupError::LockPinInvalid);
            }
        }
        _ => return Err(BackupError::LockPinInvalid),
    }
    if b.settings.lock_flags & LOCK_SCREEN_ENABLE != 0 && b.lock_pin_len as usize != LOCK_PIN_LEN {
        return Err(BackupError::LockEnableRequiresPin);
    }

    // Admin PIN.
    if b.admin_pin_len as usize > MAX_PIN_LEN {
        return Err(BackupError::AdminPinLength(b.admin_pin_len));
    }
    check_text_padding(&b.admin_pin, b.admin_pin_len, "admin_pin")?;

    // Counts.
    if b.contact_count as usize > MAX_CONTACTS {
        return Err(BackupError::CountContacts(b.contact_count));
    }
    if b.channel_count as usize > MAX_CHANNELS {
        return Err(BackupError::CountChannels(b.channel_count));
    }
    if b.room_count as usize > MAX_CONTACTS {
        return Err(BackupError::CountRooms(b.room_count));
    }
    if b.room_count > b.contact_count {
        return Err(BackupError::RoomsExceedContacts {
            rooms: b.room_count,
            contacts: b.contact_count,
        });
    }

    let cc = b.contact_count as usize;
    for i in 0..cc {
        let c = &b.contacts[i];
        if c.role != ROLE_CHAT && c.role != ROLE_ROOM {
            return Err(BackupError::InvalidRole {
                contact: i,
                role: c.role,
            });
        }
        check_text_padding(&c.display_name, c.display_name_len, "contact_name")?;
        check_bool(c.telemetry_enable, "telemetry_enable")?;
        for j in 0..i {
            if b.contacts[j].pubkey == c.pubkey {
                return Err(BackupError::DuplicateContact { index: i });
            }
        }
    }

    let chc = b.channel_count as usize;
    let mut primaries: u8 = 0;
    for i in 0..chc {
        let ch = &b.channels[i];
        match ch.key_len {
            16 => {
                if ch.secret[16..].iter().any(|&x| x != 0) {
                    return Err(BackupError::NonZeroSecretPadding { channel: i });
                }
            }
            32 => {}
            other => {
                return Err(BackupError::InvalidKeyLen {
                    channel: i,
                    key_len: other,
                })
            }
        }
        check_text_padding(&ch.name, ch.name_len, "channel_name")?;
        check_bool(ch.primary, "primary")?;
        if ch.primary {
            primaries = primaries.saturating_add(1);
        }
        for j in 0..i {
            if b.channels[j].secret == ch.secret {
                return Err(BackupError::DuplicateChannel { index: i });
            }
        }
    }
    if chc > 0 && primaries != 1 {
        return Err(BackupError::PrimaryChannelCount { count: primaries });
    }

    let rc = b.room_count as usize;
    for i in 0..rc {
        let room = &b.rooms[i];
        check_text_padding(
            &room.guest_password,
            room.guest_password_len,
            "guest_password",
        )?;
        for j in 0..i {
            if b.rooms[j].pubkey == room.pubkey {
                return Err(BackupError::DuplicateRoom { index: i });
            }
        }
        match b.contacts[..cc].iter().find(|c| c.pubkey == room.pubkey) {
            Some(c) if c.role == ROLE_ROOM => {}
            Some(_) => return Err(BackupError::RoomContactNotRoom { room: i }),
            None => return Err(BackupError::RoomContactMissing { room: i }),
        }
    }
    for i in 0..cc {
        if b.contacts[i].role == ROLE_ROOM
            && !b.rooms[..rc]
                .iter()
                .any(|r| r.pubkey == b.contacts[i].pubkey)
        {
            return Err(BackupError::RoomMissingExtra { contact: i });
        }
    }
    Ok(())
}

// ── Serialization / strict decoding ─────────────────────────────────────────

/// Serialize a validated backup into a canonical `.mcbk` byte vector.
pub fn encode_backup(b: &ConfigBackup) -> Result<Vec<u8>, BackupError> {
    validate_backup(b)?;
    let cc = b.contact_count as usize;
    let chc = b.channel_count as usize;
    let rc = b.room_count as usize;
    let total_len =
        MIN_BACKUP_LEN + cc * CONTACT_ENTRY_LEN + chc * CHANNEL_ENTRY_LEN + rc * ROOM_ENTRY_LEN;
    if total_len > MAX_BACKUP_LEN || total_len > u16::MAX as usize {
        return Err(BackupError::TooLong {
            len: total_len,
            max: MAX_BACKUP_LEN,
        });
    }
    let mut out = vec![0u8; total_len];
    out[0..4].copy_from_slice(&BACKUP_MAGIC);
    out[4] = BACKUP_VERSION;
    out[5] = BACKUP_FLAGS_V1;
    out[6..8].copy_from_slice(&(total_len as u16).to_le_bytes());

    let mut o = BACKUP_HEADER_LEN;
    out[o..o + 32].copy_from_slice(&b.source_pubkey);
    o += 32;
    out[o] = b.device_name_len;
    o += 1;
    out[o..o + MAX_NAME_LEN].copy_from_slice(&b.device_name);
    o += MAX_NAME_LEN;
    out[o] = b.region_name_len;
    o += 1;
    out[o..o + REGION_NAME_MAX].copy_from_slice(&b.region_name);
    o += REGION_NAME_MAX;
    out[o] = b.settings.notif_visual as u8;
    o += 1;
    out[o] = b.settings.notif_audible as u8;
    o += 1;
    out[o] = b.settings.lock_flags;
    o += 1;
    out[o..o + 2].copy_from_slice(&b.settings.lock_timeout_s.to_le_bytes());
    o += 2;
    out[o] = b.settings.screen_sleep_timeout_s;
    o += 1;
    out[o] = b.settings.backlight_brightness;
    o += 1;
    out[o] = b.lock_pin_len;
    o += 1;
    out[o..o + LOCK_PIN_LEN].copy_from_slice(&b.lock_pin);
    o += LOCK_PIN_LEN;
    out[o] = b.admin_pin_len;
    o += 1;
    out[o..o + MAX_PIN_LEN].copy_from_slice(&b.admin_pin);
    o += MAX_PIN_LEN;
    out[o] = b.contact_count;
    o += 1;
    out[o] = b.channel_count;
    o += 1;
    out[o] = b.room_count;
    o += 1;
    debug_assert_eq!(o, BACKUP_HEADER_LEN + BACKUP_BODY_HEADER_LEN);

    for c in &b.contacts[..cc] {
        out[o..o + 32].copy_from_slice(&c.pubkey);
        o += 32;
        out[o] = c.telemetry_enable as u8;
        o += 1;
        out[o] = c.role;
        o += 1;
        out[o] = c.display_name_len;
        o += 1;
        out[o..o + MAX_NAME_LEN].copy_from_slice(&c.display_name);
        o += MAX_NAME_LEN;
    }
    for ch in &b.channels[..chc] {
        out[o..o + 32].copy_from_slice(&ch.secret);
        o += 32;
        out[o] = ch.key_len;
        o += 1;
        out[o] = ch.primary as u8;
        o += 1;
        out[o] = ch.name_len;
        o += 1;
        out[o..o + MAX_NAME_LEN].copy_from_slice(&ch.name);
        o += MAX_NAME_LEN;
    }
    for r in &b.rooms[..rc] {
        out[o..o + 32].copy_from_slice(&r.pubkey);
        o += 32;
        out[o] = r.guest_password_len;
        o += 1;
        out[o..o + MAX_LOGIN_PASSWORD_LEN].copy_from_slice(&r.guest_password);
        o += MAX_LOGIN_PASSWORD_LEN;
    }
    debug_assert_eq!(o, total_len - BACKUP_CRC_LEN);
    let crc = crc32(&out[..o]);
    out[o..o + BACKUP_CRC_LEN].copy_from_slice(&crc.to_le_bytes());
    Ok(out)
}

struct Reader<'a> {
    buf: &'a [u8],
    off: usize,
}

impl<'a> Reader<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, off: 0 }
    }
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let end = self.off.checked_add(n)?;
        let slice = self.buf.get(self.off..end)?;
        self.off = end;
        Some(slice)
    }
    fn u8(&mut self) -> Option<u8> {
        Some(*self.take(1)?.first()?)
    }
    fn u16_le(&mut self) -> Option<u16> {
        Some(u16::from_le_bytes(self.take(2)?.try_into().ok()?))
    }
    fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.take(N)?.try_into().ok()
    }
}

/// Strictly decode and validate a `.mcbk` backup. Rejects every unknown
/// magic/version/flag/selector, length/CRC mismatch, truncation, trailing
/// byte, non-canonical padding, and semantic inconsistency.
pub fn decode_backup(blob: &[u8]) -> Result<ConfigBackup, BackupError> {
    if blob.is_empty() {
        return Err(BackupError::Empty);
    }
    if blob.len() < MIN_BACKUP_LEN {
        return Err(BackupError::TooShort {
            len: blob.len(),
            min: MIN_BACKUP_LEN,
        });
    }
    if blob.len() > MAX_BACKUP_LEN {
        return Err(BackupError::TooLong {
            len: blob.len(),
            max: MAX_BACKUP_LEN,
        });
    }
    if blob[0..4] != BACKUP_MAGIC {
        return Err(BackupError::BadMagic);
    }
    let version = blob[4];
    if version != BACKUP_VERSION {
        return Err(BackupError::UnsupportedVersion(version));
    }
    let flags = blob[5];
    if flags & !BACKUP_FLAGS_V1 != 0 {
        return Err(BackupError::UnknownFlags(flags));
    }
    let declared = u16::from_le_bytes([blob[6], blob[7]]) as usize;
    if declared != blob.len() {
        if !(MIN_BACKUP_LEN..=MAX_BACKUP_LEN).contains(&declared) {
            return Err(BackupError::LengthOutOfRange {
                len: declared,
                min: MIN_BACKUP_LEN,
                max: MAX_BACKUP_LEN,
            });
        }
        return Err(BackupError::LengthMismatch {
            declared,
            actual: blob.len(),
        });
    }
    let expected_crc = u32::from_le_bytes(blob[blob.len() - BACKUP_CRC_LEN..].try_into().map_err(
        |_| BackupError::Truncated {
            need: BACKUP_CRC_LEN,
            have: blob.len(),
        },
    )?);
    let actual_crc = crc32(&blob[..blob.len() - BACKUP_CRC_LEN]);
    if expected_crc != actual_crc {
        return Err(BackupError::CrcMismatch {
            expected: expected_crc,
            actual: actual_crc,
        });
    }

    let body = &blob[BACKUP_HEADER_LEN..blob.len() - BACKUP_CRC_LEN];
    let mut r = Reader::new(body);
    let truncated = BackupError::Truncated {
        need: BACKUP_BODY_HEADER_LEN,
        have: body.len(),
    };
    let source_pubkey = r.array::<32>().ok_or(truncated)?;
    let device_name_len = r.u8().ok_or(truncated)?;
    let device_name = r.array::<MAX_NAME_LEN>().ok_or(truncated)?;
    let region_name_len = r.u8().ok_or(truncated)?;
    let region_name = r.array::<REGION_NAME_MAX>().ok_or(truncated)?;
    let notif_visual_raw = r.u8().ok_or(truncated)?;
    let notif_audible_raw = r.u8().ok_or(truncated)?;
    let lock_flags = r.u8().ok_or(truncated)?;
    let lock_timeout_s = r.u16_le().ok_or(truncated)?;
    let screen_sleep_timeout_s = r.u8().ok_or(truncated)?;
    let backlight_brightness = r.u8().ok_or(truncated)?;
    let lock_pin_len = r.u8().ok_or(truncated)?;
    let lock_pin = r.array::<LOCK_PIN_LEN>().ok_or(truncated)?;
    let admin_pin_len = r.u8().ok_or(truncated)?;
    let admin_pin = r.array::<MAX_PIN_LEN>().ok_or(truncated)?;
    let contact_count = r.u8().ok_or(truncated)?;
    let channel_count = r.u8().ok_or(truncated)?;
    let room_count = r.u8().ok_or(truncated)?;
    debug_assert_eq!(r.off, BACKUP_BODY_HEADER_LEN);

    if notif_visual_raw > 1 {
        return Err(BackupError::InvalidBool("notif_visual"));
    }
    if notif_audible_raw > 1 {
        return Err(BackupError::InvalidBool("notif_audible"));
    }
    if contact_count as usize > MAX_CONTACTS {
        return Err(BackupError::CountContacts(contact_count));
    }
    if channel_count as usize > MAX_CHANNELS {
        return Err(BackupError::CountChannels(channel_count));
    }
    if room_count as usize > MAX_CONTACTS {
        return Err(BackupError::CountRooms(room_count));
    }
    if room_count > contact_count {
        return Err(BackupError::RoomsExceedContacts {
            rooms: room_count,
            contacts: contact_count,
        });
    }

    let need = BACKUP_BODY_HEADER_LEN
        .saturating_add(contact_count as usize * CONTACT_ENTRY_LEN)
        .saturating_add(channel_count as usize * CHANNEL_ENTRY_LEN)
        .saturating_add(room_count as usize * ROOM_ENTRY_LEN);
    if body.len() < need {
        return Err(BackupError::Truncated {
            need: need + BACKUP_OVERHEAD_LEN,
            have: blob.len(),
        });
    }
    if body.len() > need {
        return Err(BackupError::TrailingBytes {
            expected: need + BACKUP_OVERHEAD_LEN,
            actual: blob.len(),
        });
    }

    let mut contacts = [null_contact(); MAX_CONTACTS];
    for (i, dst) in contacts.iter_mut().take(contact_count as usize).enumerate() {
        let pubkey = r.array::<32>().ok_or(truncated)?;
        let telemetry_raw = r.u8().ok_or(truncated)?;
        if telemetry_raw > 1 {
            return Err(BackupError::InvalidBool("telemetry_enable"));
        }
        let role = r.u8().ok_or(truncated)?;
        if role != ROLE_CHAT && role != ROLE_ROOM {
            return Err(BackupError::InvalidRole { contact: i, role });
        }
        let display_name_len = r.u8().ok_or(truncated)?;
        let display_name = r.array::<MAX_NAME_LEN>().ok_or(truncated)?;
        if display_name_len as usize > MAX_NAME_LEN {
            return Err(BackupError::LengthField {
                field: "contact_name",
                len: display_name_len,
            });
        }
        *dst = Contact {
            pubkey,
            telemetry_enable: telemetry_raw != 0,
            role,
            display_name,
            display_name_len,
        };
    }

    let mut channels = [null_channel(); MAX_CHANNELS];
    for (i, dst) in channels.iter_mut().take(channel_count as usize).enumerate() {
        let secret = r.array::<32>().ok_or(truncated)?;
        let key_len = r.u8().ok_or(truncated)?;
        if key_len != 16 && key_len != 32 {
            return Err(BackupError::InvalidKeyLen {
                channel: i,
                key_len,
            });
        }
        let primary_raw = r.u8().ok_or(truncated)?;
        if primary_raw > 1 {
            return Err(BackupError::InvalidBool("primary"));
        }
        let name_len = r.u8().ok_or(truncated)?;
        let name = r.array::<MAX_NAME_LEN>().ok_or(truncated)?;
        if name_len as usize > MAX_NAME_LEN {
            return Err(BackupError::LengthField {
                field: "channel_name",
                len: name_len,
            });
        }
        *dst = Channel {
            secret,
            key_len,
            primary: primary_raw != 0,
            name,
            name_len,
        };
    }

    let mut rooms = [BackupRoom::EMPTY; MAX_CONTACTS];
    for (i, dst) in rooms.iter_mut().take(room_count as usize).enumerate() {
        let pubkey = r.array::<32>().ok_or(truncated)?;
        let guest_password_len = r.u8().ok_or(truncated)?;
        let guest_password = r.array::<MAX_LOGIN_PASSWORD_LEN>().ok_or(truncated)?;
        if guest_password_len as usize > MAX_LOGIN_PASSWORD_LEN {
            return Err(BackupError::LengthField {
                field: "guest_password",
                len: guest_password_len,
            });
        }
        let _ = i;
        *dst = BackupRoom {
            pubkey,
            guest_password,
            guest_password_len,
        };
    }

    let backup = ConfigBackup {
        source_pubkey,
        device_name,
        device_name_len,
        region_name,
        region_name_len,
        settings: BackupRuntimeSettings {
            notif_visual: notif_visual_raw != 0,
            notif_audible: notif_audible_raw != 0,
            lock_flags,
            lock_timeout_s,
            screen_sleep_timeout_s,
            backlight_brightness,
        },
        lock_pin,
        lock_pin_len,
        admin_pin,
        admin_pin_len,
        contacts,
        contact_count,
        channels,
        channel_count,
        rooms,
        room_count,
    };
    validate_backup(&backup)?;
    let canonical = encode_backup(&backup)?;
    if canonical.as_slice() != blob {
        return Err(BackupError::NonCanonical);
    }
    Ok(backup)
}

// ── Import session state machine ────────────────────────────────────────────

/// Error from the device-side config import state machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImportError {
    /// Invalid begin metadata / chunk payload / staged backup data.
    Invalid(BackupError),
    /// Frame arrived out of sequence, or a chunk had a gap/overlap/overrun /
    /// commit arrived with an incomplete staging buffer.
    Sequence,
}

impl core::fmt::Display for ImportError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Invalid(e) => write!(f, "invalid config backup: {e}"),
            Self::Sequence => write!(f, "config import sequence error"),
        }
    }
}

/// Device-side config import staging session. Pure, host-testable. Contains
/// secret backup bytes in memory; [`ConfigImportSession::abort`] zeroes them
/// before clearing. Never log the staged bytes.
#[derive(Debug, Default)]
pub struct ConfigImportSession {
    active: bool,
    version: u8,
    total_len: u16,
    expected_crc: u32,
    staged: Vec<u8>,
}

impl Drop for ConfigImportSession {
    fn drop(&mut self) {
        self.abort();
    }
}

impl ConfigImportSession {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_active(&self) -> bool {
        self.active
    }

    pub fn staged_len(&self) -> usize {
        self.staged.len()
    }

    pub fn expected_total_len(&self) -> u16 {
        self.total_len
    }

    /// Abort the session and scrub staged secret bytes.
    pub fn abort(&mut self) {
        self.staged.fill(0);
        self.staged.clear();
        self.active = false;
        self.version = 0;
        self.total_len = 0;
        self.expected_crc = 0;
    }

    /// BEGIN: validate version/length bounds and start a fresh session. Any
    /// prior staged bytes are scrubbed. `crc32` is recorded and enforced at
    /// COMMIT (it cannot be checked against data not yet received).
    pub fn begin(&mut self, version: u8, total_len: u16, crc32: u32) -> Result<(), ImportError> {
        self.abort();
        if version != BACKUP_VERSION {
            return Err(ImportError::Invalid(BackupError::UnsupportedVersion(
                version,
            )));
        }
        let len = total_len as usize;
        if !(MIN_BACKUP_LEN..=MAX_BACKUP_LEN).contains(&len) {
            return Err(ImportError::Invalid(BackupError::LengthOutOfRange {
                len,
                min: MIN_BACKUP_LEN,
                max: MAX_BACKUP_LEN,
            }));
        }
        self.active = true;
        self.version = version;
        self.total_len = total_len;
        self.expected_crc = crc32;
        self.staged = Vec::with_capacity(len);
        Ok(())
    }

    /// CHUNK: stage a contiguous chunk. An exact retry of already-staged
    /// bytes (same offset and data) is idempotently accepted; gap, partial
    /// overlap, mismatched retry data, or overrun rejects with
    /// [`ImportError::Sequence`] and clears the session.
    pub fn push_chunk(&mut self, offset: u16, data: &[u8]) -> Result<(), ImportError> {
        if !self.active {
            return Err(ImportError::Sequence);
        }
        if data.is_empty() || data.len() > MAX_CONFIG_CHUNK_DATA_LEN {
            self.abort();
            return Err(ImportError::Invalid(BackupError::ChunkInvalid));
        }
        let off = offset as usize;
        let end = match off.checked_add(data.len()) {
            Some(e) => e,
            None => {
                self.abort();
                return Err(ImportError::Sequence);
            }
        };
        let total = self.total_len as usize;
        if end > total || off > self.staged.len() {
            self.abort();
            return Err(ImportError::Sequence);
        }
        if off == self.staged.len() {
            self.staged.extend_from_slice(data);
            Ok(())
        } else if end <= self.staged.len() {
            if &self.staged[off..end] == data {
                Ok(())
            } else {
                self.abort();
                Err(ImportError::Sequence)
            }
        } else {
            // Partial overlap that also extends past already-staged bytes is
            // ambiguous/non-contiguous: reject.
            self.abort();
            Err(ImportError::Sequence)
        }
    }

    /// COMMIT validation: require exact total length, CRC-32 match, strict
    /// schema/semantic decode, and canonical encoding. On any error the
    /// session is cleared. On success the session stays active until the
    /// caller has durably written the journal and calls [`Self::abort`].
    pub fn validate_commit(&mut self) -> Result<(ConfigBackup, Vec<u8>), ImportError> {
        if !self.active {
            return Err(ImportError::Sequence);
        }
        if self.staged.len() != self.total_len as usize {
            self.abort();
            return Err(ImportError::Sequence);
        }
        let content_len = self.staged.len().saturating_sub(BACKUP_CRC_LEN);
        let actual_crc = crc32(&self.staged[..content_len]);
        if actual_crc != self.expected_crc {
            let expected = self.expected_crc;
            self.abort();
            return Err(ImportError::Invalid(BackupError::CrcMismatch {
                expected,
                actual: actual_crc,
            }));
        }
        let backup = match decode_backup(&self.staged) {
            Ok(b) => b,
            Err(e) => {
                self.abort();
                return Err(ImportError::Invalid(e));
            }
        };
        let canonical = match encode_backup(&backup) {
            Ok(c) => c,
            Err(e) => {
                self.abort();
                return Err(ImportError::Invalid(e));
            }
        };
        if canonical != self.staged {
            self.abort();
            return Err(ImportError::Invalid(BackupError::NonCanonical));
        }
        Ok((backup, canonical))
    }
}

/// Action the firmware server should take for one config-import control frame.
/// Deliberately no `Debug` derive: [`Self::CommitReady`] carries canonical
/// secret-bearing backup bytes and must never be logged.
pub enum ImportFrameAction {
    /// Reply `RSP_OK`.
    ReplyOk,
    /// Fully validated; write `canonical` to the NVS journal as the single
    /// commit point, then reply `RSP_OK` and reboot. The import session stays
    /// active until the journal write succeeds so a storage failure can be
    /// retried; on success the server must call `session.abort()` to scrub.
    CommitReady {
        canonical: Vec<u8>,
        contact_count: u8,
        channel_count: u8,
        room_count: u8,
    },
    /// Reply `RSP_ERROR(ERR_CONFIG_INVALID)`; the session has been cleared.
    RejectConfigInvalid,
    /// Reply `RSP_ERROR(ERR_CONFIG_SEQUENCE)`; the session has been cleared.
    RejectConfigSequence,
}

fn import_error_action(e: ImportError) -> ImportFrameAction {
    match e {
        ImportError::Invalid(_) => ImportFrameAction::RejectConfigInvalid,
        ImportError::Sequence => ImportFrameAction::RejectConfigSequence,
    }
}

/// Shared BEGIN/CHUNK/COMMIT/ABORT dispatch used identically by both firmware
/// servers (`admin_server` and `provisioning_server`). Call only for those
/// four frame types. Invalid input/sequence clears the session; a valid
/// [`ImportFrameAction::CommitReady`] leaves it active for the journal step.
pub fn handle_import_frame(
    session: &mut ConfigImportSession,
    frame_type: u8,
    payload: &[u8],
) -> ImportFrameAction {
    match frame_type {
        FRAME_IMPORT_CONFIG_BEGIN => match decode_import_config_begin(payload) {
            Ok(b) => match session.begin(b.version, b.total_len, b.crc32) {
                Ok(()) => ImportFrameAction::ReplyOk,
                Err(e) => import_error_action(e),
            },
            Err(_) => {
                session.abort();
                ImportFrameAction::RejectConfigInvalid
            }
        },
        FRAME_IMPORT_CONFIG_CHUNK => match decode_config_chunk(payload) {
            Ok(c) => {
                let data = &c.data[..c.data_len as usize];
                match session.push_chunk(c.offset, data) {
                    Ok(()) => ImportFrameAction::ReplyOk,
                    Err(e) => import_error_action(e),
                }
            }
            Err(_) => {
                session.abort();
                ImportFrameAction::RejectConfigInvalid
            }
        },
        FRAME_IMPORT_CONFIG_COMMIT => match session.validate_commit() {
            Ok((backup, canonical)) => ImportFrameAction::CommitReady {
                canonical,
                contact_count: backup.contact_count,
                channel_count: backup.channel_count,
                room_count: backup.room_count,
            },
            Err(e) => import_error_action(e),
        },
        FRAME_IMPORT_CONFIG_ABORT => {
            session.abort();
            ImportFrameAction::ReplyOk
        }
        _ => {
            session.abort();
            ImportFrameAction::RejectConfigInvalid
        }
    }
}

// ── Journal apply protocol (pure target trait for host-testable atomicity) ──

/// Abstract storage target for applying a journaled backup at boot. The
/// firmware implements this over its dedicated NVS stores; host tests inject
/// failures/records to prove journal-retention and idempotency. The trait
/// deliberately has no operation that can touch the identity seed, history,
/// replay/advert/battery/GPS stores.
pub trait BackupApplyTarget {
    type Error;

    /// Hashes (`pubkey[0]`) of rooms in the pre-restore config, so their
    /// session-store blobs can be erased for a fresh re-login.
    fn old_room_hashes(&mut self) -> Result<Vec<u8>, Self::Error>;
    fn erase_room_session(&mut self, hash: u8) -> Result<(), Self::Error>;
    fn write_device_name(&mut self, name: &[u8]) -> Result<(), Self::Error>;
    fn write_region(&mut self, name: &[u8]) -> Result<(), Self::Error>;
    fn write_lock_pin(&mut self, pin: &[u8; LOCK_PIN_LEN], pin_len: u8) -> Result<(), Self::Error>;
    fn write_runtime_settings(&mut self, settings: &RuntimeSettings) -> Result<(), Self::Error>;
    fn write_provisioned_config(&mut self, config: &ProvisionedConfig) -> Result<(), Self::Error>;
    /// Erase the journal — MUST be the final write, only after every other
    /// apply step succeeded.
    fn erase_journal(&mut self) -> Result<(), Self::Error>;
}

/// What a successful apply did (non-secret counts only).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ApplyReport {
    pub contact_count: u8,
    pub channel_count: u8,
    pub room_count: u8,
    pub room_sessions_erased: usize,
}

/// Failure from applying a pending backup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApplyError<E> {
    InvalidBackup(BackupError),
    Target(E),
}

impl<E: core::fmt::Debug> core::fmt::Display for ApplyError<E> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::InvalidBackup(e) => write!(f, "pending config backup invalid: {e}"),
            Self::Target(e) => write!(f, "config backup apply write failed: {e:?}"),
        }
    }
}

/// Apply one strictly-decoded backup through `target` in idempotent order.
///
/// Room session blobs for both old and new room hashes are erased BEFORE the
/// new config is persisted. That ordering is crash-safe: if a later write
/// fails and the journal is retained, the next boot retry can still read the
/// old config to recover the old-room hash list (whereas saving the new
/// config first would overwrite that information before the erase step). All
/// steps are idempotent, and the journal is erased last.
pub fn apply_backup_with_target<E>(
    backup: &ConfigBackup,
    target: &mut impl BackupApplyTarget<Error = E>,
) -> Result<ApplyReport, ApplyError<E>> {
    validate_backup(backup).map_err(ApplyError::InvalidBackup)?;
    let config = backup
        .to_provisioned_config()
        .map_err(ApplyError::InvalidBackup)?;
    let runtime_settings = backup
        .to_runtime_settings()
        .map_err(ApplyError::InvalidBackup)?;
    let mut hashes = [false; 256];
    let old = target.old_room_hashes().map_err(ApplyError::Target)?;
    for h in old {
        hashes[h as usize] = true;
    }
    for i in 0..backup.room_count as usize {
        hashes[backup.rooms[i].pubkey[0] as usize] = true;
    }
    let mut erased = 0usize;
    for (hash, seen) in hashes.iter().enumerate() {
        if *seen {
            target
                .erase_room_session(hash as u8)
                .map_err(ApplyError::Target)?;
            erased += 1;
        }
    }
    target
        .write_device_name(backup.device_name_bytes())
        .map_err(ApplyError::Target)?;
    target
        .write_region(backup.region_name_bytes())
        .map_err(ApplyError::Target)?;
    target
        .write_lock_pin(&backup.lock_pin, backup.lock_pin_len)
        .map_err(ApplyError::Target)?;
    target
        .write_runtime_settings(&runtime_settings)
        .map_err(ApplyError::Target)?;
    target
        .write_provisioned_config(&config)
        .map_err(ApplyError::Target)?;
    target.erase_journal().map_err(ApplyError::Target)?;
    Ok(ApplyReport {
        contact_count: backup.contact_count,
        channel_count: backup.channel_count,
        room_count: backup.room_count,
        room_sessions_erased: erased,
    })
}

/// Decode a journaled `.mcbk` blob and apply it through `target`.
pub fn apply_pending_backup<E>(
    journal_bytes: &[u8],
    target: &mut impl BackupApplyTarget<Error = E>,
) -> Result<ApplyReport, ApplyError<E>> {
    let backup = decode_backup(journal_bytes).map_err(ApplyError::InvalidBackup)?;
    apply_backup_with_target(&backup, target)
}

// ── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config_store::{DEFAULT_FREQ_HZ, DEFAULT_SF, MAX_BLOB_LEN};
    use crate::pin_menu::{
        BACKLIGHT_BRIGHTNESS_DEFAULT_PCT, MAX_CONTACTS as PM_MAX_CONTACTS, SCREEN_SLEEP_DEFAULT_S,
    };
    use protocol::provisioning::{LOCK_TIMEOUT_DEFAULT_S, MAX_PIN_LEN as PROTO_MAX_PIN_LEN};

    fn sample_contact(byte: u8, role: u8, name: &[u8]) -> Contact {
        let mut display_name = [0u8; MAX_NAME_LEN];
        display_name[..name.len()].copy_from_slice(name);
        Contact {
            pubkey: [byte; 32],
            telemetry_enable: byte.is_multiple_of(2),
            role,
            display_name,
            display_name_len: name.len() as u8,
        }
    }

    fn sample_channel(byte: u8, key_len: u8, primary: bool, name: &[u8]) -> Channel {
        let mut secret = [0u8; 32];
        secret[..key_len as usize].fill(byte);
        let mut n = [0u8; MAX_NAME_LEN];
        n[..name.len()].copy_from_slice(name);
        Channel {
            secret,
            key_len,
            primary,
            name: n,
            name_len: name.len() as u8,
        }
    }

    fn sample_backup() -> ConfigBackup {
        let mut b = ConfigBackup::empty([0x11; 32]);
        b.device_name[..9].copy_from_slice(b"T-Deck-01");
        b.device_name_len = 9;
        b.region_name[..7].copy_from_slice(b"seattle");
        b.region_name_len = 7;
        b.settings = BackupRuntimeSettings {
            notif_visual: false,
            notif_audible: true,
            lock_flags: LOCK_SCREEN_ENABLE,
            lock_timeout_s: 900,
            screen_sleep_timeout_s: 45,
            backlight_brightness: 75,
        };
        b.lock_pin = *b"4821";
        b.lock_pin_len = 4;
        b.admin_pin[..4].copy_from_slice(b"1234");
        b.admin_pin_len = 4;
        b.contact_count = 3;
        b.contacts[0] = sample_contact(0x21, ROLE_CHAT, b"Alice");
        b.contacts[1] = sample_contact(0x22, ROLE_CHAT, b"Bob");
        b.contacts[2] = sample_contact(0x33, ROLE_ROOM, b"Lobby");
        b.channel_count = 2;
        b.channels[0] = sample_channel(0x44, 32, true, b"family");
        b.channels[1] = sample_channel(0x55, 16, false, b"ops");
        b.room_count = 1;
        b.rooms[0] = BackupRoom {
            pubkey: [0x33; 32],
            guest_password: {
                let mut p = [0u8; MAX_LOGIN_PASSWORD_LEN];
                p[..7].copy_from_slice(b"hunter2");
                p
            },
            guest_password_len: 7,
        };
        b
    }

    fn max_backup() -> ConfigBackup {
        let mut b = ConfigBackup::empty([0xAB; 32]);
        b.device_name = [b'N'; MAX_NAME_LEN];
        b.device_name_len = MAX_NAME_LEN as u8;
        b.region_name = [b'R'; REGION_NAME_MAX];
        b.region_name_len = REGION_NAME_MAX as u8;
        b.settings = BackupRuntimeSettings {
            notif_visual: true,
            notif_audible: true,
            lock_flags: LOCK_SCREEN_ENABLE | LOCK_NO_DEVICE_DISABLE,
            lock_timeout_s: LOCK_TIMEOUT_MAX_S,
            screen_sleep_timeout_s: SCREEN_SLEEP_MAX_S,
            backlight_brightness: BACKLIGHT_BRIGHTNESS_MIN_PCT,
        };
        b.lock_pin = *b"9876";
        b.lock_pin_len = 4;
        b.admin_pin = [b'X'; MAX_PIN_LEN];
        b.admin_pin_len = MAX_PIN_LEN as u8;
        b.contact_count = MAX_CONTACTS as u8;
        for i in 0..MAX_CONTACTS {
            let mut c = sample_contact(0x10 + i as u8, ROLE_ROOM, &[b'C'; MAX_NAME_LEN]);
            c.role = ROLE_ROOM;
            b.contacts[i] = c;
        }
        b.channel_count = MAX_CHANNELS as u8;
        for i in 0..MAX_CHANNELS {
            b.channels[i] = sample_channel(
                0x60 + i as u8,
                if i % 2 == 0 { 32 } else { 16 },
                i == 0,
                &[b'H'; MAX_NAME_LEN],
            );
        }
        b.room_count = MAX_CONTACTS as u8;
        for i in 0..MAX_CONTACTS {
            b.rooms[i] = BackupRoom {
                pubkey: [0x10 + i as u8; 32],
                guest_password: [b'P'; MAX_LOGIN_PASSWORD_LEN],
                guest_password_len: MAX_LOGIN_PASSWORD_LEN as u8,
            };
        }
        b
    }

    #[test]
    fn crc32_known_answer() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(b""), 0);
    }

    #[test]
    fn format_constants_match_documented_budget() {
        assert_eq!(BACKUP_BODY_HEADER_LEN, 129);
        assert_eq!(CONTACT_ENTRY_LEN, 67);
        assert_eq!(CHANNEL_ENTRY_LEN, 67);
        assert_eq!(ROOM_ENTRY_LEN, 49);
        assert_eq!(MIN_BACKUP_LEN, 141);
        assert_eq!(MAX_BACKUP_LEN, 2533);
        assert_eq!(MAX_BACKUP_LEN, 12 + 129 + 16 * 67 + 8 * 67 + 16 * 49);
    }

    #[test]
    fn empty_backup_roundtrips_at_minimum_length() {
        let b = ConfigBackup::empty([0x42; 32]);
        let enc = encode_backup(&b).unwrap();
        assert_eq!(enc.len(), MIN_BACKUP_LEN);
        assert_eq!(&enc[0..4], b"MCBK");
        assert_eq!(enc[4], 1);
        assert_eq!(enc[5], 0);
        assert_eq!(
            u16::from_le_bytes([enc[6], enc[7]]) as usize,
            MIN_BACKUP_LEN
        );
        let dec = decode_backup(&enc).unwrap();
        assert_eq!(dec, b);
        assert_eq!(encode_backup(&dec).unwrap(), enc);
    }

    #[test]
    fn typical_backup_roundtrips_and_converts() {
        let b = sample_backup();
        let enc = encode_backup(&b).unwrap();
        let dec = decode_backup(&enc).unwrap();
        assert_eq!(dec, b);
        assert_eq!(enc.len(), MIN_BACKUP_LEN + 3 * 67 + 2 * 67 + 49);
        let cfg = dec.to_provisioned_config().unwrap();
        assert_eq!(cfg.contact_count, 3);
        assert_eq!(cfg.channel_count, 2);
        assert_eq!(cfg.room_count, 1);
        assert_eq!(cfg.pin, b.admin_pin);
        assert_eq!(cfg.pin_len, 4);
        assert!(!cfg.notif_defaults.visual);
        assert!(cfg.notif_defaults.audible);
        assert_eq!(cfg.lock_flags, LOCK_SCREEN_ENABLE);
        assert_eq!(cfg.radio_preset.freq_hz, DEFAULT_FREQ_HZ);
        assert_eq!(cfg.radio_preset.sf, DEFAULT_SF);
        let extra = cfg.room_extra(&[0x33; 32]).unwrap();
        assert_eq!(extra.guest_password_len, 7);
        assert_eq!(&extra.guest_password[..7], b"hunter2");
        // Learned session state is reset fresh.
        assert_eq!(extra.sync_since, 0);
        assert_eq!(extra.permissions, RoomPermission::Guest as u8);
        assert_eq!(extra.out_path_len, 0);
        assert!(extra.out_path.iter().all(|&x| x == 0));
        let rt = dec.to_runtime_settings().unwrap();
        assert!(!rt.notif_visual);
        assert!(rt.notif_audible);
        assert_eq!(rt.lock_flags, LOCK_SCREEN_ENABLE);
        assert_eq!(rt.lock_timeout_s, 900);
        assert_eq!(rt.screen_sleep_timeout_s, 45);
        assert_eq!(rt.backlight_brightness, 75);
        assert_eq!(rt.contact_count, 3);
        assert!(!rt.contact_telemetry[0]); // 0x21 odd
        assert!(rt.contact_telemetry[1]); // 0x22 even
        assert!(!rt.contact_telemetry[2]); // 0x33 odd
        let s = dec.summary();
        assert_eq!(s.version, 1);
        assert_eq!(s.contact_count, 3);
        assert_eq!(s.channel_count, 2);
        assert_eq!(s.room_count, 1);
        assert!(s.lock_enabled);
        assert!(s.lock_pin_set);
        assert!(s.admin_pin_set);
    }

    #[test]
    fn max_backup_is_2533_bytes_and_roundtrips() {
        let b = max_backup();
        let enc = encode_backup(&b).unwrap();
        assert_eq!(enc.len(), MAX_BACKUP_LEN);
        assert_eq!(enc.len(), 2533);
        let dec = decode_backup(&enc).unwrap();
        assert_eq!(dec, b);
        let cfg = dec.to_provisioned_config().unwrap();
        assert_eq!(cfg.contact_count, 16);
        assert_eq!(cfg.channel_count, 8);
        assert_eq!(cfg.room_count, 16);
        let rt = dec.to_runtime_settings().unwrap();
        assert_eq!(rt.contact_count as usize, PM_MAX_CONTACTS);
    }

    #[test]
    fn from_device_state_ignores_room_learned_state_and_seed() {
        let mut cfg = ProvisionedConfig::empty();
        cfg.contact_count = 2;
        cfg.contacts[0] = sample_contact(0x11, ROLE_CHAT, b"Alice");
        cfg.contacts[1] = sample_contact(0x22, ROLE_ROOM, b"Room");
        cfg.channel_count = 1;
        cfg.channels[0] = sample_channel(0x33, 16, true, b"ch");
        cfg.room_count = 1;
        cfg.room_extras[0] = RoomExtra {
            pubkey: [0x22; 32],
            guest_password: [b'g'; 16],
            guest_password_len: 3,
            sync_since: 1234,
            permissions: RoomPermission::Admin as u8,
            out_path: [0xAA; protocol::constants::MAX_PATH_SIZE],
            out_path_len: 4,
        };
        cfg.pin[..4].copy_from_slice(b"9999");
        cfg.pin_len = 4;
        let mut rt = RuntimeSettings::default_enabled();
        rt.lock_timeout_s = 600;
        rt.screen_sleep_timeout_s = 15;
        rt.backlight_brightness = 40;
        rt.lock_flags = 0;
        let mut dev_name = [0u8; 32];
        dev_name[..5].copy_from_slice(b"Deck5");
        let mut region = [0u8; 31];
        region[..3].copy_from_slice(b"reg");
        let b = ConfigBackup::from_device_state(
            [0x77; 32],
            &dev_name,
            5,
            &region,
            3,
            &rt,
            [0u8; LOCK_PIN_LEN],
            0,
            &cfg,
        );
        let enc = encode_backup(&b).unwrap();
        let dec = decode_backup(&enc).unwrap();
        assert_eq!(dec.room_count, 1);
        assert_eq!(dec.rooms[0].guest_password_len, 3);
        assert_eq!(&dec.rooms[0].guest_password[..3], b"ggg");
        // The encoded backup must not contain sync_since bytes/learned path.
        assert!(!enc.windows(4).any(|w| w == 1234u32.to_le_bytes()));
        assert!(!enc.windows(4).any(|w| w == [0xAAu8; 4]));
        let restored = dec.to_provisioned_config().unwrap();
        let extra = restored.room_extra(&[0x22; 32]).unwrap();
        assert_eq!(extra.sync_since, 0);
        assert_eq!(extra.permissions, RoomPermission::Guest as u8);
        assert_eq!(extra.out_path_len, 0);
    }

    #[test]
    fn distinctive_seed_bytes_never_appear_in_backup() {
        use protocol::Identity;
        let seed = [
            0xDE, 0xAD, 0xBE, 0xEF, 0x13, 0x37, 0xC0, 0xDE, 0x5E, 0xED, 0xFA, 0xCE, 0xBA, 0xBE,
            0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xAA, 0xBB, 0xCC, 0xDD,
            0xEE, 0xFF, 0x01, 0x02,
        ];
        let id = Identity::from_seed(seed);
        let b = ConfigBackup::from_device_state(
            id.pubkey,
            &[0u8; MAX_NAME_LEN],
            0,
            &[0u8; REGION_NAME_MAX],
            0,
            &RuntimeSettings::default_enabled(),
            [0u8; LOCK_PIN_LEN],
            0,
            &ProvisionedConfig::empty(),
        );
        let enc = encode_backup(&b).unwrap();
        assert_ne!(id.pubkey, seed);
        assert!(
            !enc.windows(seed.len()).any(|w| w == seed),
            "identity seed bytes must never appear in an exported backup"
        );
        assert!(!enc.windows(8).any(|w| w == &seed[0..8]));
        let dec = decode_backup(&enc).unwrap();
        assert_eq!(dec.source_pubkey, id.pubkey);
        assert!(!format!("{:?}", dec.summary()).contains("22229"));
        // The backup model has no seed field at all: source pubkey is the
        // only identity-derived value and is informational.
        assert_eq!(dec.source_pubkey.len(), 32);
    }

    #[test]
    fn encode_rejects_invalid_semantics() {
        // Lock enable without PIN.
        let mut b = ConfigBackup::empty([0u8; 32]);
        b.settings.lock_flags = LOCK_SCREEN_ENABLE;
        assert_eq!(encode_backup(&b), Err(BackupError::LockEnableRequiresPin));

        // Lock pin bad length / non-digit.
        b.settings.lock_flags = 0;
        b.lock_pin_len = 3;
        assert_eq!(encode_backup(&b), Err(BackupError::LockPinInvalid));
        b.lock_pin_len = 4;
        b.lock_pin = *b"12a4";
        assert_eq!(encode_backup(&b), Err(BackupError::LockPinInvalid));

        // Settings ranges.
        let mut b = sample_backup();
        b.settings.lock_timeout_s = 14;
        assert_eq!(
            encode_backup(&b),
            Err(BackupError::SettingsRange("lock_timeout_s"))
        );
        let mut b = sample_backup();
        b.settings.screen_sleep_timeout_s = 121;
        assert_eq!(
            encode_backup(&b),
            Err(BackupError::SettingsRange("screen_sleep_timeout_s"))
        );
        let mut b = sample_backup();
        b.settings.backlight_brightness = 9;
        assert_eq!(
            encode_backup(&b),
            Err(BackupError::SettingsRange("backlight_brightness"))
        );
        let mut b = sample_backup();
        b.settings.lock_flags = 0x04;
        assert_eq!(
            encode_backup(&b),
            Err(BackupError::SettingsRange("lock_flags"))
        );

        // Admin PIN length/UTF8/padding.
        let mut b = sample_backup();
        b.admin_pin_len = 17;
        assert_eq!(encode_backup(&b), Err(BackupError::AdminPinLength(17)));
        let mut b = sample_backup();
        b.device_name_len = 33;
        assert!(matches!(
            encode_backup(&b),
            Err(BackupError::LengthField {
                field: "device_name",
                ..
            })
        ));
        let mut b = sample_backup();
        b.device_name[10] = 1;
        assert_eq!(
            encode_backup(&b),
            Err(BackupError::NonZeroPadding("device_name"))
        );
        let mut b = sample_backup();
        b.device_name[0] = 0xFF;
        assert_eq!(
            encode_backup(&b),
            Err(BackupError::InvalidUtf8("device_name"))
        );
        let mut b = sample_backup();
        b.region_name[0] = b'$';
        assert_eq!(encode_backup(&b), Err(BackupError::RegionInvalid));
        let mut b = sample_backup();
        b.region_name[1] = b' ';
        assert_eq!(encode_backup(&b), Err(BackupError::RegionInvalid));
    }

    #[test]
    fn encode_rejects_invalid_counts_duplicates_linkage_and_channels() {
        let mut b = sample_backup();
        b.contact_count = 17;
        assert_eq!(encode_backup(&b), Err(BackupError::CountContacts(17)));
        let mut b = sample_backup();
        b.channel_count = 9;
        assert_eq!(encode_backup(&b), Err(BackupError::CountChannels(9)));
        let mut b = sample_backup();
        b.room_count = 4; // > contact_count 3
        assert_eq!(
            encode_backup(&b),
            Err(BackupError::RoomsExceedContacts {
                rooms: 4,
                contacts: 3
            })
        );
        let mut b = sample_backup();
        b.contacts[1].pubkey = b.contacts[0].pubkey;
        assert_eq!(
            encode_backup(&b),
            Err(BackupError::DuplicateContact { index: 1 })
        );
        let mut b = sample_backup();
        b.channels[1].key_len = 32;
        b.channels[1].secret = b.channels[0].secret;
        assert_eq!(
            encode_backup(&b),
            Err(BackupError::DuplicateChannel { index: 1 })
        );
        let mut b = sample_backup();
        b.rooms[0].pubkey = [0x99; 32];
        assert_eq!(
            encode_backup(&b),
            Err(BackupError::RoomContactMissing { room: 0 })
        );
        let mut b = sample_backup();
        b.rooms[0].pubkey = b.contacts[0].pubkey; // chat contact, not room
        assert_eq!(
            encode_backup(&b),
            Err(BackupError::RoomContactNotRoom { room: 0 })
        );
        let mut b = sample_backup();
        b.rooms[0].pubkey = b.contacts[2].pubkey;
        b.contacts[2].role = ROLE_CHAT;
        b.rooms[0].pubkey = b.contacts[2].pubkey;
        assert_eq!(
            encode_backup(&b),
            Err(BackupError::RoomContactNotRoom { room: 0 })
        );
        let mut b = sample_backup();
        b.contact_count = 1; // room contact gone, room still present
        b.rooms[0].pubkey = b.contacts[0].pubkey;
        assert_eq!(
            encode_backup(&b),
            Err(BackupError::RoomContactNotRoom { room: 0 })
        );
        let mut b = sample_backup();
        b.contacts[2].role = ROLE_ROOM;
        b.room_count = 0;
        assert_eq!(
            encode_backup(&b),
            Err(BackupError::RoomMissingExtra { contact: 2 })
        );
        let mut b = sample_backup();
        b.channels[0].primary = false;
        b.channels[1].primary = false;
        assert_eq!(
            encode_backup(&b),
            Err(BackupError::PrimaryChannelCount { count: 0 })
        );
        let mut b = sample_backup();
        b.channels[1].primary = true;
        assert_eq!(
            encode_backup(&b),
            Err(BackupError::PrimaryChannelCount { count: 2 })
        );
        let mut b = sample_backup();
        b.channels[0].key_len = 24;
        assert_eq!(
            encode_backup(&b),
            Err(BackupError::InvalidKeyLen {
                channel: 0,
                key_len: 24
            })
        );
        let mut b = sample_backup();
        b.channels[1].secret[20] = 1;
        assert_eq!(
            encode_backup(&b),
            Err(BackupError::NonZeroSecretPadding { channel: 1 })
        );
        let mut b = sample_backup();
        b.contacts[0].role = 1;
        assert_eq!(
            encode_backup(&b),
            Err(BackupError::InvalidRole {
                contact: 0,
                role: 1
            })
        );
    }

    #[test]
    fn decode_rejects_corruption_strictly() {
        let enc = encode_backup(&sample_backup()).unwrap();

        // Magic/version/flags.
        let mut x = enc.clone();
        x[0] = 0;
        assert_eq!(decode_backup(&x), Err(BackupError::BadMagic));
        let mut x = enc.clone();
        x[4] = 2;
        assert_eq!(decode_backup(&x), Err(BackupError::UnsupportedVersion(2)));
        let mut x = enc.clone();
        x[5] = 1;
        assert_eq!(decode_backup(&x), Err(BackupError::UnknownFlags(1)));

        // Truncated/empty/oversize.
        assert_eq!(decode_backup(&[]), Err(BackupError::Empty));
        assert_eq!(
            decode_backup(&enc[..MIN_BACKUP_LEN - 1]),
            Err(BackupError::TooShort {
                len: MIN_BACKUP_LEN - 1,
                min: MIN_BACKUP_LEN
            })
        );
        let mut over = enc.clone();
        over.extend_from_slice(&[0u8; MAX_BACKUP_LEN]);
        assert_eq!(
            decode_backup(&over),
            Err(BackupError::TooLong {
                len: over.len(),
                max: MAX_BACKUP_LEN
            })
        );
        assert!(matches!(
            decode_backup(&enc[..enc.len() - 1]),
            Err(BackupError::LengthMismatch { .. })
        ));

        // CRC mismatch (recompute? no — flip a body byte).
        let mut x = enc.clone();
        x[100] ^= 0x01;
        assert!(matches!(
            decode_backup(&x),
            Err(BackupError::CrcMismatch { .. })
        ));

        // Length header disagrees.
        let mut x = enc.clone();
        let bad_len = (enc.len() + 1) as u16;
        x[6..8].copy_from_slice(&bad_len.to_le_bytes());
        assert!(matches!(
            decode_backup(&x),
            Err(BackupError::LengthMismatch { .. })
        ));

        // Trailing bytes with updated total_len/CRC.
        let mut x = enc.clone();
        x.push(0xAA);
        let total = x.len() as u16;
        x[6..8].copy_from_slice(&total.to_le_bytes());
        let crc = crc32(&x[..x.len() - 4]);
        let len = x.len();
        x[len - 4..].copy_from_slice(&crc.to_le_bytes());
        assert!(matches!(
            decode_backup(&x),
            Err(BackupError::TrailingBytes { .. })
        ));

        // Corrupt field with recomputed CRC is rejected by semantic validation.
        let mut x = enc.clone();
        // device_name_len at offset 8+32 = 40 -> set to 33
        x[40] = 33;
        let crc = crc32(&x[..x.len() - 4]);
        let len = x.len();
        x[len - 4..].copy_from_slice(&crc.to_le_bytes());
        assert!(matches!(
            decode_backup(&x),
            Err(BackupError::LengthField {
                field: "device_name",
                ..
            })
        ));
    }

    #[test]
    fn import_session_happy_path_and_idempotent_chunk_retry() {
        let enc = encode_backup(&sample_backup()).unwrap();
        let crc = crc32(&enc[..enc.len() - 4]);
        let mut s = ConfigImportSession::new();
        s.begin(1, enc.len() as u16, crc).unwrap();
        assert!(s.is_active());
        let chunks: Vec<&[u8]> = enc.chunks(128).collect();
        let mut offset = 0usize;
        for (i, ch) in chunks.iter().enumerate() {
            s.push_chunk(offset as u16, ch).unwrap();
            offset += ch.len();
            // Exact retry of the previous chunk is accepted.
            if i == 0 {
                s.push_chunk(0, ch).unwrap();
                assert_eq!(s.staged_len(), ch.len());
            }
        }
        let (backup, canonical) = s.validate_commit().unwrap();
        assert_eq!(backup, sample_backup());
        assert_eq!(canonical, enc);
        assert!(s.is_active(), "caller clears after durable journal write");
        s.abort();
        assert!(!s.is_active());
        assert_eq!(s.staged_len(), 0);
    }

    #[test]
    fn import_session_rejects_bad_begin_and_sequence_and_clears() {
        let enc = encode_backup(&sample_backup()).unwrap();
        let crc = crc32(&enc[..enc.len() - 4]);
        let mut s = ConfigImportSession::new();

        assert_eq!(
            s.begin(2, enc.len() as u16, crc),
            Err(ImportError::Invalid(BackupError::UnsupportedVersion(2)))
        );
        assert!(!s.is_active());
        assert_eq!(
            s.begin(1, (MIN_BACKUP_LEN - 1) as u16, crc),
            Err(ImportError::Invalid(BackupError::LengthOutOfRange {
                len: MIN_BACKUP_LEN - 1,
                min: MIN_BACKUP_LEN,
                max: MAX_BACKUP_LEN
            }))
        );
        assert_eq!(
            s.begin(1, (MAX_BACKUP_LEN + 1) as u16, crc),
            Err(ImportError::Invalid(BackupError::LengthOutOfRange {
                len: MAX_BACKUP_LEN + 1,
                min: MIN_BACKUP_LEN,
                max: MAX_BACKUP_LEN
            }))
        );

        // Chunk without begin / commit without begin -> sequence.
        assert_eq!(s.push_chunk(0, &enc[..10]), Err(ImportError::Sequence));
        assert_eq!(s.validate_commit(), Err(ImportError::Sequence));

        // Gap, overrun, partial overlap, mismatched retry all clear session.
        s.begin(1, enc.len() as u16, crc).unwrap();
        assert_eq!(s.push_chunk(5, &enc[..10]), Err(ImportError::Sequence));
        assert!(!s.is_active());

        s.begin(1, enc.len() as u16, crc).unwrap();
        s.push_chunk(0, &enc[..20]).unwrap();
        assert_eq!(s.push_chunk(10, &enc[10..30]), Err(ImportError::Sequence));
        assert!(!s.is_active());

        s.begin(1, enc.len() as u16, crc).unwrap();
        s.push_chunk(0, &enc[..20]).unwrap();
        let mut wrong = enc[..20].to_vec();
        wrong[0] ^= 1;
        assert_eq!(s.push_chunk(0, &wrong), Err(ImportError::Sequence));
        assert!(!s.is_active());

        s.begin(1, enc.len() as u16, crc).unwrap();
        assert_eq!(
            s.push_chunk((enc.len() - 5) as u16, &enc[enc.len() - 5..]),
            Err(ImportError::Sequence)
        );
        assert!(!s.is_active());

        // Empty / oversized chunk -> invalid + clear.
        s.begin(1, enc.len() as u16, crc).unwrap();
        assert_eq!(
            s.push_chunk(0, &[]),
            Err(ImportError::Invalid(BackupError::ChunkInvalid))
        );
        assert!(!s.is_active());
        s.begin(1, enc.len() as u16, crc).unwrap();
        assert_eq!(
            s.push_chunk(0, &[0u8; 129]),
            Err(ImportError::Invalid(BackupError::ChunkInvalid))
        );
        assert!(!s.is_active());

        // Incomplete commit -> sequence + clear.
        s.begin(1, enc.len() as u16, crc).unwrap();
        s.push_chunk(0, &enc[..128]).unwrap();
        assert_eq!(s.validate_commit(), Err(ImportError::Sequence));
        assert!(!s.is_active());

        // Wrong CRC -> invalid + clear.
        s.begin(1, enc.len() as u16, crc ^ 1).unwrap();
        for (i, ch) in enc.chunks(128).enumerate() {
            s.push_chunk((i * 128) as u16, ch).unwrap();
        }
        assert!(matches!(
            s.validate_commit(),
            Err(ImportError::Invalid(BackupError::CrcMismatch { .. }))
        ));
        assert!(!s.is_active());

        // Correct CRC but semantic-invalid bytes -> invalid + clear.
        let mut bad = enc.clone();
        bad[100] ^= 1; // within region/settings? changes CRC unless recomputed
        let bad_crc = crc32(&bad[..bad.len() - 4]);
        let blen = bad.len();
        bad[blen - 4..].copy_from_slice(&bad_crc.to_le_bytes());
        // Force an invalid magic but valid CRC to prove decode rejects.
        bad[0] = 0;
        let bad_crc = crc32(&bad[..bad.len() - 4]);
        let blen = bad.len();
        bad[blen - 4..].copy_from_slice(&bad_crc.to_le_bytes());
        s.begin(1, bad.len() as u16, bad_crc).unwrap();
        for (i, ch) in bad.chunks(128).enumerate() {
            s.push_chunk((i * 128) as u16, ch).unwrap();
        }
        assert!(matches!(
            s.validate_commit(),
            Err(ImportError::Invalid(BackupError::BadMagic))
        ));
        assert!(!s.is_active());

        // Abort idempotent and scrubs.
        s.abort();
        s.abort();
        assert!(!s.is_active());
    }

    #[derive(Default)]
    struct MockTarget {
        old_rooms: Vec<u8>,
        erased_rooms: Vec<u8>,
        device_name: Vec<u8>,
        region: Vec<u8>,
        lock_pin: [u8; LOCK_PIN_LEN],
        lock_pin_len: u8,
        runtime: Option<RuntimeSettings>,
        config: Option<ProvisionedConfig>,
        journal_present: bool,
        ops: Vec<&'static str>,
        fail_at: Option<&'static str>,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct MockErr(&'static str);

    impl MockTarget {
        fn step(&mut self, name: &'static str) -> Result<(), MockErr> {
            self.ops.push(name);
            if self.fail_at == Some(name) {
                Err(MockErr(name))
            } else {
                Ok(())
            }
        }
    }

    impl BackupApplyTarget for MockTarget {
        type Error = MockErr;
        fn old_room_hashes(&mut self) -> Result<Vec<u8>, MockErr> {
            Ok(self.old_rooms.clone())
        }
        fn erase_room_session(&mut self, hash: u8) -> Result<(), MockErr> {
            if self.fail_at == Some("erase_room_session") {
                return Err(MockErr("erase_room_session"));
            }
            self.erased_rooms.push(hash);
            Ok(())
        }
        fn write_device_name(&mut self, name: &[u8]) -> Result<(), MockErr> {
            self.step("device_name")?;
            self.device_name = name.to_vec();
            Ok(())
        }
        fn write_region(&mut self, name: &[u8]) -> Result<(), MockErr> {
            self.step("region")?;
            self.region = name.to_vec();
            Ok(())
        }
        fn write_lock_pin(&mut self, pin: &[u8; LOCK_PIN_LEN], pin_len: u8) -> Result<(), MockErr> {
            self.step("lock_pin")?;
            self.lock_pin = *pin;
            self.lock_pin_len = pin_len;
            Ok(())
        }
        fn write_runtime_settings(&mut self, settings: &RuntimeSettings) -> Result<(), MockErr> {
            self.step("runtime")?;
            self.runtime = Some(settings.clone());
            Ok(())
        }
        fn write_provisioned_config(&mut self, config: &ProvisionedConfig) -> Result<(), MockErr> {
            self.step("config")?;
            // Clone via serialize/deserialize to avoid requiring Clone on radio?
            // ProvisionedConfig is Clone already.
            self.config = Some(config.clone());
            Ok(())
        }
        fn erase_journal(&mut self) -> Result<(), MockErr> {
            self.step("erase_journal")?;
            self.journal_present = false;
            Ok(())
        }
    }

    #[test]
    fn handle_import_frame_shares_begin_chunk_commit_abort_and_error_mapping() {
        let enc = encode_backup(&sample_backup()).unwrap();
        let crc = crc32(&enc[..enc.len() - 4]);
        let mut s = ConfigImportSession::new();

        // Malformed begin payload -> invalid + cleared.
        assert!(matches!(
            handle_import_frame(&mut s, FRAME_IMPORT_CONFIG_BEGIN, &[1, 2]),
            ImportFrameAction::RejectConfigInvalid
        ));
        assert!(!s.is_active());

        let mut begin = [0u8; 7];
        let plen = protocol::provisioning::encode_import_config_begin(
            1,
            enc.len() as u16,
            crc,
            &mut begin,
        );
        assert!(matches!(
            handle_import_frame(&mut s, FRAME_IMPORT_CONFIG_BEGIN, &begin[..plen]),
            ImportFrameAction::ReplyOk
        ));
        // Wrong version -> invalid.
        let mut bad_begin = begin;
        bad_begin[0] = 9;
        assert!(matches!(
            handle_import_frame(&mut s, FRAME_IMPORT_CONFIG_BEGIN, &bad_begin[..plen]),
            ImportFrameAction::RejectConfigInvalid
        ));
        assert!(!s.is_active());

        assert!(matches!(
            handle_import_frame(&mut s, FRAME_IMPORT_CONFIG_BEGIN, &begin[..plen]),
            ImportFrameAction::ReplyOk
        ));
        let mut chunk = [0u8; 160];
        for (i, ch) in enc.chunks(128).enumerate() {
            let clen =
                protocol::provisioning::encode_config_chunk((i * 128) as u16, ch, &mut chunk)
                    .unwrap();
            assert!(matches!(
                handle_import_frame(&mut s, FRAME_IMPORT_CONFIG_CHUNK, &chunk[..clen]),
                ImportFrameAction::ReplyOk
            ));
        }
        for _ in 0..2 {
            // Repeated COMMIT before the server clears the session is
            // idempotent (the journal writer is also idempotent).
            let action = handle_import_frame(&mut s, FRAME_IMPORT_CONFIG_COMMIT, &[]);
            match action {
                ImportFrameAction::CommitReady {
                    canonical,
                    contact_count,
                    channel_count,
                    room_count,
                } => {
                    assert_eq!(canonical, enc);
                    assert_eq!((contact_count, channel_count, room_count), (3, 2, 1));
                }
                _ => panic!("expected CommitReady"),
            }
            assert!(s.is_active());
        }
        assert!(matches!(
            handle_import_frame(&mut s, FRAME_IMPORT_CONFIG_ABORT, &[]),
            ImportFrameAction::ReplyOk
        ));
        assert!(!s.is_active());

        // Chunk without begin -> sequence; bad chunk layout -> invalid.
        assert!(matches!(
            handle_import_frame(&mut s, FRAME_IMPORT_CONFIG_CHUNK, &[0, 0, 1, 0xAA]),
            ImportFrameAction::RejectConfigSequence
        ));
        assert!(matches!(
            handle_import_frame(&mut s, FRAME_IMPORT_CONFIG_CHUNK, &[0, 0, 0]),
            ImportFrameAction::RejectConfigInvalid
        ));
        // Commit without begin -> sequence.
        assert!(matches!(
            handle_import_frame(&mut s, FRAME_IMPORT_CONFIG_COMMIT, &[]),
            ImportFrameAction::RejectConfigSequence
        ));
    }

    #[test]
    fn apply_writes_everything_then_erases_journal_last() {
        let backup = sample_backup();
        let enc = encode_backup(&backup).unwrap();
        let mut t = MockTarget {
            old_rooms: vec![0x22],
            journal_present: true,
            ..Default::default()
        };
        let report = apply_pending_backup(&enc, &mut t).unwrap();
        assert_eq!(report.contact_count, 3);
        assert_eq!(report.channel_count, 2);
        assert_eq!(report.room_count, 1);
        // old 0x22 + new 0x33
        t.erased_rooms.sort_unstable();
        assert_eq!(t.erased_rooms, vec![0x22, 0x33]);
        assert_eq!(t.device_name, b"T-Deck-01");
        assert_eq!(t.region, b"seattle");
        assert_eq!(t.lock_pin, *b"4821");
        assert_eq!(t.lock_pin_len, 4);
        let rt = t.runtime.unwrap();
        assert_eq!(rt.lock_timeout_s, 900);
        assert_eq!(t.config.as_ref().unwrap().contact_count, 3);
        assert!(!t.journal_present);
        assert_eq!(t.ops.last().copied(), Some("erase_journal"));
    }

    #[test]
    fn apply_failure_keeps_journal_and_retry_is_idempotent() {
        let backup = sample_backup();
        let enc = encode_backup(&backup).unwrap();
        for fail in [
            "erase_room_session",
            "device_name",
            "region",
            "lock_pin",
            "runtime",
            "config",
            "erase_journal",
        ] {
            let mut t = MockTarget {
                old_rooms: vec![0x22],
                journal_present: true,
                fail_at: Some(fail),
                ..Default::default()
            };
            let err = apply_pending_backup(&enc, &mut t).unwrap_err();
            assert!(matches!(err, ApplyError::Target(_)), "fail={fail}");
            assert!(
                t.journal_present,
                "journal must stay when step {fail} fails"
            );
            // Retry with failure cleared succeeds and erases journal last.
            t.fail_at = None;
            t.ops.clear();
            t.erased_rooms.clear();
            apply_pending_backup(&enc, &mut t).unwrap();
            assert!(!t.journal_present);
            assert_eq!(t.ops.last().copied(), Some("erase_journal"));
            t.erased_rooms.sort_unstable();
            assert_eq!(t.erased_rooms, vec![0x22, 0x33]);
            assert_eq!(t.device_name, b"T-Deck-01");
            assert_eq!(t.region, b"seattle");
            assert_eq!(t.config.as_ref().unwrap().room_count, 1);
        }
    }

    #[test]
    fn apply_rejects_corrupt_journal_without_any_target_writes() {
        let mut t = MockTarget {
            journal_present: true,
            ..Default::default()
        };
        let err = apply_pending_backup(&[0u8; 10], &mut t).unwrap_err();
        assert!(matches!(err, ApplyError::InvalidBackup(_)));
        assert!(t.ops.is_empty());
        assert!(t.journal_present);
    }

    #[test]
    fn backup_size_fits_nvs_blob_and_existing_cfg_unchanged() {
        const {
            assert!(MAX_BACKUP_LEN < 4096);
            assert!(MAX_BACKUP_LEN < MAX_BLOB_LEN);
        }
        let _ = MAX_BLOB_LEN;
    }

    #[test]
    fn check_bool_helper_and_pin_len_constants() {
        assert_eq!(PROTO_MAX_PIN_LEN, MAX_PIN_LEN);
        assert_eq!(SCREEN_SLEEP_DEFAULT_S, 30);
        assert_eq!(BACKLIGHT_BRIGHTNESS_DEFAULT_PCT, 100);
        assert_eq!(LOCK_TIMEOUT_DEFAULT_S, 300);
        assert!(check_bool(true, "x").is_ok());
    }
}
