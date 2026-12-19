// SPDX-License-Identifier: GPL-3.0-only
//! Pure logic backing the in-place entity update frames:
//! `FRAME_UPDATE_CONTACT`, `FRAME_UPDATE_CHANNEL`, and `FRAME_UPDATE_ROOM`.
//!
//! Both USB-serial servers (`firmware/src/provisioning_server.rs` for the
//! first-boot staging path and `firmware/src/admin_server.rs` for the live
//! runtime path) call these exact functions, so the decode/mutate decision is
//! host-testable without the detached xtensa toolchain — the same split
//! [`crate::room_admin`] and [`crate::region_admin`] use. NVS persistence,
//! reply framing, and (for contacts) live `PolicyFilter` synchronization stay
//! in the servers.
//!
//! # Update semantics
//!
//! - `UPDATE_CONTACT`: addressed by full pubkey; a flags bitmask selects any
//!   combination of telemetry and display-name changes. Every unselected
//!   field (pubkey, role, other contact fields, and a room's paired
//!   [`crate::config_store::RoomExtra`]) is preserved. At least one flag bit
//!   must be set, and a selected name must be at most 32 bytes of valid UTF-8.
//! - `UPDATE_CHANNEL`: addressed by the full 32-byte channel secret; renames
//!   only. Secret, `key_len`, `primary`/default status, and other channels are
//!   preserved.
//! - `UPDATE_ROOM`: addressed by full pubkey and requires a `ROLE_ROOM`
//!   contact; renames only. Role, guest password, learned `RoomExtra` fields,
//!   and every other contact are preserved.
//!
//! `Updated` outcomes carry the previous record so `admin_server` can restore
//! it atomically if the NVS persist fails. `Unchanged` lets the runtime server
//! skip a redundant flash write while still replying `RSP_OK` (same idempotent
//! contract as the other persisting `SET_*`/`ADD_*` frames).

use crate::config_store::{
    Channel, ChannelNotFound, ChannelUpdateOutcome, Contact, ContactNotFound, ContactUpdateOutcome,
    ProvisionedConfig, RoomNotFound,
};
use protocol::provisioning::{
    decode_update_channel, decode_update_contact, decode_update_room, CONTACT_UPDATE_NAME,
    CONTACT_UPDATE_TELEMETRY,
};

/// Fields selected by a successfully decoded `UPDATE_CONTACT` request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ContactUpdateApplied {
    /// Full pubkey of the contact that was (or already was) updated.
    pub pubkey: [u8; 32],
    /// Requested telemetry value, when the telemetry flag bit was set.
    pub telemetry_enable: Option<bool>,
    /// New display-name length, when the name flag bit was set.
    pub display_name_len: Option<u8>,
}

/// Outcome of dispatching a `FRAME_UPDATE_CONTACT` payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpdateContactOutcome {
    /// At least one selected field changed; `previous` is the complete record
    /// before the mutation (for rollback if NVS persistence fails).
    Updated {
        applied: ContactUpdateApplied,
        previous: Contact,
    },
    /// All selected fields already matched the stored contact (no NVS write
    /// needed).
    Unchanged(ContactUpdateApplied),
    /// No contact with that full pubkey exists.
    NotFound,
    /// Payload decode/validation failed; config untouched.
    DecodeError,
}

/// Handle one `FRAME_UPDATE_CONTACT` request end to end (pure): decode and
/// validate the payload, then update only the selected fields in place.
pub fn handle_update_contact(
    config: &mut ProvisionedConfig,
    payload: &[u8],
) -> UpdateContactOutcome {
    let Ok(req) = decode_update_contact(payload) else {
        return UpdateContactOutcome::DecodeError;
    };
    let has_telemetry = req.update_flags & CONTACT_UPDATE_TELEMETRY != 0;
    let has_name = req.update_flags & CONTACT_UPDATE_NAME != 0;
    let telemetry_enable = has_telemetry.then_some(req.telemetry_enable);
    let display_name_len = has_name.then_some(req.display_name_len);
    let name_len = (req.display_name_len as usize).min(req.display_name.len());
    let display_name = has_name.then_some(&req.display_name[..name_len]);
    let applied = ContactUpdateApplied {
        pubkey: req.pubkey,
        telemetry_enable,
        display_name_len,
    };
    match config.update_contact(&req.pubkey, telemetry_enable, display_name) {
        Ok(ContactUpdateOutcome::Updated { previous }) => {
            UpdateContactOutcome::Updated { applied, previous }
        }
        Ok(ContactUpdateOutcome::Unchanged) => UpdateContactOutcome::Unchanged(applied),
        Err(ContactNotFound) => UpdateContactOutcome::NotFound,
    }
}

/// Outcome of dispatching a `FRAME_UPDATE_CHANNEL` payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpdateChannelOutcome {
    /// The channel name changed; `previous` is the complete record before the
    /// mutation (for rollback if NVS persistence fails).
    Updated {
        secret: [u8; 32],
        name_len: u8,
        previous: Channel,
    },
    /// The channel already had that name (no NVS write needed).
    Unchanged { secret: [u8; 32], name_len: u8 },
    /// No channel with that full 32-byte secret exists.
    NotFound,
    /// Payload decode/validation failed; config untouched.
    DecodeError,
}

/// Handle one `FRAME_UPDATE_CHANNEL` request end to end (pure). Renames the
/// channel whose full secret matches, preserving its key, `key_len`, default
/// flag, and every other channel.
pub fn handle_update_channel(
    config: &mut ProvisionedConfig,
    payload: &[u8],
) -> UpdateChannelOutcome {
    let Ok(req) = decode_update_channel(payload) else {
        return UpdateChannelOutcome::DecodeError;
    };
    let name_len = (req.name_len as usize).min(req.name.len());
    match config.update_channel_name(&req.secret, &req.name[..name_len]) {
        Ok(ChannelUpdateOutcome::Updated { previous }) => UpdateChannelOutcome::Updated {
            secret: req.secret,
            name_len: req.name_len,
            previous,
        },
        Ok(ChannelUpdateOutcome::Unchanged) => UpdateChannelOutcome::Unchanged {
            secret: req.secret,
            name_len: req.name_len,
        },
        Err(ChannelNotFound) => UpdateChannelOutcome::NotFound,
    }
}

/// Outcome of dispatching a `FRAME_UPDATE_ROOM` payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpdateRoomOutcome {
    /// The room's display name changed; `previous` is the room's complete
    /// `Contact` record before the mutation (for rollback if NVS persistence
    /// fails). Its `RoomExtra` is untouched.
    Updated {
        pubkey: [u8; 32],
        name_len: u8,
        previous: Contact,
    },
    /// The room already had that name (no NVS write needed).
    Unchanged { pubkey: [u8; 32], name_len: u8 },
    /// No room-role contact with that pubkey exists.
    NotFound,
    /// Payload decode/validation failed; config untouched.
    DecodeError,
}

/// Handle one `FRAME_UPDATE_ROOM` request end to end (pure). Renames the room
/// whose pubkey matches, preserving role, guest password, learned extras, and
/// every other contact.
pub fn handle_update_room(config: &mut ProvisionedConfig, payload: &[u8]) -> UpdateRoomOutcome {
    let Ok(req) = decode_update_room(payload) else {
        return UpdateRoomOutcome::DecodeError;
    };
    let name_len = (req.name_len as usize).min(req.name.len());
    match config.update_room_name(&req.pubkey, &req.name[..name_len]) {
        Ok(ContactUpdateOutcome::Updated { previous }) => UpdateRoomOutcome::Updated {
            pubkey: req.pubkey,
            name_len: req.name_len,
            previous,
        },
        Ok(ContactUpdateOutcome::Unchanged) => UpdateRoomOutcome::Unchanged {
            pubkey: req.pubkey,
            name_len: req.name_len,
        },
        Err(RoomNotFound) => UpdateRoomOutcome::NotFound,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config_store::{RoomExtra, MAX_NAME_LEN, ROLE_CHAT, ROLE_ROOM};
    use protocol::provisioning::{
        encode_update_channel, encode_update_contact, encode_update_room, MAX_ROOM_PATH_LEN,
    };
    use protocol::room::RoomPermission;

    fn contact(byte: u8, role: u8, name: &[u8]) -> Contact {
        let mut display_name = [0u8; MAX_NAME_LEN];
        display_name[..name.len()].copy_from_slice(name);
        Contact {
            pubkey: [byte; 32],
            telemetry_enable: false,
            role,
            display_name,
            display_name_len: name.len() as u8,
        }
    }

    fn channel(byte: u8, primary: bool, name: &[u8]) -> Channel {
        let mut padded = [0u8; MAX_NAME_LEN];
        padded[..name.len()].copy_from_slice(name);
        Channel {
            secret: [byte; 32],
            key_len: 32,
            primary,
            name: padded,
            name_len: name.len() as u8,
        }
    }

    fn contact_payload(pubkey: &[u8; 32], telemetry: Option<bool>, name: Option<&[u8]>) -> Vec<u8> {
        let mut buf = [0u8; 80];
        let len = encode_update_contact(pubkey, telemetry, name, &mut buf).unwrap();
        buf[..len].to_vec()
    }

    // ── handle_update_contact ────────────────────────────────────────────────

    #[test]
    fn contact_update_telemetry_only_preserves_name_role_and_neighbours() {
        let mut config = ProvisionedConfig::empty();
        config
            .upsert_contact(contact(0x11, ROLE_CHAT, b"Alice"))
            .unwrap();
        config
            .upsert_contact(contact(0x22, ROLE_CHAT, b"Bob"))
            .unwrap();
        let before = config.contacts[0];

        let outcome =
            handle_update_contact(&mut config, &contact_payload(&[0x11; 32], Some(true), None));
        match outcome {
            UpdateContactOutcome::Updated { applied, previous } => {
                assert_eq!(previous, before);
                assert_eq!(applied.pubkey, [0x11; 32]);
                assert_eq!(applied.telemetry_enable, Some(true));
                assert_eq!(applied.display_name_len, None);
            }
            other => panic!("expected Updated, got {other:?}"),
        }
        assert!(config.contacts[0].telemetry_enable);
        assert_eq!(config.contacts[0], {
            let mut expected = before;
            expected.telemetry_enable = true;
            expected
        });
        assert_eq!(config.contacts[1], contact(0x22, ROLE_CHAT, b"Bob"));
        assert_eq!(config.contact_count, 2);
    }

    #[test]
    fn contact_update_name_only_preserves_telemetry_and_clears_when_empty() {
        let mut config = ProvisionedConfig::empty();
        let mut alice = contact(0x11, ROLE_CHAT, b"Alice");
        alice.telemetry_enable = true;
        config.upsert_contact(alice).unwrap();

        let outcome = handle_update_contact(
            &mut config,
            &contact_payload(&[0x11; 32], None, Some(b"Renamed")),
        );
        assert!(matches!(outcome, UpdateContactOutcome::Updated { .. }));
        assert!(config.contacts[0].telemetry_enable);
        assert_eq!(config.contacts[0].display_name_len, 7);
        assert_eq!(&config.contacts[0].display_name[..7], b"Renamed");

        let outcome =
            handle_update_contact(&mut config, &contact_payload(&[0x11; 32], None, Some(&[])));
        assert!(matches!(outcome, UpdateContactOutcome::Updated { .. }));
        assert_eq!(config.contacts[0].display_name_len, 0);
        assert!(config.contacts[0].telemetry_enable);
    }

    #[test]
    fn contact_update_both_fields_in_one_frame() {
        let mut config = ProvisionedConfig::empty();
        config
            .upsert_contact(contact(0x11, ROLE_CHAT, b"Alice"))
            .unwrap();
        let payload = contact_payload(&[0x11; 32], Some(true), Some("Élodie".as_bytes()));
        let outcome = handle_update_contact(&mut config, &payload);
        match outcome {
            UpdateContactOutcome::Updated { applied, .. } => {
                assert_eq!(applied.telemetry_enable, Some(true));
                assert_eq!(applied.display_name_len, Some("Élodie".len() as u8));
            }
            other => panic!("expected Updated, got {other:?}"),
        }
        assert!(config.contacts[0].telemetry_enable);
        assert_eq!(
            &config.contacts[0].display_name[..config.contacts[0].display_name_len as usize],
            "Élodie".as_bytes()
        );
    }

    #[test]
    fn contact_update_unchanged_and_not_found_and_decode_error() {
        let mut config = ProvisionedConfig::empty();
        config
            .upsert_contact(contact(0x11, ROLE_CHAT, b"Alice"))
            .unwrap();
        assert!(matches!(
            handle_update_contact(&mut config, &contact_payload(&[0x11; 32], None, Some(b"Alice"))),
            UpdateContactOutcome::Unchanged(applied)
                if applied.telemetry_enable.is_none()
                    && applied.display_name_len == Some(5)
        ));
        assert_eq!(
            handle_update_contact(&mut config, &contact_payload(&[0xEE; 32], Some(true), None)),
            UpdateContactOutcome::NotFound
        );
        // Truncated, zero flags, over-length name, and invalid UTF-8 all
        // decode-fail without mutating config.
        let before = config.clone();
        for payload in [
            vec![0u8; 4],
            {
                let mut p = vec![0u8; 33];
                p[..32].copy_from_slice(&[0x11; 32]);
                p[32] = 0;
                p
            },
            {
                let mut p = vec![0u8; 33];
                p[..32].copy_from_slice(&[0x11; 32]);
                p[32] = CONTACT_UPDATE_NAME;
                p.push((MAX_NAME_LEN + 1) as u8);
                p.extend_from_slice(&[b'a'; MAX_NAME_LEN + 1]);
                p
            },
            {
                let mut p = vec![0u8; 33];
                p[..32].copy_from_slice(&[0x11; 32]);
                p[32] = CONTACT_UPDATE_NAME;
                p.push(2);
                p.extend_from_slice(&[0xFF, 0xFE]);
                p
            },
        ] {
            assert_eq!(
                handle_update_contact(&mut config, &payload),
                UpdateContactOutcome::DecodeError
            );
            assert_eq!(config.contacts[0], before.contacts[0]);
        }
    }

    #[test]
    fn contact_update_on_room_preserves_room_role_and_extras() {
        let mut config = ProvisionedConfig::empty();
        let pubkey = [0x55u8; 32];
        let mut extra = RoomExtra::EMPTY;
        extra.pubkey = pubkey;
        extra.guest_password[..2].copy_from_slice(b"pw");
        extra.guest_password_len = 2;
        extra.sync_since = 99;
        extra.permissions = RoomPermission::ReadWrite as u8;
        config
            .upsert_room(contact(0x55, ROLE_ROOM, b"Lobby"), extra)
            .unwrap();
        let before_extra = *config.room_extra(&pubkey).unwrap();

        let outcome = handle_update_contact(
            &mut config,
            &contact_payload(&pubkey, Some(true), Some(b"Lobby 2")),
        );
        assert!(matches!(outcome, UpdateContactOutcome::Updated { .. }));
        assert_eq!(config.contacts[0].role, ROLE_ROOM);
        assert!(config.contacts[0].telemetry_enable);
        assert_eq!(config.contacts[0].display_name_len, 7);
        assert_eq!(*config.room_extra(&pubkey).unwrap(), before_extra);
    }

    // ── handle_update_channel ────────────────────────────────────────────────

    #[test]
    fn channel_update_renames_and_preserves_key_and_default_flag() {
        let mut config = ProvisionedConfig::empty();
        config
            .upsert_channel(channel(0x22, true, b"family"))
            .unwrap();
        config
            .upsert_channel(channel(0x33, false, b"other"))
            .unwrap();
        let before = config.channels[0];

        let mut buf = [0u8; 80];
        let plen = encode_update_channel(&[0x22; 32], b"family-renamed", &mut buf).unwrap();
        let outcome = handle_update_channel(&mut config, &buf[..plen]);
        match outcome {
            UpdateChannelOutcome::Updated {
                secret,
                name_len,
                previous,
            } => {
                assert_eq!(secret, [0x22; 32]);
                assert_eq!(name_len, 14);
                assert_eq!(previous, before);
            }
            other => panic!("expected Updated, got {other:?}"),
        }
        assert_eq!(config.channels[0].secret, before.secret);
        assert_eq!(config.channels[0].key_len, before.key_len);
        assert!(config.channels[0].primary);
        assert_eq!(
            &config.channels[0].name[..config.channels[0].name_len as usize],
            b"family-renamed"
        );
        assert_eq!(config.channels[1], channel(0x33, false, b"other"));

        let plen = encode_update_channel(&[0x22; 32], b"family-renamed", &mut buf).unwrap();
        assert_eq!(
            handle_update_channel(&mut config, &buf[..plen]),
            UpdateChannelOutcome::Unchanged {
                secret: [0x22; 32],
                name_len: 14
            }
        );
        let plen = encode_update_channel(&[0xEE; 32], b"nope", &mut buf).unwrap();
        assert_eq!(
            handle_update_channel(&mut config, &buf[..plen]),
            UpdateChannelOutcome::NotFound
        );
        assert_eq!(
            handle_update_channel(&mut config, &[0u8; 4]),
            UpdateChannelOutcome::DecodeError
        );
    }

    #[test]
    fn channel_update_clear_name_preserves_secret_and_primary() {
        let mut config = ProvisionedConfig::empty();
        config
            .upsert_channel(channel(0x22, true, b"family"))
            .unwrap();
        let mut buf = [0u8; 80];
        let plen = encode_update_channel(&[0x22; 32], &[], &mut buf).unwrap();
        assert!(matches!(
            handle_update_channel(&mut config, &buf[..plen]),
            UpdateChannelOutcome::Updated { name_len: 0, .. }
        ));
        assert_eq!(config.channels[0].name_len, 0);
        assert_eq!(config.channels[0].secret, [0x22; 32]);
        assert!(config.channels[0].primary);
        assert_eq!(config.default_channel().map(|c| c.secret[0]), Some(0x22));
    }

    // ── handle_update_room ───────────────────────────────────────────────────

    #[test]
    fn room_update_renames_and_preserves_credentials_and_extras() {
        let mut config = ProvisionedConfig::empty();
        config
            .upsert_contact(contact(0x11, ROLE_CHAT, b"Alice"))
            .unwrap();
        let room_pubkey = [0x55u8; 32];
        let mut extra = RoomExtra::EMPTY;
        extra.pubkey = room_pubkey;
        extra.guest_password[..7].copy_from_slice(b"hunter2");
        extra.guest_password_len = 7;
        extra.sync_since = 42;
        extra.permissions = RoomPermission::ReadWrite as u8;
        extra.out_path[..2].copy_from_slice(&[0xAA, 0xBB]);
        extra.out_path_len = 2;
        config
            .upsert_room(contact(0x55, ROLE_ROOM, b"Lobby"), extra)
            .unwrap();
        let before_contact = config.contacts[1];
        let before_extra = *config.room_extra(&room_pubkey).unwrap();

        let mut buf = [0u8; 80];
        let plen = encode_update_room(&room_pubkey, b"Lobby Renamed", &mut buf).unwrap();
        let outcome = handle_update_room(&mut config, &buf[..plen]);
        match outcome {
            UpdateRoomOutcome::Updated {
                pubkey,
                name_len,
                previous,
            } => {
                assert_eq!(pubkey, room_pubkey);
                assert_eq!(name_len, 13);
                assert_eq!(previous, before_contact);
            }
            other => panic!("expected Updated, got {other:?}"),
        }
        assert_eq!(config.contacts[1].role, ROLE_ROOM);
        assert_eq!(config.contacts[1].pubkey, room_pubkey);
        assert_eq!(config.contacts[1].display_name_len, 13);
        assert_eq!(&config.contacts[1].display_name[..13], b"Lobby Renamed");
        assert_eq!(*config.room_extra(&room_pubkey).unwrap(), before_extra);
        assert_eq!(config.contacts[0], contact(0x11, ROLE_CHAT, b"Alice"));

        assert_eq!(
            handle_update_room(&mut config, &buf[..plen]),
            UpdateRoomOutcome::Unchanged {
                pubkey: room_pubkey,
                name_len: 13
            }
        );
        // A chat contact's pubkey is not a room.
        let plen = encode_update_room(&[0x11; 32], b"Nope", &mut buf).unwrap();
        assert_eq!(
            handle_update_room(&mut config, &buf[..plen]),
            UpdateRoomOutcome::NotFound
        );
        assert_eq!(
            handle_update_room(&mut config, &[0u8; 4]),
            UpdateRoomOutcome::DecodeError
        );
        // MAX_ROOM_PATH_LEN import keeps the extra fixture honest about capacity.
        assert!(MAX_ROOM_PATH_LEN >= extra.out_path_len as usize);
    }
}
