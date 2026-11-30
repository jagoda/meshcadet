// SPDX-License-Identifier: GPL-3.0-only
//! Boot-time projection of every provisioned channel into a fixed-size
//! decryption/transmission table — the host-testable half of ADR-0019 §D1.
//!
//! The firmware radio loop holds one [`ChannelSet`] for the whole boot. RX
//! fans out over its cached 1-byte hashes; TX resolves the UI's selected hash
//! through the same table. Each hash is computed exactly once, at boot, so the
//! RX path no longer recomputes `SHA256(secret)[0]` per packet
//! (ADR-0019 §F2/§X-5).
//!
//! The set is a *projection* of [`ProvisionedConfig`] — it is never persisted,
//! and no wire-format or NVS-layout field changes (ADR-0019 §D7). Order is the
//! config order, so a hash collision resolves deterministically to the lowest
//! index (§F4).

use crate::config_store::{ProvisionedConfig, MAX_CHANNELS};
use protocol::codec::{channel_hash_var, decode_grp_txt_var, GrpTxtFields};

/// One channel's cached on-air identity: the 1-byte hash plus the exact
/// secret slice used for both hashing and AES/HMAC.
///
/// `secret`/`key_len` are private so the only way to obtain the wire-boundary
/// slice is [`ChannelKey::secret`], which always honours the resolved length
/// (16 for a 128-bit channel, 32 for a 256-bit one). That makes the
/// "unclamped `key_len` cast" defect structurally unavailable to callers.
#[derive(Clone, Copy, Debug)]
pub struct ChannelKey {
    /// The 1-byte wire channel hash (`SHA256(secret[..key_len])[0]`).
    pub hash: u8,
    secret: [u8; 32],
    key_len: u8,
}

impl ChannelKey {
    const EMPTY: Self = Self {
        hash: 0,
        secret: [0; 32],
        key_len: 32,
    };

    /// The significant secret slice (`secret[..key_len]`) used at the wire
    /// boundary — never a raw cast of a persisted `key_len` byte.
    pub fn secret(&self) -> &[u8] {
        &self.secret[..self.key_len as usize]
    }

    /// The resolved secret length: 16 or 32 bytes.
    pub fn key_len(&self) -> u8 {
        self.key_len
    }
}

/// Every provisioned channel, with each hash cached once at boot.
///
/// Fixed-size and heap-free: `MAX_CHANNELS` entries plus a length. An empty
/// set is the zero-channel device state and makes GRP_TXT TX/RX unreachable
/// (ADR-0019 §D6).
#[derive(Clone, Copy, Debug)]
pub struct ChannelSet {
    entries: [ChannelKey; MAX_CHANNELS],
    len: u8,
    /// The default channel's hash — ADR-0019 §D4 step 3's fallback for a
    /// compose open with no explicit conversation. Derived from
    /// [`ProvisionedConfig::default_channel`] at projection time, so the
    /// dispatcher's notion of "the default" and the UI's cannot drift (the
    /// set itself needs no `primary` flags: nothing on the radio path
    /// consults them). `None` iff the set is empty.
    default_hash: Option<u8>,
}

impl ChannelSet {
    /// Project a provisioned config into a channel set, computing each
    /// channel's hash exactly once. `key_len_resolved()` is the shared clamp,
    /// so a corrupted NVS byte can never produce an out-of-bounds slice or a
    /// hash that disagrees with the admin/provisioning read-back (X-3).
    pub fn from_config(config: &ProvisionedConfig) -> Self {
        let count = (config.channel_count as usize).min(MAX_CHANNELS);
        let mut set = Self {
            entries: [ChannelKey::EMPTY; MAX_CHANNELS],
            len: 0,
            // `default_channel()` is primary-else-first-else-None (§D3 layer
            // 3), so this is the same value the host read-back and compose
            // chain use — including the legacy-blob repair arm.
            default_hash: config
                .default_channel()
                .map(|ch| channel_hash_var(&ch.secret[..ch.key_len_resolved()])),
        };
        for ch in &config.channels[..count] {
            let key_len = ch.key_len_resolved();
            set.entries[set.len as usize] = ChannelKey {
                hash: channel_hash_var(&ch.secret[..key_len]),
                secret: ch.secret,
                key_len: key_len as u8,
            };
            set.len += 1;
        }
        set
    }

    /// Build a one-entry set — the `hil` feature's compiled-in channel arm,
    /// which has no `ProvisionedConfig`.
    pub fn from_single(secret: [u8; 32], key_len: usize) -> Self {
        let key_len = normalize_key_len(key_len);
        let hash = channel_hash_var(&secret[..key_len]);
        let mut set = Self {
            entries: [ChannelKey::EMPTY; MAX_CHANNELS],
            len: 1,
            // The one compiled-in channel is trivially the default.
            default_hash: Some(hash),
        };
        set.entries[0] = ChannelKey {
            hash,
            secret,
            key_len: key_len as u8,
        };
        set
    }

    /// No provisioned channel — GRP_TXT TX/RX is disabled.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Number of on-air channels.
    pub fn len(&self) -> u8 {
        self.len
    }

    /// Iterate the live entries in config/index order.
    pub fn iter(&self) -> impl Iterator<Item = &ChannelKey> {
        self.entries[..self.len as usize].iter()
    }

    /// TX resolution: the first entry whose cached hash matches. Lowest index
    /// wins, making a 1-byte hash collision deterministic (ADR-0019 §F4).
    pub fn secret_for_hash(&self, hash: u8) -> Option<&ChannelKey> {
        self.iter().find(|key| key.hash == hash)
    }

    /// The default channel's on-air hash (ADR-0019 §D3/§D4): the channel
    /// compose opens on when there is no explicit conversation, and the
    /// fallback step of `firmware_core::ui::compose_target`'s chain. `None` iff
    /// no channel is provisioned.
    pub fn default_hash(&self) -> Option<u8> {
        self.default_hash
    }

    /// RX fan-out: scan the cached hash bytes and try `decode_grp_txt_var`
    /// only for matching candidates, returning the first genuine MAC pass.
    ///
    /// A payload whose hash matches no entry returns `None` after only byte
    /// comparisons — zero crypto (ADR-0019 §F2). A matching hash with the
    /// wrong key fails the MAC and moves on to the next candidate, preserving
    /// first-*genuine*-match under a hash collision (§F4). The returned hash is
    /// the wire conversation key (`payload[0]`), identical for every
    /// candidate, so a false accept cannot mis-file the message.
    pub fn try_decrypt(
        &self,
        payload: &[u8],
        plaintext_buf: &mut [u8],
    ) -> Option<(u8, GrpTxtFields)> {
        let hash = *payload.first()?;
        for key in self.iter().filter(|key| key.hash == hash) {
            if let Ok(fields) = decode_grp_txt_var(key.secret(), payload, plaintext_buf) {
                return Some((hash, fields));
            }
        }
        None
    }
}

/// The firmware's persisted `key_len` has always been a raw byte; every
/// consumer clamps it to the two supported secret widths. `Channel`'s
/// `key_len_resolved` has the identical rule.
fn normalize_key_len(key_len: usize) -> usize {
    if key_len == 16 {
        16
    } else {
        32
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config_store::{Channel, MAX_NAME_LEN};
    use protocol::codec::encode_grp_txt_var;

    fn channel(secret: [u8; 32], key_len: u8, primary: bool, name: &[u8]) -> Channel {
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

    fn config(channels: &[Channel]) -> ProvisionedConfig {
        let mut cfg = ProvisionedConfig::empty();
        for ch in channels {
            cfg.upsert_channel(*ch).unwrap();
        }
        cfg
    }

    fn encrypted(secret: &[u8], text: &[u8]) -> Vec<u8> {
        let mut payload = [0u8; 253];
        let len = encode_grp_txt_var(secret, 0x1234_5678, 0, 0, text, &mut payload);
        payload[..len].to_vec()
    }

    fn plaintext_text<'a>(fields: &GrpTxtFields, plaintext_buf: &'a [u8]) -> &'a [u8] {
        let end = fields.text_offset + fields.text_len;
        let text = &plaintext_buf[fields.text_offset..end];
        // AES zero-pads the final block; the firmware trims at the first NUL
        // (`c_str`), so the test helper does the same.
        let end = text.iter().position(|&b| b == 0).unwrap_or(text.len());
        &text[..end]
    }

    /// Find two distinct 32-byte secrets whose 1-byte channel hashes collide.
    fn colliding_secrets() -> ([u8; 32], [u8; 32], u8) {
        let mut seen: [Option<[u8; 32]>; 256] = [None; 256];
        for n in 0u32..10_000 {
            let mut secret = [0xA5u8; 32];
            secret[..4].copy_from_slice(&n.to_le_bytes());
            let hash = channel_hash_var(&secret);
            if let Some(previous) = seen[hash as usize] {
                return (previous, secret, hash);
            }
            seen[hash as usize] = Some(secret);
        }
        panic!("no 1-byte hash collision found in 10,000 secrets");
    }

    #[test]
    fn eight_channel_set_decrypts_entry_five_and_reports_its_hash() {
        let secrets: Vec<[u8; 32]> = (1u8..=8).map(|b| [b; 32]).collect();
        let channels: Vec<Channel> = secrets
            .iter()
            .enumerate()
            .map(|(i, secret)| channel(*secret, 32, i == 0, b"channel"))
            .collect();
        let set = ChannelSet::from_config(&config(&channels));
        assert_eq!(set.len(), 8);

        let payload = encrypted(&secrets[5], b"hello channel five");
        let mut pt_buf = [0u8; 256];
        let (hash, fields) = set
            .try_decrypt(&payload, &mut pt_buf)
            .expect("entry 5's packet must decrypt under the eight-entry set");
        assert_eq!(hash, channel_hash_var(&secrets[5]));
        assert_eq!(plaintext_text(&fields, &pt_buf), b"hello channel five");
    }

    #[test]
    fn packet_under_a_secret_in_no_entry_returns_none_without_a_candidate() {
        let secrets: Vec<[u8; 32]> = (1u8..=8).map(|b| [b; 32]).collect();
        let channels: Vec<Channel> = secrets
            .iter()
            .map(|secret| channel(*secret, 32, false, b"channel"))
            .collect();
        let set = ChannelSet::from_config(&config(&channels));

        // No cached hash matches, so there is no candidate to hand the decoder
        // (the zero-cost path) — `secret_for_hash` proves the candidate count.
        let outsider = [0xEEu8; 32];
        let payload = encrypted(&outsider, b"not ours");
        assert!(set.secret_for_hash(payload[0]).is_none());
        let mut pt_buf = [0u8; 256];
        assert_eq!(set.try_decrypt(&payload, &mut pt_buf), None);
    }

    #[test]
    fn empty_set_rejects_the_published_test_secret_packet() {
        let set = ChannelSet::from_config(&ProvisionedConfig::empty());
        assert!(set.is_empty());
        assert_eq!(set.len(), 0);

        let payload = encrypted(&[0x6du8; 32], b"published test channel");
        let mut pt_buf = [0u8; 256];
        assert_eq!(
            set.try_decrypt(&payload, &mut pt_buf),
            None,
            "a zero-channel device must accept no GRP_TXT at all"
        );
    }

    #[test]
    fn hash_collision_tries_past_the_wrong_key_to_the_genuine_match() {
        let (wrong, right, hash) = colliding_secrets();
        assert_eq!(channel_hash_var(&wrong), hash);
        assert_eq!(channel_hash_var(&right), hash);

        let set = ChannelSet::from_config(&config(&[
            channel(wrong, 32, false, b"wrong"),
            channel(right, 32, false, b"right"),
        ]));
        assert_eq!(
            set.secret_for_hash(hash)
                .expect("collision resolves")
                .secret(),
            &wrong[..],
            "TX/lowest-index resolution stays deterministic"
        );

        let payload = encrypted(&right, b"second candidate");
        let mut pt_buf = [0u8; 256];
        let (rx_hash, fields) = set
            .try_decrypt(&payload, &mut pt_buf)
            .expect("the genuine second candidate must decrypt");
        assert_eq!(rx_hash, hash);
        assert_eq!(plaintext_text(&fields, &pt_buf), b"second candidate");
    }

    #[test]
    fn mixed_16_and_32_byte_key_lengths_both_decrypt() {
        let short = [0x11u8; 32];
        let long = [0x22u8; 32];
        let set = ChannelSet::from_config(&config(&[
            channel(short, 16, false, b"128-bit"),
            channel(long, 32, false, b"256-bit"),
        ]));

        let short_payload = encrypted(&short[..16], b"short key");
        let long_payload = encrypted(&long, b"long key");

        let mut pt_buf = [0u8; 256];
        let (short_hash, short_fields) = set
            .try_decrypt(&short_payload, &mut pt_buf)
            .expect("the 128-bit entry must decrypt");
        assert_eq!(short_hash, channel_hash_var(&short[..16]));
        assert_eq!(
            plaintext_text(&short_fields, &pt_buf),
            b"short key",
            "128-bit channels hash and MAC over secret[..16]"
        );

        let (long_hash, long_fields) = set
            .try_decrypt(&long_payload, &mut pt_buf)
            .expect("the 256-bit entry must decrypt");
        assert_eq!(long_hash, channel_hash_var(&long));
        assert_eq!(plaintext_text(&long_fields, &pt_buf), b"long key");
    }

    #[test]
    fn truncated_misaligned_and_empty_payloads_return_none_without_panicking() {
        let secret = [0x33u8; 32];
        let set = ChannelSet::from_config(&config(&[channel(secret, 32, false, b"family")]));
        let hash = channel_hash_var(&secret);
        let valid = encrypted(&secret, b"valid");
        let mut pt_buf = [0u8; 256];

        assert_eq!(set.try_decrypt(&[], &mut pt_buf), None);
        assert_eq!(set.try_decrypt(&[hash], &mut pt_buf), None);
        assert_eq!(set.try_decrypt(&[hash, 0], &mut pt_buf), None);
        assert_eq!(set.try_decrypt(&valid[..3], &mut pt_buf), None);
        assert_eq!(set.try_decrypt(&valid[..18], &mut pt_buf), None);
        assert_eq!(
            set.try_decrypt(&valid[..valid.len() - 1], &mut pt_buf),
            None,
            "a non-block-aligned ciphertext is a decode failure, not a panic"
        );
    }

    #[test]
    fn matching_hash_with_the_wrong_secret_returns_none() {
        let (wrong, right, hash) = colliding_secrets();
        let set = ChannelSet::from_config(&config(&[channel(wrong, 32, false, b"wrong")]));
        assert_eq!(
            set.secret_for_hash(hash).expect("hash matches").secret(),
            &wrong[..]
        );

        let payload = encrypted(&right, b"right key, wrong hash owner");
        let mut pt_buf = [0u8; 256];
        assert_eq!(
            set.try_decrypt(&payload, &mut pt_buf),
            None,
            "the MAC must fail when only the 1-byte hash matches"
        );
    }

    #[test]
    fn secret_for_hash_picks_the_lowest_index_under_a_collision() {
        let (first, second, hash) = colliding_secrets();
        let set = ChannelSet::from_config(&config(&[
            channel(first, 32, false, b"first"),
            channel(second, 32, false, b"second"),
        ]));
        assert_eq!(
            set.secret_for_hash(hash)
                .expect("collision resolves")
                .secret(),
            &first[..],
            "lowest config index wins deterministically"
        );
        assert!(set.secret_for_hash(hash.wrapping_add(1)).is_none());
    }

    // ── Stage C: the default channel (ADR-0019 §D3/§D4) ────────────────

    #[test]
    fn default_hash_is_the_flagged_entry_even_when_it_is_not_first() {
        let first = [0x11u8; 32];
        let flagged = [0x22u8; 32];
        let set = ChannelSet::from_config(&config(&[
            channel(first, 32, false, b"first"),
            channel(flagged, 32, true, b"default"),
        ]));
        assert_eq!(
            set.default_hash(),
            Some(channel_hash_var(&flagged)),
            "the default is the flagged entry, not index 0"
        );
    }

    #[test]
    fn default_hash_falls_back_to_the_first_entry_with_no_flag() {
        // A legacy blob whose flag was lost: `default_channel()`'s `else
        // first` arm must still name entry 0, so the UI and dispatcher agree.
        let first = [0x11u8; 32];
        let mut cfg = config(&[
            channel(first, 32, true, b"first"),
            channel([0x22u8; 32], 32, false, b"second"),
        ]);
        cfg.channels[..cfg.channel_count as usize]
            .iter_mut()
            .for_each(|ch| ch.primary = false);
        let set = ChannelSet::from_config(&cfg);
        assert_eq!(set.default_hash(), Some(channel_hash_var(&first)));
    }

    #[test]
    fn default_hash_is_none_for_the_empty_set() {
        let set = ChannelSet::from_config(&ProvisionedConfig::empty());
        assert!(set.is_empty());
        assert_eq!(set.default_hash(), None, "zero channels ⇒ zero default");
    }

    #[test]
    fn from_single_defaults_to_its_only_entry() {
        let secret = [0x33u8; 32];
        let set = ChannelSet::from_single(secret, 16);
        assert_eq!(set.len(), 1);
        assert_eq!(set.default_hash(), Some(channel_hash_var(&secret[..16])));
    }

    // ── Stage B: TX routing ──────────────────────────────────────────────

    #[test]
    fn non_default_entry_seven_transmits_under_its_own_secret() {
        // The ADR's explicit Stage B case: eight channels, entry 0 is the
        // default, and the send targets entry 7. Resolution must not consult
        // `primary`.
        let secrets: Vec<[u8; 32]> = (1u8..=8).map(|b| [b; 32]).collect();
        let channels: Vec<Channel> = secrets
            .iter()
            .enumerate()
            .map(|(i, secret)| channel(*secret, 32, i == 0, b"channel"))
            .collect();
        let set = ChannelSet::from_config(&config(&channels));
        let target_hash = channel_hash_var(&secrets[7]);
        assert_ne!(target_hash, channel_hash_var(&secrets[0]));

        let key = set
            .secret_for_hash(target_hash)
            .expect("entry 7 must resolve even though entry 0 is default");
        assert_eq!(key.secret(), &secrets[7][..]);

        let payload = encrypted(key.secret(), b"sent on entry seven");
        let mut pt_buf = [0u8; 256];
        let (hash, fields) = set
            .try_decrypt(&payload, &mut pt_buf)
            .expect("the non-default frame must decode under its own channel");
        assert_eq!(hash, target_hash);
        assert_eq!(plaintext_text(&fields, &pt_buf), b"sent on entry seven");

        // The same frame must NOT decode under entry 0's key.
        let mut entry_zero_only = [0u8; 256];
        assert!(
            decode_grp_txt_var(&secrets[0], &payload, &mut entry_zero_only).is_err(),
            "a non-default send is encrypted for its own channel, not the default"
        );
    }

    #[test]
    fn unknown_hash_resolves_to_no_key_and_the_refusal_is_constructible() {
        let secret = [0x44u8; 32];
        let set = ChannelSet::from_config(&config(&[channel(secret, 32, true, b"family")]));
        let unknown = channel_hash_var(&[0x99u8; 32]);
        assert_ne!(unknown, channel_hash_var(&secret));

        assert!(set.secret_for_hash(unknown).is_none());
        assert_eq!(
            set.try_decrypt(&encrypted(&[0x99u8; 32], b"no route"), &mut [0u8; 256]),
            None
        );

        let refusal = crate::ui::GroupSendRefusal::unresolved(unknown);
        assert_eq!(refusal.channel_hash, unknown);
        assert!(refusal.reason.contains("0x"));
        assert!(refusal.reason.contains("not provisioned"));
    }
}
