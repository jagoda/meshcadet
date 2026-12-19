// SPDX-License-Identifier: GPL-3.0-only
//! Provisioning-codec golden-vector generator.
//!
//! `site/provisioner/codec.js` is a hand-ported, pure-JS reimplementation of
//! `protocol::provisioning` (+ the `FRAME_RSP_HISTORY_ENTRY` codec in
//! `protocol::history`) — see `docs/adr/0007-provisioner-codec.md` for why
//! it's pure JS instead of WASM. A hand port has no compiler to catch wire
//! drift, so this module is the guard: it calls the REAL Rust encode/decode
//! functions (the single source of truth) to build a representative set of
//! frames, and emits them as JSON so a JS test harness can assert its own
//! codec reproduces every one byte-for-byte
//! (`site/provisioner/codec.conformance.test.mjs`, driven by
//! `.github/workflows/pages-check.yml`).
//!
//! # Vector shape
//!
//! Each vector is either:
//! - `"direction": "encode"` — a host→device command. `params` are the
//!   logical inputs; the JS codec must call its own `encode*` function with
//!   the same params and reproduce `frame_hex`/`payload_hex` exactly.
//! - `"direction": "decode"` — a device→host response. `frame_hex` is built
//!   by the REAL Rust `encode_*` function, and `expect` is populated from
//!   the REAL Rust `decode_*` function's output (a full encode→decode round
//!   trip through the Rust codec, not hand-copied input values) — so a
//!   vector can never silently encode an encode/decode asymmetry that
//!   doesn't already exist in the Rust codec itself. The JS codec must
//!   decode `frame_hex` and reproduce `expect` field-for-field.
//!
//! Frame-only response types (`RSP_OK`, `RSP_CONTACTS_DONE`,
//! `RSP_CHANNELS_DONE`, `RSP_HISTORY_DONE`) carry `"op": "frame_only"` and no
//! `expect` — there is no payload struct, just an empty-payload frame to
//! round-trip through `decode_frame`.
//!
//! `#[cfg(test)]` below is the "cargo test fixture" half of the mission's
//! Scope item 2: a self-check that every generated vector's `frame_hex`
//! actually re-decodes (via `decode_frame`) to the `frame_type`/`payload_hex`
//! recorded alongside it, catching a bug in this generator itself before it
//! ever reaches the JS side.

use protocol::history::{
    decode_rsp_history_entry, encode_rsp_history_entry, HistoryEntry, HistoryMsgType,
};
use protocol::provisioning::*;
use protocol::{build_self_advert_card, Identity, MAX_ADVERT_CARD_LEN};

// ── Minimal JSON writer ──────────────────────────────────────────────────────
//
// Hand-rolled rather than pulling in serde_json: this generator emits ~30
// fixed-shape records, and the consumer is a plain-JS `JSON.parse` — no need
// for a derive-based serializer to produce that.

#[derive(Debug, Clone)]
pub enum Json {
    Bool(bool),
    Num(i64),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(&'static str, Json)>),
}

impl Json {
    fn write(&self, out: &mut String) {
        match self {
            Json::Bool(v) => out.push_str(if *v { "true" } else { "false" }),
            Json::Num(v) => out.push_str(&v.to_string()),
            Json::Str(v) => {
                out.push('"');
                for c in v.chars() {
                    match c {
                        '"' => out.push_str("\\\""),
                        '\\' => out.push_str("\\\\"),
                        '\n' => out.push_str("\\n"),
                        '\r' => out.push_str("\\r"),
                        '\t' => out.push_str("\\t"),
                        c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
                        c => out.push(c),
                    }
                }
                out.push('"');
            }
            Json::Arr(items) => {
                out.push('[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    item.write(out);
                }
                out.push(']');
            }
            Json::Obj(pairs) => {
                out.push('{');
                for (i, (k, v)) in pairs.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    out.push('"');
                    out.push_str(k);
                    out.push_str("\":");
                    v.write(out);
                }
                out.push('}');
            }
        }
    }
}

fn hexj(bytes: &[u8]) -> Json {
    Json::Str(hex::encode(bytes))
}

fn s(text: &str) -> Json {
    Json::Str(text.to_string())
}

fn n(v: i64) -> Json {
    Json::Num(v)
}

fn b(v: bool) -> Json {
    Json::Bool(v)
}

// ── Vector ────────────────────────────────────────────────────────────────────

struct Vector {
    name: &'static str,
    op: &'static str,
    direction: &'static str,
    frame_type: u8,
    frame_hex: String,
    payload_hex: String,
    params: Option<Json>,
    expect: Option<Json>,
}

impl Vector {
    fn to_json(&self) -> Json {
        let mut pairs = vec![
            ("name", s(self.name)),
            ("op", s(self.op)),
            ("direction", s(self.direction)),
            ("frame_type", n(self.frame_type as i64)),
            ("frame_hex", s(&self.frame_hex)),
            ("payload_hex", s(&self.payload_hex)),
        ];
        if let Some(p) = &self.params {
            pairs.push(("params", p.clone()));
        }
        if let Some(e) = &self.expect {
            pairs.push(("expect", e.clone()));
        }
        Json::Obj(pairs)
    }
}

fn frame_hex_for(frame_type: u8, payload: &[u8]) -> String {
    let mut buf = [0u8; 512];
    let flen = encode_frame(frame_type, payload, &mut buf);
    hex::encode(&buf[..flen])
}

fn encode_vector(
    name: &'static str,
    op: &'static str,
    frame_type: u8,
    payload: &[u8],
    params: Json,
) -> Vector {
    Vector {
        name,
        op,
        direction: "encode",
        frame_type,
        frame_hex: frame_hex_for(frame_type, payload),
        payload_hex: hex::encode(payload),
        params: Some(params),
        expect: None,
    }
}

fn decode_vector(
    name: &'static str,
    op: &'static str,
    frame_type: u8,
    payload: &[u8],
    expect: Json,
) -> Vector {
    Vector {
        name,
        op,
        direction: "decode",
        frame_type,
        frame_hex: frame_hex_for(frame_type, payload),
        payload_hex: hex::encode(payload),
        params: None,
        expect: Some(expect),
    }
}

fn frame_only_vector(name: &'static str, frame_type: u8) -> Vector {
    Vector {
        name,
        op: "frame_only",
        direction: "decode",
        frame_type,
        frame_hex: frame_hex_for(frame_type, &[]),
        payload_hex: String::new(),
        params: None,
        expect: None,
    }
}

// ── Response-payload builders: encode via Rust, then decode via Rust, then
//    serialize the DECODED struct — never the hand-picked inputs — as
//    `expect`. ─────────────────────────────────────────────────────────────

fn rsp_status_expect_json(d: &RspStatusPayload) -> Json {
    Json::Obj(vec![
        ("provisioned", b(d.provisioned)),
        ("pubkey", hexj(&d.pubkey)),
        ("contact_count", n(d.contact_count as i64)),
        ("channel_count", n(d.channel_count as i64)),
        ("gps_has_fix", b(d.gps_has_fix)),
        ("gps_lat_e7", n(d.gps_lat_e7 as i64)),
        ("gps_lon_e7", n(d.gps_lon_e7 as i64)),
        ("gps_fix_age_secs", n(d.gps_fix_age_secs as i64)),
        ("gps_clock_synced", b(d.gps_clock_synced)),
        (
            "gps_clock_sync_age_secs",
            n(d.gps_clock_sync_age_secs as i64),
        ),
        ("battery_percent", n(d.battery_percent as i64)),
        ("battery_charging", b(d.battery_charging)),
        ("battery_raw_mv", n(d.battery_raw_mv as i64)),
        ("battery_held_raw_mv", n(d.battery_held_raw_mv as i64)),
        ("battery_level", n(d.battery_level as i64)),
        ("battery_confirmed", b(d.battery_confirmed)),
    ])
}

fn rsp_status_vector(name: &'static str, payload_in: RspStatusPayload) -> Vector {
    let mut buf = [0u8; 64];
    let plen = encode_rsp_status(&payload_in, &mut buf);
    let d = decode_rsp_status(&buf[..plen]).expect("golden generator: rsp_status self-decode");
    let expect = rsp_status_expect_json(&d);
    decode_vector(name, "rsp_status", FRAME_RSP_STATUS, &buf[..plen], expect)
}

/// Builds a golden vector for `decode_rsp_status`'s legacy short-payload
/// backward-compatibility path (ADR-0002's staged-rollout amendments): a
/// firmware/host pairing where one side predates `battery_raw_mv` (55-byte
/// payload) or `battery_held_raw_mv` (57-byte payload) must still decode,
/// with the missing trailing field(s) defaulting to `0` — see
/// `protocol::provisioning::decode_rsp_status`'s own doc comment and its
/// `rsp_status_legacy_*_byte_payload_decodes_with_zero_*` tests, which this
/// mirrors on the JS side.
fn rsp_status_truncated_vector(
    name: &'static str,
    payload_in: RspStatusPayload,
    truncate_to: usize,
) -> Vector {
    let mut buf = [0u8; 64];
    let plen = encode_rsp_status(&payload_in, &mut buf);
    assert!(
        truncate_to <= plen,
        "{name}: truncate_to exceeds encoded length"
    );
    let truncated = &buf[..truncate_to];
    let d = decode_rsp_status(truncated)
        .expect("golden generator: rsp_status legacy-length self-decode");
    let expect = rsp_status_expect_json(&d);
    decode_vector(name, "rsp_status", FRAME_RSP_STATUS, truncated, expect)
}

fn rsp_identity_vector(name: &'static str, pubkey: [u8; 32], device_name: &[u8]) -> Vector {
    let mut buf = [0u8; 64];
    let plen = encode_rsp_identity(&pubkey, device_name, &mut buf);
    let d = decode_rsp_identity(&buf[..plen]).expect("golden generator: rsp_identity self-decode");
    let expect = Json::Obj(vec![
        ("pubkey", hexj(&d.pubkey)),
        ("pub_hash", n(d.pub_hash as i64)),
        (
            "device_name",
            s(std::str::from_utf8(&d.device_name[..d.device_name_len as usize]).unwrap()),
        ),
        ("device_name_len", n(d.device_name_len as i64)),
    ]);
    decode_vector(
        name,
        "rsp_identity",
        FRAME_RSP_IDENTITY,
        &buf[..plen],
        expect,
    )
}

fn rsp_contact_vector(
    name: &'static str,
    index: u8,
    pubkey: [u8; 32],
    telemetry_enable: bool,
    display_name: &[u8],
) -> Vector {
    let mut buf = [0u8; 64];
    let plen = encode_rsp_contact(index, &pubkey, telemetry_enable, display_name, &mut buf);
    let d = decode_rsp_contact(&buf[..plen]).expect("golden generator: rsp_contact self-decode");
    let expect = Json::Obj(vec![
        ("index", n(d.index as i64)),
        ("pubkey", hexj(&d.pubkey)),
        ("telemetry_enable", b(d.telemetry_enable)),
        (
            "display_name",
            s(std::str::from_utf8(&d.display_name[..d.display_name_len as usize]).unwrap()),
        ),
        ("display_name_len", n(d.display_name_len as i64)),
    ]);
    decode_vector(name, "rsp_contact", FRAME_RSP_CONTACT, &buf[..plen], expect)
}

fn rsp_channel_vector(
    name: &'static str,
    index: u8,
    channel_hash: u8,
    key_len: u8,
    primary: bool,
    ch_name: &[u8],
) -> Vector {
    let mut buf = [0u8; 64];
    let plen = encode_rsp_channel(index, channel_hash, key_len, primary, ch_name, &mut buf);
    let d = decode_rsp_channel(&buf[..plen]).expect("golden generator: rsp_channel self-decode");
    let expect = Json::Obj(vec![
        ("index", n(d.index as i64)),
        ("channel_hash", n(d.channel_hash as i64)),
        ("key_len", n(d.key_len as i64)),
        ("primary", b(d.primary)),
        (
            "name",
            s(std::str::from_utf8(&d.name[..d.name_len as usize]).unwrap()),
        ),
        ("name_len", n(d.name_len as i64)),
    ]);
    decode_vector(name, "rsp_channel", FRAME_RSP_CHANNEL, &buf[..plen], expect)
}

fn rsp_room_vector(
    name: &'static str,
    index: u8,
    pubkey: [u8; 32],
    sync_since: u32,
    permissions: u8,
    out_path: &[u8],
    room_name: &[u8],
) -> Vector {
    let mut buf = [0u8; 160];
    let plen = encode_rsp_room(
        index,
        &pubkey,
        sync_since,
        permissions,
        out_path,
        room_name,
        &mut buf,
    );
    let d = decode_rsp_room(&buf[..plen]).expect("golden generator: rsp_room self-decode");
    let expect = Json::Obj(vec![
        ("index", n(d.index as i64)),
        ("pubkey", hexj(&d.pubkey)),
        ("sync_since", n(d.sync_since as i64)),
        ("permissions", n(d.permissions as i64)),
        ("out_path", hexj(&d.out_path[..d.out_path_len as usize])),
        ("out_path_len", n(d.out_path_len as i64)),
        (
            "name",
            s(std::str::from_utf8(&d.name[..d.name_len as usize]).unwrap()),
        ),
        ("name_len", n(d.name_len as i64)),
    ]);
    decode_vector(name, "rsp_room", FRAME_RSP_ROOM, &buf[..plen], expect)
}

fn rsp_lock_vector(
    name: &'static str,
    lock_flags: u8,
    lock_timeout_s: u16,
    pin_set: bool,
) -> Vector {
    let payload_in = RspLockPayload {
        lock_flags,
        lock_timeout_s,
        pin_set,
    };
    let mut buf = [0u8; 8];
    let plen = encode_rsp_lock(&payload_in, &mut buf);
    let d = decode_rsp_lock(&buf[..plen]).expect("golden generator: rsp_lock self-decode");
    let expect = Json::Obj(vec![
        ("lock_flags", n(d.lock_flags as i64)),
        ("lock_timeout_s", n(d.lock_timeout_s as i64)),
        ("pin_set", b(d.pin_set)),
    ]);
    decode_vector(name, "rsp_lock", FRAME_RSP_LOCK, &buf[..plen], expect)
}

fn rsp_region_vector(name: &'static str, region_name: &[u8]) -> Vector {
    let mut buf = [0u8; 32];
    let plen =
        encode_rsp_region(region_name, &mut buf).expect("golden generator: rsp_region encode");
    let d = decode_rsp_region(&buf[..plen]).expect("golden generator: rsp_region self-decode");
    let expect = Json::Obj(vec![
        (
            "name",
            s(std::str::from_utf8(&d.name[..d.name_len as usize]).unwrap()),
        ),
        ("name_len", n(d.name_len as i64)),
    ]);
    decode_vector(name, "rsp_region", FRAME_RSP_REGION, &buf[..plen], expect)
}

fn rsp_device_info_vector(
    name: &'static str,
    board: &[u8],
    protocol_version: u8,
    flags: u8,
) -> Vector {
    let payload = RspDeviceInfoPayload::new(board, protocol_version, flags)
        .expect("golden generator: rsp_device_info payload");
    let mut buf = [0u8; RSP_DEVICE_INFO_PAYLOAD_LEN];
    let plen = encode_rsp_device_info(&payload, &mut buf)
        .expect("golden generator: rsp_device_info encode");
    let d = decode_rsp_device_info(&buf[..plen])
        .expect("golden generator: rsp_device_info self-decode");
    let expect = Json::Obj(vec![
        ("board", s(d.board_slug())),
        ("board_len", n(d.board_len as i64)),
        ("protocol_version", n(d.protocol_version as i64)),
        ("flags", n(d.flags as i64)),
    ]);
    decode_vector(
        name,
        "rsp_device_info",
        FRAME_RSP_DEVICE_INFO,
        &buf[..plen],
        expect,
    )
}

fn rsp_notif_defaults_vector(name: &'static str, visual: bool, audible: bool) -> Vector {
    let payload_in = NotifDefaultsPayload { visual, audible };
    let mut buf = [0u8; 8];
    let plen = encode_rsp_notif_defaults(&payload_in, &mut buf);
    let d = decode_rsp_notif_defaults(&buf[..plen])
        .expect("golden generator: rsp_notif_defaults self-decode");
    let expect = Json::Obj(vec![("visual", b(d.visual)), ("audible", b(d.audible))]);
    decode_vector(
        name,
        "rsp_notif_defaults",
        FRAME_RSP_NOTIF_DEFAULTS,
        &buf[..plen],
        expect,
    )
}

fn rsp_error_vector(name: &'static str, error_code: u8, msg: &[u8]) -> Vector {
    let mut buf = [0u8; 128];
    let plen = encode_rsp_error(error_code, msg, &mut buf);
    let d = decode_rsp_error(&buf[..plen]).expect("golden generator: rsp_error self-decode");
    let expect = Json::Obj(vec![
        ("error_code", n(d.error_code as i64)),
        (
            "msg",
            s(std::str::from_utf8(&d.msg[..d.msg_len as usize]).unwrap()),
        ),
        ("msg_len", n(d.msg_len as i64)),
    ]);
    decode_vector(name, "rsp_error", FRAME_RSP_ERROR, &buf[..plen], expect)
}

fn rsp_history_entry_vector(
    name: &'static str,
    index: u8,
    sender_hash: u8,
    msg_type: HistoryMsgType,
    timestamp: u32,
    text: &[u8],
    is_ours: bool,
) -> Vector {
    let mut text_buf = [0u8; protocol::history::MAX_HISTORY_TEXT_LEN];
    text_buf[..text.len()].copy_from_slice(text);
    let entry = HistoryEntry {
        sender_hash,
        msg_type,
        timestamp,
        text: text_buf,
        text_len: text.len() as u8,
    };
    let mut buf = [0u8; protocol::history::MAX_RSP_HISTORY_ENTRY_PAYLOAD];
    let plen = encode_rsp_history_entry(index, &entry, is_ours, &mut buf);
    let (d_index, d_entry, d_is_ours) = decode_rsp_history_entry(&buf[..plen])
        .expect("golden generator: rsp_history_entry self-decode");
    let expect = Json::Obj(vec![
        ("index", n(d_index as i64)),
        ("sender_hash", n(d_entry.sender_hash as i64)),
        ("msg_type", n(d_entry.msg_type as i64)),
        ("timestamp", n(d_entry.timestamp as i64)),
        (
            "text",
            s(std::str::from_utf8(&d_entry.text[..d_entry.text_len as usize]).unwrap()),
        ),
        ("text_len", n(d_entry.text_len as i64)),
        ("is_ours", b(d_is_ours)),
    ]);
    decode_vector(
        name,
        "rsp_history_entry",
        FRAME_RSP_HISTORY_ENTRY,
        &buf[..plen],
        expect,
    )
}

/// Builds a golden vector for `FRAME_RSP_ADVERT`: the device's signed
/// self-advert "biz card", carried as the frame's ENTIRE payload verbatim
/// (no inner length field — see `FRAME_RSP_ADVERT`'s doc comment in
/// `provisioning.rs`). Unlike every other decode vector, there is no
/// `protocol::provisioning::decode_*` function to round-trip through: the
/// card is opaque signed bytes the host/browser can only validate
/// structurally and pass through (see `Session::query_advert`,
/// `host/src/session.rs`), never parse into fields. `expect` is therefore
/// just the card's own hex — proving codec.js's `decodeRspAdvert` reproduces
/// the payload verbatim after its structural sanity check passes, exactly
/// mirroring what the Rust host CLI does with the same bytes.
fn rsp_advert_vector(
    name: &'static str,
    seed: [u8; 32],
    timestamp: u32,
    card_name: &str,
) -> Vector {
    let identity = Identity::from_seed(seed);
    let mut card_buf = [0u8; MAX_ADVERT_CARD_LEN];
    let n_card = build_self_advert_card(&identity, timestamp, card_name, &mut card_buf);
    let card = &card_buf[..n_card];
    decode_vector(
        name,
        "rsp_advert",
        FRAME_RSP_ADVERT,
        card,
        Json::Str(hex::encode(card)),
    )
}

fn rsp_config_chunk_vector(name: &'static str, offset: u16, data: &[u8]) -> Vector {
    let mut buf = [0u8; 160];
    let plen = encode_rsp_config_chunk(offset, data, &mut buf)
        .expect("golden generator: rsp_config_chunk encode");
    let d = decode_rsp_config_chunk(&buf[..plen])
        .expect("golden generator: rsp_config_chunk self-decode");
    let expect = Json::Obj(vec![
        ("offset", n(d.offset as i64)),
        ("data_len", n(d.data_len as i64)),
        ("data", hexj(&d.data)),
    ]);
    decode_vector(
        name,
        "rsp_config_chunk",
        FRAME_RSP_CONFIG_CHUNK,
        &buf[..plen],
        expect,
    )
}

fn rsp_config_done_vector(name: &'static str, total_len: u16, crc32: u32, version: u8) -> Vector {
    let mut buf = [0u8; 16];
    let plen = encode_rsp_config_done(total_len, crc32, version, &mut buf);
    let d = decode_rsp_config_done(&buf[..plen])
        .expect("golden generator: rsp_config_done self-decode");
    let expect = Json::Obj(vec![
        ("total_len", n(d.total_len as i64)),
        ("crc32", n(d.crc32 as i64)),
        ("version", n(d.version as i64)),
    ]);
    decode_vector(
        name,
        "rsp_config_done",
        FRAME_RSP_CONFIG_DONE,
        &buf[..plen],
        expect,
    )
}

// ── The vector set ───────────────────────────────────────────────────────────

// The leading run of `v.push(encode_vector(..))` calls right after `Vec::new()`
// trips `vec_init_then_push`, but the full vector set below is not a single
// mechanical literal — most entries are built from scoped `{ .. }` blocks with
// their own local bindings (encode buffers, decoded structs), so a `vec![]`
// rewrite isn't a clean, mechanical translation.
#[allow(clippy::vec_init_then_push)]
fn build_vectors() -> Vec<Vector> {
    let mut v = Vec::new();

    // ── Commands (encode direction) ─────────────────────────────────────────

    v.push(encode_vector(
        "query_status",
        "query_status",
        FRAME_QUERY_STATUS,
        &[],
        Json::Obj(vec![]),
    ));
    v.push(encode_vector(
        "query_contacts",
        "query_contacts",
        FRAME_QUERY_CONTACTS,
        &[],
        Json::Obj(vec![]),
    ));
    v.push(encode_vector(
        "query_channels",
        "query_channels",
        FRAME_QUERY_CHANNELS,
        &[],
        Json::Obj(vec![]),
    ));
    v.push(encode_vector(
        "query_rooms",
        "query_rooms",
        FRAME_QUERY_ROOMS,
        &[],
        Json::Obj(vec![]),
    ));

    {
        // Payload: `host_unix_time(4 LE)` — the browser sends its own wall-clock
        // unix time here since this USB-only, host-driven path is independent
        // of GPS/the GPS shield's RTC either way; see FRAME_QUERY_ADVERT's doc
        // comment in provisioning.rs.
        let host_unix_time: u32 = 0x6789_ABCD;
        let mut buf = [0u8; 4];
        let plen = encode_query_advert(host_unix_time, &mut buf);
        v.push(encode_vector(
            "query_advert",
            "query_advert",
            FRAME_QUERY_ADVERT,
            &buf[..plen],
            Json::Obj(vec![("host_unix_time", n(host_unix_time as i64))]),
        ));
    }

    {
        let pubkey = [0xABu8; 32];
        let name = b"Alice";
        let mut buf = [0u8; 64];
        let plen = encode_add_contact(&pubkey, true, name, &mut buf);
        v.push(encode_vector(
            "add_contact_with_name",
            "add_contact",
            FRAME_ADD_CONTACT,
            &buf[..plen],
            Json::Obj(vec![
                ("pubkey", hexj(&pubkey)),
                ("telemetry_enable", b(true)),
                ("name", s(std::str::from_utf8(name).unwrap())),
            ]),
        ));
    }
    {
        let pubkey = [0x11u8; 32];
        let mut buf = [0u8; 64];
        let plen = encode_add_contact(&pubkey, false, &[], &mut buf);
        v.push(encode_vector(
            "add_contact_no_name",
            "add_contact",
            FRAME_ADD_CONTACT,
            &buf[..plen],
            Json::Obj(vec![
                ("pubkey", hexj(&pubkey)),
                ("telemetry_enable", b(false)),
                ("name", s("")),
            ]),
        ));
    }
    {
        let pubkey = [0x22u8; 32];
        let mut buf = [0u8; 32];
        let plen = encode_del_contact(&pubkey, &mut buf);
        v.push(encode_vector(
            "del_contact",
            "del_contact",
            FRAME_DEL_CONTACT,
            &buf[..plen],
            Json::Obj(vec![("pubkey", hexj(&pubkey))]),
        ));
    }
    {
        let pubkey = [0xB1u8; 32];
        let mut buf = [0u8; 80];
        let plen = encode_update_contact(&pubkey, Some(true), None, &mut buf)
            .expect("golden generator: update_contact telemetry encode");
        v.push(encode_vector(
            "update_contact_telemetry_only",
            "update_contact",
            FRAME_UPDATE_CONTACT,
            &buf[..plen],
            Json::Obj(vec![
                ("pubkey", hexj(&pubkey)),
                ("telemetry_enable", b(true)),
            ]),
        ));
    }
    {
        let pubkey = [0xB2u8; 32];
        let name = b"Alice Renamed";
        let mut buf = [0u8; 80];
        let plen = encode_update_contact(&pubkey, None, Some(name), &mut buf)
            .expect("golden generator: update_contact name encode");
        v.push(encode_vector(
            "update_contact_name_only",
            "update_contact",
            FRAME_UPDATE_CONTACT,
            &buf[..plen],
            Json::Obj(vec![
                ("pubkey", hexj(&pubkey)),
                ("name", s(std::str::from_utf8(name).unwrap())),
            ]),
        ));
    }
    {
        let pubkey = [0xB3u8; 32];
        let name = b"Bob";
        let mut buf = [0u8; 80];
        let plen = encode_update_contact(&pubkey, Some(false), Some(name), &mut buf)
            .expect("golden generator: update_contact both encode");
        v.push(encode_vector(
            "update_contact_name_and_telemetry",
            "update_contact",
            FRAME_UPDATE_CONTACT,
            &buf[..plen],
            Json::Obj(vec![
                ("pubkey", hexj(&pubkey)),
                ("telemetry_enable", b(false)),
                ("name", s(std::str::from_utf8(name).unwrap())),
            ]),
        ));
    }
    {
        let secret = [0x6Du8; 32];
        let name = b"family";
        let mut buf = [0u8; 70];
        let plen = encode_add_channel(&secret, 32, true, name, &mut buf);
        v.push(encode_vector(
            "add_channel_primary_256",
            "add_channel",
            FRAME_ADD_CHANNEL,
            &buf[..plen],
            Json::Obj(vec![
                ("secret", hexj(&secret)),
                ("key_len", n(32)),
                ("primary", b(true)),
                ("name", s(std::str::from_utf8(name).unwrap())),
            ]),
        ));
    }
    {
        let secret = [0x6Du8; 32];
        let name = b"family-renamed";
        let mut buf = [0u8; 80];
        let plen = encode_update_channel(&secret, name, &mut buf)
            .expect("golden generator: update_channel encode");
        v.push(encode_vector(
            "update_channel_rename",
            "update_channel",
            FRAME_UPDATE_CHANNEL,
            &buf[..plen],
            Json::Obj(vec![
                ("secret", hexj(&secret)),
                ("name", s(std::str::from_utf8(name).unwrap())),
            ]),
        ));
    }
    {
        let mut secret = [0u8; 32];
        secret[..16].copy_from_slice(&[0xABu8; 16]);
        let name = b"family128";
        let mut buf = [0u8; 70];
        let plen = encode_add_channel(&secret, 16, false, name, &mut buf);
        v.push(encode_vector(
            "add_channel_secondary_128",
            "add_channel",
            FRAME_ADD_CHANNEL,
            &buf[..plen],
            Json::Obj(vec![
                ("secret", hexj(&secret)),
                ("key_len", n(16)),
                ("primary", b(false)),
                ("name", s(std::str::from_utf8(name).unwrap())),
            ]),
        ));
    }
    {
        let secret = [0x33u8; 32];
        let mut buf = [0u8; 32];
        let plen = encode_del_channel(&secret, &mut buf);
        v.push(encode_vector(
            "del_channel",
            "del_channel",
            FRAME_DEL_CHANNEL,
            &buf[..plen],
            Json::Obj(vec![("secret", hexj(&secret))]),
        ));
    }
    {
        let pubkey = [0x5Au8; 32];
        let password = b"hunter2";
        let name = b"Lobby";
        let mut buf = [0u8; 64];
        let plen = encode_add_room(&pubkey, password, name, &mut buf);
        v.push(encode_vector(
            "add_room_with_password_and_name",
            "add_room",
            FRAME_ADD_ROOM,
            &buf[..plen],
            Json::Obj(vec![
                ("pubkey", hexj(&pubkey)),
                ("guest_password", s(std::str::from_utf8(password).unwrap())),
                ("name", s(std::str::from_utf8(name).unwrap())),
            ]),
        ));
    }
    {
        let pubkey = [0x5Bu8; 32];
        let mut buf = [0u8; 64];
        let plen = encode_add_room(&pubkey, &[], &[], &mut buf);
        v.push(encode_vector(
            "add_room_no_password_no_name",
            "add_room",
            FRAME_ADD_ROOM,
            &buf[..plen],
            Json::Obj(vec![
                ("pubkey", hexj(&pubkey)),
                ("guest_password", s("")),
                ("name", s("")),
            ]),
        ));
    }
    {
        let pubkey = [0x5Du8; 32];
        let mut buf = [0u8; 32];
        let plen = encode_del_room(&pubkey, &mut buf);
        v.push(encode_vector(
            "del_room",
            "del_room",
            FRAME_DEL_ROOM,
            &buf[..plen],
            Json::Obj(vec![("pubkey", hexj(&pubkey))]),
        ));
    }
    {
        let pubkey = [0x5Eu8; 32];
        let name = b"Lobby Renamed";
        let mut buf = [0u8; 80];
        let plen = encode_update_room(&pubkey, name, &mut buf)
            .expect("golden generator: update_room encode");
        v.push(encode_vector(
            "update_room_rename",
            "update_room",
            FRAME_UPDATE_ROOM,
            &buf[..plen],
            Json::Obj(vec![
                ("pubkey", hexj(&pubkey)),
                ("name", s(std::str::from_utf8(name).unwrap())),
            ]),
        ));
    }
    {
        let pubkey = [0x5Fu8; 32];
        let mut buf = [0u8; 80];
        let plen = encode_update_room(&pubkey, &[], &mut buf)
            .expect("golden generator: update_room clear encode");
        v.push(encode_vector(
            "update_room_clear_name",
            "update_room",
            FRAME_UPDATE_ROOM,
            &buf[..plen],
            Json::Obj(vec![("pubkey", hexj(&pubkey)), ("name", s(""))]),
        ));
    }
    {
        let mut buf = [0u8; 8];
        let plen = encode_set_notif_defaults(true, false, &mut buf);
        v.push(encode_vector(
            "set_notif_defaults",
            "set_notif_defaults",
            FRAME_SET_NOTIF_DEFAULTS,
            &buf[..plen],
            Json::Obj(vec![("visual", b(true)), ("audible", b(false))]),
        ));
    }
    v.push(encode_vector(
        "query_notif_defaults",
        "query_notif_defaults",
        FRAME_QUERY_NOTIF_DEFAULTS,
        &[],
        Json::Obj(vec![]),
    ));
    // The read-back half: the SAME `visual(1) | audible(1)` payload the SET
    // vector above carries, built through the real Rust encoder and decoded
    // by the real Rust decoder, so the JS codec cannot drift on either the
    // bytes or the field names. Both non-default combinations are covered
    // (the all-false and all-true pairs pin the flag polarity).
    v.push(rsp_notif_defaults_vector(
        "rsp_notif_defaults_visual_only",
        true,
        false,
    ));
    v.push(rsp_notif_defaults_vector(
        "rsp_notif_defaults_both_on",
        true,
        true,
    ));
    {
        let pin = b"1234";
        let mut buf = [0u8; 32];
        let plen = encode_set_pin(pin, &mut buf);
        v.push(encode_vector(
            "set_pin",
            "set_pin",
            FRAME_SET_PIN,
            &buf[..plen],
            Json::Obj(vec![("pin", s(std::str::from_utf8(pin).unwrap()))]),
        ));
    }
    {
        // Empty pin => pin lock disabled (see SetPinPayload::pin_len doc).
        let mut buf = [0u8; 32];
        let plen = encode_set_pin(&[], &mut buf);
        v.push(encode_vector(
            "set_pin_empty_disables_lock",
            "set_pin",
            FRAME_SET_PIN,
            &buf[..plen],
            Json::Obj(vec![("pin", s(""))]),
        ));
    }
    {
        let name = b"T-Deck Alpha";
        let mut buf = [0u8; 40];
        let plen = encode_set_device_name(name, &mut buf);
        v.push(encode_vector(
            "set_device_name",
            "set_device_name",
            FRAME_SET_DEVICE_NAME,
            &buf[..plen],
            Json::Obj(vec![("name", s(std::str::from_utf8(name).unwrap()))]),
        ));
    }
    {
        // Empty name => clear the stored name (see SetDeviceNamePayload::name_len doc).
        let mut buf = [0u8; 40];
        let plen = encode_set_device_name(&[], &mut buf);
        v.push(encode_vector(
            "set_device_name_empty_clears",
            "set_device_name",
            FRAME_SET_DEVICE_NAME,
            &buf[..plen],
            Json::Obj(vec![("name", s(""))]),
        ));
    }
    v.push(encode_vector(
        "query_lock",
        "query_lock",
        FRAME_QUERY_LOCK,
        &[],
        Json::Obj(vec![]),
    ));
    v.push(encode_vector(
        "query_region",
        "query_region",
        FRAME_QUERY_REGION,
        &[],
        Json::Obj(vec![]),
    ));
    {
        let name = b"seattle";
        let mut buf = [0u8; 32];
        let plen = encode_set_region(name, &mut buf).expect("golden generator: set_region encode");
        v.push(encode_vector(
            "set_region",
            "set_region",
            FRAME_SET_REGION,
            &buf[..plen],
            Json::Obj(vec![("name", s(std::str::from_utf8(name).unwrap()))]),
        ));
    }
    {
        let name = b"#bay-area";
        let mut buf = [0u8; 32];
        let plen = encode_set_region(name, &mut buf).expect("golden generator: set_region encode");
        v.push(encode_vector(
            "set_region_hash_prefix",
            "set_region",
            FRAME_SET_REGION,
            &buf[..plen],
            Json::Obj(vec![("name", s(std::str::from_utf8(name).unwrap()))]),
        ));
    }
    {
        let mut buf = [0u8; 32];
        let plen = encode_set_region(b"", &mut buf).expect("golden generator: set_region clear");
        v.push(encode_vector(
            "set_region_empty_clears",
            "set_region",
            FRAME_SET_REGION,
            &buf[..plen],
            Json::Obj(vec![("name", s(""))]),
        ));
    }
    {
        let pin = *b"1234";
        let mut buf = [0u8; 8];
        let plen = encode_set_lock_pin(&pin, &mut buf);
        v.push(encode_vector(
            "set_lock_pin",
            "set_lock_pin",
            FRAME_SET_LOCK_PIN,
            &buf[..plen],
            Json::Obj(vec![("pin", s(std::str::from_utf8(&pin).unwrap()))]),
        ));
    }
    {
        let mut buf = [0u8; 8];
        let plen = encode_set_lock_config(LOCK_SCREEN_ENABLE, 300, &mut buf);
        v.push(encode_vector(
            "set_lock_config_enabled",
            "set_lock_config",
            FRAME_SET_LOCK_CONFIG,
            &buf[..plen],
            Json::Obj(vec![
                ("lock_flags", n(LOCK_SCREEN_ENABLE as i64)),
                ("lock_timeout_s", n(300)),
            ]),
        ));
    }
    {
        let mut buf = [0u8; 8];
        let plen = encode_set_lock_config(0, LOCK_TIMEOUT_MIN_S, &mut buf);
        v.push(encode_vector(
            "set_lock_config_disabled_min_timeout",
            "set_lock_config",
            FRAME_SET_LOCK_CONFIG,
            &buf[..plen],
            Json::Obj(vec![
                ("lock_flags", n(0)),
                ("lock_timeout_s", n(LOCK_TIMEOUT_MIN_S as i64)),
            ]),
        ));
    }
    v.push(encode_vector(
        "commit_provisioning",
        "commit_provisioning",
        FRAME_COMMIT_PROVISIONING,
        &[],
        Json::Obj(vec![]),
    ));
    v.push(encode_vector(
        "export_history",
        "export_history",
        FRAME_EXPORT_HISTORY,
        &[],
        Json::Obj(vec![]),
    ));
    v.push(encode_vector(
        "clear_history",
        "clear_history",
        FRAME_CLEAR_HISTORY,
        &[],
        Json::Obj(vec![]),
    ));

    v.push(encode_vector(
        "export_config",
        "export_config",
        FRAME_EXPORT_CONFIG,
        &[],
        Json::Obj(vec![]),
    ));
    {
        let mut buf = [0u8; 16];
        let plen = encode_import_config_begin(1, 2533, 0xCBF4_3926, &mut buf);
        v.push(encode_vector(
            "import_config_begin",
            "import_config_begin",
            FRAME_IMPORT_CONFIG_BEGIN,
            &buf[..plen],
            Json::Obj(vec![
                ("version", n(1)),
                ("total_len", n(2533)),
                ("crc32", n(0xCBF4_3926)),
            ]),
        ));
    }
    {
        let data: Vec<u8> = (0..131u16).map(|i| (i & 0xFF) as u8).collect();
        let data = &data[..128];
        let mut buf = [0u8; 160];
        let plen = encode_config_chunk(0x1234, data, &mut buf)
            .expect("golden generator: import_config_chunk encode");
        v.push(encode_vector(
            "import_config_chunk_max",
            "import_config_chunk",
            FRAME_IMPORT_CONFIG_CHUNK,
            &buf[..plen],
            Json::Obj(vec![("offset", n(0x1234)), ("data", hexj(data))]),
        ));
    }
    {
        let data = b"abc";
        let mut buf = [0u8; 160];
        let plen = encode_config_chunk(0, data, &mut buf)
            .expect("golden generator: import_config_chunk encode");
        v.push(encode_vector(
            "import_config_chunk_small",
            "import_config_chunk",
            FRAME_IMPORT_CONFIG_CHUNK,
            &buf[..plen],
            Json::Obj(vec![("offset", n(0)), ("data", hexj(data))]),
        ));
    }
    v.push(encode_vector(
        "import_config_commit",
        "import_config_commit",
        FRAME_IMPORT_CONFIG_COMMIT,
        &[],
        Json::Obj(vec![]),
    ));
    v.push(encode_vector(
        "import_config_abort",
        "import_config_abort",
        FRAME_IMPORT_CONFIG_ABORT,
        &[],
        Json::Obj(vec![]),
    ));

    // ── Responses (decode direction) ────────────────────────────────────────

    v.push(frame_only_vector("rsp_ok", FRAME_RSP_OK));
    v.push(rsp_error_vector("rsp_error", 7, b"bad pin"));
    v.push(rsp_error_vector("rsp_error_empty_msg", 1, b""));

    v.push(rsp_status_vector(
        "rsp_status_unprovisioned_zero",
        RspStatusPayload {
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
        },
    ));
    v.push(rsp_status_vector(
        "rsp_status_provisioned_with_gps_and_battery",
        RspStatusPayload {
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
            battery_level: 1,
            battery_confirmed: true,
        },
    ));

    v.push(rsp_status_truncated_vector(
        "rsp_status_legacy_55_byte_zero_raw_mv",
        RspStatusPayload {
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
            battery_level: 4,         // sliced off before decode — must not survive
            battery_confirmed: false, // sliced off before decode — must not survive
        },
        55,
    ));
    v.push(rsp_status_truncated_vector(
        "rsp_status_legacy_57_byte_zero_held_raw_mv",
        RspStatusPayload {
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
            battery_level: 2,         // sliced off before decode — must not survive
            battery_confirmed: false, // sliced off before decode — must not survive
        },
        57,
    ));
    v.push(rsp_status_truncated_vector(
        "rsp_status_legacy_59_byte_derived_level_confirmed_true",
        RspStatusPayload {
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
            battery_level: 4,         // sliced off before decode — must not survive
            battery_confirmed: false, // sliced off before decode — must not survive
        },
        59,
    ));

    v.push(rsp_identity_vector(
        "rsp_identity_no_name",
        [0xCCu8; 32],
        b"",
    ));
    v.push(rsp_identity_vector(
        "rsp_identity_with_name",
        [0xDDu8; 32],
        b"T-Deck Alpha",
    ));

    v.push(rsp_contact_vector(
        "rsp_contact",
        3,
        [0x44u8; 32],
        true,
        b"Bob",
    ));
    v.push(frame_only_vector(
        "rsp_contacts_done",
        FRAME_RSP_CONTACTS_DONE,
    ));

    v.push(rsp_channel_vector(
        "rsp_channel",
        1,
        0x7F,
        32,
        true,
        b"family",
    ));
    v.push(frame_only_vector(
        "rsp_channels_done",
        FRAME_RSP_CHANNELS_DONE,
    ));

    v.push(rsp_room_vector(
        "rsp_room_with_path",
        0,
        [0x5Eu8; 32],
        0xDEAD_BEEF,
        2,
        &[0x11, 0x22, 0x33],
        b"Lobby",
    ));
    v.push(rsp_room_vector(
        "rsp_room_no_path_yet",
        1,
        [0x5Fu8; 32],
        0,
        0,
        &[],
        b"New Room",
    ));
    v.push(frame_only_vector("rsp_rooms_done", FRAME_RSP_ROOMS_DONE));

    v.push(rsp_advert_vector(
        "rsp_advert",
        [0x2au8; 32],
        1_700_000_000,
        "Cadet Card",
    ));

    v.push(rsp_lock_vector(
        "rsp_lock_enabled_pin_set",
        LOCK_SCREEN_ENABLE,
        LOCK_TIMEOUT_DEFAULT_S,
        true,
    ));
    v.push(rsp_lock_vector(
        "rsp_lock_disabled_no_pin",
        0,
        LOCK_TIMEOUT_DEFAULT_S,
        false,
    ));

    v.push(rsp_region_vector("rsp_region_configured", b"seattle"));
    v.push(rsp_region_vector("rsp_region_unconfigured", b""));

    v.push(encode_vector(
        "query_device_info",
        "query_device_info",
        FRAME_QUERY_DEVICE_INFO,
        &[],
        Json::Obj(vec![]),
    ));
    // The two real board slugs, with the flags firmware-core derives for a
    // T-Deck Plus (display + physical keyboard) and a Heltec V4 TFT kit
    // (display + buzzer). The board field is fixed-width and zero-padded, so
    // these vectors also pin the padding, not just the slug bytes.
    v.push(rsp_device_info_vector(
        "rsp_device_info_tdeck_plus",
        b"tdeck-plus",
        DEVICE_INFO_PROTOCOL_VERSION,
        DEVICE_INFO_FLAG_HAS_DISPLAY | DEVICE_INFO_FLAG_PHYSICAL_KEYBOARD,
    ));
    v.push(rsp_device_info_vector(
        "rsp_device_info_heltec_v4",
        b"heltec-v4",
        DEVICE_INFO_PROTOCOL_VERSION,
        DEVICE_INFO_FLAG_HAS_DISPLAY | DEVICE_INFO_FLAG_BUZZER,
    ));

    v.push(rsp_history_entry_vector(
        "rsp_history_entry_received_dm",
        0,
        0x9A,
        HistoryMsgType::Dm,
        1_700_000_000,
        b"hello world",
        false,
    ));
    v.push(rsp_history_entry_vector(
        "rsp_history_entry_sent_grptxt_empty_text",
        5,
        0x33,
        HistoryMsgType::GrpTxt,
        1_700_000_100,
        b"",
        true,
    ));
    v.push(frame_only_vector(
        "rsp_history_done",
        FRAME_RSP_HISTORY_DONE,
    ));

    v.push(rsp_config_chunk_vector(
        "rsp_config_chunk",
        0x0102,
        b"secret backup slice",
    ));
    v.push(rsp_config_chunk_vector(
        "rsp_config_chunk_max_128",
        0x0000,
        &[0x5Au8; 128],
    ));
    v.push(rsp_config_done_vector(
        "rsp_config_done",
        2533,
        0xCBF4_3926,
        1,
    ));

    v
}

/// Render every golden vector as a pretty-printed JSON array.
pub fn golden_vectors_json() -> String {
    let vectors = build_vectors();
    let mut out = String::from("[\n");
    for (i, vec) in vectors.iter().enumerate() {
        out.push_str("  ");
        vec.to_json().write(&mut out);
        if i + 1 < vectors.len() {
            out.push(',');
        }
        out.push('\n');
    }
    out.push_str("]\n");
    out
}

// ── Config backup (.mcbk) golden vectors ────────────────────────────────────
//
// `site/provisioner/config-backup.js` is a hand port of
// `firmware_core::config_backup` (the `.mcbk` logical schema + CRC-32 +
// chunker). This generator emits full-backup vectors from the real Rust
// codec; `site/provisioner/config-backup.conformance.test.mjs` rebuilds each
// backup object, encodes it byte-for-byte, decodes the golden bytes back to
// the same fields, and checks the non-secret summary + chunk split.

fn backup_json(b: &firmware_core::config_backup::ConfigBackup) -> Json {
    use firmware_core::config_backup::*;
    let mut contacts = Vec::new();
    for c in &b.contacts[..b.contact_count as usize] {
        contacts.push(Json::Obj(vec![
            ("pubkey", hexj(&c.pubkey)),
            ("telemetry_enable", b_json(c.telemetry_enable)),
            ("role", n(c.role as i64)),
            ("display_name", hexj(&c.display_name)),
            ("display_name_len", n(c.display_name_len as i64)),
        ]));
    }
    let mut channels = Vec::new();
    for ch in &b.channels[..b.channel_count as usize] {
        channels.push(Json::Obj(vec![
            ("secret", hexj(&ch.secret)),
            ("key_len", n(ch.key_len as i64)),
            ("primary", b_json(ch.primary)),
            ("name", hexj(&ch.name)),
            ("name_len", n(ch.name_len as i64)),
        ]));
    }
    let mut rooms = Vec::new();
    for r in &b.rooms[..b.room_count as usize] {
        rooms.push(Json::Obj(vec![
            ("pubkey", hexj(&r.pubkey)),
            ("guest_password", hexj(&r.guest_password)),
            ("guest_password_len", n(r.guest_password_len as i64)),
        ]));
    }
    Json::Obj(vec![
        ("version", n(BACKUP_VERSION as i64)),
        ("flags", n(BACKUP_FLAGS_V1 as i64)),
        ("source_pubkey", hexj(&b.source_pubkey)),
        ("device_name", hexj(&b.device_name)),
        ("device_name_len", n(b.device_name_len as i64)),
        ("region_name", hexj(&b.region_name)),
        ("region_name_len", n(b.region_name_len as i64)),
        (
            "settings",
            Json::Obj(vec![
                ("notif_visual", b_json(b.settings.notif_visual)),
                ("notif_audible", b_json(b.settings.notif_audible)),
                ("lock_flags", n(b.settings.lock_flags as i64)),
                ("lock_timeout_s", n(b.settings.lock_timeout_s as i64)),
                (
                    "screen_sleep_timeout_s",
                    n(b.settings.screen_sleep_timeout_s as i64),
                ),
                (
                    "backlight_brightness",
                    n(b.settings.backlight_brightness as i64),
                ),
            ]),
        ),
        ("lock_pin", hexj(&b.lock_pin)),
        ("lock_pin_len", n(b.lock_pin_len as i64)),
        ("admin_pin", hexj(&b.admin_pin)),
        ("admin_pin_len", n(b.admin_pin_len as i64)),
        ("contacts", Json::Arr(contacts)),
        ("channels", Json::Arr(channels)),
        ("rooms", Json::Arr(rooms)),
    ])
}

fn b_json(v: bool) -> Json {
    Json::Bool(v)
}

fn backup_summary_json(b: &firmware_core::config_backup::ConfigBackup) -> Json {
    let s = b.summary();
    Json::Obj(vec![
        ("version", n(s.version as i64)),
        ("source_pubkey", hexj(&s.source_pubkey)),
        ("device_name", hexj(&s.device_name)),
        ("device_name_len", n(s.device_name_len as i64)),
        ("region_name", hexj(&s.region_name)),
        ("region_name_len", n(s.region_name_len as i64)),
        ("contact_count", n(s.contact_count as i64)),
        ("channel_count", n(s.channel_count as i64)),
        ("room_count", n(s.room_count as i64)),
        ("lock_enabled", b_json(s.lock_enabled)),
        ("lock_pin_set", b_json(s.lock_pin_set)),
        ("lock_timeout_s", n(s.lock_timeout_s as i64)),
        ("admin_pin_set", b_json(s.admin_pin_set)),
        ("notif_visual", b_json(s.notif_visual)),
        ("notif_audible", b_json(s.notif_audible)),
    ])
}

fn backup_vector_json(name: &'static str, b: &firmware_core::config_backup::ConfigBackup) -> Json {
    use firmware_core::config_backup::*;
    let bytes = encode_backup(b).expect("golden generator: encode_backup");
    let decoded = decode_backup(&bytes).expect("golden generator: decode_backup self-check");
    assert_eq!(&decoded, b, "{name}: backup self-roundtrip mismatch");
    let content_len = bytes.len() - BACKUP_CRC_LEN;
    let crc = crc32(&bytes[..content_len]);
    let mut chunks = Vec::new();
    for (i, chunk) in bytes.chunks(128).enumerate() {
        chunks.push(Json::Obj(vec![
            ("offset", n((i * 128) as i64)),
            ("data", hexj(chunk)),
        ]));
    }
    Json::Obj(vec![
        ("name", s(name)),
        ("backup_hex", hexj(&bytes)),
        ("total_len", n(bytes.len() as i64)),
        ("crc32", n(crc as i64)),
        ("backup", backup_json(&decoded)),
        ("summary", backup_summary_json(&decoded)),
        ("chunks", Json::Arr(chunks)),
    ])
}

fn sample_backup(name: &'static str) -> firmware_core::config_backup::ConfigBackup {
    use firmware_core::config_backup::*;
    let mut b = ConfigBackup::empty([0x11; 32]);
    match name {
        "empty_minimal" => b,
        "typical" => {
            b.device_name[..9].copy_from_slice(b"T-Deck-01");
            b.device_name_len = 9;
            b.region_name[..7].copy_from_slice(b"seattle");
            b.region_name_len = 7;
            b.settings = BackupRuntimeSettings {
                notif_visual: false,
                notif_audible: true,
                lock_flags: 1,
                lock_timeout_s: 900,
                screen_sleep_timeout_s: 45,
                backlight_brightness: 75,
            };
            b.lock_pin = *b"4821";
            b.lock_pin_len = 4;
            b.admin_pin[..4].copy_from_slice(b"1234");
            b.admin_pin_len = 4;
            b.contact_count = 3;
            for (i, (byte, role, nm)) in [
                (0x21u8, 0u8, &b"Alice"[..]),
                (0x22u8, 0u8, &b"Bob"[..]),
                (0x33u8, 3u8, &b"Lobby"[..]),
            ]
            .into_iter()
            .enumerate()
            {
                b.contacts[i] = firmware_core::config_store::Contact {
                    pubkey: [byte; 32],
                    telemetry_enable: byte % 2 == 0,
                    role,
                    display_name: {
                        let mut a = [0u8; 32];
                        a[..nm.len()].copy_from_slice(nm);
                        a
                    },
                    display_name_len: nm.len() as u8,
                };
            }
            b.channel_count = 2;
            for (i, (byte, key_len, primary, nm)) in [
                (0x44u8, 32u8, true, &b"family"[..]),
                (0x55u8, 16u8, false, &b"ops"[..]),
            ]
            .into_iter()
            .enumerate()
            {
                let mut secret = [0u8; 32];
                secret[..key_len as usize].fill(byte);
                let mut a = [0u8; 32];
                a[..nm.len()].copy_from_slice(nm);
                b.channels[i] = firmware_core::config_store::Channel {
                    secret,
                    key_len,
                    primary,
                    name: a,
                    name_len: nm.len() as u8,
                };
            }
            b.room_count = 1;
            b.rooms[0] = BackupRoom {
                pubkey: [0x33; 32],
                guest_password: {
                    let mut p = [0u8; 16];
                    p[..7].copy_from_slice(b"hunter2");
                    p
                },
                guest_password_len: 7,
            };
            b
        }
        "max_size" => {
            b.source_pubkey = [0xAB; 32];
            b.device_name = [b'N'; 32];
            b.device_name_len = 32;
            b.region_name = [b'R'; 31];
            b.region_name_len = 31;
            b.settings = BackupRuntimeSettings {
                notif_visual: true,
                notif_audible: true,
                lock_flags: 3,
                lock_timeout_s: 3600,
                screen_sleep_timeout_s: 120,
                backlight_brightness: 10,
            };
            b.lock_pin = *b"9876";
            b.lock_pin_len = 4;
            b.admin_pin = [b'X'; 16];
            b.admin_pin_len = 16;
            b.contact_count = 16;
            for (i, slot) in b.contacts.iter_mut().enumerate() {
                *slot = firmware_core::config_store::Contact {
                    pubkey: [0x10 + i as u8; 32],
                    telemetry_enable: i % 2 == 0,
                    role: 3,
                    display_name: [b'C'; 32],
                    display_name_len: 32,
                };
            }
            b.channel_count = 8;
            for (i, slot) in b.channels.iter_mut().enumerate() {
                let key_len = if i % 2 == 0 { 32u8 } else { 16u8 };
                let mut secret = [0u8; 32];
                secret[..key_len as usize].fill(0x60 + i as u8);
                *slot = firmware_core::config_store::Channel {
                    secret,
                    key_len,
                    primary: i == 0,
                    name: [b'H'; 32],
                    name_len: 32,
                };
            }
            b.room_count = 16;
            for (i, slot) in b.rooms.iter_mut().enumerate() {
                *slot = BackupRoom {
                    pubkey: [0x10 + i as u8; 32],
                    guest_password: [b'P'; 16],
                    guest_password_len: 16,
                };
            }
            b
        }
        _ => unreachable!(),
    }
}

/// Render the `.mcbk` backup golden vectors as JSON.
pub fn config_backup_vectors_json() -> String {
    let vectors = [
        backup_vector_json("empty_minimal", &sample_backup("empty_minimal")),
        backup_vector_json("typical", &sample_backup("typical")),
        backup_vector_json("max_size", &sample_backup("max_size")),
    ];
    let mut out = String::from("[\n");
    for (i, vec) in vectors.iter().enumerate() {
        out.push_str("  ");
        vec.write(&mut out);
        if i + 1 < vectors.len() {
            out.push(',');
        }
        out.push('\n');
    }
    out.push_str("]\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every vector's `frame_hex` must decode (via the REAL `decode_frame`)
    /// back to exactly its own recorded `frame_type`/`payload_hex` — this is
    /// the generator's own self-check, independent of the JS side.
    #[test]
    fn golden_vectors_are_internally_consistent() {
        let vectors = build_vectors();
        assert!(!vectors.is_empty(), "generator produced zero vectors");
        for vec in &vectors {
            let frame_bytes = hex::decode(&vec.frame_hex)
                .unwrap_or_else(|e| panic!("{}: frame_hex is not valid hex: {e}", vec.name));
            let (frame_type, payload) = decode_frame(&frame_bytes)
                .unwrap_or_else(|e| panic!("{}: frame_hex does not decode: {e:?}", vec.name));
            assert_eq!(
                frame_type, vec.frame_type,
                "{}: frame_type mismatch",
                vec.name
            );
            assert_eq!(
                hex::encode(payload),
                vec.payload_hex,
                "{}: payload_hex mismatch",
                vec.name
            );
        }
    }

    /// Every vector name is unique — the JS harness indexes by name for
    /// failure reporting, and a duplicate would silently shadow a case.
    #[test]
    fn golden_vector_names_are_unique() {
        let vectors = build_vectors();
        let mut names: Vec<&str> = vectors.iter().map(|v| v.name).collect();
        names.sort_unstable();
        let mut deduped = names.clone();
        deduped.dedup();
        assert_eq!(names.len(), deduped.len(), "duplicate vector name found");
    }

    /// Sanity check on the emitted JSON's gross shape (matching bracket
    /// counts) — a cheap guard against a malformed writer, independent of
    /// actually parsing JSON (this crate has no JSON parser).
    #[test]
    fn golden_vectors_json_is_balanced() {
        let json = golden_vectors_json();
        assert_eq!(json.matches('{').count(), json.matches('}').count());
        assert_eq!(json.matches('[').count(), json.matches(']').count());
        assert!(json.trim_start().starts_with('['));
    }

    #[test]
    fn config_backup_golden_vectors_are_internally_consistent() {
        let json = config_backup_vectors_json();
        assert_eq!(json.matches('{').count(), json.matches('}').count());
        assert_eq!(json.matches('[').count(), json.matches(']').count());
        assert!(json.contains("\"max_size\""));
        for name in ["empty_minimal", "typical", "max_size"] {
            let b = sample_backup(name);
            let enc = firmware_core::config_backup::encode_backup(&b).unwrap();
            assert_eq!(
                firmware_core::config_backup::decode_backup(&enc).unwrap(),
                b
            );
            if name == "max_size" {
                assert_eq!(enc.len(), firmware_core::config_backup::MAX_BACKUP_LEN);
            }
        }
    }
}
